//! Song recognition (DESIGN.md §5.4). Provider code lives behind `Recogniser`.

pub mod shazam;

/// A recognised song.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// The provider's track ID. It becomes `songs.track_key` (M3).
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub art_url: Option<String>,
    /// Apple's free clip of the song. The app window plays it (M5.5).
    pub preview_url: Option<String>,
}

/// Identifies a song from a fingerprint made on this machine. An implementation must
/// never send raw audio (hard constraint 3).
pub trait Recogniser {
    type Fingerprint;

    /// Fingerprints 16 kHz mono audio. `None` if there is nothing to look up (silence).
    fn fingerprint(samples: &[f32]) -> Option<Self::Fingerprint>;

    /// `Ok(None)` means the service doesn't know the song.
    async fn recognise(&self, fingerprint: &Self::Fingerprint) -> anyhow::Result<Option<Track>>;
}
