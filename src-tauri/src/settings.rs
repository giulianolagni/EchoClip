//! User settings, persisted in the `settings` table of the shared database.
//!
//! The embedding keys are the ones [`echoclip_core::mcp::resolve_provider`]
//! reads, so the desktop app and `--mcp` mode always agree on the provider.

use std::path::Path;

use echoclip_core::embeddings::{DEFAULT_OLLAMA_MODEL, DEFAULT_OLLAMA_URL};
use echoclip_core::mcp::{
    DEFAULT_MCP_HTTP_PORT, EMBEDDING_MODE_SETTING, OLLAMA_MODEL_SETTING, OLLAMA_URL_SETTING,
};
use echoclip_core::{CaptureConfig, Database, EmbeddingMode, FirewallConfig};
use serde::{Deserialize, Serialize};
use tauri::Url;

/// The accepted global shortcuts, in the order they are tried as fallbacks.
pub const SUPPORTED_SHORTCUTS: [&str; 2] = ["Alt+Space", "Ctrl+Shift+V"];
const MAX_RETENTION_DAYS: u32 = 3650;

const RETENTION_DAYS_KEY: &str = "retention_days";
/// Stored for "keep forever", which a missing key cannot express.
const RETENTION_FOREVER: &str = "never";
const BLOCKLIST_KEY: &str = "blocklist";
const ENTROPY_ENABLED_KEY: &str = "entropy_enabled";
const CLIPBOARD_ENABLED_KEY: &str = "clipboard_enabled";
const SCREENSHOT_DIRS_KEY: &str = "screenshot_dirs";
const GLOBAL_SHORTCUT_KEY: &str = "global_shortcut";
const MCP_HTTP_ENABLED_KEY: &str = "mcp_http_enabled";
const MCP_HTTP_PORT_KEY: &str = "mcp_http_port";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AppSettings {
    /// `None` keeps captures forever. Applies to later captures.
    pub retention_days: Option<u32>,
    pub blocklist: Vec<String>,
    pub entropy_enabled: bool,
    pub clipboard_enabled: bool,
    pub screenshot_dirs: Vec<String>,
    pub global_shortcut: String,
    pub embedding_mode: EmbeddingMode,
    pub ollama_url: String,
    pub ollama_model: String,
    pub mcp_http_enabled: bool,
    pub mcp_http_port: u16,
}

impl Default for AppSettings {
    fn default() -> Self {
        let capture = CaptureConfig::default();
        let firewall = FirewallConfig::default();
        Self {
            retention_days: capture.retention_days,
            blocklist: firewall.blocklist,
            entropy_enabled: firewall.entropy_enabled,
            clipboard_enabled: capture.clipboard_enabled,
            screenshot_dirs: capture
                .screenshot_dirs
                .iter()
                .map(|dir| dir.to_string_lossy().into_owned())
                .collect(),
            global_shortcut: SUPPORTED_SHORTCUTS[0].to_owned(),
            embedding_mode: EmbeddingMode::LocalNgram,
            ollama_url: DEFAULT_OLLAMA_URL.to_owned(),
            ollama_model: DEFAULT_OLLAMA_MODEL.to_owned(),
            mcp_http_enabled: false,
            mcp_http_port: DEFAULT_MCP_HTTP_PORT,
        }
    }
}

/// The canonical spelling of a supported shortcut.
fn canonical_shortcut(shortcut: &str) -> Option<&'static str> {
    let wanted: String = shortcut.chars().filter(|c| !c.is_whitespace()).collect();
    SUPPORTED_SHORTCUTS
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(&wanted))
}

/// Trimmed, non-empty and unique, keeping the order.
fn clean_list(values: &[String]) -> Vec<String> {
    let mut cleaned: Vec<String> = Vec::new();
    for value in values.iter().map(|value| value.trim()) {
        if !value.is_empty() && !cleaned.iter().any(|seen| seen == value) {
            cleaned.push(value.to_owned());
        }
    }
    cleaned
}

/// Checks an Ollama base URL, filling in the default for a blank one.
pub fn validate_ollama_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(DEFAULT_OLLAMA_URL.to_owned());
    }
    let valid = Url::parse(url)
        .is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.has_host());
    if valid {
        Ok(url.to_owned())
    } else {
        Err("the Ollama URL must be an http:// or https:// address".to_owned())
    }
}

/// The model name, or the default for a blank one.
pub fn model_or_default(model: &str) -> String {
    match model.trim() {
        "" => DEFAULT_OLLAMA_MODEL.to_owned(),
        model => model.to_owned(),
    }
}

