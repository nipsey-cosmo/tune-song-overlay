// No console window in release builds. Only Windows has a subsystem; other targets ignore it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod classify;
mod commands;
mod engine;
mod history;
mod overlay;
mod platform;
mod recognise;
mod settings;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use serde_json::json;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{App, AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use audio::{AudioSource, History, PlatformSource};
use classify::Yamnet;
use engine::Engine;
use history::Songs;
use recognise::shazam::Shazam;
use recognise::{Recogniser, Track};
use settings::Settings;

/// Seconds of audio in a query (DESIGN.md §6).
const QUERY_SECS: usize = 8;

/// The classifier scores one patch this often (DESIGN.md §5.3).
const FRAME: Duration = Duration::from_millis(480);
/// Frames in the mean score: about 3 s, so a short sting or sound effect isn't "music".
const SMOOTH: usize = 6;
/// A cover is a small JPEG. More than this is not a cover.
const MAX_ART: usize = 2 * 1024 * 1024;
/// The label of the app window (History, Favourites, Apps, Settings).
const APP_WINDOW: &str = "main";

/// One identify at a time. A second press while Shazam answers does nothing.
static IDENTIFYING: AtomicBool = AtomicBool::new(false);
/// The classifier hears music now.
static MUSIC: AtomicBool = AtomicBool::new(false);
/// A manual identify waits for its card. The open query shows it, also if the engine
/// started that query.
static SHOW_CARD: AtomicBool = AtomicBool::new(false);
/// The last song that got a card. Ctrl+Alt+H flips its heart. In memory only, so the
/// hotkey does nothing between a start and the first song.
static LAST: Mutex<Option<Track>> = Mutex::new(None);

/// Capture state shared by the tray, hotkeys and commands.
struct Capture {
    source: Mutex<PlatformSource>,
    history: Arc<History>,
}

/// `%APPDATA%\Tune` (`~/Library/Application Support/Tune` on macOS): the song database, the
/// settings file and the cover art.
struct DataDir(PathBuf);

/// The tray's Pause / Resume item. Ctrl+Alt+M changes its text too.
struct PauseItem(MenuItem<tauri::Wry>);

fn main() {
    if let Some(msg) = audio::unsupported() {
        fail(&msg);
    }

    let app = tauri::Builder::default()
        // First, so a second Tune exits before it makes anything. It shows the first one.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            show_app(app, "history")
        }))
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            commands::toggle_favourite,
            commands::set_card_rect,
            commands::list_songs,
            commands::remove_song,
            commands::export_csv,
            commands::open_search,
            commands::list_apps,
            commands::get_settings,
            commands::set_settings,
            commands::dead_hotkeys,
            commands::finish_welcome,
            commands::get_autostart,
            commands::set_autostart
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == APP_WINDOW {
                    // Close hides the app window. Tune stays in the tray, where Quit is.
                    api.prevent_close();
                    let _ = window.hide();
                    // The page stops its song clip: a hidden window must not play.
                    let _ = window.emit("app-hidden", ());
                } else {
                    // Capture must not run with no indicator (hard constraint 5). If
                    // something closes the overlay (`taskkill` does), Tune stops.
                    window.app_handle().exit(0);
                }
            }
        })
        .build(tauri::generate_context!())
        .map_err(anyhow::Error::from)
        .and_then(|#[allow(unused_mut)] mut app| {
            // No Dock icon or Cmd+Tab entry, as `LSUIElement` in Info.plist says. Also for
            // `tauri dev`, which has no bundle. tao applies it when the app finishes launching.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            start(&app).map(|()| app)
        });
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
    let art = dir.join("art");
    std::fs::create_dir_all(&art)?;
    let songs = Songs::open(&dir.join("tune.db"))?;
    let missing_art = songs.missing_art()?;
    app.manage(songs);
    let settings = Settings::load(&dir.join("settings.json"));
    overlay::set_corner(settings.corner);
    let welcomed = settings.welcomed;
    app.manage(Mutex::new(settings));
    // The app window can show the cover files in `art` and no other file.
    app.asset_protocol_scope().allow_directory(&art, false)?;
    app.manage(DataDir(dir));
    let history = Arc::new(History::new());
    app.manage(Capture {
        source: Mutex::new(PlatformSource::new(history.clone())),
        history,
    });
    app.manage(Shazam::new()?);
    // For the cover downloads.
    app.manage(
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?,
    );
    app.manage(Mutex::new(Engine::default()));
    let yamnet = Yamnet::new()?;
    if !welcomed {
        // Paused before the overlay exists, so its watcher never shows the indicator.
        overlay::set_paused(app.handle(), true);
    }
    overlay::create(app)?;
    app_window(app)?;
    tray(app)?;
    // Another app can own a hotkey. The tray still works, so that isn't fatal.
    if let Err(e) = hotkeys(app) {
        eprintln!("hotkeys: couldn't register: {e:#}");
    }
    log_apps(app.handle());
    // The first run starts paused, on the first-run screen. Its button starts capture.
    set_paused(app.handle(), !welcomed);
    if !welcomed {
        show_app(app.handle(), "history");
    }
    let handle = app.handle().clone();
    thread::Builder::new()
        .name("classify".into())
        .spawn(move || classify(&handle, yamnet))
        .context("couldn't start the classifier thread")?;
    // Covers for the songs from before the cover cache (M5), and for a download that failed.
    let handle = app.handle().clone();
    tauri::async_runtime::spawn(async move {
        for (key, url) in missing_art {
            cache_art(&handle, &key, &url).await;
        }
    });
    Ok(())
}

