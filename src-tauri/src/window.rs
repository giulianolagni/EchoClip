//! Showing and hiding the Spotlight window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, Window, WindowEvent};

use crate::state::{lock, AppState};

pub const MAIN_WINDOW: &str = "main";
pub const FOCUS_SEARCH_EVENT: &str = "echoclip://focus-search";
pub const OPEN_SETTINGS_EVENT: &str = "echoclip://open-settings";
pub const DATA_CHANGED_EVENT: &str = "echoclip://data-changed";

/// A tray click blurs the window before it is reported. Within this time of a
/// blur, the click is taken as the request to hide that already happened.
const TRAY_CLICK_GRACE: Duration = Duration::from_millis(300);

/// Whether the window has focus, as last reported by its focus events.
///
/// `is_focused()` is not used: on Windows it follows the outer window only, and
/// can be wrong while the webview inside it has the keyboard.
#[derive(Default)]
pub struct WindowFocus(AtomicBool);

/// Sends an event to the frontend.
pub fn emit(app: &AppHandle, event: &str) {
    if let Err(error) = app.emit(event, ()) {
        eprintln!("echoclip: could not emit {event}: {error}");
    }
}

/// Shows and focuses the window.
pub fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    for result in [window.unminimize(), window.show(), window.set_focus()] {
        if let Err(error) = result {
            eprintln!("echoclip: could not show the window: {error}");
        }
    }
}

/// Shows the window ready for typing a search.
pub fn show_search(app: &AppHandle) {
    show(app);
    emit(app, FOCUS_SEARCH_EVENT);
}

/// Hides the window if it has focus, and otherwise brings it up.
pub fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let focused = app
        .try_state::<WindowFocus>()
        .is_some_and(|focus| focus.0.load(Ordering::Relaxed));
    let in_front = focused && window.is_visible().unwrap_or(false);
    if !in_front {
        show_search(app);
    } else if let Err(error) = window.hide() {
        eprintln!("echoclip: could not hide the window: {error}");
    }
}

/// [`toggle`] for a click on the tray icon.
pub fn toggle_from_tray(app: &AppHandle) {
    let just_blurred = app.try_state::<AppState>().is_some_and(|state| {
        lock(&state.blur_hidden_at)
            .take()
            .is_some_and(|hidden| hidden.elapsed() < TRAY_CLICK_GRACE)
    });
    if !just_blurred {
        toggle(app);
    }
}

/// Hides on focus loss, and instead of closing.
pub fn handle_event(window: &Window, event: &WindowEvent) {
    if window.label() != MAIN_WINDOW {
        return;
    }
    match event {
        WindowEvent::Focused(focused) => {
            if let Some(focus) = window.try_state::<WindowFocus>() {
                focus.0.store(*focused, Ordering::Relaxed);
            }
            if *focused {
                return;
            }
            // The state is absent until setup has run.
            let Some(state) = window.try_state::<AppState>() else {
                return;
            };
            if state.settings_open.load(Ordering::Relaxed) {
                return;
            }
            match window.hide() {
                Ok(()) => *lock(&state.blur_hidden_at) = Some(std::time::Instant::now()),
                Err(error) => eprintln!("echoclip: could not hide the window: {error}"),
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            // Closing would destroy the only window; quitting is in the tray.
            api.prevent_close();
            if let Err(error) = window.hide() {
                eprintln!("echoclip: could not hide the window: {error}");
            }
        }
        _ => {}
    }
}
