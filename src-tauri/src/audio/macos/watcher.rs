//! Keeps one tap per selected app that plays, and mixes them into the history.

use std::collections::HashSet;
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

/// A tap and what the watcher remembers about it.
struct Live {
    tap: Tap,
    /// IO cycles at the last scan, to see that the IOProc still runs.
    cycles: u64,
    /// When the app last played.
    played: Instant,
}

pub fn run(apps: Selection, history: Arc<History>, stop: Arc<AtomicBool>) {
    let mut live: Vec<Live> = Vec::new();
    let mut said = HashSet::new();
    let mut out = Vec::with_capacity(SAMPLE_RATE as usize);
    let start = Instant::now();
    let mut produced = 0u64;
    let mut next_scan = start;

    while !stop.load(Ordering::Relaxed) {
        if Instant::now() >= next_scan {
            rescan(&apps, &mut live, &mut said);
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

fn rescan(apps: &Selection, live: &mut Vec<Live>, said: &mut HashSet<String>) {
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

    live.retain_mut(|l| {
        let why = match wanted.iter().find(|w| w.id == l.tap.app) {
            None => Some("not selected or gone"),
            Some(w) if w.objects != l.tap.objects => Some("its processes changed"),
            Some(w) => {
                if w.playing {
                    l.played = now;
                }
                let cycles = l.tap.health.cycles.load(Ordering::Relaxed);
                // The IO of a tap starts when its app first plays and then runs on,
                // through pauses. An app that plays while its IO stands still lost its
                // tap (an audio server restart, say): make a new one.
                let stalled = w.playing && cycles == l.cycles && now - l.tap.started > SCAN;
                l.cycles = cycles;
                if now - l.played > IDLE {
                    Some("silent for a minute")
                } else if l.tap.rate_changed() {
                    Some("the output rate changed")
                } else if stalled {
                    Some("its IO stopped")
                } else {
                    warn(w, &l.tap, said);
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
        // A tap starts when the app plays; it stays through pauses (see IDLE).
        if !w.playing || live.iter().any(|l| l.tap.app == w.id) {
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
                said.remove(&format!("fail {}", w.id));
                live.push(Live {
                    tap,
                    cycles: 0,
                    played: now,
                });
            }
            // Once per app, not every 2 s.
            Err(e) => {
                if said.insert(format!("fail {}", w.id)) {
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
