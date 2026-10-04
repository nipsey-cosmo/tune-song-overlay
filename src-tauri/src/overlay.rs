//! The corner overlay window (DESIGN.md §5.5).
//!
//! Tauri builds the window; after that, every show, hide, move and restyle goes through Win32.
//! tao caches window flags and re-applies all of them on any setter call, and its `show()`
//! uses `SW_SHOW`, which activates the window. Calling Win32 directly keeps every change
//! non-activating, so the overlay can never knock a video out of fullscreen.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsWindowVisible, SetWindowLongPtrW,
    SetWindowPos, ShowWindowAsync, GWL_EXSTYLE, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SW_HIDE, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

const LABEL: &str = "overlay";
/// Logical px. Room for the M3 song card; the unused area is transparent and click-through.
const SIZE: (i32, i32) = (320, 96);
/// ponytail: polls the foreground window instead of a SetWinEventHook. A few cheap Win32
/// calls per tick; switch to the hook if this ever shows up in a profile.
const POLL: Duration = Duration::from_millis(250);
/// Never activates, no taskbar or Alt+Tab entry, clicks fall through to whatever is below.
/// (M3 clears WS_EX_TRANSPARENT while the cursor is over the card.) Topmost is set via SetWindowPos.
const EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0,
);

// ponytail: global flag until the engine owns the running/paused state (M4).
static PAUSED: AtomicBool = AtomicBool::new(false);

pub fn create(app: &AppHandle) -> anyhow::Result<()> {
    let win = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("overlay.html".into()))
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
        .build()?;
    // HWND wraps a raw pointer and isn't Send, so hand the thread the address.
    let hwnd = win.hwnd()?.0 as isize;
    thread::Builder::new()
        .name("overlay-watch".into())
        .spawn(move || watch(HWND(hwnd as _)))?;
    Ok(())
}

pub fn is_paused() -> bool {
    PAUSED.load(Ordering::Relaxed)
}

/// Hides the indicator while paused (hard constraint 5). The caller stops capture before
/// hiding and shows the indicator before capture starts again.
pub fn set_paused(app: &AppHandle, paused: bool) {
    PAUSED.store(paused, Ordering::Relaxed);
    if let Some(hwnd) = app.get_webview_window(LABEL).and_then(|w| w.hwnd().ok()) {
        // Immediate feedback; the watcher also enforces this every tick.
        // SAFETY: plain Win32 call on our own live window handle.
        unsafe {
            let _ = ShowWindowAsync(hwnd, if paused { SW_HIDE } else { SW_SHOWNOACTIVATE });
        }
    }
}

fn watch(hwnd: HWND) {
    let mut last_fg = HWND::default();
    loop {
        // SAFETY: Win32 calls on our own window and read-only queries on others.
        unsafe { sync(hwnd, &mut last_fg) };
        thread::sleep(POLL);
    }
}

/// Brings the window in line with the pause flag and the foreground window's monitor.
/// Idempotent, so it's safe to run on every tick.
unsafe fn sync(hwnd: HWND, last_fg: &mut HWND) {
    if PAUSED.load(Ordering::Relaxed) {
        if IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
        }
        return;
    }

    // Re-assert our styles in case anything made tao rewrite GWL_EXSTYLE from its cache.
    // tao always adds WS_EX_APPWINDOW, which would put the overlay in Alt+Tab, where
    // selecting it would activate it. Strip it.
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let want = (ex | EX_STYLE.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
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
            let target = corner(info.rcWork, dpi);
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
}

/// Physical-pixel window rect whose bottom-right corner is the work area's bottom-right corner.
fn corner(work: RECT, dpi: u32) -> RECT {
    let scale = |v: i32| (i64::from(v) * i64::from(dpi) / 96) as i32;
    RECT {
        left: work.right - scale(SIZE.0),
        top: work.bottom - scale(SIZE.1),
        right: work.right,
        bottom: work.bottom,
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
            corner(rect(0, 0, 1920, 1040), 96),
            rect(1600, 944, 1920, 1040)
        );
    }

    #[test]
    fn corner_scales_with_dpi_on_a_second_monitor() {
        // 150% monitor to the right of the primary one.
        assert_eq!(
            corner(rect(1920, 0, 4480, 1392), 144),
            rect(4000, 1248, 4480, 1392)
        );
    }

    #[test]
    fn corner_on_a_monitor_left_of_primary() {
        assert_eq!(
            corner(rect(-1920, 0, 0, 1040), 96),
            rect(-320, 944, 0, 1040)
        );
    }
}
