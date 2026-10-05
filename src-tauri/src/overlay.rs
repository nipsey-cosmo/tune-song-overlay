//! The corner overlay window (DESIGN.md §5.5).
//!
//! Tauri builds the window; after that, every show, hide, move and restyle goes through Win32.
//! tao caches window flags and re-applies all of them on any setter call, and its `show()`
//! uses `SW_SHOW`, which activates the window. Calling Win32 directly keeps every change
//! non-activating, so the overlay can never knock a video out of fullscreen.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use tauri::{App, AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use windows::Win32::Foundation::{HWND, POINT, RECT};

use crate::settings::Corner;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsWindowVisible,
    SetWindowLongPtrW, SetWindowPos, ShowWindowAsync, GWL_EXSTYLE, HWND_TOPMOST,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

const LABEL: &str = "overlay";
/// Logical px. Room for the song card; the unused area is transparent and click-through.
const SIZE: (i32, i32) = (320, 96);
/// ponytail: polls the foreground window instead of a SetWinEventHook. A few cheap Win32
/// calls per tick; switch to the hook if this ever shows up in a profile.
const POLL: Duration = Duration::from_millis(250);
/// The poll while the card shows, so the card takes clicks soon after the cursor gets to it.
const CARD_POLL: Duration = Duration::from_millis(30);
/// How long a start waits for WebView2. After a forced stop (for example `timeout` in a
/// console), the old WebView2 browser process can keep the data folder for about 50 s, and
/// no new webview can start in that time.
const WEBVIEW_WAIT: Duration = Duration::from_secs(90);
/// The error WebView2 gives in that time: ERROR_BUSY, "The requested resource is in use."
/// ponytail: matched in the error text, because wry boxes the error. If the text changes,
/// the start fails at once with the real error, as for any other WebView2 failure.
const WEBVIEW_BUSY: &str = "0x800700AA";
/// Never activates, no taskbar or Alt+Tab entry, clicks fall through to whatever is below.
/// `sync` clears WS_EX_TRANSPARENT while the cursor is over the card. Topmost is set via SetWindowPos.
const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0,
);

// ponytail: global flag until the engine owns the running/paused state (M4).
static PAUSED: AtomicBool = AtomicBool::new(false);
/// The corner of the work area that the overlay sits in: bit 0 is left, bit 1 is top.
static CORNER: AtomicU8 = AtomicU8::new(0);
/// The card's box in CSS px from the window's top-left corner: [left, top, right, bottom].
/// `None` while the card is hidden.
static CARD: Mutex<Option<[f32; 4]>> = Mutex::new(None);

/// Call this before `App::run`, not from a `setup` hook or with an `AppHandle`. Only then
/// does Tauri make the window directly and return a WebView2 failure. On the other paths it
/// only logs the failure, `build()` returns `Ok`, and the first `hwnd()` fails with "the
/// underlying handle is not available".
pub fn create(app: &App) -> anyhow::Result<()> {
    let start = Instant::now();
    let mut told = false;
    let win = loop {
        match build(app) {
            Ok(win) => break win,
            Err(e) if e.to_string().contains(WEBVIEW_BUSY) && start.elapsed() < WEBVIEW_WAIT => {
                if !told {
                    eprintln!("overlay: an old WebView2 process is in the way. Tune waits for it.");
                    told = true;
                }
                thread::sleep(Duration::from_secs(1));
            }
            Err(e) => return Err(e).context("couldn't make the overlay window"),
        }
    };
    // HWND wraps a raw pointer and isn't Send, so hand the thread the address.
    let hwnd = win.hwnd()?.0 as isize;
    let app = app.handle().clone();
    thread::Builder::new()
        .name("overlay-watch".into())
        .spawn(move || watch(&app, HWND(hwnd as _)))?;
    Ok(())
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
        // The watcher positions it, then shows it with SW_SHOWNOACTIVATE.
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
    if let Some(hwnd) = app.get_webview_window(LABEL).and_then(|w| w.hwnd().ok()) {
        // Immediate feedback; the watcher also enforces this every tick.
        // SAFETY: plain Win32 call on our own live window handle.
        unsafe {
            let _ = ShowWindowAsync(hwnd, if paused { SW_HIDE } else { SW_SHOWNOACTIVATE });
        }
    }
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

fn watch(app: &AppHandle, hwnd: HWND) {
    let mut last_fg = HWND::default();
    let mut hover = false;
    loop {
        let card = *CARD.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: Win32 calls on our own window and read-only queries on others.
        let over = unsafe { sync(hwnd, &mut last_fg, card) };
        if over != hover {
            hover = over;
            // The webview gets no mouse events while the window is click-through, so it
            // can't see the cursor leave. It pauses the card's timer on this event.
            let _ = app.emit("card-hover", hover);
        }
        thread::sleep(if card.is_some() { CARD_POLL } else { POLL });
    }
}

/// Brings the window in line with the pause flag, the cursor and the foreground window's
/// monitor. Idempotent, so it's safe to run on every tick. Returns whether the cursor is
/// over the card.
unsafe fn sync(hwnd: HWND, last_fg: &mut HWND, card: Option<[f32; 4]>) -> bool {
    if PAUSED.load(Ordering::Relaxed) {
        if IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
        }
        return false;
    }

    let (mut win, mut cursor) = (RECT::default(), POINT::default());
    let over = card.is_some_and(|card| {
        GetWindowRect(hwnd, &mut win).is_ok()
            && GetCursorPos(&mut cursor).is_ok()
            && over_card(win, card, GetDpiForWindow(hwnd), cursor)
    });

    // Re-assert our styles in case anything made tao rewrite GWL_EXSTYLE from its cache.
    // tao always adds WS_EX_APPWINDOW, which would put the overlay in Alt+Tab, where
    // selecting it would activate it. Strip it.
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let mut want = (ex | EX_STYLE.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
    if over {
        // The card takes clicks. WS_EX_NOACTIVATE stays, so a click can't take focus.
        want &= !(WS_EX_TRANSPARENT.0 as isize);
    }
    if ex != want {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
    }

    let fg = GetForegroundWindow();
    if !fg.is_invalid() && fg != hwnd {
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi, mut dpi_y) = (96, 96);
        if GetMonitorInfoW(mon, &mut info).as_bool()
            && GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y).is_ok()
        {
            let at = CORNER.load(Ordering::Relaxed);
            let target = corner(info.rcWork, dpi, at & 1 != 0, at & 2 != 0);
            let mut current = RECT::default();
            let _ = GetWindowRect(hwnd, &mut current);
            // A new foreground window (e.g. a player going fullscreen) may have been raised
            // above us, so re-assert topmost even if the position hasn't changed.
            if current != target || fg != *last_fg {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    target.left,
                    target.top,
                    target.right - target.left,
                    target.bottom - target.top,
                    SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                );
            }
        }
        *last_fg = fg;
    }

    if !IsWindowVisible(hwnd).as_bool() {
        let _ = ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
    }
    over
}

