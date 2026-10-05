//! Decides when to ask Shazam and when a match is a new find (DESIGN.md §6).
//! Pure logic: the caller gives the time, the classifier's verdict and each answer.

use std::collections::HashMap;

use crate::history::DUPLICATE_MS;

/// Music must play this long before a query, so the clip is all music.
const CLIP_MS: i64 = 8_000;
/// After a match: the next query, to see if the song changed.
const RECHECK_MS: i64 = 30_000;
/// After 1, 2 and 3 or more misses in a row. Unknown film scores must not cause many calls.
const BACKOFF_MS: [i64; 3] = [15_000, 30_000, 60_000];

#[derive(Default)]
pub struct Engine {
    /// When the music started. `None` while there is no music.
    music_since: Option<i64>,
    /// No query before this time.
    next_query_at: i64,
    /// Misses in a row.
    misses: usize,
    /// When each song was last heard, by track key.
    heard: HashMap<String, i64>,
}

impl Engine {
    /// Call for each classifier frame. True means: ask now. It stays true until `answer`
    /// gets the reply, so the caller must run one query at a time.
    pub fn tick(&mut self, now_ms: i64, music: bool) -> bool {
        if !music {
            self.music_since = None;
            return false;
        }
        let since = *self.music_since.get_or_insert(now_ms);
        now_ms - since >= CLIP_MS && now_ms >= self.next_query_at
    }

    /// Call with each reply (`None` for no match or an error). True means a new find:
    /// show the card and count it. A song heard less than 10 minutes ago is not new, and
    /// each time we hear it starts the 10 minutes again.
    pub fn answer(&mut self, now_ms: i64, key: Option<&str>) -> bool {
        let Some(key) = key else {
            self.next_query_at = now_ms + BACKOFF_MS[self.misses.min(BACKOFF_MS.len() - 1)];
            self.misses += 1;
            return false;
        };
        self.misses = 0;
        self.next_query_at = now_ms + RECHECK_MS;
        let last = self.heard.insert(key.to_owned(), now_ms);
        last.is_none_or(|last| now_ms - last >= DUPLICATE_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    #[test]
    fn asks_after_eight_seconds_of_music_and_not_before() {
        let mut e = Engine::default();
        assert!(!e.tick(0, true));
        assert!(!e.tick(7_999, true));
        assert!(e.tick(8_000, true));
        // A gap in the music starts the 8 s again.
        assert!(!e.tick(8_500, false));
        assert!(!e.tick(9_000, true));
        assert!(!e.tick(16_999, true));
        assert!(e.tick(17_000, true));
    }

    #[test]
    fn a_miss_backs_off_15_30_60_seconds_and_a_match_resets_it() {
        let mut e = Engine::default();
        e.tick(0, true);
        let mut now = 8_000;
        for wait in [15_000, 30_000, 60_000, 60_000] {
            assert!(e.tick(now, true));
            assert!(!e.answer(now, None));
            assert!(!e.tick(now + wait - 1, true));
            now += wait;
        }
        assert!(e.answer(now, Some("a")));
        assert!(!e.tick(now + 29_999, true));
        assert!(e.tick(now + 30_000, true));
        // The first miss after a match waits 15 s again.
        assert!(!e.answer(now + 30_000, None));
        assert!(e.tick(now + 45_000, true));
    }

    #[test]
    fn a_song_is_new_only_if_not_heard_for_ten_minutes() {
        let mut e = Engine::default();
        assert!(e.answer(0, Some("a")));
        // The same song still plays: each re-check hears it again.
        assert!(!e.answer(30_000, Some("a")));
        assert!(e.answer(60_000, Some("b")));
        // Back to "a" inside 10 minutes of when we last heard it.
        assert!(!e.answer(30_000 + 10 * MIN - 1, Some("a")));
        assert!(e.answer(30_000 + 20 * MIN, Some("a")));
    }
}