impl AppSettings {
    /// A normalized copy, or the reason the settings cannot be used.
    pub fn validated(&self) -> Result<Self, String> {
        if let Some(days) = self.retention_days {
            if !(1..=MAX_RETENTION_DAYS).contains(&days) {
                return Err(format!(
                    "retention must be from 1 to {MAX_RETENTION_DAYS} days"
                ));
            }
        }
        let screenshot_dirs = clean_list(&self.screenshot_dirs);
        if screenshot_dirs
            .iter()
            .any(|dir| !Path::new(dir).is_absolute())
        {
            return Err("screenshot folders must be absolute paths".to_owned());
        }
        let global_shortcut = canonical_shortcut(&self.global_shortcut).ok_or_else(|| {
            format!(
                "the global shortcut must be one of: {}",
                SUPPORTED_SHORTCUTS.join(", ")
            )
        })?;
        if self.mcp_http_port == 0 {
            return Err("the MCP HTTP port must not be 0".to_owned());
        }
        Ok(Self {
            blocklist: clean_list(&self.blocklist),
            screenshot_dirs,
            global_shortcut: global_shortcut.to_owned(),
            ollama_url: validate_ollama_url(&self.ollama_url)?,
            ollama_model: model_or_default(&self.ollama_model),
            ..self.clone()
        })
    }

    /// Whether a different embedding provider is needed.
    pub fn embedding_differs(&self, other: &Self) -> bool {
        self.embedding_mode != other.embedding_mode
            || (self.embedding_mode == EmbeddingMode::Ollama
                && (self.ollama_url != other.ollama_url || self.ollama_model != other.ollama_model))
    }
}

fn mode_name(mode: EmbeddingMode) -> &'static str {
    match mode {
        EmbeddingMode::Ollama => "Ollama",
        EmbeddingMode::LocalNgram => "LocalNgram",
        EmbeddingMode::LexicalOnly => "LexicalOnly",
    }
}

/// Reads a mode the way `resolve_provider` does.
fn parse_mode(value: &str) -> Option<EmbeddingMode> {
    let name: String = value
        .chars()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match name.as_str() {
        "ollama" => Some(EmbeddingMode::Ollama),
        "localngram" => Some(EmbeddingMode::LocalNgram),
        "lexicalonly" => Some(EmbeddingMode::LexicalOnly),
        _ => None,
    }
}