/// Whether the cursor (screen px) is over the card. `card` is in CSS px from the window's
/// top-left corner, and `dpi` is the window's.
fn over_card(win: RECT, card: [f32; 4], dpi: u32, cursor: POINT) -> bool {
    let css = |px: i32| px as f32 * 96.0 / dpi as f32;
    let (x, y) = (css(cursor.x - win.left), css(cursor.y - win.top));
    (card[0]..card[2]).contains(&x) && (card[1]..card[3]).contains(&y)
}

/// Physical-pixel window rect in a corner of the work area: the bottom-right one, unless
/// `left` or `top` say otherwise.
fn corner(work: RECT, dpi: u32, left: bool, top: bool) -> RECT {
    let scale = |v: i32| (i64::from(v) * i64::from(dpi) / 96) as i32;
    let (width, height) = (scale(SIZE.0), scale(SIZE.1));
    let x = if left { work.left } else { work.right - width };
    let y = if top { work.top } else { work.bottom - height };
    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn corner_at_100_percent() {
        // 1080p with a 40px taskbar at the bottom.
        assert_eq!(
            corner(rect(0, 0, 1920, 1040), 96, false, false),
            rect(1600, 944, 1920, 1040)
        );
    }

    #[test]
    fn corner_scales_with_dpi_on_a_second_monitor() {
        // 150% monitor to the right of the primary one.
        assert_eq!(
            corner(rect(1920, 0, 4480, 1392), 144, false, false),
            rect(4000, 1248, 4480, 1392)
        );
    }

    #[test]
    fn corner_on_a_monitor_left_of_primary() {
        assert_eq!(
            corner(rect(-1920, 0, 0, 1040), 96, false, false),
            rect(-320, 944, 0, 1040)
        );
    }

    #[test]
    fn corner_at_the_top_left_of_a_second_monitor() {
        let work = rect(1920, 0, 4480, 1392);
        assert_eq!(corner(work, 144, true, true), rect(1920, 0, 2400, 144));
        assert_eq!(corner(work, 144, true, false), rect(1920, 1248, 2400, 1392));
        assert_eq!(corner(work, 144, false, true), rect(4000, 0, 4480, 144));
    }

    #[test]
    fn cursor_over_the_card() {
        // A 158 x 44 card, 12 px from the window's bottom-right corner.
        let card = [150.0, 40.0, 308.0, 84.0];
        let at = |x, y| POINT { x, y };

        let win = rect(1600, 944, 1920, 1040);
        assert!(over_card(win, card, 96, at(1800, 1000)));
        assert!(!over_card(win, card, 96, at(1700, 1000))); // left of the card
        assert!(!over_card(win, card, 96, at(1910, 1000))); // in the 12 px edge gap
        assert!(!over_card(win, card, 96, at(1800, 960))); // above the card

        // 150% monitor: the same card is 1.5 times larger in screen px.
        let win = rect(4000, 1248, 4480, 1392);
        assert!(over_card(win, card, 144, at(4230, 1310)));
        assert!(!over_card(win, card, 144, at(4220, 1310)));
    }
}
