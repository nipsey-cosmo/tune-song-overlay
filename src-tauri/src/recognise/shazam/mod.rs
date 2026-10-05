//! Shazam recogniser, with no API key.
//!
//! The signature algorithm and the request format are adapted from SongRec
//! (https://github.com/marin-m/SongRec, GPL-3.0) by Marin Moulinier. This is an unofficial
//! API and it can break: check SongRec for fixes.

mod signature;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context};
use reqwest::header::{CONTENT_LANGUAGE, USER_AGENT};
use reqwest::StatusCode;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{Recogniser, Track};
use signature::Signature;

/// ponytail: SongRec picks from 100 Android user agents. Five are enough for about 30
/// requests an hour; add more if Shazam starts to rate-limit.
const USER_AGENTS: [&str; 5] = [
    "Dalvik/2.1.0 (Linux; U; Android 5.0.2; VS980 4G Build/LRX22G)",
    "Dalvik/2.1.0 (Linux; U; Android 5.1.1; SM-P905V Build/LMY47X)",
    "Dalvik/2.1.0 (Linux; U; Android 5.0.2; SM-S920L Build/LRX22G)",
    "Dalvik/2.1.0 (Linux; U; Android 6.0.1; SM-G920F Build/MMB29K)",
    "Dalvik/2.1.0 (Linux; U; Android 5.0; SM-G900F Build/LRX21T)",
];

/// Apple's host for the free song clips. The app window's content security policy
/// (`media-src` in `tauri.conf.json`) names the same host.
const PREVIEW_HOST: &str = "https://audio-ssl.itunes.apple.com/";

#[derive(Clone)]
pub struct Shazam {
    http: reqwest::Client,
}

impl Shazam {
    pub fn new() -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self { http })
    }
}

impl Recogniser for Shazam {
    type Fingerprint = Signature;

    fn fingerprint(samples: &[f32]) -> Option<Signature> {
        Signature::from_samples(samples)
    }

    async fn recognise(&self, signature: &Signature) -> anyhow::Result<Option<Track>> {
        // Shazam's clients send the time as 32 bits.
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u32;
        // The location and timezone are SongRec's fixed values, never the user's.
        let body = json!({
            "geolocation": { "altitude": 300, "latitude": 45, "longitude": 2 },
            "signature": {
                "samplems": signature.duration_ms(),
                "timestamp": now_ms,
                "uri": signature.to_uri(),
            },
            "timestamp": now_ms,
            "timezone": "Europe/Paris",
        });
        let id = Uuid::new_v4();
        let url = format!(
            "https://amp.shazam.com/discovery/v5/en/US/android/-/tag/{}/{}\
             ?sync=true&webv3=true&sampling=true&connected=&shazamapiversion=v3&sharehub=true&video=v3",
            id.to_string().to_uppercase(),
            Uuid::new_v4(),
        );
        let agent = USER_AGENTS[id.as_u128() as usize % USER_AGENTS.len()];

        let reply = self
            .http
            .post(url)
            .header(USER_AGENT, agent)
            .header(CONTENT_LANGUAGE, "en_US")
            .json(&body)
            .send()
            .await
            .context("couldn't reach Shazam")?;
        if reply.status() == StatusCode::TOO_MANY_REQUESTS {
            bail!("Shazam rate-limited this IP address");
        }
        let json: Value = reply
            .error_for_status()?
            .json()
            .await
            .context("couldn't read Shazam's reply")?;
        Ok(parse_track(&json))
    }
}