/// The stored settings. A missing or unreadable value takes its default.
pub fn load_settings(db: &Database) -> AppSettings {
    let defaults = AppSettings::default();
    let read = |key: &str| {
        db.get_setting(key).unwrap_or_else(|error| {
            eprintln!("echoclip: could not read setting {key}: {error}");
            None
        })
    };
    let flag = |key: &str, default: bool| {
        read(key)
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let list = |key: &str, default: Vec<String>| {
        read(key)
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or(default)
    };
    let text = |key: &str, default: String| {
        read(key)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(default)
    };
    let retention_days = match read(RETENTION_DAYS_KEY) {
        Some(value) if value == RETENTION_FOREVER => None,
        Some(value) => value
            .parse()
            .ok()
            .filter(|days| (1..=MAX_RETENTION_DAYS).contains(days))
            .or(defaults.retention_days),
        None => defaults.retention_days,
    };

    AppSettings {
        retention_days,
        blocklist: list(BLOCKLIST_KEY, defaults.blocklist),
        entropy_enabled: flag(ENTROPY_ENABLED_KEY, defaults.entropy_enabled),
        clipboard_enabled: flag(CLIPBOARD_ENABLED_KEY, defaults.clipboard_enabled),
        screenshot_dirs: list(SCREENSHOT_DIRS_KEY, defaults.screenshot_dirs),
        global_shortcut: read(GLOBAL_SHORTCUT_KEY)
            .and_then(|value| canonical_shortcut(&value))
            .map_or(defaults.global_shortcut, str::to_owned),
        embedding_mode: read(EMBEDDING_MODE_SETTING)
            .and_then(|value| parse_mode(&value))
            .unwrap_or(defaults.embedding_mode),
        ollama_url: text(OLLAMA_URL_SETTING, defaults.ollama_url),
        ollama_model: text(OLLAMA_MODEL_SETTING, defaults.ollama_model),
        mcp_http_enabled: flag(MCP_HTTP_ENABLED_KEY, defaults.mcp_http_enabled),
        mcp_http_port: read(MCP_HTTP_PORT_KEY)
            .and_then(|value| value.parse().ok())
            .filter(|port| *port != 0)
            .unwrap_or(defaults.mcp_http_port),
    }
}

/// Stores every setting.
pub fn save_settings(db: &Database, settings: &AppSettings) -> Result<(), String> {
    let json = |value: &[String]| serde_json::to_string(value).map_err(|e| e.to_string());
    let retention = settings
        .retention_days
        .map_or_else(|| RETENTION_FOREVER.to_owned(), |days| days.to_string());
    let entries = [
        (RETENTION_DAYS_KEY, retention),
        (BLOCKLIST_KEY, json(&settings.blocklist)?),
        (ENTROPY_ENABLED_KEY, settings.entropy_enabled.to_string()),
        (
            CLIPBOARD_ENABLED_KEY,
            settings.clipboard_enabled.to_string(),
        ),
        (SCREENSHOT_DIRS_KEY, json(&settings.screenshot_dirs)?),
        (GLOBAL_SHORTCUT_KEY, settings.global_shortcut.clone()),
        (
            EMBEDDING_MODE_SETTING,
            mode_name(settings.embedding_mode).to_owned(),
        ),
        (OLLAMA_URL_SETTING, settings.ollama_url.clone()),
        (OLLAMA_MODEL_SETTING, settings.ollama_model.clone()),
        (MCP_HTTP_ENABLED_KEY, settings.mcp_http_enabled.to_string()),
        (MCP_HTTP_PORT_KEY, settings.mcp_http_port.to_string()),
    ];
    for (key, value) in entries {
        db.set_setting(key, &value)
            .map_err(|error| format!("could not save setting {key}: {error}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use echoclip_core::resolve_provider;

    fn database() -> Database {
        Database::open_in_memory().expect("database")
    }

    fn absolute(name: &str) -> String {
        std::env::temp_dir()
            .join(name)
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn settings_round_trip_through_the_database() {
        let db = database();
        assert_eq!(load_settings(&db), AppSettings::default());

        let updated = AppSettings {
            retention_days: None,
            blocklist: vec!["Vault".into()],
            entropy_enabled: false,
            clipboard_enabled: false,
            screenshot_dirs: vec![absolute("shots")],
            global_shortcut: "Ctrl+Shift+V".into(),
            embedding_mode: EmbeddingMode::Ollama,
            ollama_url: "http://127.0.0.1:9999".into(),
            ollama_model: "custom".into(),
            mcp_http_enabled: true,
            mcp_http_port: 5000,
        };
        save_settings(&db, &updated).expect("save");

        assert_eq!(load_settings(&db), updated);
    }

    #[test]
    fn mcp_mode_resolves_the_saved_provider() {
        let db = database();
        for (mode, expected) in [
            (EmbeddingMode::Ollama, Some("ollama")),
            (EmbeddingMode::LocalNgram, Some("local-ngram")),
            (EmbeddingMode::LexicalOnly, None),
        ] {
            let settings = AppSettings {
                embedding_mode: mode,
                ..AppSettings::default()
            };
            save_settings(&db, &settings).expect("save");
            let provider = resolve_provider(&db).expect("resolve");
            assert_eq!(provider.as_ref().map(|p| p.name()), expected);
        }
    }

    #[test]
    fn validation_normalizes_values() {
        let settings = AppSettings {
            blocklist: vec![" Vault ".into(), String::new(), "Vault".into()],
            global_shortcut: " ctrl + shift + v ".into(),
            ollama_url: "  ".into(),
            ollama_model: String::new(),
            screenshot_dirs: Vec::new(),
            ..AppSettings::default()
        }
        .validated()
        .expect("valid");

        assert_eq!(settings.blocklist, ["Vault"]);
        assert_eq!(settings.global_shortcut, "Ctrl+Shift+V");
        assert_eq!(settings.ollama_url, DEFAULT_OLLAMA_URL);
        assert_eq!(settings.ollama_model, DEFAULT_OLLAMA_MODEL);
    }

    #[test]
    fn validation_rejects_unusable_values() {
        let base = AppSettings {
            screenshot_dirs: Vec::new(),
            ..AppSettings::default()
        };
        let cases = [
            AppSettings {
                retention_days: Some(0),
                ..base.clone()
            },
            AppSettings {
                screenshot_dirs: vec!["relative/dir".into()],
                ..base.clone()
            },
            AppSettings {
                global_shortcut: "Ctrl+Q".into(),
                ..base.clone()
            },
            AppSettings {
                ollama_url: "file:///tmp/socket".into(),
                ..base.clone()
            },
            AppSettings {
                mcp_http_port: 0,
                ..base.clone()
            },
        ];
        for case in cases {
            assert!(case.validated().is_err(), "accepted {case:?}");
        }
        assert!(base.validated().is_ok());
    }
}
