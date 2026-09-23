// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod overlay;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::App;

fn main() {
    let result = tauri::Builder::default()
        .setup(|app| {
            overlay::create(app.handle())?;
            tray(app)?;
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(e) = result {
        eprintln!("Tune failed to start: {e}");
        std::process::exit(1);
    }
}

/// M0 tray: Pause/Resume and Quit. Identify now, History, Favourites and Settings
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
                let paused = overlay::toggle_paused(app);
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
