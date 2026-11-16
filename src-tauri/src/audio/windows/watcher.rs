//! Keeps one capture stream per running selected app and mixes them into the history.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{Owned, Result};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

use super::process_loopback::Stream;
use super::sessions;
use crate::audio::mixer::{mix, History};
use crate::audio::{Selection, SAMPLE_RATE};

/// Mixer tick.
const TICK: Duration = Duration::from_millis(50);
/// ponytail: polls the process list instead of WMI start/stop events. One snapshot every
/// 2 s is cheap; an app that starts plays at most 2 s before capture picks it up.
const SCAN: Duration = Duration::from_secs(2);

pub fn run(apps: Selection, history: Arc<History>, stop: Arc<AtomicBool>) {
    let mut streams: Vec<Stream> = Vec::new();
    let mut out = Vec::with_capacity(SAMPLE_RATE as usize);
    let start = Instant::now();
    let mut produced = 0u64;
    let mut next_scan = start;

    while !stop.load(Ordering::Relaxed) {
        if Instant::now() >= next_scan {
            rescan(&apps, &mut streams);
            next_scan += SCAN;
        }
        // Emit exactly as many samples as wall-clock time says are due, so the history
        // stays in real time even if no selected app is running.
        let due = start.elapsed().as_micros() as u64 * u64::from(SAMPLE_RATE) / 1_000_000;
        mix(
            (due - produced) as usize,
            streams.iter_mut().map(|s| &mut s.cons),
            &mut out,
        );
        produced = due;
        history.push(&out);
        thread::sleep(TICK);
    }
    // Dropping `streams` stops and joins every capture thread.
}

fn rescan(apps: &Selection, streams: &mut Vec<Stream>) {
    let procs = match processes() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("capture: process list failed: {e}");
            return;
        }
    };
    let roots = match apps {
        Selection::Only(apps) => roots(&procs, apps),
        // ponytail: lists the audio sessions each 2 s. IAudioSessionNotification gives
        // events, if this ever shows up in a profile.
        Selection::Except(excluded) => match sessions::pids() {
            Ok(sessions) => {
                let pids: Vec<u32> = sessions.iter().map(|s| s.0).collect();
                except_roots(&procs, &pids, excluded)
            }
            Err(e) => {
                eprintln!("capture: session list failed: {e}");
                return;
            }
        },
    };
    let roots = outside_tree(&procs, roots, std::process::id());
    streams.retain(|s| {
        let keep = !s.finished() && roots.iter().any(|r| r.pid == s.pid);
        if !keep {
            eprintln!("capture: stopped {} (pid {})", s.exe, s.pid);
        }
        keep
    });
    for r in roots {
        if streams.iter().any(|s| s.pid == r.pid) {
            continue;
        }
        match Stream::start(r.pid, r.exe.clone()) {
            Ok(s) => {
                eprintln!("capture: started {} (pid {})", r.exe, r.pid);
                streams.push(s);
            }
            Err(e) => eprintln!("capture: couldn't start {}: {e}", r.exe),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    /// Lowercase executable name.
    pub exe: String,
}

pub fn processes() -> Result<Vec<Proc>> {
    // SAFETY: plain Toolhelp calls on a snapshot handle we own.
    unsafe {
        let snap = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..std::mem::zeroed()
        };
        let mut procs = Vec::new();
        let mut more = Process32FirstW(*snap, &mut entry).is_ok();
        while more {
            let name = &entry.szExeFile;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            procs.push(Proc {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                exe: String::from_utf16_lossy(&name[..len]).to_lowercase(),
            });
            more = Process32NextW(*snap, &mut entry).is_ok();
        }
        Ok(procs)
    }
}

/// The top process of each running selected app: one whose parent isn't the same
/// executable. Capture includes the whole process tree under it, which matters for
/// browsers, whose audio plays from a child process.
/// ponytail: O(n²) over ~300 processes every 2 s; use a HashMap if that ever matters.
pub fn roots<'a>(procs: &'a [Proc], apps: &[String]) -> Vec<&'a Proc> {
    procs
        .iter()
        .filter(|p| apps.contains(&p.exe))
        .filter(|p| !procs.iter().any(|q| q.pid == p.parent && q.exe == p.exe))
        .collect()
}

