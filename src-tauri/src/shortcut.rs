//! The global shortcut that toggles the Spotlight window.

use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcut, ShortcutState};

use crate::settings::SUPPORTED_SHORTCUTS;
use crate::window;

/// Registers and releases system-wide shortcuts.
pub trait ShortcutBackend {
    fn register(&self, accelerator: &str) -> Result<(), String>;
    fn unregister(&self, accelerator: &str) -> Result<(), String>;
}

fn plugin(app: &AppHandle) -> Result<tauri::State<'_, GlobalShortcut<tauri::Wry>>, String> {
    app.try_state()
        .ok_or_else(|| "global shortcuts are not available on this system".to_owned())
}

impl ShortcutBackend for AppHandle {
    fn register(&self, accelerator: &str) -> Result<(), String> {
        plugin(self)?
            .register(accelerator)
            .map_err(|error| format!("could not register {accelerator}: {error}"))
    }

    fn unregister(&self, accelerator: &str) -> Result<(), String> {
        plugin(self)?
            .unregister(accelerator)
            .map_err(|error| format!("could not release {accelerator}: {error}"))
    }
}

/// Loads the shortcut plugin. Failure leaves the app usable from the tray.
pub fn init(app: &AppHandle) {
    let handler = tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, _shortcut, event| {
            if event.state() == ShortcutState::Pressed {
                window::toggle(app);
            }
        })
        .build();
    if let Err(error) = app.plugin(handler) {
        eprintln!("echoclip: global shortcuts are unavailable: {error}");
    }
}

/// Registers `preferred`, or failing that another supported shortcut. Returns
/// the one now active.
pub fn register_with_fallback(backend: &dyn ShortcutBackend, preferred: &str) -> Option<String> {
    let fallbacks = SUPPORTED_SHORTCUTS
        .into_iter()
        .filter(|shortcut| *shortcut != preferred);
    std::iter::once(preferred)
        .chain(fallbacks)
        .find(|shortcut| {
            backend
                .register(shortcut)
                .map_err(|error| eprintln!("echoclip: {error}"))
                .is_ok()
        })
        .map(str::to_owned)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Records registrations, refusing the shortcuts listed as taken.
    #[derive(Default)]
    pub(crate) struct FakeShortcuts {
        pub(crate) taken: Vec<&'static str>,
        pub(crate) registered: RefCell<Vec<String>>,
    }

    impl ShortcutBackend for FakeShortcuts {
        fn register(&self, accelerator: &str) -> Result<(), String> {
            if self.taken.contains(&accelerator) {
                return Err(format!("{accelerator} is taken"));
            }
            self.registered.borrow_mut().push(accelerator.to_owned());
            Ok(())
        }

        fn unregister(&self, accelerator: &str) -> Result<(), String> {
            self.registered
                .borrow_mut()
                .retain(|known| known != accelerator);
            Ok(())
        }
    }

    #[test]
    fn falls_back_when_the_preferred_shortcut_is_taken() {
        let free = FakeShortcuts::default();
        assert_eq!(
            register_with_fallback(&free, "Alt+Space").as_deref(),
            Some("Alt+Space")
        );

        let busy = FakeShortcuts {
            taken: vec!["Alt+Space"],
            ..FakeShortcuts::default()
        };
        assert_eq!(
            register_with_fallback(&busy, "Alt+Space").as_deref(),
            Some("Ctrl+Shift+V")
        );

        let none = FakeShortcuts {
            taken: SUPPORTED_SHORTCUTS.to_vec(),
            ..FakeShortcuts::default()
        };
        assert_eq!(register_with_fallback(&none, "Alt+Space"), None);
    }
}
