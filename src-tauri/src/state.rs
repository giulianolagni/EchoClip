//! The running services, and how settings changes are applied to them.
//!
//! None of the locks here may be held across a call that waits for the main
//! thread, which also takes some of them.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use echoclip_core::{
    resolve_provider, start_http_server, CaptureConfig, CaptureController, Database,
    EmbeddingWorker, FirewallConfig, McpHttpServer, McpServer, PrivacyFirewall, ScreenshotWatcher,
};

use crate::settings::{load_settings, save_settings, AppSettings};
use crate::shortcut::ShortcutBackend;

const REINDEX_BATCH: usize = 64;

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct AppState {
    pub db: Arc<Database>,
    pub firewall: Arc<PrivacyFirewall>,
    pub worker: Arc<EmbeddingWorker>,
    pub capture: Arc<CaptureController>,
    pub screenshot_watcher: Mutex<Option<ScreenshotWatcher>>,
    pub mcp_http: Mutex<Option<McpHttpServer>>,
    /// The shortcut actually registered, which may be a fallback.
    pub active_shortcut: Mutex<Option<String>>,
    pub settings_open: AtomicBool,
    pub image_cache_dir: PathBuf,
    pub clipboard_thread: Mutex<Option<JoinHandle<()>>>,
    /// Kept alive because on Linux the copied data lives as long as its owner.
    pub clipboard: Mutex<Option<arboard::Clipboard>>,
    /// When losing focus last hid the window.
    pub blur_hidden_at: Mutex<Option<Instant>>,
    pub shutting_down: AtomicBool,
    /// Serializes settings changes.
    settings_update: Mutex<()>,
}

fn firewall_config(settings: &AppSettings, base: FirewallConfig) -> FirewallConfig {
    FirewallConfig {
        blocklist: settings.blocklist.clone(),
        entropy_enabled: settings.entropy_enabled,
        ..base
    }
}

fn capture_config(settings: &AppSettings, base: CaptureConfig) -> CaptureConfig {
    CaptureConfig {
        clipboard_enabled: settings.clipboard_enabled,
        screenshot_dirs: settings.screenshot_dirs.iter().map(PathBuf::from).collect(),
        retention_days: settings.retention_days,
        ..base
    }
}