/// The app window. It starts hidden, the tray opens it, and a close hides it.
fn app_window(app: &App) -> tauri::Result<()> {
    WebviewWindowBuilder::new(app, APP_WINDOW, WebviewUrl::App("app.html".into()))
        .title("Tune")
        .inner_size(760.0, 640.0)
        .min_inner_size(420.0, 360.0)
        .theme(Some(tauri::Theme::Dark))
        // The mockup's panel colour, so the window isn't white before the page loads.
        .background_color(tauri::window::Color(0x14, 0x16, 0x1C, 0xFF))
        .visible(false)
        .build()?;
    Ok(())
}

/// Shows the app window on a tab: "history", "favourites", "apps" or "settings".
fn show_app(app: &AppHandle, tab: &str) {
    let Some(window) = app.get_webview_window(APP_WINDOW) else {
        return;
    };
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
    let _ = app.emit_to(APP_WINDOW, "show-tab", tab);
}

fn settings(app: &AppHandle) -> Settings {
    let settings = app.state::<Mutex<Settings>>();
    let settings = settings.lock().unwrap_or_else(|e| e.into_inner());
    settings.clone()
}

/// Saves new settings and puts them to work. Returns them as saved, each value in its range.
fn apply_settings(app: &AppHandle, new: Settings) -> anyhow::Result<Settings> {
    let current = settings(app);
    let new = new.edited(&current);
    // Before the save: a hotkey that is not free must leave the settings as they were.
    rebind(app, &current, &new)?;
    let old = {
        let state = app.state::<Mutex<Settings>>();
        let mut current = state.lock().unwrap_or_else(|e| e.into_inner());
        new.save(&app.state::<DataDir>().0.join("settings.json"))?;
        std::mem::replace(&mut *current, new.clone())
    };
    overlay::set_corner(new.corner);
    if new.selection() != old.selection() && !overlay::is_paused() {
        // Starts capture again, with the new apps.
        set_paused(app, false);
    }
    // The overlay reads the corner and the card time.
    let _ = app.emit("settings-changed", &new);
    Ok(new)
}

/// Ends the first run: saves `welcomed` and starts capture. After that it changes nothing.
fn finish_welcome(app: &AppHandle) -> anyhow::Result<Settings> {
    let new = {
        let state = app.state::<Mutex<Settings>>();
        let mut current = state.lock().unwrap_or_else(|e| e.into_inner());
        if current.welcomed {
            return Ok(current.clone());
        }
        let new = Settings {
            welcomed: true,
            ..current.clone()
        };
        new.save(&app.state::<DataDir>().0.join("settings.json"))?;
        *current = new.clone();
        new
    };
    set_paused(app, false);
    let _ = app.emit("settings-changed", &new);
    Ok(new)
}