/// More levels than a real process tree has. It also ends a loop of reused process IDs.
const DEPTH: usize = 32;

/// The processes above `p`, nearest first.
fn ancestors<'a>(procs: &'a [Proc], p: &'a Proc) -> impl Iterator<Item = &'a Proc> {
    std::iter::successors(Some(p), |c| {
        procs.iter().find(|q| q.pid == c.parent && q.pid != c.pid)
    })
    .skip(1)
    .take(DEPTH)
}

/// `p` is the process `top`, or a process below it.
pub fn within(procs: &[Proc], p: &Proc, top: u32) -> bool {
    p.pid == top || ancestors(procs, p).any(|a| a.pid == top)
}

/// Tune must not hear itself: the app window plays song clips from Tune's own WebView2
/// processes (M5.5). `own` is Tune's process ID. This leaves out a root in Tune's process
/// tree, and a root above Tune, because a stream takes the whole tree below its root.
/// ponytail: trusts the parent process IDs, as `except_roots` does. Windows uses an ID
/// again after a process ends, so an app whose dead parent had Tune's ID looks like
/// Tune's child and gets no capture. Compare the process start times if that shows up.
pub fn outside_tree<'a>(procs: &'a [Proc], roots: Vec<&'a Proc>, own: u32) -> Vec<&'a Proc> {
    let tune = procs.iter().find(|p| p.pid == own);
    roots
        .into_iter()
        .filter(|r| !within(procs, r, own) && !tune.is_some_and(|t| within(procs, t, r.pid)))
        .collect()
}

