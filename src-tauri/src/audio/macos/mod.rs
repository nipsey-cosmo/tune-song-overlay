//! macOS `AudioSource`: Core Audio process taps of the selected apps only (macOS 14.2 or
//! later). It never opens an input device and never taps the whole system.
//!
//! An app's id is its lowercase bundle id ("com.google.chrome"), and `AppInfo::name` is the
//! running app's own name. See `processes.rs` for how a helper process finds its app.

mod ca;
mod processes;
mod resample;
mod tap;
mod watcher;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use super::{AppInfo, AudioSource, History, Selection};

/// Process taps arrived in macOS 14.2.
const MIN_VERSION: (u32, u32) = (14, 2);

pub struct MacSource {
    history: Arc<History>,
    running: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl MacSource {
    pub fn new(history: Arc<History>) -> Self {
        Self {
            history,
            running: None,
        }
    }
}

impl AudioSource for MacSource {
    fn start(&mut self, apps: &Selection) -> anyhow::Result<()> {
        self.stop();
        if permission() == Some(false) {
            // Capture still starts: the taps then give silence, and they work as soon as
            // the user allows Tune and Tune starts again.
            eprintln!(
                "capture: Tune may not record app audio. Allow it under System Settings > \
                 Privacy & Security > Screen & System Audio Recording, then start Tune again."
            );
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (apps, history, stop) = (apps.clone(), self.history.clone(), stop.clone());
            thread::Builder::new()
                .name("capture-watch".into())
                .spawn(move || watcher::run(apps, history, stop))?
        };
        self.running = Some((stop, thread));
        Ok(())
    }

    fn stop(&mut self) {
        if let Some((stop, thread)) = self.running.take() {
            stop.store(true, Ordering::Relaxed);
            let _ = thread.join();
        }
        self.history.clear();
    }

    fn list_apps(&self) -> anyhow::Result<Vec<AppInfo>> {
        Ok(processes::list_apps()?)
    }
}

impl Drop for MacSource {
    /// Releases the taps, so no stale aggregate device outlives a source.
    fn drop(&mut self) {
        self.stop();
    }
}

/// Why this Mac can't capture app audio, as a message for the user. `None` if it can.
pub fn unsupported() -> Option<String> {
    let version = os_version()?;
    too_old(&version).then(|| {
        format!(
            "Tune needs macOS 14.2 or later to capture app audio.\nThis Mac runs macOS {version}."
        )
    })
}

/// "14.1.2" is older than `MIN_VERSION`. A version Tune can't read counts as new enough.
fn too_old(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten().or(Some(0))) {
        (Some(major), Some(minor)) => (major, minor) < MIN_VERSION,
        _ => false,
    }
}

/// The macOS version, such as "26.1".
fn os_version() -> Option<String> {
    let mut buf = [0u8; 32];
    let mut len = buf.len();
    // SAFETY: sysctlbyname writes at most `len` bytes into `buf` and updates `len`.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let text = buf.get(..len)?;
    let text = text.split(|&b| b == 0).next()?;
    Some(String::from_utf8_lossy(text).into_owned())
}