/// Registers each hotkey that changed, then lets the old one go. If a new hotkey is not
/// free, all hotkeys stay as they were.
fn rebind(app: &AppHandle, old: &Settings, new: &Settings) -> anyhow::Result<()> {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;

    let shortcuts = app.global_shortcut();
    let changed: Vec<_> = old
        .keys()
        .into_iter()
        .zip(new.keys())
        .filter_map(|(old, text)| {
            let (old, new) = (settings::hotkey(old), settings::hotkey(text)?);
            (old != Some(new)).then_some((old, new, text))
        })
        .collect();
    for (i, (_, key, text)) in changed.iter().enumerate() {
        if let Err(e) = shortcuts.register(*key) {
            eprintln!("hotkeys: couldn't register {text}: {e}");
            for (_, done, _) in &changed[..i] {
                let _ = shortcuts.unregister(*done);
            }
            anyhow::bail!("{text} belongs to a different app or to a different Tune hotkey");
        }
    }
    for (old, _, _) in changed {
        // An old hotkey that a different app owns was never registered. That is not an error.
        if let Some(old) = old {
            let _ = shortcuts.unregister(old);
        }
    }
    Ok(())
}

/// The classifier worker: scores the newest audio twice a second, and starts an identify
/// when the engine says so. All of it runs on this machine.
fn classify(app: &AppHandle, mut yamnet: Yamnet) {
    let history = app.state::<Capture>().history.clone();
    let mut scores = [0.0f32; SMOOTH];
    loop {
        thread::sleep(FRAME);
        if overlay::is_paused() {
            // Capture is off. Start from "no music" after a resume.
            scores = [0.0; SMOOTH];
        } else {
            let audio = history.last(1);
            // Silence isn't music. No model run, so Tune uses almost no CPU when no app plays.
            let score = if audio.iter().all(|&s| s == 0.0) {
                0.0
            } else {
                yamnet.music(&audio).unwrap_or_else(|e| {
                    eprintln!("classify: {e:#}");
                    0.0
                })
            };
            scores.rotate_left(1);
            scores[SMOOTH - 1] = score;
        }
        let mean = scores.iter().sum::<f32>() / SMOOTH as f32;
        let music = mean >= 1.0 - settings(app).sensitivity;
        if MUSIC.swap(music, Ordering::Relaxed) != music {
            #[cfg(debug_assertions)]
            eprintln!("classify: music {music} (score {mean:.2})");
            emit_state(app);
        }
        let engine = app.state::<Mutex<Engine>>();
        let ask = engine
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tick(now_ms(), music);
        if ask {
            identify_now(app, false);
        }
    }
}

/// Tells the overlay which indicator to show (DESIGN.md §3.1). `overlay::set_paused`
/// sends "paused", and the window is hidden in that time.
fn emit_state(app: &AppHandle) {
    if overlay::is_paused() {
        return;
    }
    let state = if IDENTIFYING.load(Ordering::Relaxed) {
        "identifying"
    } else if MUSIC.load(Ordering::Relaxed) {
        "music"
    } else {
        "listening"
    };
    let _ = app.emit("state-changed", state);
    tray_state(app, state);
}

/// The tray's icon and tooltip say what Tune does now: "listening", "music",
/// "identifying" or "paused".
fn tray_state(app: &AppHandle, state: &str) {
    if let Some(tray) = app.tray_by_id("tune") {
        let text = if state == "music" {
            "hearing music"
        } else {
            state
        };
        let _ = tray.set_tooltip(Some(format!("Tune: {text}")));
        let _ = tray.set_icon(Some(Image::new_owned(tray_icon(state), TRAY_PX, TRAY_PX)));
    }
}

