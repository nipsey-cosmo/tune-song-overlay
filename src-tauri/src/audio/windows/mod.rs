//! Windows `AudioSource`: WASAPI process loopback of the selected apps only.
//! It never opens an input device and never falls back to whole-system loopback.

mod process_loopback;
mod sessions;
mod watcher;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

use super::{AppInfo, AudioSource, History, Selection};

/// Process loopback arrived in Windows 10 2004 (build 19041).
const MIN_BUILD: u32 = 19041;

pub struct WindowsSource {
    history: Arc<History>,
    running: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl WindowsSource {
    pub fn new(history: Arc<History>) -> Self {
        Self {
            history,
            running: None,
        }
    }
}

impl AudioSource for WindowsSource {
    fn start(&mut self, apps: &Selection) -> anyhow::Result<()> {
        self.stop();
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
        Ok(sessions::list_apps()?)
    }
}

/// The Windows build, if process loopback is too old to work on it.
pub fn unsupported_build() -> Option<u32> {
    let mut v = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: RtlGetVersion only fills in the struct we pass. Unlike GetVersionEx, it
    // reports the real build whatever the app manifest says.
    let ok = unsafe { RtlGetVersion(&mut v) }.is_ok();
    (ok && v.dwBuildNumber < MIN_BUILD).then_some(v.dwBuildNumber)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::{dump, SAMPLE_RATE};
    use std::process::Command;
    use std::time::Duration;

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

    fn tone(hz: f32) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("tune-test-{hz}.wav"));
        let samples: Vec<f32> = (0..SAMPLE_RATE * 3)
            .map(|i| 0.05 * (2.0 * std::f32::consts::PI * hz * i as f32 / SAMPLE_RATE as f32).sin())
            .collect();
        dump::write_wav(&path, &samples).unwrap();
        path
    }

    fn spawn(exe: &str, args: &[&str]) -> std::process::Child {
        use std::process::Stdio;
        Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// Hardware test: needs an output device and Python on PATH, and plays two quiet
    /// tones for a few seconds. powershell.exe (selected) plays 440 Hz; python.exe (not
    /// selected) plays 1000 Hz. Run with `cargo test -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn captures_the_selected_app_and_nothing_else() {
        let (a, b) = (tone(440.0), tone(1000.0));
        let players = [
            spawn(
                "powershell.exe",
                &[
                    "-NoProfile",
                    "-Command",
                    &format!("(New-Object Media.SoundPlayer '{}').PlayLooping(); Start-Sleep 10", a.display()),
                ],
            ),
            spawn(
                "python",
                &[
                    "-c",
                    &format!(
                        "import winsound, time; winsound.PlaySound(r'{}', winsound.SND_FILENAME | winsound.SND_ASYNC | winsound.SND_LOOP); time.sleep(10)",
                        b.display()
                    ),
                ],
            ),
        ];

        let history = Arc::new(History::new());
        let mut source = WindowsSource::new(history.clone());
        source
            .start(&Selection::Only(vec!["powershell.exe".to_string()]))
            .unwrap();
        thread::sleep(Duration::from_secs(6));
        let audio = history.last(2);
        source.stop();
        for mut p in players {
            let _ = p.kill();
        }

        let (selected, other) = (amplitude(&audio, 440.0), amplitude(&audio, 1000.0));
        eprintln!("440 Hz (selected) = {selected:.4}, 1000 Hz (not selected) = {other:.4}");
        assert!(selected > 0.01, "the selected app wasn't captured");
        assert!(
            selected > 50.0 * other,
            "an unselected app leaked into the capture"
        );
    }
}
