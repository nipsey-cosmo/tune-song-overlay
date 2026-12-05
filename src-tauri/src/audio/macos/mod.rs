//! macOS `AudioSource`: a Core Audio process tap of the selected apps only (macOS 14.2 or
//! later). It must never open an input device and never tap the whole system.
//!
//! TODO(macos-audio): this is a stub. It captures nothing, lists no apps, and says that
//! every Mac can capture. An app's id is its lowercase bundle id ("com.google.chrome"), and
//! `AppInfo::name` is the running app's own name.

use std::sync::Arc;

use super::{AppInfo, AudioSource, History, Selection};

pub struct MacSource {
    history: Arc<History>,
}

impl MacSource {
    pub fn new(history: Arc<History>) -> Self {
        Self { history }
    }
}

impl AudioSource for MacSource {
    fn start(&mut self, _apps: &Selection) -> anyhow::Result<()> {
        // TODO(macos-audio): stop any earlier capture, then tap the selected apps' output
        // into `self.history` at `SAMPLE_RATE` mono.
        self.stop();
        Ok(())
    }

    fn stop(&mut self) {
        // TODO(macos-audio): stop the taps before the history is cleared.
        self.history.clear();
    }

    fn list_apps(&self) -> anyhow::Result<Vec<AppInfo>> {
        // TODO(macos-audio): the apps with an audio process object, and whether each plays.
        Ok(Vec::new())
    }
}

/// Why this Mac can't capture app audio, as a message for the user. `None` if it can.
pub fn unsupported() -> Option<String> {
    // TODO(macos-audio): process taps need macOS 14.2. Say so on an older version.
    None
}
