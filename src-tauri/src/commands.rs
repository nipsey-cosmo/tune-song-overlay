//! Commands the frontend calls.

use tauri::State;

use crate::history::Songs;
use crate::{now_ms, overlay};

/// Flips the heart of a song and returns the new state.
#[tauri::command]
pub fn toggle_favourite(songs: State<Songs>, key: String) -> Result<bool, String> {
    songs
        .toggle_favourite(&key, now_ms())
        .map_err(|e| e.to_string())
}

/// The overlay says where its card is (CSS px in the window), or `None` when the card hides.
#[tauri::command]
pub fn set_card_rect(rect: Option<[f32; 4]>) {
    overlay::set_card(rect);
}