/// The tray icon's size in px.
#[cfg(not(target_os = "macos"))]
const TRAY_PX: u32 = 32;
/// The menu bar shows icons 18 pt high, so 36 px is sharp on a 2x screen.
#[cfg(target_os = "macos")]
const TRAY_PX: u32 = 36;

/// The tray icon for a state, as 32x32 RGBA: the app icon (`icons/icon.svg`) at 1/16
/// scale. Drawn here, so there are no icon files to keep in step with the states.
/// listening: accent ring. music: accent ring and dot. identifying: muted ring with an
/// accent arc over the top quarter. paused: muted ring.
#[cfg(not(target_os = "macos"))]
fn tray_icon(state: &str) -> Vec<u8> {
    const GROUND: [f32; 3] = [20.0, 22.0, 28.0];
    const ACCENT: [f32; 3] = [255.0, 106.0, 95.0];
    const MUTED: [f32; 3] = [140.0, 147.0, 161.0];
    // How much of a pixel is inside a shape, from the pixel centre's signed distance to
    // the shape's edge (negative inside). A 1 px ramp is enough anti-aliasing at this size.
    let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0);
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t);
    let mut rgba = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32 {
        for x in 0..32 {
            // From the icon's centre, to the pixel's centre.
            let (dx, dy) = (x as f32 - 15.5, y as f32 - 15.5);
            let r = dx.hypot(dy);
            // The rounded square: 16 px from the centre to a side, corner radius 7.
            let (qx, qy) = ((dx.abs() - 9.0).max(0.0), (dy.abs() - 9.0).max(0.0));
            let square = cover(qx.hypot(qy) - 7.0);
            // The ring: radius 8, 3 px wide.
            let ring = cover((r - 8.0).abs() - 1.5);
            let dot = if state == "music" {
                cover(r - 3.0)
            } else {
                0.0
            };
            let ring_colour = match state {
                "listening" | "music" => ACCENT,
                "identifying" => {
                    // The angle from straight up, and the distance along the ring to the
                    // arc's end.
                    let off_arc = (dx.atan2(-dy).abs() - std::f32::consts::FRAC_PI_4) * r;
                    mix(MUTED, ACCENT, cover(off_arc))
                }
                _ => MUTED,
            };
            let colour = mix(mix(GROUND, ring_colour, ring), ACCENT, dot);
            rgba.extend(colour.map(|c| c.round() as u8));
            rgba.push((square * 255.0).round() as u8);
        }
    }
    rgba
}

/// The menu bar icon for a state, as 36x36 RGBA. A coloured icon on a dark square looks
/// out of place in the macOS menu bar, so this is a template image: the menu bar tints it
/// for light and dark, and only the alpha counts. The states differ in shape and strength
/// instead of colour. listening: ring. music: ring and dot. identifying: faint ring with a
/// full arc over the top quarter. paused: faint ring.
#[cfg(target_os = "macos")]
fn tray_icon(state: &str) -> Vec<u8> {
    const FAINT: f32 = 0.35;
    // As in the Windows icon: coverage from the signed distance to the shape's edge.
    let cover = |d: f32| (0.5 - d).clamp(0.0, 1.0);
    let mut rgba = Vec::with_capacity(36 * 36 * 4);
    for y in 0..36 {
        for x in 0..36 {
            let (dx, dy) = (x as f32 - 17.5, y as f32 - 17.5);
            let r = dx.hypot(dy);
            // The ring: radius 12, 3.5 px (1.75 pt) wide, like a menu bar symbol's stroke.
            let ring = cover((r - 12.0).abs() - 1.75);
            let strength = match state {
                "listening" | "music" => 1.0,
                "identifying" => {
                    let off_arc = (dx.atan2(-dy).abs() - std::f32::consts::FRAC_PI_4) * r;
                    FAINT + (1.0 - FAINT) * cover(off_arc)
                }
                _ => FAINT,
            };
            let dot = if state == "music" {
                cover(r - 5.0)
            } else {
                0.0
            };
            let alpha = (ring * strength).max(dot);
            rgba.extend([0, 0, 0, (alpha * 255.0).round() as u8]);
        }
    }
    rgba
}

