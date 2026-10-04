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
use crate::audio::mixer::{mix, History};
use crate::audio::SAMPLE_RATE;

/// Mixer tick.
const TICK: Duration = Duration::from_millis(50);
/// ponytail: polls the process list instead of WMI start/stop events. One snapshot every
/// 2 s is cheap; an app that starts plays at most 2 s before capture picks it up.
const SCAN: Duration = Duration::from_secs(2);

pub fn run(apps: Vec<String>, history: Arc<History>, stop: Arc<AtomicBool>) {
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

fn rescan(apps: &[String], streams: &mut Vec<Stream>) {
    let procs = match processes() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("capture: process list failed: {e}");
            return;
        }
    };
    let roots = roots(&procs, apps);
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
