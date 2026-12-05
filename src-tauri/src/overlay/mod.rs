//! The corner overlay window (DESIGN.md §5.5).
//!
//! This module holds the state that the rest of the app sets: paused, the corner and the
//! card's box. Each platform module makes the window, keeps it in the corner and shows or
//! hides it, without ever taking focus (hard constraint 6).

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use self::macos as platform;
#[cfg(windows)]
use self::windows as platform;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;

use tauri::{App, AppHandle, Emitter, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use crate::settings::Corner;

const LABEL: &str = "overlay";
/// Logical px. Room for the song card; the unused area is transparent and click-through.
const SIZE: (i32, i32) = (320, 96);

// ponytail: global flag until the engine owns the running/paused state (M4).
static PAUSED: AtomicBool = AtomicBool::new(false);
/// The corner of the work area that the overlay sits in: bit 0 is left, bit 1 is top.
static CORNER: AtomicU8 = AtomicU8::new(0);
/// The card's box in CSS px from the window's top-left corner: [left, top, right, bottom].
/// `None` while the card is hidden.
static CARD: Mutex<Option<[f32; 4]>> = Mutex::new(None);

/// Makes the overlay window and starts the thread that keeps it in its corner.
///
/// Call this before `App::run`, not from a `setup` hook or with an `AppHandle`. Only then
/// does Tauri make the window directly and return a WebView2 failure. On the other paths it
/// only logs the failure, `build()` returns `Ok`, and the first `hwnd()` fails with "the
/// underlying handle is not available".
pub fn create(app: &App) -> anyhow::Result<()> {
    platform::create(app)
}

fn build(app: &App) -> tauri::Result<WebviewWindow> {
    WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("overlay.html".into()))
        .title("Tune")
        .inner_size(SIZE.0.into(), SIZE.1.into())
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        // Makes tao's own cached styles include WS_EX_NOACTIVATE too.
        .focusable(false)
        // macOS: the first click on the card reaches the page, although the window is never
        // key. Other platforms ignore it.
        .accept_first_mouse(true)
        // The platform code positions it, then shows it without activating it.
        .visible(false)
        .build()
}

pub fn is_paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

/// Hides the indicator while paused (hard constraint 5). The caller stops capture before
/// hiding and shows the indicator before capture starts again.
pub fn set_paused(app: &AppHandle, paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
    if paused {
        set_card(None);
    }
    let _ = app.emit("state-changed", if paused { "paused" } else { "listening" });
    platform::show(app, !paused);
}

/// The watcher moves the window on its next tick.
pub fn set_corner(corner: Corner) {
    let bits = match corner {
        Corner::BottomRight => 0,
        Corner::BottomLeft => 1,
        Corner::TopRight => 2,
        Corner::TopLeft => 3,
    };
    CORNER.store(bits, Ordering::Relaxed);
}

/// The overlay says where its card is, or `None` when the card hides.
pub fn set_card(rect: Option<[f32; 4]>) {
    *CARD.lock().unwrap_or_else(|e| e.into_inner()) = rect;
}