/// Unix time in ms, as the `songs` table keeps it.
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Shows an error box (there's no console in release) and exits.
fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    platform::error_box(msg);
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
        tray_state(app, "paused");
    } else {
        overlay::set_paused(app, false);
        if let Err(e) = source.start(&settings(app).selection()) {
            eprintln!("capture: couldn't start: {e}");
        }
        emit_state(app);
    }
    let item = &app.state::<PauseItem>().0;
    let _ = item.set_text(if paused { "Resume" } else { "Pause" });
}

/// The tray's Pause / Resume item and the pause hotkey.
fn toggle_pause(app: &AppHandle) {
    // Before the first-run screen is done, capture never starts: Resume shows that screen.
    if !settings(app).welcomed {
        show_app(app, "history");
        return;
    }
    set_paused(app, !overlay::is_paused());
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
            eprintln!("capturing: {:?}", settings(app).selection());
        }
        Err(e) => eprintln!("audio apps: couldn't list: {e}"),
    }
}

/// The first selected app that plays audio now: the best guess at where a song comes from.
/// ponytail: the mixer adds the streams together, so two apps that play at the same time
/// can't be told apart. Per-stream levels would fix that.
fn playing_app(app: &AppHandle) -> Option<String> {
    let selection = settings(app).selection();
    let cap = app.state::<Capture>();
    let source = cap.source.lock().unwrap_or_else(|e| e.into_inner());
    let apps = source.list_apps().ok()?;
    apps.into_iter()
        .find(|a| a.playing && selection.wants(&a.exe))
        .map(|a| a.exe)
}

/// Fingerprints the last 8 s, asks Shazam and shows a new find as a card. Only the
/// fingerprint leaves the machine (hard constraint 3). `manual` is the hotkey or the tray:
/// it always shows the card. The engine's own queries show a song once in 10 minutes
/// (DESIGN.md §3.3).
fn identify_now(app: &AppHandle, manual: bool) {
    if manual {
        SHOW_CARD.store(true, Ordering::Relaxed);
    }
    if IDENTIFYING.swap(true, Ordering::Relaxed) {
        return;
    }
    let cap = app.state::<Capture>();
    let samples = cap.history.last(QUERY_SECS);
    let source_app = playing_app(app);
    let shazam = app.state::<Shazam>().inner().clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let track = identify(&app, &shazam, &samples).await;
        let manual = SHOW_CARD.swap(false, Ordering::Relaxed);
        // A pause while Shazam answered: the overlay is hidden, so drop the answer.
        let paused = overlay::is_paused();
        // The engine gets the answer before the next query can start.
        let key = track.as_ref().map(|t| t.key.as_str());
        let engine = app.state::<Mutex<Engine>>();
        let new = !paused
            && engine
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .answer(now_ms(), key);
        IDENTIFYING.store(false, Ordering::Relaxed);
        emit_state(&app);
        let Some(track) = track.filter(|_| !paused) else {
            return;
        };
        if manual || new {
            found(&app, &track, source_app.as_deref());
        } else {
            eprintln!("identify: \"{}\" again, no card", track.title);
        }
    });
}

async fn identify(app: &AppHandle, shazam: &Shazam, samples: &[f32]) -> Option<Track> {
    // Pause clears the history, so a paused app also ends here.
    let Some(fingerprint) = Shazam::fingerprint(samples) else {
        eprintln!("identify: no sound from the selected apps");
        return None;
    };
    emit_state(app);
    match shazam.recognise(&fingerprint).await {
        Ok(Some(track)) => return Some(track),
        Ok(None) => eprintln!("identify: no match"),
        Err(e) => eprintln!("identify: failed: {e:#}"),
    }
    None
}

