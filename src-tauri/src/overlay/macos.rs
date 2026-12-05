//! The overlay on macOS (DESIGN.md §5.5).
//!
//! TODO(macos-overlay): a first, naive version through Tauri's own window calls. It is
//! click-through all the time, so the card takes no clicks and sends no `card-hover`, it
//! only knows the primary monitor, and tao's `show()` makes the window key. The real overlay
//! is a non-activating `NSPanel` that never takes focus (hard constraint 6), sits over
//! full-screen apps, follows the active screen, and takes clicks only over the card (`CARD`).

use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use anyhow::Context;
use tauri::{App, AppHandle, Manager, PhysicalPosition, WebviewWindow};

use super::{build, CORNER, LABEL, PAUSED, SIZE};

/// How often the watcher puts the window in its corner and in line with the pause flag.
const POLL: Duration = Duration::from_millis(250);

/// See `overlay::create`.
pub fn create(app: &App) -> anyhow::Result<()> {
    let win = build(app).context("couldn't make the overlay window")?;
    // TODO(macos-overlay): click-through only outside the card.
    win.set_ignore_cursor_events(true)?;
    // On each desktop (Space), as the indicator must show wherever the user is.
    win.set_visible_on_all_workspaces(true)?;
    sync(&win);
    thread::Builder::new()
        .name("overlay-watch".into())
        .spawn(move || loop {
            thread::sleep(POLL);
            sync(&win);
        })?;
    Ok(())
}

/// Shows or hides the window at once. The watcher also enforces this every tick.
pub fn show(app: &AppHandle, visible: bool) {
    if let Some(win) = app.get_webview_window(LABEL) {
        // TODO(macos-overlay): show without making the window key (`orderFrontRegardless`).
        let _ = if visible { win.show() } else { win.hide() };
    }
}

/// Puts the window in its corner of the primary monitor and in line with the pause flag.
/// Idempotent, so it's safe to run on every tick.
fn sync(win: &WebviewWindow) {
    if PAUSED.load(Ordering::Relaxed) {
        if win.is_visible().unwrap_or(false) {
            let _ = win.hide();
        }
        return;
    }
    // TODO(macos-overlay): the screen with the active window, not the primary one.
    if let Ok(Some(monitor)) = win.primary_monitor() {
        let work = monitor.work_area();
        let at = CORNER.load(Ordering::Relaxed);
        let target = corner(
            (work.position.x, work.position.y),
            (work.size.width, work.size.height),
            monitor.scale_factor(),
            at & 1 != 0,
            at & 2 != 0,
        );
        if win.outer_position().ok() != Some(target) {
            let _ = win.set_position(target);
        }
    }
    if !win.is_visible().unwrap_or(true) {
        show(win.app_handle(), true);
    }
}

/// The window's top-left corner, in physical px, in a corner of the work area: the
/// bottom-right one, unless `left` or `top` say otherwise.
fn corner(
    (x, y): (i32, i32),
    (width, height): (u32, u32),
    scale: f64,
    left: bool,
    top: bool,
) -> PhysicalPosition<i32> {
    let px = |v: i32| (f64::from(v) * scale).round() as i32;
    let (w, h) = (px(SIZE.0), px(SIZE.1));
    let right = x.saturating_add_unsigned(width);
    let bottom = y.saturating_add_unsigned(height);
    PhysicalPosition::new(
        if left { x } else { right - w },
        if top { y } else { bottom - h },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corner_of_a_retina_work_area() {
        // A 1512 x 982 pt screen at 2x, with a 33 pt menu bar at the top.
        let (at, size) = ((0, 66), (3024, 1898));
        assert_eq!(
            corner(at, size, 2.0, false, false),
            PhysicalPosition::new(2384, 1772)
        );
        assert_eq!(
            corner(at, size, 2.0, true, true),
            PhysicalPosition::new(0, 66)
        );
        assert_eq!(
            corner(at, size, 1.0, true, false),
            PhysicalPosition::new(0, 1868)
        );
    }
}
