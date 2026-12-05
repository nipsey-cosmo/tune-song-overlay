//! Which app plays each audio process's sound, for the app picker and the taps.
//!
//! Core Audio lists a "process object" for each process that has used audio. Browsers and
//! web views play from helper processes: Chrome from "Google Chrome Helper" (a child of
//! Chrome), Safari from `com.apple.WebKit.GPU`, an XPC service whose parent is launchd, so
//! the parent process doesn't lead to Safari. macOS itself tracks which app is
//! *responsible* for each process (TCC asks for permissions in that app's name), and
//! `responsibility_get_pid_responsible_for_pid` reads it. That's the owner Tune uses.
//!
//! An app's id is its lowercase bundle id ("com.google.chrome"). A process whose owner
//! isn't an app (a daemon, or a command-line tool that disclaimed its terminal) has the
//! lowercase name of its owner's executable as its id ("afplay").

use std::collections::HashMap;

use objc2_core_audio::{
    kAudioHardwarePropertyProcessObjectList, kAudioProcessPropertyIsRunningOutput,
    kAudioProcessPropertyPID, AudioObjectID,
};

use super::ca;
use crate::audio::{AppInfo, Selection};

extern "C" {
    /// The process that macOS holds responsible for `pid`: the app for its helpers and XPC
    /// services, the terminal app for a command run in it, else `pid` itself. Private, but
    /// exported by libSystem since macOS 10.14 and used by Chromium, LLDB and others. -1 if
    /// `pid` doesn't exist.
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
}

/// One Core Audio process object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioProc {
    pub object: AudioObjectID,
    pub pid: i32,
    /// It plays sound now.
    pub output: bool,
}

/// What Tune knows about a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub responsible: i32,
    /// Lowercase executable file name.
    pub exe: String,
    /// Set if the process is an app: its lowercase bundle id and its name.
    pub app: Option<(String, String)>,
}

/// The processes that matter this round, by process ID.
pub type Table = HashMap<i32, Info>;

/// The audio of one app: every process object it owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppAudio {
    /// As `AppInfo::exe`.
    pub id: String,
    pub name: Option<String>,
    /// The owner is an app, not a daemon or a command-line tool.
    pub is_app: bool,
    pub playing: bool,
    /// Sorted, so two lists compare equal when the processes are the same.
    pub objects: Vec<AudioObjectID>,
}

/// The process that owns `pid`'s sound.
pub fn owner(table: &Table, pid: i32) -> i32 {
    match table.get(&pid) {
        Some(info) if info.responsible > 0 && table.contains_key(&info.responsible) => {
            info.responsible
        }
        _ => pid,
    }
}

/// The sound of `pid` is Tune's own: the app window plays song clips (DESIGN.md §5.1,
/// M5.5) from Tune's WebKit processes. `own` is Tune's process ID. Tune's processes are
/// the ones macOS holds Tune responsible for: its WebKit XPC services, and any child it
/// starts. (Unlike Windows, the parent process doesn't matter: a child that disclaims
/// Tune is a program of its own, which is how the hardware test starts its players.)
/// When Tune runs from a terminal (`tauri dev`), the terminal is responsible for Tune, and
/// WebKit may give its processes Tune's responsible process instead of Tune; a WebKit
/// process that shares Tune's responsible process is Tune's too.
pub fn is_tune(table: &Table, pid: i32, own: i32) -> bool {
    if pid == own || owner(table, pid) == own {
        return true;
    }
    let tune_owner = owner(table, own);
    let webkit = table
        .get(&pid)
        .is_some_and(|i| i.exe.starts_with("com.apple.webkit."));
    tune_owner != own && webkit && owner(table, pid) == tune_owner
}

/// Groups the audio processes by owning app, without Tune's own. In A–Z order of id.
pub fn group(table: &Table, procs: &[AudioProc], own: i32) -> Vec<AppAudio> {
    let mut apps: Vec<AppAudio> = Vec::new();
    for p in procs {
        if is_tune(table, p.pid, own) {
            continue;
        }
        let o = owner(table, p.pid);
        let info = table.get(&o);
        let (id, name, is_app) = match info.and_then(|i| i.app.clone()) {
            Some((bundle, name)) => (bundle, Some(name), true),
            None => match info {
                Some(i) if !i.exe.is_empty() => (i.exe.clone(), None, false),
                // The process ended while we looked. It has no sound to capture.
                _ => continue,
            },
        };
        match apps.iter_mut().find(|a| a.id == id) {
            Some(a) => {
                a.playing |= p.output;
                a.objects.push(p.object);
            }
            None => apps.push(AppAudio {
                id,
                name,
                is_app,
                playing: p.output,
                objects: vec![p.object],
            }),
        }
    }
    for a in &mut apps {
        a.objects.sort_unstable();
        a.objects.dedup();
    }
    apps.sort_by(|a, b| a.id.cmp(&b.id));
    apps
}

