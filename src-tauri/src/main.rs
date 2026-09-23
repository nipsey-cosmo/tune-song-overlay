// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod overlay;

use std::sync::{Arc, Mutex};

use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{App, AppHandle, Manager};

use audio::windows::WindowsSource;
use audio::{AudioSource, History};

/// Capture state shared by the tray, hotkeys and (later) commands.
struct Capture {
    source: Mutex<WindowsSource>,
    // Only the debug dump reads it until identify arrives (M2).
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    history: Arc<History>,
    apps: Vec<String>,
}

fn main() {
    if let Some(build) = audio::windows::unsupported_build() {
        fail(&format!(
            "Tune needs Windows 10 version 2004 or later to capture app audio.\n\
             This PC runs build {build}."
        ));
    }

    let result = tauri::Builder::default()
        .setup(|app| {
            let history = Arc::new(History::new());
            app.manage(Capture {
                source: Mutex::new(WindowsSource::new(history.clone())),
                history,
                apps: audio::default_apps(),
            });
            overlay::create(app.handle())?;
            tray(app)?;
            #[cfg(debug_assertions)]
            debug_hotkey(app)?;
            log_apps(app.handle());
            set_paused(app.handle(), false);
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(e) = result {
        fail(&format!("Tune failed to start: {e}"));
    }
}

/// Shows an error box (there's no console in release) and exits.
fn fail(msg: &str) -> ! {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    eprintln!("{msg}");
    // SAFETY: a plain modal message box with no owner window.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(msg),
            &HSTRING::from("Tune"),
            MB_OK | MB_ICONERROR,
        )
    };
    std::process::exit(1);
}

/// Pause stops capture before the indicator hides; resume shows the indicator before
/// capture starts. So the indicator is visible whenever capture runs (hard constraint 5).
fn set_paused(app: &AppHandle, paused: bool) {
    let cap = app.state::<Capture>();
    let mut source = cap.source.lock().unwrap_or_else(|e| e.into_inner());
    if paused {
        source.stop();
        overlay::set_paused(app, true);
    } else {
        overlay::set_paused(app, false);
        if let Err(e) = source.start(&cap.apps) {
            eprintln!("capture: couldn't start: {e}");
        }
    }
}

fn log_apps(app: &AppHandle) {
    let cap = app.state::<Capture>();
    let source = cap.source.lock().unwrap_or_else(|e| e.into_inner());
    match source.list_apps() {
        Ok(apps) => {
            let list: Vec<String> = apps
                .iter()
                .map(|a| format!("{}{}", a.exe, if a.playing { " (playing)" } else { "" }))
                .collect();
            eprintln!("audio apps: {}", list.join(", "));
            eprintln!("capturing: {}", cap.apps.join(", "));
        }
        Err(e) => eprintln!("audio apps: couldn't list: {e}"),
    }
}

/// M1 tray: Pause/Resume and Quit. Identify now, History, Favourites and Settings
/// arrive with the milestones that make them do something.
fn tray(app: &App) -> tauri::Result<()> {
    let pause = MenuItem::with_id(app, "pause", "Pause", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&pause, &quit])?;

    let mut tray = TrayIconBuilder::with_id("tune")
        .tooltip("Tune")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "pause" => {
                let paused = !overlay::is_paused();
                set_paused(app, paused);
                let _ = pause.set_text(if paused { "Resume" } else { "Pause" });
            }
            "quit" => app.exit(0),
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Debug builds only: Ctrl+Alt+D writes the last 10 s of captured audio to a WAV in %TEMP%.
#[cfg(debug_assertions)]
fn debug_hotkey(app: &App) -> anyhow::Result<()> {
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut, ShortcutState};

    let dump = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyD);
    app.handle().plugin(
        tauri_plugin_global_shortcut::Builder::new()
            .with_shortcut(dump)?
            .with_handler(move |app, shortcut, event| {
                if shortcut == &dump && event.state() == ShortcutState::Pressed {
                    dump_wav(app);
                }
            })
            .build(),
    )?;
    Ok(())
}

#[cfg(debug_assertions)]
fn dump_wav(app: &AppHandle) {
    let samples = app.state::<Capture>().history.last(10);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("tune-{stamp}.wav"));
    match audio::dump::write_wav(&path, &samples) {
        Ok(()) => eprintln!("dump: wrote {}", path.display()),
        Err(e) => eprintln!("dump: failed: {e}"),
    }
    log_apps(app);
}