/// Saves the sighting and shows the card. The history decides if the sighting counts
/// (DESIGN.md §3.3).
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
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(track.clone());
    show_card(app, track, favourite);
    // The app window loads its list again, and the row of this song flashes.
    let _ = app.emit("songs-changed", &track.key);
    if let Some(url) = track.art_url.clone() {
        let (app, key) = (app.clone(), track.key.clone());
        tauri::async_runtime::spawn(async move { cache_art(&app, &key, &url).await });
    }
}

fn show_card(app: &AppHandle, track: &Track, favourite: bool) {
    let card = json!({
        "key": track.key,
        "title": track.title,
        "artist": track.artist,
        "favourite": favourite,
    });
    let _ = app.emit("track-identified", card);
}

/// Ctrl+Alt+H: flips the heart of the last song, and shows its card again so the new
/// heart is visible (DESIGN.md §3.2).
fn heart_last(app: &AppHandle) {
    let Some(track) = LAST.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        eprintln!("heart: no song found yet");
        return;
    };
    match app.state::<Songs>().toggle_favourite(&track.key, now_ms()) {
        Ok(favourite) => {
            show_card(app, &track, favourite);
            let _ = app.emit("songs-changed", ());
        }
        // The user removed the song from the history.
        Err(e) => eprintln!("heart: \"{}\": {e}", track.title),
    }
}

/// Saves a song's cover in `art` and puts the path in the song's row (DESIGN.md §5.6).
/// The URL comes from Shazam's reply, and the request carries no audio.
async fn cache_art(app: &AppHandle, key: &str, url: &str) {
    match download_art(app, key, url).await {
        Ok(()) => {
            let _ = app.emit("songs-changed", ());
        }
        Err(e) => eprintln!("art: no cover for {key}: {e:#}"),
    }
}

async fn download_art(app: &AppHandle, key: &str, url: &str) -> anyhow::Result<()> {
    // The key comes from the network too: only letters and digits go into the file name.
    let name: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let dir = app.state::<DataDir>().0.join("art");
    let path = dir.join(format!("{name}.jpg"));
    if !path.exists() {
        anyhow::ensure!(url.starts_with("https://"), "the URL is not https");
        let http = app.state::<reqwest::Client>().inner().clone();
        let reply = http.get(url).send().await?.error_for_status()?;
        let kind = reply.headers().get(reqwest::header::CONTENT_TYPE);
        let image = kind.is_some_and(|k| k.as_bytes().starts_with(b"image/"));
        anyhow::ensure!(image, "the reply is not an image");
        let bytes = reply.bytes().await?;
        anyhow::ensure!(bytes.len() <= MAX_ART, "the image is too large");
        std::fs::write(&path, &bytes)?;
    }
    app.state::<Songs>().set_art(key, &path.to_string_lossy())?;
    Ok(())
}

