//! Audio capture (DESIGN.md §5.1). Platform code lives behind `AudioSource`.

#[cfg(debug_assertions)]
pub mod dump;
pub mod mixer;
pub mod windows;

pub use mixer::History;

/// Both YAMNet and the Shazam signature want 16 kHz mono.
pub const SAMPLE_RATE: u32 = 16_000;

/// An app that has an audio session on an output device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    /// Lowercase executable name, e.g. "chrome.exe".
    pub exe: String,
    /// It is playing audio right now.
    pub playing: bool,
}

/// Which apps to capture (DESIGN.md §3.5). Lowercase executable names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// These apps and nothing else.
    Only(Vec<String>),
    /// Each app that plays audio, but not these.
    Except(Vec<String>),
}

impl Selection {
    /// The selection lets this executable in.
    pub fn wants(&self, exe: &str) -> bool {
        match self {
            Self::Only(apps) => apps.iter().any(|a| a == exe),
            Self::Except(apps) => !apps.iter().any(|a| a == exe),
        }
    }
}

/// Captures the selected apps' output into a shared `History`.
pub trait AudioSource {
    /// Starts capture of this selection, replacing any earlier one.
    fn start(&mut self, apps: &Selection) -> anyhow::Result<()>;
    /// Stops all capture and clears the history.
    fn stop(&mut self);
    /// Apps with an audio session on any output device.
    fn list_apps(&self) -> anyhow::Result<Vec<AppInfo>>;
}

/// The song that `TUNE_TEST_PCM` points at, as raw 16 kHz mono f32 samples (see CLAUDE.md).
/// `None` (and a note) if the variable is not set, so the test that asks can skip.
#[cfg(test)]
pub fn test_pcm() -> Option<Vec<f32>> {
    let Ok(path) = std::env::var("TUNE_TEST_PCM") else {
        eprintln!("TUNE_TEST_PCM is not set: skipped");
        return None;
    };
    let bytes = std::fs::read(path).unwrap();
    let samples = bytes.as_chunks::<4>().0.iter();
    Some(samples.map(|b| f32::from_le_bytes(*b)).collect())
}

/// Ticked in "Only these apps" until the user changes the list. A streaming app (Netflix,
/// Prime Video, Disney+) shows in the Apps tab when it plays, and the user ticks it there.
/// In A–Z order, as the settings keep a list.
pub const DEFAULT_APPS: [&str; 7] = [
    "brave.exe",
    "chrome.exe",
    "firefox.exe",
    "msedge.exe",
    "opera.exe",
    "vivaldi.exe",
    "vlc.exe",
];

/// Apps for calls: flagged in the Apps tab, and ticked in "All apps except" by default.
/// In A–Z order too.
pub const CALL_APPS: [&str; 6] = [
    "discord.exe",
    "ms-teams.exe",
    "skype.exe",
    "slack.exe",
    "teams.exe",
    "zoom.exe",
];