/// The apps to tap. "All apps except" takes apps only, never a daemon or a tool: FaceTime
/// plays its calls from `avconferenced`, a daemon with no app, and a call app could do the
/// same. That's the safe side of hard constraint 2. "Only these apps" takes what the user
/// ticked.
pub fn targets(apps: Vec<AppAudio>, selection: &Selection) -> Vec<AppAudio> {
    apps.into_iter()
        .filter(|a| match selection {
            Selection::Only(_) => selection.wants(&a.id),
            Selection::Except(_) => a.is_app && selection.wants(&a.id),
        })
        .collect()
}

/// Every Core Audio process object, now.
pub fn audio_procs() -> ca::Result<Vec<AudioProc>> {
    let objects: Vec<AudioObjectID> =
        ca::get_list(ca::SYSTEM, kAudioHardwarePropertyProcessObjectList)?;
    Ok(objects
        .into_iter()
        .filter_map(|object| {
            // A process that ends between the list and here fails: leave it out.
            let pid: i32 = ca::get(object, kAudioProcessPropertyPID).ok()?;
            let output: u32 = ca::get(object, kAudioProcessPropertyIsRunningOutput).ok()?;
            Some(AudioProc {
                object,
                pid,
                output: output != 0,
            })
        })
        .collect())
}

/// Looks up the processes that `group` and `is_tune` need: each of `pids` and the
/// process responsible for it. A process that has ended is left out.
pub fn load(pids: impl IntoIterator<Item = i32>) -> Table {
    let mut table = Table::new();
    let mut todo: Vec<i32> = pids.into_iter().collect();
    while let Some(pid) = todo.pop() {
        if pid <= 0 || table.contains_key(&pid) {
            continue;
        }
        let Some(exe) = exe(pid) else { continue };
        // SAFETY: a plain query; it returns -1 for a process that doesn't exist.
        let responsible = unsafe { responsibility_get_pid_responsible_for_pid(pid) };
        // The responsible process is responsible for itself, so this ends.
        todo.push(responsible);
        let app = app(pid);
        table.insert(
            pid,
            Info {
                responsible,
                exe,
                app,
            },
        );
    }
    table
}

/// The app list for the picker: each app with an audio process, and whether it plays.
/// A daemon or a tool shows only while it plays: macOS has a dozen silent ones
/// (`corespeechd`, `heard`…) that nobody wants to pick.
pub fn list_apps() -> ca::Result<Vec<AppInfo>> {
    let procs = audio_procs()?;
    let own = std::process::id() as i32;
    let table = load(procs.iter().map(|p| p.pid).chain([own]));
    Ok(group(&table, &procs, own)
        .into_iter()
        .filter(|a| a.is_app || a.playing)
        .map(|a| AppInfo {
            exe: a.id,
            name: a.name,
            playing: a.playing,
        })
        .collect())
}

/// Lowercase file name of the process's executable.
fn exe(pid: i32) -> Option<String> {
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath writes at most `buf.len()` bytes and returns the length.
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    let path = String::from_utf8_lossy(&buf[..len as usize]);
    path.rsplit('/').next().map(str::to_lowercase)
}