/// What to capture in "All apps except": the top process of each app that has an audio
/// session (`sessions` are process IDs), with no excluded app in reach. A stream takes a
/// whole process tree and one stream can leave out only one tree, so Tune never uses the
/// exclude mode here. It leaves out:
/// - a session below an excluded app, with any name (the new Teams plays its sound from a
///   WebView2 child process). A browser that an excluded app started is left out too,
///   until the browser starts again. That is the safe side;
/// - a tree with an excluded app in it;
/// - a tree with a different capture target in it (Explorer, above most apps), so no app
///   is in two streams.
pub fn except_roots<'a>(procs: &'a [Proc], sessions: &[u32], excluded: &[String]) -> Vec<&'a Proc> {
    let is_excluded = |p: &Proc| excluded.contains(&p.exe);
    let mut tops: Vec<&Proc> = Vec::new();
    for p in procs.iter().filter(|p| sessions.contains(&p.pid)) {
        if is_excluded(p) || ancestors(procs, p).any(is_excluded) {
            continue;
        }
        let top = ancestors(procs, p)
            .take_while(|a| a.exe == p.exe)
            .last()
            .unwrap_or(p);
        if !tops.iter().any(|t| t.pid == top.pid) {
            tops.push(top);
        }
    }
    let unsafe_tree = |top: &Proc| {
        procs.iter().any(|q| {
            (is_excluded(q) || tops.iter().any(|t| t.pid == q.pid))
                && ancestors(procs, q).any(|a| a.pid == top.pid)
        })
    };
    tops.iter().copied().filter(|t| !unsafe_tree(t)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, parent: u32, exe: &str) -> Proc {
        Proc {
            pid,
            parent,
            exe: exe.into(),
        }
    }

    #[test]
    fn roots_picks_the_top_of_each_selected_tree_only() {
        let procs = [
            proc(1, 0, "explorer.exe"),
            proc(10, 1, "chrome.exe"),
            proc(11, 10, "chrome.exe"), // audio utility child: covered by 10's tree
            proc(12, 10, "chrome.exe"),
            proc(20, 1, "vlc.exe"),
            proc(21, 1, "vlc.exe"),     // second VLC window: its own root
            proc(30, 1, "discord.exe"), // not selected: never captured
            proc(31, 30, "discord.exe"),
        ];
        let apps = ["chrome.exe".to_string(), "vlc.exe".to_string()];
        let pids: Vec<u32> = roots(&procs, &apps).iter().map(|p| p.pid).collect();
        assert_eq!(pids, [10, 20, 21]);
    }

    fn except(procs: &[Proc], sessions: &[u32], excluded: &[&str]) -> Vec<u32> {
        let excluded: Vec<String> = excluded.iter().map(|s| s.to_string()).collect();
        let roots = except_roots(procs, sessions, &excluded);
        roots.iter().map(|p| p.pid).collect()
    }

    #[test]
    fn except_takes_each_app_with_a_session_and_never_an_excluded_one() {
        let procs = [
            proc(1, 0, "explorer.exe"),
            proc(10, 1, "chrome.exe"),
            proc(11, 10, "chrome.exe"), // plays the audio
            proc(20, 1, "vlc.exe"),     // no audio session: no stream
            proc(30, 1, "discord.exe"),
            proc(31, 30, "discord.exe"),
            proc(40, 1, "ms-teams.exe"),
            proc(41, 40, "msedgewebview2.exe"), // Teams' audio, with a different name
            proc(50, 1, "spotify.exe"),
        ];
        let excluded = ["discord.exe", "ms-teams.exe"];
        assert_eq!(except(&procs, &[11, 31, 41, 50], &excluded), [10, 50]);
        // With nothing excluded, the call apps are apps like any other.
        assert_eq!(except(&procs, &[11, 31, 41, 50], &[]), [10, 30, 41, 50]);
    }

    #[test]
    fn except_leaves_out_a_tree_that_holds_an_excluded_app_or_a_different_target() {
        let procs = [
            proc(1, 0, "explorer.exe"), // has a session, and all the apps are below it
            proc(10, 1, "chrome.exe"),
            proc(30, 1, "discord.exe"),
            proc(60, 1, "launcher.exe"), // has a session, and it started Zoom
            proc(61, 60, "zoom.exe"),
        ];
        let excluded = ["discord.exe", "zoom.exe"];
        assert_eq!(except(&procs, &[1, 10, 60], &excluded), [10]);
        // Explorer alone holds Discord, so it stays out.
        assert_eq!(except(&procs, &[1], &excluded), [] as [u32; 0]);
        // No excluded app runs: Explorer still loses to the app below it.
        assert_eq!(except(&procs[..2], &[1, 10], &excluded), [10]);
    }

    #[test]
    fn tune_never_captures_its_own_process_tree() {
        let procs = [
            proc(1, 0, "explorer.exe"),
            proc(10, 1, "chrome.exe"),
            proc(70, 1, "tune.exe"),
            proc(71, 70, "msedgewebview2.exe"), // Tune's WebView2
            proc(72, 71, "msedgewebview2.exe"), // plays the clip
            proc(80, 1, "outlook.exe"),
            proc(81, 80, "msedgewebview2.exe"), // a different app's WebView2
        ];
        let pids = |roots: Vec<&Proc>| -> Vec<u32> {
            let roots = outside_tree(&procs, roots, 70);
            roots.iter().map(|p| p.pid).collect()
        };

        // "Only these apps", with WebView2 ticked.
        let only = ["chrome.exe".to_string(), "msedgewebview2.exe".to_string()];
        assert_eq!(pids(roots(&procs, &only)), [10, 81]);
        // "All apps except": the clip has an audio session.
        assert_eq!(pids(except_roots(&procs, &[10, 72, 81], &[])), [10, 81]);
        // Tune itself is not a target, and Explorer's tree has Tune in it.
        assert_eq!(pids(vec![&procs[0], &procs[2], &procs[1]]), [10]);
        // Tune isn't in the list (a test with a different process ID): nothing changes.
        let all: Vec<&Proc> = procs.iter().collect();
        assert_eq!(outside_tree(&procs, all, 999).len(), procs.len());
    }

    #[test]
    fn roots_handles_a_child_whose_parent_has_exited() {
        let procs = [proc(11, 10, "chrome.exe")];
        let pids: Vec<u32> = roots(&procs, &["chrome.exe".to_string()])
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, [11]);
    }
}
