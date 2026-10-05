//! Song history in SQLite (DESIGN.md §5.6). Song details only, never audio.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{params, Connection};

use crate::recognise::Track;

/// The same song again within this time is one sighting: no change to the row (DESIGN.md §3.3).
pub const DUPLICATE_MS: i64 = 10 * 60 * 1000;

/// One entry per schema version. Add a new entry to change the schema; never edit an old one.
const MIGRATIONS: [&str; 1] = ["
    CREATE TABLE songs (
      track_key        TEXT PRIMARY KEY,
      title            TEXT NOT NULL,
      artist           TEXT NOT NULL,
      album            TEXT,
      art_url          TEXT,
      art_path         TEXT,
      links_json       TEXT,
      first_found_at   INTEGER NOT NULL,
      last_found_at    INTEGER NOT NULL,
      last_source_app  TEXT,
      times_found      INTEGER NOT NULL DEFAULT 1,
      favourited_at    INTEGER
    );
    CREATE INDEX idx_songs_last  ON songs(last_found_at);
    CREATE INDEX idx_songs_first ON songs(first_found_at);
    CREATE INDEX idx_songs_times ON songs(times_found);
"];

pub struct Songs(Mutex<Connection>);

impl Songs {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::new(Connection::open(path)?)
    }

    fn new(mut conn: Connection) -> rusqlite::Result<Self> {
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", i as i64 + 1)?;
            tx.commit()?;
        }
        Ok(Self(Mutex::new(conn)))
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a sighting and says whether the song is a favourite. A new song gets a row.
    /// A known song moves to the top and counts once more, unless the last sighting was
    /// less than 10 minutes ago.
    pub fn found(
        &self,
        track: &Track,
        source_app: Option<&str>,
        now_ms: i64,
    ) -> rusqlite::Result<bool> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO songs (track_key, title, artist, album, art_url,
                                first_found_at, last_found_at, last_source_app)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)
             ON CONFLICT(track_key) DO UPDATE SET
               last_found_at = excluded.last_found_at,
               last_source_app = excluded.last_source_app,
               times_found = times_found + 1
             WHERE excluded.last_found_at - songs.last_found_at >= ?8",
            params![
                track.key,
                track.title,
                track.artist,
                track.album,
                track.art_url,
                now_ms,
                source_app,
                DUPLICATE_MS
            ],
        )?;
        conn.query_row(
            "SELECT favourited_at IS NOT NULL FROM songs WHERE track_key = ?1",
            [&track.key],
            |row| row.get(0),
        )
    }

    /// Flips the heart and returns the new state. An unknown key is an error.
    pub fn toggle_favourite(&self, key: &str, now_ms: i64) -> rusqlite::Result<bool> {
        self.conn().query_row(
            "UPDATE songs SET favourited_at = CASE WHEN favourited_at IS NULL THEN ?2 END
             WHERE track_key = ?1
             RETURNING favourited_at IS NOT NULL",
            params![key, now_ms],
            |row| row.get(0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60 * 1000;

    fn songs() -> Songs {
        Songs::new(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn track() -> Track {
        Track {
            key: "40333609".into(),
            title: "Sneaky Snitch".into(),
            artist: "Kevin MacLeod".into(),
            album: None,
            art_url: Some("https://example.com/art.jpg".into()),
        }
    }

    /// (first_found_at, last_found_at, last_source_app, times_found)
    fn row(songs: &Songs) -> (i64, i64, Option<String>, i64) {
        songs
            .conn()
            .query_row(
                "SELECT first_found_at, last_found_at, last_source_app, times_found FROM songs",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    }

    #[test]
    fn a_song_found_again_counts_only_after_ten_minutes() {
        let songs = songs();
        songs.found(&track(), Some("chrome.exe"), 0).unwrap();
        assert_eq!(row(&songs), (0, 0, Some("chrome.exe".into()), 1));

        // Still inside the window: the row doesn't change.
        songs
            .found(&track(), Some("vlc.exe"), 10 * MIN - 1)
            .unwrap();
        assert_eq!(row(&songs), (0, 0, Some("chrome.exe".into()), 1));

        songs.found(&track(), Some("vlc.exe"), 10 * MIN).unwrap();
        assert_eq!(row(&songs), (0, 10 * MIN, Some("vlc.exe".into()), 2));
    }

    #[test]
    fn the_heart_toggles_and_a_later_sighting_keeps_it() {
        let songs = songs();
        assert!(!songs.found(&track(), None, 0).unwrap());
        assert!(songs.toggle_favourite("40333609", 1).unwrap());
        assert!(songs.found(&track(), None, 20 * MIN).unwrap());
        assert!(!songs.toggle_favourite("40333609", 2).unwrap());
        assert!(songs.toggle_favourite("unknown", 3).is_err());
    }

    #[test]
    fn a_second_open_keeps_the_songs() {
        let path = std::env::temp_dir().join(format!("tune-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Songs::open(&path)
            .unwrap()
            .found(&track(), None, 0)
            .unwrap();
        // The migration must not run again on a database that already has the table.
        let songs = Songs::open(&path).unwrap();
        assert_eq!(row(&songs).3, 1);
        drop(songs);
        std::fs::remove_file(&path).unwrap();
    }
}
