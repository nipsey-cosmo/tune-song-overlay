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

/// Captures the selected apps' output into a shared `History`.
pub trait AudioSource {
    /// Starts capture of these executables (lowercase names), replacing any earlier selection.
    fn start(&mut self, apps: &[String]) -> anyhow::Result<()>;
    /// Stops all capture and clears the history.
    fn stop(&mut self);
    /// Apps with an audio session on any output device.
    fn list_apps(&self) -> anyhow::Result<Vec<AppInfo>>;
}

/// ponytail: hard-coded until the Apps tab (M5) lets the user choose.
pub fn default_apps() -> Vec<String> {
    [
        "chrome.exe",
        "msedge.exe",
        "firefox.exe",
        "brave.exe",
        "opera.exe",
        "vivaldi.exe",
        "vlc.exe",
    ]
    .map(String::from)
    .to_vec()
}
