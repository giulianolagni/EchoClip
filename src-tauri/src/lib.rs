//! Tauri desktop shell for EchoClip.

mod commands;
mod settings;
mod shortcut;
mod state;
mod tray;
mod window;

use std::error::Error;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use echoclip_core::{default_data_dir, default_db_path, Database};
use tauri::{App, AppHandle, Manager, RunEvent};

use crate::settings::load_settings;
use crate::state::{lock, reindex_in_background, AppState};

/// How often the tray label is checked, so that a timed pause visibly ends.
const TICK: Duration = Duration::from_secs(2);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[tauri::command]
fn get_version() -> String {
    echoclip_core::version().to_string()
}

fn cleanup_expired(state: &AppState) -> u64 {
    state.db.cleanup_expired().unwrap_or_else(|error| {
        eprintln!("echoclip: could not delete expired items: {error}");
        0
    })
}

/// Keeps the tray current and, every hour, deletes expired items and retries
/// pending embeddings.
fn start_maintenance(app: AppHandle) -> std::io::Result<()> {
    thread::Builder::new()
        .name("echoclip-maintenance".into())
        .spawn(move || {
            let mut cleaned_at = Instant::now();
            loop {
                thread::sleep(TICK);
                let state = app.state::<AppState>();
                if state.shutting_down.load(Ordering::Acquire) {
                    break;
                }
                tray::sync(&app);
                if cleaned_at.elapsed() >= CLEANUP_INTERVAL {
                    cleaned_at = Instant::now();
                    if cleanup_expired(&state) > 0 {
                        window::emit(&app, window::DATA_CHANGED_EVENT);
                    }
                    reindex_in_background(state.worker.clone());
                }
            }
        })?;
    Ok(())
}

fn setup(app: &mut App) -> Result<(), Box<dyn Error>> {
    // The same locations `--mcp` resolves, so both see the same memory.
    let db_path = default_db_path()?;
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let image_cache_dir = default_data_dir()?.join("images");
    std::fs::create_dir_all(&image_cache_dir)?;
    let db = Arc::new(Database::open(&db_path)?);
    let state = AppState::new(db, image_cache_dir)?;
    cleanup_expired(&state);
    // The configured scope does not know about a relocated data directory.
    app.asset_protocol_scope()
        .allow_directory(&state.image_cache_dir, true)?;
    state.start_services();
    reindex_in_background(state.worker.clone());
    let preferred = load_settings(&state.db).global_shortcut;
    app.manage(state);

    let handle = app.handle().clone();
    shortcut::init(&handle);
    let active = shortcut::register_with_fallback(&handle, &preferred);
    *lock(&app.state::<AppState>().active_shortcut) = active;
    tray::create(&handle)?;
    start_maintenance(handle)?;
    Ok(())
}

/// Builds and runs the desktop application, exiting with status 1 on startup failure.
pub fn run() {
    let result = tauri::Builder::default()
        // Managed here so that no focus event can come before it.
        .manage(window::WindowFocus::default())
        .on_window_event(window::handle_event)
        .setup(|app| {
            if let Err(error) = setup(app) {
                eprintln!("failed to start EchoClip: {error}");
                std::process::exit(1);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_version,
            commands::search_items,
            commands::copy_item_to_clipboard,
            commands::copy_ocr_text,
            commands::toggle_pin,
            commands::delete_item,
            commands::purge_recent,
            commands::get_stats,
            commands::get_settings,
            commands::update_settings,
            commands::set_capture_paused,
            commands::test_embedding_provider,
            commands::reindex_embeddings,
            commands::get_mcp_config_snippet,
            commands::set_settings_open,
            commands::hide_window,
            commands::open_external_url,
        ])
        .build(tauri::generate_context!());

    match result {
        Ok(app) => app.run(|app, event| {
            if let RunEvent::Exit = event {
                if let Some(state) = app.try_state::<AppState>() {
                    state.shutdown();
                }
            }
        }),
        Err(error) => {
            eprintln!("failed to run EchoClip: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_version_returns_core_version() {
        assert_eq!(get_version(), echoclip_core::version());
    }
}