/// The app's lowercase bundle id and name, if `pid` is an app that LaunchServices knows.
fn app(pid: i32) -> Option<(String, String)> {
    use objc2_app_kit::NSRunningApplication;
    objc2::rc::autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
        let bundle = app.bundleIdentifier()?.to_string().to_lowercase();
        let name = app
            .localizedName()
            .map_or_else(|| bundle.clone(), |n| n.to_string());
        Some((bundle, name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(responsible: i32, exe: &str, app: Option<(&str, &str)>) -> Info {
        Info {
            responsible,
            exe: exe.into(),
            app: app.map(|(b, n)| (b.into(), n.into())),
        }
    }

    /// A Mac with Chrome, Safari, a FaceTime call, a terminal that runs `afplay`, a
    /// disclaimed `afplay`, and Tune with its own WebKit process.
    fn table() -> Table {
        Table::from([
            (1, info(1, "launchd", None)),
            (
                10,
                info(
                    10,
                    "google chrome",
                    Some(("com.google.chrome", "Google Chrome")),
                ),
            ),
            (11, info(10, "google chrome helper", None)),
            (12, info(10, "google chrome helper (renderer)", None)),
            (20, info(20, "safari", Some(("com.apple.safari", "Safari")))),
            (21, info(20, "com.apple.webkit.gpu", None)),
            (30, info(30, "avconferenced", None)),
            (
                31,
                info(31, "facetime", Some(("com.apple.facetime", "FaceTime"))),
            ),
            (
                40,
                info(40, "terminal", Some(("com.apple.terminal", "Terminal"))),
            ),
            (41, info(40, "zsh", None)),
            (42, info(40, "afplay", None)),
            (43, info(43, "afplay", None)),
            (70, info(70, "tune", Some(("com.tune.app", "Tune")))),
            (71, info(70, "com.apple.webkit.gpu", None)),
            (72, info(70, "tune-helper", None)),
        ])
    }

    fn proc(object: u32, pid: i32, output: bool) -> AudioProc {
        AudioProc {
            object,
            pid,
            output,
        }
    }

    fn ids(apps: &[AppAudio]) -> Vec<&str> {
        apps.iter().map(|a| a.id.as_str()).collect()
    }

    #[test]
    fn helpers_belong_to_the_app_responsible_for_them() {
        let t = table();
        assert_eq!(owner(&t, 11), 10); // Chrome's helper: its parent
        assert_eq!(owner(&t, 21), 20); // Safari's GPU process: parent is launchd
        assert_eq!(owner(&t, 42), 40); // a command in Terminal belongs to Terminal
        assert_eq!(owner(&t, 43), 43); // unless it disclaimed it
        assert_eq!(owner(&t, 99), 99); // gone
    }

    #[test]
    fn group_makes_one_app_of_all_its_processes() {
        let t = table();
        let procs = [
            proc(100, 11, false),
            proc(101, 12, true),
            proc(102, 10, false),
            proc(200, 21, false),
            proc(300, 30, true),
            proc(420, 42, false),
            proc(430, 43, true),
            proc(999, 99, true), // ended while we looked
        ];
        let apps = group(&t, &procs, 70);
        assert_eq!(
            ids(&apps),
            [
                "afplay",
                "avconferenced",
                "com.apple.safari",
                "com.apple.terminal",
                "com.google.chrome"
            ]
        );
        let chrome = &apps[4];
        assert_eq!(chrome.objects, [100, 101, 102]);
        assert!(chrome.playing && chrome.is_app);
        assert_eq!(chrome.name.as_deref(), Some("Google Chrome"));
        assert!(!apps[2].playing);
        let afplay = &apps[0];
        assert!(!afplay.is_app && afplay.name.is_none() && afplay.objects == [430]);
    }

    #[test]
    fn tune_never_lists_or_captures_itself() {
        let t = table();
        let procs = [
            proc(700, 70, true),
            proc(710, 71, true),
            proc(720, 72, true),
            proc(100, 11, true),
        ];
        assert_eq!(ids(&group(&t, &procs, 70)), ["com.google.chrome"]);
        // Tune's tree, as a different process: Tune's processes are apps like any other.
        assert_eq!(group(&t, &procs, 5).len(), 2);
    }

    #[test]
    fn tune_run_from_a_terminal_still_leaves_out_its_webkit_process() {
        // `tauri dev`: Terminal is responsible for Tune, and for Tune's GPU process too.
        let mut t = table();
        t.insert(80, info(40, "tune", None));
        t.insert(81, info(40, "com.apple.webkit.gpu", None));
        let procs = [
            proc(810, 81, true),
            proc(420, 42, true),
            proc(200, 21, true),
        ];
        let apps = group(&t, &procs, 80);
        assert_eq!(ids(&apps), ["com.apple.safari", "com.apple.terminal"]);
        assert_eq!(apps[1].objects, [420]);
    }

    #[test]
    fn only_takes_the_ticked_apps_and_except_takes_apps_only() {
        let t = table();
        let procs = [
            proc(100, 11, true),
            proc(200, 21, true),
            proc(300, 30, true),
            proc(430, 43, true),
        ];
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let only = Selection::Only(s(&["com.google.chrome", "afplay"]));
        assert_eq!(
            ids(&targets(group(&t, &procs, 70), &only)),
            ["afplay", "com.google.chrome"]
        );
        // FaceTime's call plays from avconferenced, which no exclusion names: still out.
        let except = Selection::Except(s(&["com.apple.facetime"]));
        assert_eq!(
            ids(&targets(group(&t, &procs, 70), &except)),
            ["com.apple.safari", "com.google.chrome"]
        );
        let except = Selection::Except(s(&["com.apple.safari"]));
        assert_eq!(
            ids(&targets(group(&t, &procs, 70), &except)),
            ["com.google.chrome"]
        );
    }

    /// Prints the real audio processes and their owners. Not a check: run it by hand with
    /// `cargo test probe_audio_processes -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn probe_audio_processes() {
        let procs = audio_procs().unwrap();
        let own = std::process::id() as i32;
        let t = load(procs.iter().map(|p| p.pid).chain([own]));
        for p in &procs {
            let i = t.get(&p.pid);
            let o = owner(&t, p.pid);
            eprintln!(
                "obj {} pid {} out {} exe {:?} resp {:?} -> owner {} {:?} tune {}",
                p.object,
                p.pid,
                p.output,
                i.map(|i| &i.exe),
                i.map(|i| i.responsible),
                o,
                t.get(&o).map(|i| (&i.exe, &i.app)),
                is_tune(&t, p.pid, own),
            );
        }
        for a in group(&t, &procs, own) {
            eprintln!("{a:?}");
        }
    }
}