/// `None` if the reply has no track, which is how Shazam says "no match".
fn parse_track(json: &Value) -> Option<Track> {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let track = &json["track"];
    let album = track["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|section| section["type"] == "SONG")
        .flat_map(|section| section["metadata"].as_array().into_iter().flatten())
        .find(|item| item["title"] == "Album")
        .and_then(|item| text(&item["text"]));
    // The clip of the exact track that Shazam found. The reply is network data and the app
    // window plays this URL, so a URL on a different host is dropped.
    let preview_url = track["hub"]["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|action| action["type"] == "uri")
        .and_then(|action| text(&action["uri"]))
        .filter(|uri| uri.starts_with(PREVIEW_HOST));
    Some(Track {
        key: text(&track["key"])?,
        title: text(&track["title"])?,
        artist: text(&track["subtitle"])?,
        album,
        art_url: text(&track["images"]["coverart"]),
        preview_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_match() {
        let json = json!({
            "matches": [{ "id": "1" }],
            "track": {
                "key": "40333609",
                "title": "Sneaky Snitch",
                "subtitle": "Kevin MacLeod",
                "images": { "coverart": "https://example.com/art.jpg" },
                "hub": { "type": "APPLEMUSIC", "actions": [
                    { "id": "1720840053", "name": "apple", "type": "applemusicplay" },
                    { "name": "apple", "type": "uri",
                      "uri": "https://audio-ssl.itunes.apple.com/itunes-assets/clip.m4a" },
                ]},
                "sections": [
                    { "type": "SONG", "metadata": [
                        { "title": "Album", "text": "Scoring - Comedy" },
                        { "title": "Released", "text": "2014" },
                    ]},
                    { "type": "LYRICS" },
                ],
            },
        });
        assert_eq!(
            parse_track(&json),
            Some(Track {
                key: "40333609".into(),
                title: "Sneaky Snitch".into(),
                artist: "Kevin MacLeod".into(),
                album: Some("Scoring - Comedy".into()),
                art_url: Some("https://example.com/art.jpg".into()),
                preview_url: Some(
                    "https://audio-ssl.itunes.apple.com/itunes-assets/clip.m4a".into()
                ),
            })
        );
    }

    #[test]
    fn parses_a_track_with_no_album_or_art() {
        let json = json!({ "track": { "key": "1", "title": "T", "subtitle": "A" } });
        let track = parse_track(&json).unwrap();
        assert_eq!((track.album, track.art_url), (None, None));
        assert_eq!(track.preview_url, None);
    }

    #[test]
    fn a_clip_must_be_a_uri_action_on_apples_host() {
        let clip = |actions: Value| {
            let hub = json!({ "actions": actions });
            let json =
                json!({ "track": { "key": "1", "title": "T", "subtitle": "A", "hub": hub } });
            parse_track(&json).unwrap().preview_url
        };
        // A track with no Apple Music entry has no `uri` action.
        assert_eq!(clip(json!([{ "type": "applemusicplay", "id": "1" }])), None);
        // The host is a prefix check with the `/`, so a longer host name doesn't pass.
        for uri in [
            "https://example.com/clip.m4a",
            "http://audio-ssl.itunes.apple.com/clip.m4a",
            "https://audio-ssl.itunes.apple.com.example.com/clip.m4a",
        ] {
            assert_eq!(clip(json!([{ "type": "uri", "uri": uri }])), None, "{uri}");
        }
    }

    #[test]
    fn no_track_means_no_match() {
        assert_eq!(parse_track(&json!({ "matches": [], "tagid": "x" })), None);
    }

    /// Network test: sends one real fingerprint to Shazam. Point `TUNE_TEST_PCM` at a song
    /// as raw 16 kHz mono f32 samples (`ffmpeg -i song.mp3 -ar 16000 -ac 1 -f f32le song.pcm`).
    /// Run with `cargo test shazam -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn identifies_a_real_song() {
        let Some(samples) = crate::audio::test_pcm() else {
            return;
        };
        // The last 8 s at most, as the app sends.
        let clip = &samples[samples.len().saturating_sub(8 * 16_000)..];
        let fingerprint = Shazam::fingerprint(clip).unwrap();
        let shazam = Shazam::new().unwrap();
        let track = tauri::async_runtime::block_on(shazam.recognise(&fingerprint)).unwrap();
        eprintln!("{track:?}");
        assert!(track.is_some(), "Shazam didn't know the song");
    }
}
