// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod commands;
mod history;
mod overlay;
mod recognise;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{App, AppHandle, Emitter, Manager};

use audio::windows::WindowsSource;
use audio::{AudioSource, History};
use history::Songs;
use recognise::shazam::Shazam;
use recognise::{Recogniser, Track};

/// Seconds of audio in a query (DESIGN.md §6).
const QUERY_SECS: usize = 8;

/// One identify at a time. A second press while Shazam answers does nothing.
static IDENTIFYING: AtomicBool = AtomicBool::new(false);

/// Capture state shared by the tray, hotkeys and (later) commands.
struct Capture {
    source: Mutex<WindowsSource>,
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

    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            commands::toggle_favourite,
            commands::set_card_rect
        ])
        .build(tauri::generate_context!())
        .map_err(anyhow::Error::from)
        .and_then(|app| start(&app).map(|()| app));
    match app {
        Ok(app) => app.run(|_, _| {}),
        Err(e) => fail(&format!("Tune failed to start: {e:#}")),
    }
}

/// Runs before the event loop starts, not in a `setup` hook. Tauri panics on a `setup`
/// error, and a window made there can't report a WebView2 failure (see `overlay::create`).
fn start(app: &App) -> anyhow::Result<()> {
    // Song details only, never audio (hard constraint 4).
    let dir = app.path().data_dir()?.join("Tune");
    std::fs::create_dir_all(&dir)?;
    app.manage(Songs::open(&dir.join("tune.db"))?);
    let history = Arc::new(History::new());
    app.manage(Capture {
        source: Mutex::new(WindowsSource::new(history.clone())),
        history,
        apps: audio::default_apps(),
    });
    app.manage(Shazam::new()?);
    overlay::create(app)?;
    tray(app)?;
    // Another app can own a hotkey. The tray still works, so that isn't fatal.
    if let Err(e) = hotkeys(app) {
        eprintln!("hotkeys: couldn't register: {e:#}");
    }
    log_apps(app.handle());
    set_paused(app.handle(), false);
    Ok(())
}

/// Unix time in ms, as the `songs` table keeps it.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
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

/// The first selected app that plays audio now: the best guess at where a song comes from.
/// ponytail: the mixer adds the streams together, so two apps that play at the same time
/// can't be told apart. Per-stream levels would fix that.
fn playing_app(cap: &Capture) -> Option<String> {
    let source = cap.source.lock().unwrap_or_else(|e| e.into_inner());
    let apps = source.list_apps().ok()?;
    apps.into_iter()
        .find(|a| a.playing && cap.apps.contains(&a.exe))
        .map(|a| a.exe)
}

/// Fingerprints the last 8 s, asks Shazam and shows the song as a card. Only the
/// fingerprint leaves the machine (hard constraint 3).
fn identify_now(app: &AppHandle) {
    if IDENTIFYING.swap(true, Ordering::Relaxed) {
        return;
    }
    let cap = app.state::<Capture>();
    let samples = cap.history.last(QUERY_SECS);
    let source_app = playing_app(&cap);
    let shazam = app.state::<Shazam>().inner().clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        identify(&app, &shazam, &samples, source_app.as_deref()).await;
        IDENTIFYING.store(false, Ordering::Relaxed);
    });
}

async fn identify(app: &AppHandle, shazam: &Shazam, samples: &[f32], source_app: Option<&str>) {
    // Pause clears the history, so a paused app also ends here.
    let Some(fingerprint) = Shazam::fingerprint(samples) else {
        eprintln!("identify: no sound from the selected apps");
        return;
    };
    let _ = app.emit("state-changed", "identifying");
    let result = shazam.recognise(&fingerprint).await;
    // A pause while Shazam answered: the overlay is hidden, so drop the answer.
    if overlay::is_paused() {
        return;
    }
    let _ = app.emit("state-changed", "listening");
    match result {
        Ok(Some(track)) => found(app, &track, source_app),
        Ok(None) => eprintln!("identify: no match"),
        Err(e) => eprintln!("identify: failed: {e:#}"),
    }
}

/// Saves the sighting and shows the card. A manual identify always shows the card; the
/// history decides if the sighting counts (DESIGN.md §3.3).
fn found(app: &AppHandle, track: &Track, source_app: Option<&str>) {
    eprintln!(
        "identify: \"{}\" by {} (key: {}, from: {})",
        track.title,
        track.artist,
        track.key,
        source_app.unwrap_or("-"),
    );
    let songs = app.state::<Songs>();
    // A history failure must not hide the song.
    let favourite = songs
        .found(track, source_app, now_ms())
        .unwrap_or_else(|e| {
            eprintln!("history: couldn't save the song: {e}");
            false
        });
    let card = json!({
        "key": track.key,
        "title": track.title,
        "artist": track.artist,
        "favourite": favourite,
    });
    let _ = app.emit("track-identified", card);
}

/// M2 tray: Pause/Resume, Identify now and Quit. History, Favourites and Settings
/// arrive with the milestones that make them do something.
fn tray(app: &App) -> tauri::Result<()> {
    let pause = MenuItem::with_id(app, "pause", "Pause", true, None::<&str>)?;
    let identify = MenuItem::with_id(app, "identify", "Identify now", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&pause, &identify, &quit])?;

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
            "identify" => identify_now(app),
            "quit" => app.exit(0),
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Ctrl+Alt+I identifies the song now. Debug builds only: Ctrl+Alt+D writes the last 10 s
/// of captured audio to a WAV in %TEMP%, and Ctrl+Alt+T shows a test card.
fn hotkeys(app: &App) -> anyhow::Result<()> {
    use tauri_plugin_global_shortcut::{Builder, Code, Modifiers, Shortcut, ShortcutState};

    let mods = Some(Modifiers::CONTROL | Modifiers::ALT);
    let identify = Shortcut::new(mods, Code::KeyI);
    let builder = Builder::new().with_shortcut(identify)?;
    #[cfg(debug_assertions)]
    let (dump, test_card) = (
        Shortcut::new(mods, Code::KeyD),
        Shortcut::new(mods, Code::KeyT),
    );
    #[cfg(debug_assertions)]
    let builder = builder.with_shortcuts([dump, test_card])?;

    app.handle().plugin(
        builder
            .with_handler(move |app, shortcut, event| {
                if event.state() != ShortcutState::Pressed {
                    return;
                }
                if shortcut == &identify {
                    identify_now(app);
                }
                #[cfg(debug_assertions)]
                if shortcut == &dump {
                    dump_wav(app);
                }
                #[cfg(debug_assertions)]
                if shortcut == &test_card {
                    found(app, &test_track(), None);
                }
            })
            .build(),
    )?;
    Ok(())
}

/// A card with no song and no Shazam request, to check the card over any window. It goes
/// through the real history, so the heart works and one "Test card" row stays in `songs`.
#[cfg(debug_assertions)]
fn test_track() -> Track {
    Track {
        key: "tune-test-card".into(),
        title: "Test card".into(),
        artist: "Tune debug build".into(),
        album: None,
        art_url: None,
    }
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
