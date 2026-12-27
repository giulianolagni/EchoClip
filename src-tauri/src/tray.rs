//! The system tray icon and its menu.

use std::thread;

use tauri::menu::{Menu, MenuEvent, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::state::AppState;
use crate::{commands, window};

const OPEN: &str = "open";
const PAUSE_15: &str = "pause_15";
const PAUSE_TOGGLE: &str = "pause_toggle";
const PURGE_15: &str = "purge_15";
const SETTINGS: &str = "settings";
const QUIT: &str = "quit";
const QUICK_MINUTES: u64 = 15;

/// The menu entry whose label follows the capture state.
struct PauseItem(MenuItem<Wry>);

fn pause_label(paused: bool) -> &'static str {
    if paused {
        "Retomar captura"
    } else {
        "Pausar captura"
    }
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let item = |id: &str, label: &str| MenuItem::with_id(app, id, label, true, None::<&str>);
    let pause_toggle = item(PAUSE_TOGGLE, pause_label(false))?;
    let menu = Menu::with_items(
        app,
        &[
            &item(OPEN, "Abrir EchoClip")?,
            &item(PAUSE_15, "Pausar captura (15 min)")?,
            &pause_toggle,
            &item(PURGE_15, "Purgar últimos 15 minutos")?,
            &item(SETTINGS, "Configurações")?,
            &item(QUIT, "Sair")?,
        ],
    )?;
    let mut tray = TrayIconBuilder::new()
        .tooltip("EchoClip")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(handle_menu)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                window::toggle_from_tray(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    app.manage(PauseItem(pause_toggle));
    Ok(())
}

/// Updates the menu after the capture state may have changed.
pub fn sync(app: &AppHandle) {
    let (Some(state), Some(item)) = (app.try_state::<AppState>(), app.try_state::<PauseItem>())
    else {
        return;
    };
    let label = pause_label(state.capture.is_paused());
    if item.0.text().is_ok_and(|current| current == label) {
        return;
    }
    if let Err(error) = item.0.set_text(label) {
        eprintln!("echoclip: could not update the tray menu: {error}");
    }
}

/// Runs `job` away from the main thread, which menu events arrive on.
fn in_background(app: &AppHandle, job: impl FnOnce(&AppHandle, &AppState) + Send + 'static) {
    let app = app.clone();
    let spawned = thread::Builder::new()
        .name("echoclip-tray".into())
        .spawn(move || job(&app, &app.state::<AppState>()));
    if let Err(error) = spawned {
        eprintln!("echoclip: could not run the tray action: {error}");
    }
}

fn handle_menu(app: &AppHandle, event: MenuEvent) {
    let state = app.state::<AppState>();
    match event.id().as_ref() {
        OPEN => window::show_search(app),
        PAUSE_15 => {
            state.capture.pause_for_minutes(QUICK_MINUTES);
            sync(app);
        }
        PAUSE_TOGGLE => {
            state.capture.set_paused(!state.capture.is_paused());
            sync(app);
        }
        PURGE_15 => in_background(app, |app, state| {
            if let Err(error) = commands::purge(app, state, QUICK_MINUTES) {
                eprintln!("echoclip: purge failed: {error}");
            }
        }),
        SETTINGS => {
            window::show(app);
            window::emit(app, window::OPEN_SETTINGS_EVENT);
        }
        QUIT => in_background(app, |app, state| {
            state.shutdown();
            app.exit(0);
        }),
        _ => {}
    }
}