/// Embeds every item lacking a vector from the active model. Returns how many
/// were updated, or an error if none could be.
pub fn reindex_all(worker: &EmbeddingWorker) -> Result<usize, String> {
    let mut total = 0;
    loop {
        match worker.reindex_pending(REINDEX_BATCH) {
            Ok(0) => return Ok(total),
            Ok(updated) => total += updated,
            Err(error) if total > 0 => {
                eprintln!("echoclip: reindexing stopped early: {error}");
                return Ok(total);
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// [`reindex_all`] without waiting for it.
pub fn reindex_in_background(worker: Arc<EmbeddingWorker>) {
    let spawned = thread::Builder::new()
        .name("echoclip-reindex".into())
        .spawn(move || {
            if let Err(error) = reindex_all(&worker) {
                eprintln!("echoclip: reindexing failed: {error}");
            }
        });
    if let Err(error) = spawned {
        eprintln!("echoclip: could not start reindexing: {error}");
    }
}

impl AppState {
    /// Builds the services from the stored settings without starting capture.
    pub fn new(db: Arc<Database>, image_cache_dir: PathBuf) -> Result<Self, String> {
        let settings = load_settings(&db);
        let firewall = Arc::new(PrivacyFirewall::new(firewall_config(
            &settings,
            FirewallConfig::default(),
        )));
        let provider = resolve_provider(&db).map_err(|e| e.to_string())?;
        let worker =
            Arc::new(EmbeddingWorker::new(db.clone(), provider).map_err(|e| e.to_string())?);
        let capture = Arc::new(CaptureController::new(
            db.clone(),
            firewall.clone(),
            worker.clone(),
            image_cache_dir.clone(),
            capture_config(&settings, CaptureConfig::default()),
        ));
        Ok(Self {
            db,
            firewall,
            worker,
            capture,
            screenshot_watcher: Mutex::default(),
            mcp_http: Mutex::default(),
            active_shortcut: Mutex::default(),
            settings_open: AtomicBool::new(false),
            image_cache_dir,
            clipboard_thread: Mutex::default(),
            clipboard: Mutex::default(),
            blur_hidden_at: Mutex::default(),
            shutting_down: AtomicBool::new(false),
            settings_update: Mutex::default(),
        })
    }

    /// Starts clipboard capture, the screenshot watcher and, if enabled, the
    /// MCP HTTP server. Failures are logged and leave the rest running.
    pub fn start_services(&self) {
        *lock(&self.clipboard_thread) = Some(self.capture.clone().start_clipboard_loop());
        self.restart_watcher();
        let settings = load_settings(&self.db);
        if settings.mcp_http_enabled {
            if let Err(error) = self.restart_mcp_http(&settings) {
                eprintln!("echoclip: {error}");
            }
        }
    }

    /// Stops the background services. Later calls do nothing.
    pub fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        self.capture.stop_clipboard_loop();
        let clipboard_thread = lock(&self.clipboard_thread).take();
        if clipboard_thread.is_some_and(|thread| thread.join().is_err()) {
            eprintln!("echoclip: clipboard thread panicked");
        }
        drop(lock(&self.screenshot_watcher).take());
        drop(lock(&self.mcp_http).take());
    }

    /// Watches the configured folders that exist.
    fn restart_watcher(&self) {
        let mut slot = lock(&self.screenshot_watcher);
        *slot = None;
        let (dirs, missing): (Vec<PathBuf>, Vec<PathBuf>) = self
            .capture
            .config()
            .screenshot_dirs
            .into_iter()
            .partition(|dir| dir.is_dir());
        for dir in missing {
            eprintln!(
                "echoclip: screenshot folder not found: {}",
                dir.to_string_lossy()
            );
        }
        if dirs.is_empty() {
            return;
        }
        match self.capture.clone().start_screenshot_watcher(dirs) {
            Ok(watcher) => *slot = Some(watcher),
            Err(error) => eprintln!("echoclip: screenshot capture is off: {error}"),
        }
    }

    /// Stops the MCP HTTP server, then starts it again if `settings` enable it.
    /// The provider comes from the database, so save `settings` first.
    fn restart_mcp_http(&self, settings: &AppSettings) -> Result<(), String> {
        let mut slot = lock(&self.mcp_http);
        // The old server must release the port before the new one binds.
        *slot = None;
        if !settings.mcp_http_enabled {
            return Ok(());
        }
        let provider = resolve_provider(&self.db).map_err(|e| e.to_string())?;
        let server = McpServer::new(self.db.clone(), self.firewall.clone(), provider);
        let port = settings.mcp_http_port;
        let running = start_http_server(Arc::new(server), port)
            .map_err(|e| format!("could not start the MCP HTTP server on port {port}: {e}"))?;
        *slot = Some(running);
        Ok(())
    }

    /// Validates, saves and applies new settings. On error nothing changes.
    pub fn update_settings(
        &self,
        settings: &AppSettings,
        shortcuts: &dyn ShortcutBackend,
    ) -> Result<AppSettings, String> {
        let _updating = lock(&self.settings_update);
        let old = load_settings(&self.db);
        let new = settings.validated()?;
        // Folders already configured may be temporarily missing.
        if let Some(dir) = new
            .screenshot_dirs
            .iter()
            .find(|dir| !old.screenshot_dirs.contains(dir) && !Path::new(dir).is_dir())
        {
            return Err(format!("screenshot folder not found: {dir}"));
        }

        let previous = lock(&self.active_shortcut).clone();
        let switch_shortcut = new.global_shortcut != old.global_shortcut
            && previous.as_deref() != Some(new.global_shortcut.as_str());
        if switch_shortcut {
            shortcuts.register(&new.global_shortcut)?;
        }

        if let Err(error) = self.commit(&old, &new) {
            if switch_shortcut {
                if let Err(release) = shortcuts.unregister(&new.global_shortcut) {
                    eprintln!("echoclip: {release}");
                }
            }
            return Err(error);
        }

        if switch_shortcut {
            if let Some(previous) = previous {
                if let Err(error) = shortcuts.unregister(&previous) {
                    eprintln!("echoclip: {error}");
                }
            }
            *lock(&self.active_shortcut) = Some(new.global_shortcut.clone());
        }
        Ok(new)
    }

    /// Saves `new` and applies it, restoring `old` if a step fails.
    fn commit(&self, old: &AppSettings, new: &AppSettings) -> Result<(), String> {
        let embedding_changed = old.embedding_differs(new);
        let mcp_changed = old.mcp_http_enabled != new.mcp_http_enabled
            || (new.mcp_http_enabled
                && (old.mcp_http_port != new.mcp_http_port || embedding_changed));
        let restore = |error: String| {
            if let Err(restore) = save_settings(&self.db, old) {
                eprintln!("echoclip: {restore}");
            }
            error
        };

        save_settings(&self.db, new).map_err(restore)?;
        // Everything that can fail comes before the services are changed.
        let provider = resolve_provider(&self.db).map_err(|e| restore(e.to_string()))?;
        if mcp_changed {
            if let Err(error) = self.restart_mcp_http(new) {
                let error = restore(error);
                if let Err(previous) = self.restart_mcp_http(old) {
                    eprintln!("echoclip: {previous}");
                }
                return Err(error);
            }
        }

        self.firewall
            .update_config(firewall_config(new, self.firewall.config()));
        let dirs_changed = old.screenshot_dirs != new.screenshot_dirs;
        self.capture
            .update_config(capture_config(new, self.capture.config()));
        if dirs_changed {
            self.restart_watcher();
        }
        if embedding_changed {
            self.worker.set_provider(provider);
            reindex_in_background(self.worker.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::{Ipv4Addr, TcpListener};

    use echoclip_core::{EmbeddingMode, FirewallDecision};

    use super::*;
    use crate::shortcut::tests::FakeShortcuts;

    /// A state over an in-memory database, with nothing watched.
    pub(crate) fn state() -> AppState {
        let db = Arc::new(Database::open_in_memory().expect("database"));
        let settings = AppSettings {
            screenshot_dirs: Vec::new(),
            ..AppSettings::default()
        };
        save_settings(&db, &settings).expect("save");
        let cache = std::env::temp_dir().join("echoclip-test-images");
        AppState::new(db, cache).expect("state")
    }

    fn with_active_shortcut(shortcuts: &FakeShortcuts) -> AppState {
        let state = state();
        shortcuts.register("Alt+Space").expect("register");
        *lock(&state.active_shortcut) = Some("Alt+Space".into());
        state
    }

    #[test]
    fn update_applies_to_the_running_services() {
        let shortcuts = FakeShortcuts::default();
        let state = with_active_shortcut(&shortcuts);
        let mut settings = load_settings(&state.db);
        settings.blocklist = vec!["Vault".into()];
        settings.clipboard_enabled = false;
        settings.retention_days = None;
        settings.embedding_mode = EmbeddingMode::LexicalOnly;
        settings.global_shortcut = "Ctrl+Shift+V".into();

        let applied = state
            .update_settings(&settings, &shortcuts)
            .expect("update");

        assert_eq!(load_settings(&state.db), applied);
        assert!(matches!(
            state.firewall.inspect_context(Some("Vault"), None),
            FirewallDecision::Blocked { .. }
        ));
        assert!(!state.capture.config().clipboard_enabled);
        assert_eq!(state.capture.config().retention_days, None);
        assert!(state.worker.active_provider().is_none());
        assert_eq!(*shortcuts.registered.borrow(), ["Ctrl+Shift+V"]);
        assert_eq!(
            lock(&state.active_shortcut).as_deref(),
            Some("Ctrl+Shift+V")
        );
    }

    #[test]
    fn a_taken_shortcut_changes_nothing() {
        let shortcuts = FakeShortcuts {
            taken: vec!["Ctrl+Shift+V"],
            ..FakeShortcuts::default()
        };
        let state = with_active_shortcut(&shortcuts);
        let before = load_settings(&state.db);
        let settings = AppSettings {
            global_shortcut: "Ctrl+Shift+V".into(),
            clipboard_enabled: false,
            ..before.clone()
        };

        assert!(state.update_settings(&settings, &shortcuts).is_err());

        assert_eq!(load_settings(&state.db), before);
        assert!(state.capture.config().clipboard_enabled);
        assert_eq!(*shortcuts.registered.borrow(), ["Alt+Space"]);
    }

    #[test]
    fn a_busy_mcp_port_changes_nothing() {
        let shortcuts = FakeShortcuts::default();
        let state = with_active_shortcut(&shortcuts);
        let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let before = load_settings(&state.db);
        let settings = AppSettings {
            mcp_http_enabled: true,
            mcp_http_port: busy.local_addr().expect("address").port(),
            global_shortcut: "Ctrl+Shift+V".into(),
            ..before.clone()
        };

        assert!(state.update_settings(&settings, &shortcuts).is_err());

        assert_eq!(load_settings(&state.db), before);
        assert!(lock(&state.mcp_http).is_none());
        assert_eq!(*shortcuts.registered.borrow(), ["Alt+Space"]);
    }

    #[test]
    fn a_new_folder_must_exist() {
        let state = state();
        let missing = std::env::temp_dir().join("echoclip-test-no-such-folder");
        let settings = AppSettings {
            screenshot_dirs: vec![missing.to_string_lossy().into_owned()],
            ..load_settings(&state.db)
        };

        assert!(state
            .update_settings(&settings, &FakeShortcuts::default())
            .is_err());
    }

    #[test]
    fn mcp_server_starts_and_stops_with_the_setting() {
        let state = state();
        let shortcuts = FakeShortcuts::default();
        // Freed here so that the server can take it.
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .expect("free port")
            .port();
        let mut settings = load_settings(&state.db);
        settings.mcp_http_enabled = true;
        settings.mcp_http_port = port;

        state.update_settings(&settings, &shortcuts).expect("start");
        assert_eq!(
            lock(&state.mcp_http).as_ref().map(|s| s.addr().port()),
            Some(port)
        );

        settings.mcp_http_enabled = false;
        state.update_settings(&settings, &shortcuts).expect("stop");
        assert!(lock(&state.mcp_http).is_none());
    }
}
