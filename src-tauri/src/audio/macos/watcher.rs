//! Keeps one tap per selected app that plays, and mixes them into the history.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::processes::{self, AppAudio};
use super::tap::Tap;
use crate::audio::mixer::{mix, History};
use crate::audio::{Selection, SAMPLE_RATE};

/// Mixer tick.
const TICK: Duration = Duration::from_millis(50);
/// ponytail: polls Core Audio's process list instead of listening for its changes. One
/// look every 2 s is cheap; an app that starts to play is heard at most 2 s later.
const SCAN: Duration = Duration::from_secs(2);
/// A tap stays this long after its app stops playing, so a paused video that plays
/// again loses nothing. After that it goes, so silent apps cost nothing.
const IDLE: Duration = Duration::from_secs(60);
/// An app that plays but gives only zeros for this long has no permission (see `warn`).
const SILENT: Duration = Duration::from_secs(4);
/// After a tap whose IO stood still, the next try waits this long, then twice as long
/// each time, up to `MAX_RETRY`.
const FIRST_RETRY: Duration = Duration::from_secs(4);
const MAX_RETRY: Duration = Duration::from_secs(120);

/// A tap and what the watcher remembers about it.
struct Live {
    tap: Tap,
    /// IO cycles at the last scan, to see that the IOProc still runs.
    cycles: u64,
}

/// What the watcher remembers between scans.
#[derive(Default)]
struct Memory {
    /// When each app last played.
    played: HashMap<String, Instant>,
    /// Apps whose tap stalled: no new tap before the time, and the wait for the next one.
    retry: HashMap<String, (Instant, Duration)>,
    /// Messages already logged, so each shows once.
    said: HashSet<String>,
}

pub fn run(apps: Selection, history: Arc<History>, stop: Arc<AtomicBool>) {
    let mut live: Vec<Live> = Vec::new();
    let mut memory = Memory::default();
    let mut out = Vec::with_capacity(SAMPLE_RATE as usize);
    let start = Instant::now();
    let mut produced = 0u64;
    let mut next_scan = start;

    while !stop.load(Ordering::Relaxed) {
        if Instant::now() >= next_scan {
            rescan(&apps, &mut live, &mut memory, &stop);
            next_scan += SCAN;
        }
        // Emit exactly as many samples as wall-clock time says are due, so the history
        // stays in real time even if no selected app plays.
        let due = start.elapsed().as_micros() as u64 * u64::from(SAMPLE_RATE) / 1_000_000;
        mix(
            (due - produced) as usize,
            live.iter_mut().map(|l| &mut l.tap.cons),
            &mut out,
        );
        produced = due;
        history.push(&out);
        thread::sleep(TICK);
    }
    // Dropping `live` stops every tap and releases its Core Audio objects.
}

fn rescan(apps: &Selection, live: &mut Vec<Live>, memory: &mut Memory, stop: &AtomicBool) {
    let procs = match processes::audio_procs() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("capture: process list failed: {e}");
            return;
        }
    };
    let own = std::process::id() as i32;
    let table = processes::load(procs.iter().map(|p| p.pid).chain([own]));
    let wanted = processes::targets(&table, processes::group(&table, &procs, own), apps);
    let now = Instant::now();
    for w in wanted.iter().filter(|w| w.playing) {
        memory.played.insert(w.id.clone(), now);
    }
    let recent = |id: &str, played: &HashMap<String, Instant>| {
        played.get(id).is_some_and(|&t| now - t <= IDLE)
    };

    live.retain_mut(|l| {
        let why = match wanted.iter().find(|w| w.id == l.tap.app) {
            None => Some("not selected or gone"),
            Some(w) if w.objects != l.tap.objects => Some("its processes changed"),
            Some(w) => {
                let cycles = l.tap.health.cycles.load(Ordering::Relaxed);
                // A tap's IO starts when its app plays (even if the tap came first) and
                // then runs on, through pauses. An app that plays while its IO stands
                // still lost its tap (an audio server restart, say): make a new one.
                let stalled = w.playing && cycles == l.cycles && now - l.tap.started > SCAN;
                if cycles != l.cycles {
                    memory.retry.remove(&w.id);
                }
                l.cycles = cycles;
                if !recent(&w.id, &memory.played) {
                    Some("silent for a minute")
                } else if l.tap.rate_changed() {
                    Some("the output rate changed")
                } else if stalled {
                    let wait = memory
                        .retry
                        .get(&w.id)
                        .map_or(FIRST_RETRY, |&(_, wait)| (wait * 2).min(MAX_RETRY));
                    memory.retry.insert(w.id.clone(), (now + wait, wait));
                    if memory.said.insert(format!("stall {}", w.id)) {
                        eprintln!(
                            "capture: the tap of {} stopped running; trying again later",
                            w.id
                        );
                    }
                    // Logged once, above.
                    return false;
                } else {
                    warn(w, &l.tap, &mut memory.said);
                    None
                }
            }
        };
        if let Some(why) = why {
            eprintln!("capture: stopped {} ({why})", l.tap.app);
        }
        why.is_none()
    });

    for w in wanted {
        // `stop` waits for this thread, and making a tap takes a moment: look between taps.
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // A new app gets a tap when it plays. An app that played within IDLE gets its tap
        // back at once (its processes or the output rate changed): a tap made while the
        // app is silent starts by itself when the app plays, so nothing is lost on resume.
        let due = memory.retry.get(&w.id).is_none_or(|&(at, _)| now >= at);
        if !recent(&w.id, &memory.played) || !due || live.iter().any(|l| l.tap.app == w.id) {
            continue;
        }
        match Tap::start(&w.id, w.objects.clone()) {
            Ok(tap) => {
                eprintln!(
                    "capture: started {} ({} processes, {} Hz)",
                    w.id,
                    w.objects.len(),
                    tap.rate
                );
                memory.said.remove(&format!("fail {}", w.id));
                live.push(Live { tap, cycles: 0 });
            }
            // Once per app, not every 2 s.
            Err(e) => {
                if memory.said.insert(format!("fail {}", w.id)) {
                    eprintln!("capture: couldn't start {}: {e}", w.id);
                }
            }
        }
    }
}

/// Without the "System Audio Recording" permission, a tap runs but gives only zeros. If an
/// app plays and its tap has heard nothing for a few seconds, say so once.
fn warn(app: &AppAudio, tap: &Tap, said: &mut HashSet<String>) {
    let silent = !tap.health.heard.load(Ordering::Relaxed) && tap.started.elapsed() > SILENT;
    if app.playing && silent && said.insert(format!("silent {}", app.id)) {
        eprintln!(
            "capture: {} plays, but its tap hears only silence. Is Tune allowed under System \
             Settings > Privacy & Security > Screen & System Audio Recording?",
            app.id
        );
    }
}