/// The tray menu (DESIGN.md §3.6).
fn tray(app: &App) -> tauri::Result<()> {
    let item = |id: &str, text: &str| MenuItem::with_id(app, id, text, true, None::<&str>);
    let pause = item("pause", "Pause")?;
    let menu = Menu::with_items(
        app,
        &[
            &pause,
            &item("identify", "Identify now")?,
            &PredefinedMenuItem::separator(app)?,
            &item("history", "History")?,
            &item("favourites", "Favourites")?,
            &item("settings", "Settings")?,
            &PredefinedMenuItem::separator(app)?,
            &item("quit", "Quit")?,
        ],
    )?;
    app.manage(PauseItem(pause));

    TrayIconBuilder::with_id("tune")
        .tooltip("Tune")
        // `start` sets the state's icon soon after.
        .icon(Image::new_owned(tray_icon("paused"), TRAY_PX, TRAY_PX))
        // macOS: the menu bar tints the icon for light and dark (see `tray_icon`).
        .icon_as_template(cfg!(target_os = "macos"))
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "pause" => toggle_pause(app),
            "identify" => identify_now(app, true),
            "quit" => app.exit(0),
            tab @ ("history" | "favourites" | "settings") => show_app(app, tab),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

/// Three hotkeys from the settings: identify the song now, flip the heart of the last song,
/// and pause. Debug builds only: Ctrl+Alt+D writes the last 10 s of captured audio to a
/// WAV in the temp folder, and Ctrl+Alt+T shows a test card.
fn hotkeys(app: &App) -> anyhow::Result<()> {
    use tauri_plugin_global_shortcut::{Builder, GlobalShortcutExt, ShortcutState};
    #[cfg(debug_assertions)]
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

    #[cfg(debug_assertions)]
    let key = |code| Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), code);
    #[cfg(debug_assertions)]
    let (dump, test_card) = (key(Code::KeyD), key(Code::KeyT));

    app.handle().plugin(
        Builder::new()
            .with_handler(move |app, shortcut, event| {
                if event.state() != ShortcutState::Pressed {
                    return;
                }
                // The user can change the three hotkeys, so each press reads them again.
                let now = settings(app);
                let [identify, heart, pause] = now.keys().map(settings::hotkey);
                let pressed = Some(*shortcut);
                if pressed == identify {
                    identify_now(app, true);
                }
                if pressed == heart {
                    heart_last(app);
                }
                if pressed == pause {
                    toggle_pause(app);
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
    let now = settings(app.handle());
    #[allow(unused_mut)]
    let mut keys: Vec<_> = now
        .keys()
        .into_iter()
        .filter_map(settings::hotkey)
        .collect();
    #[cfg(debug_assertions)]
    keys.extend([dump, test_card]);
    // One at a time: a hotkey that another app owns must not take the others with it.
    for key in keys {
        if let Err(e) = app.global_shortcut().register(key) {
            eprintln!("hotkeys: couldn't register {key}: {e}");
        }
    }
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
        preview_url: None,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn each_state_has_its_own_tray_icon() {
        let pixel = |icon: &[u8], x: usize, y: usize| {
            let i = (y * 32 + x) * 4;
            icon[i..i + 4].to_vec()
        };
        let icons = ["listening", "music", "identifying", "paused"].map(tray_icon);
        for icon in &icons {
            assert_eq!(icon.len(), 32 * 32 * 4);
            // Outside the rounded square's corner.
            assert_eq!(pixel(icon, 0, 0)[3], 0);
        }
        let [listening, music, identifying, paused] = &icons;
        // The dot shows only for music; the others have the ground in the centre.
        assert_eq!(pixel(music, 16, 16), [0xFF, 0x6A, 0x5F, 0xFF]);
        assert_eq!(pixel(listening, 16, 16), [0x14, 0x16, 0x1C, 0xFF]);
        // On the ring, at the top and at the bottom.
        assert_eq!(pixel(identifying, 16, 8), [0xFF, 0x6A, 0x5F, 0xFF]);
        assert_eq!(pixel(identifying, 16, 23), [0x8C, 0x93, 0xA1, 0xFF]);
        assert_eq!(pixel(paused, 16, 8), [0x8C, 0x93, 0xA1, 0xFF]);
        for (i, a) in icons.iter().enumerate() {
            for b in &icons[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn each_state_has_its_own_menu_bar_icon() {
        let alpha = |icon: &[u8], x: usize, y: usize| icon[(y * 36 + x) * 4 + 3];
        let icons = ["listening", "music", "identifying", "paused"].map(tray_icon);
        for icon in &icons {
            assert_eq!(icon.len(), 36 * 36 * 4);
            // Transparent in the corner, and black, as a template image is.
            assert_eq!(alpha(icon, 0, 0), 0);
            assert!(icon.chunks(4).all(|p| p[..3] == [0, 0, 0]));
        }
        let [listening, music, identifying, paused] = &icons;
        // The dot shows only for music.
        assert_eq!(alpha(music, 18, 18), 255);
        assert_eq!(alpha(listening, 18, 18), 0);
        // On the ring, at the top and at the bottom.
        assert_eq!(alpha(listening, 18, 6), 255);
        assert_eq!(alpha(identifying, 18, 6), 255);
        assert_eq!(alpha(identifying, 18, 29), 89);
        assert_eq!(alpha(paused, 18, 6), 89);
        for (i, a) in icons.iter().enumerate() {
            for b in &icons[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
