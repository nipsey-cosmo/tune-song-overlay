//! Audio capture (DESIGN.md §5.1). Platform code lives behind `AudioSource`.

#[cfg(debug_assertions)]
pub mod dump;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod mixer;
#[cfg(windows)]
pub mod windows;

pub use mixer::History;

/// The `AudioSource` of this platform. The rest of the app uses this name only.
#[cfg(windows)]
pub type PlatformSource = windows::WindowsSource;
#[cfg(target_os = "macos")]
pub type PlatformSource = macos::MacSource;

/// Why this computer can't capture app audio, as a message for the user. `None` if it can.
#[cfg(windows)]
pub fn unsupported() -> Option<String> {
    windows::unsupported_build().map(|build| {
        format!(
            "Tune needs Windows 10 version 2004 or later to capture app audio.\n\
             This PC runs build {build}."
        )
    })
}
#[cfg(target_os = "macos")]
pub use macos::unsupported;

/// Both YAMNet and the Shazam signature want 16 kHz mono.
pub const SAMPLE_RATE: u32 = 16_000;

/// An app that has an audio session on an output device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    /// The app's id, in lowercase. On Windows the executable name ("chrome.exe"), on macOS
    /// the bundle id ("com.google.chrome").
    pub exe: String,
    /// The name to show. `None` on Windows, where the app window has its own table of names.
    /// On macOS the running app gives its name.
    pub name: Option<String>,
    /// It is playing audio right now.
    pub playing: bool,
}

/// Which apps to capture (DESIGN.md §3.5). App ids, as in `AppInfo::exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// These apps and nothing else.
    Only(Vec<String>),
    /// Each app that plays audio, but not these.
    Except(Vec<String>),
}

impl Selection {
    /// The selection lets this app in.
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
#[cfg(windows)]
pub const DEFAULT_APPS: [&str; 7] = [
    "brave.exe",
    "chrome.exe",
    "firefox.exe",
    "msedge.exe",
    "opera.exe",
    "vivaldi.exe",
    "vlc.exe",
];
#[cfg(target_os = "macos")]
pub const DEFAULT_APPS: [&str; 8] = [
    "com.apple.safari",
    "com.brave.browser",
    "com.google.chrome",
    "com.microsoft.edgemac",
    "com.operasoftware.opera",
    "com.vivaldi.vivaldi",
    "org.mozilla.firefox",
    "org.videolan.vlc",
];

/// Apps for calls: flagged in the Apps tab, and ticked in "All apps except" by default.
/// In A–Z order too.
#[cfg(windows)]
pub const CALL_APPS: [&str; 6] = [
    "discord.exe",
    "ms-teams.exe",
    "skype.exe",
    "slack.exe",
    "teams.exe",
    "zoom.exe",
];
/// "com.microsoft.teams2" is the new Teams, "com.microsoft.teams" the classic one.
#[cfg(target_os = "macos")]
pub const CALL_APPS: [&str; 7] = [
    "com.apple.facetime",
    "com.hnc.discord",
    "com.microsoft.teams",
    "com.microsoft.teams2",
    "com.skype.skype",
    "com.tinyspeck.slackmacgap",
    "us.zoom.xos",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_lists_are_lowercase_and_in_order() {
        for list in [&DEFAULT_APPS[..], &CALL_APPS[..]] {
            assert!(list.is_sorted());
            assert!(list.iter().all(|app| *app == app.to_lowercase()));
        }
    }
}