/// Whether Tune may record app audio: `Some(false)` if the user said no, `None` if macOS
/// can't tell or hasn't asked yet. There is no public call for this; TCC's
/// `TCCAccessPreflight` is private but stable, and AudioCap uses it the same way. It never
/// shows the prompt; the first tap does.
fn permission() -> Option<bool> {
    type Preflight = unsafe extern "C" fn(
        service: *const objc2_core_foundation::CFString,
        options: *const std::ffi::c_void,
    ) -> i32;
    let path = c"/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC";
    // SAFETY: dlopen and dlsym with C strings; the library stays loaded (no dlclose), so
    // the function pointer stays valid. The signature is the one TCC exports.
    unsafe {
        let lib = libc::dlopen(path.as_ptr(), libc::RTLD_NOW);
        if lib.is_null() {
            return None;
        }
        let sym = libc::dlsym(lib, c"TCCAccessPreflight".as_ptr());
        if sym.is_null() {
            return None;
        }
        let preflight: Preflight = std::mem::transmute(sym);
        let service = objc2_core_foundation::CFString::from_static_str("kTCCServiceAudioCapture");
        match preflight(&*service, std::ptr::null()) {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_before_14_2_are_too_old() {
        assert!(too_old("13.6.1"));
        assert!(too_old("14"));
        assert!(too_old("14.1.2"));
        assert!(!too_old("14.2"));
        assert!(!too_old("15.0"));
        assert!(!too_old("26.1"));
        assert!(!too_old("garbage"));
    }

    #[test]
    fn this_mac_has_a_version() {
        let v = os_version().unwrap();
        assert!(v.split('.').next().unwrap().parse::<u32>().is_ok(), "{v}");
    }
}

/// The hardware test writes its tones with the debug WAV dump, which a release build
/// doesn't have.
#[cfg(all(test, debug_assertions))]
mod hardware {
    use super::*;
    use crate::audio::{dump, SAMPLE_RATE};
    use std::ffi::CString;
    use std::time::Duration;

    extern "C" {
        /// Private, like its sibling in `processes.rs`: a process spawned with this is
        /// responsible for itself, not the terminal that runs the test.
        fn responsibility_spawnattrs_setdisclaim(
            attrs: *mut libc::posix_spawnattr_t,
            disclaim: libc::c_int,
        ) -> libc::c_int;
    }

    /// Amplitude of the `hz` component (Goertzel, one DFT bin).
    fn amplitude(samples: &[f32], hz: f32) -> f32 {
        let w = 2.0 * std::f32::consts::PI * hz / SAMPLE_RATE as f32;
        let (mut s1, mut s2) = (0.0f32, 0.0f32);
        for &x in samples {
            let s0 = x + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        let power = s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2;
        2.0 * power.sqrt() / samples.len() as f32
    }

    /// A 12 s tone in `target/`, so the test writes nothing outside the project.
    fn tone(hz: f32) -> std::path::PathBuf {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("tune-test-{hz}.wav"));
        let samples: Vec<f32> = (0..SAMPLE_RATE * 12)
            .map(|i| 0.05 * (2.0 * std::f32::consts::PI * hz * i as f32 / SAMPLE_RATE as f32).sin())
            .collect();
        dump::write_wav(&path, &samples).unwrap();
        path
    }

    /// Starts `args` as its own responsible process, so Tune sees it as an app of its own
    /// (its id is its executable name) instead of part of the terminal.
    fn spawn(args: &[&str]) -> libc::pid_t {
        let args: Vec<CString> = args.iter().map(|a| CString::new(*a).unwrap()).collect();
        let mut argv: Vec<*mut libc::c_char> = args.iter().map(|a| a.as_ptr().cast_mut()).collect();
        argv.push(std::ptr::null_mut());
        extern "C" {
            static environ: *const *mut libc::c_char;
        }
        // SAFETY: argv is a null-terminated array of C strings that outlive the call, and
        // the spawn attributes are made, used and destroyed here.
        unsafe {
            let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
            assert_eq!(libc::posix_spawnattr_init(&mut attr), 0);
            assert_eq!(responsibility_spawnattrs_setdisclaim(&mut attr, 1), 0);
            let mut pid = 0;
            let rc = libc::posix_spawn(
                &mut pid,
                argv[0],
                std::ptr::null(),
                &attr,
                argv.as_ptr(),
                environ,
            );
            libc::posix_spawnattr_destroy(&mut attr);
            assert_eq!(rc, 0, "couldn't start {:?}", args[0]);
            pid
        }
    }

    fn kill(pid: libc::pid_t) {
        // SAFETY: plain calls on a child process that this test started.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
    }

    /// Hardware test: needs an output device and the "System Audio Recording" permission
    /// for the app that runs the test (the terminal; macOS asks the first time). Plays two
    /// quiet tones for about 10 s. afplay (selected) plays 440 Hz; osascript (not
    /// selected), with AVAudioPlayer, plays 1000 Hz. Run with
    /// `cargo test captures -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn captures_the_selected_app_and_nothing_else() {
        let (a, b) = (tone(440.0), tone(1000.0));
        let script = format!(
            "ObjC.import('AVFoundation'); \
             var p = $.AVAudioPlayer.alloc.initWithContentsOfURLError($.NSURL.fileURLWithPath('{}'), null); \
             p.play; delay(11);",
            b.display()
        );
        let players = [
            spawn(&["/usr/bin/afplay", &a.display().to_string()]),
            spawn(&["/usr/bin/osascript", "-l", "JavaScript", "-e", &script]),
        ];
        eprintln!("permission: {:?}", permission());

        let history = Arc::new(History::new());
        let mut source = MacSource::new(history.clone());
        // Both players have started and show as playing.
        thread::sleep(Duration::from_secs(2));
        let apps = source.list_apps().unwrap();
        eprintln!("apps: {apps:?}");
        source
            .start(&Selection::Only(vec!["afplay".to_string()]))
            .unwrap();
        thread::sleep(Duration::from_secs(6));
        let audio = history.last(2);
        source.stop();
        for p in players {
            kill(p);
        }

        assert!(
            apps.iter().any(|a| a.exe == "afplay" && a.playing),
            "afplay isn't listed"
        );
        assert!(
            apps.iter().any(|a| a.exe == "osascript" && a.playing),
            "osascript isn't listed"
        );
        let (selected, other) = (amplitude(&audio, 440.0), amplitude(&audio, 1000.0));
        eprintln!("440 Hz (selected) = {selected:.4}, 1000 Hz (not selected) = {other:.4}");
        assert!(selected > 0.01, "the selected app wasn't captured");
        assert!(
            selected > 50.0 * other,
            "an unselected app leaked into the capture"
        );
    }
}
