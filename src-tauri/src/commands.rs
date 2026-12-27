//! The typed IPC commands, and the logic behind them.
//!
//! Commands that can block run on a blocking thread, never on the main one.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use echoclip_core::paths::{resolve_db_path, PathOverrides, DATA_DIR_ENV, DB_PATH_ENV};
use echoclip_core::{
    image_content_hash, text_content_hash, Database, EmbeddingMode, EmbeddingProvider, Item,
    ItemKind, LocalNgramProvider, MemoryStats, OllamaProvider, ProviderStatus, SearchFilters,
    SearchResult,
};
use image::DynamicImage;
use serde::Serialize;
use serde_json::json;
use tauri::{AppHandle, Manager, State, Url};

use crate::settings::{load_settings, model_or_default, validate_ollama_url, AppSettings};
use crate::state::{lock, reindex_all, AppState};
use crate::{tray, window};

const DEFAULT_SEARCH_LIMIT: usize = 50;
const MAX_SEARCH_LIMIT: usize = 200;
/// Seven days, as for the MCP tool.
const MAX_MINUTES: u64 = 7 * 24 * 60;

#[derive(Serialize, Debug)]
pub struct SearchResultDto {
    pub id: String,
    pub kind: ItemKind,
    pub content_text: Option<String>,
    pub ocr_text: Option<String>,
    pub image_path: Option<String>,
    pub source_app: Option<String>,
    pub window_title: Option<String>,
    pub pinned: bool,
    pub has_embedding: bool,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub score: f64,
    pub match_kind: echoclip_core::MatchKind,
}

impl From<SearchResult> for SearchResultDto {
    fn from(result: SearchResult) -> Self {
        let item = result.item;
        Self {
            id: item.id,
            kind: item.kind,
            content_text: item.content_text,
            ocr_text: item.ocr_text,
            image_path: item.image_path,
            source_app: item.source_app,
            window_title: item.window_title,
            pinned: item.pinned,
            has_embedding: item.has_embedding,
            created_at: item.created_at,
            expires_at: item.expires_at,
            score: result.score,
            match_kind: result.match_kind,
        }
    }
}

#[derive(Serialize, Debug)]
pub struct SearchResponseDto {
    pub results: Vec<SearchResultDto>,
    /// `"hybrid"` or `"lexical"`.
    pub search_mode: &'static str,
    pub active_provider: String,
    pub active_model: String,
}

#[derive(Serialize, Debug)]
pub struct AppStatsDto {
    #[serde(flatten)]
    pub memory: MemoryStats,
    pub firewall_blocked_count: u64,
    pub capture_paused: bool,
    /// Unix epoch milliseconds.
    pub paused_until: Option<u64>,
    pub active_provider: String,
    pub active_model: String,
    pub active_dimensions: usize,
    pub mcp_http_enabled: bool,
    /// Set while the server is running.
    pub mcp_http_addr: Option<String>,
    pub db_path: Option<String>,
    pub active_shortcut: Option<String>,
}

#[derive(Serialize, Debug)]
pub struct CaptureStatusDto {
    pub paused: bool,
    pub paused_until: Option<u64>,
}

#[derive(Serialize, Debug)]
pub struct McpConfigDto {
    pub executable_path: String,
    pub db_path: String,
    pub json_snippet: String,
    pub http_enabled: bool,
    pub http_url: Option<String>,
}

/// The name and model of the provider, without contacting it.
fn describe(provider: Option<&Arc<dyn EmbeddingProvider>>) -> (String, String, usize) {
    provider.map_or_else(
        || ("none".to_owned(), String::new(), 0),
        |p| (p.name().to_owned(), p.model_id().to_owned(), p.dimensions()),
    )
}

/// Hybrid search, falling back to full text if the query cannot be embedded.
fn search(
    db: &Database,
    provider: Option<&Arc<dyn EmbeddingProvider>>,
    query: &str,
    kind: Option<&str>,
    pinned_only: bool,
    limit: Option<usize>,
) -> Result<SearchResponseDto, String> {
    let filters = SearchFilters {
        kind: kind
            .map(ItemKind::from_str)
            .transpose()
            .map_err(|e| e.to_string())?,
        pinned_only,
    };
    let limit = limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let embedding = provider
        .filter(|_| !query.trim().is_empty())
        .and_then(|provider| {
            provider
                .embed(query)
                .map_err(|error| eprintln!("echoclip: searching by text only: {error}"))
                .ok()
        });
    let results = db
        .hybrid_search(query, embedding.as_deref(), &filters, limit)
        .map_err(|e| e.to_string())?;
    let (active_provider, active_model, _) = describe(provider);
    Ok(SearchResponseDto {
        results: results.into_iter().map(SearchResultDto::from).collect(),
        search_mode: if embedding.is_some() {
            "hybrid"
        } else {
            "lexical"
        },
        active_provider,
        active_model,
    })
}

fn find_item(db: &Database, id: &str) -> Result<Item, String> {
    db.get_item_by_id(id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "item not found".to_owned())
}

enum ClipboardPayload {
    Text(String),
    Image(DynamicImage),
}

impl ClipboardPayload {
    /// The hash under which capture recognizes this content.
    fn content_hash(&self) -> String {
        match self {
            Self::Text(text) => text_content_hash(text),
            Self::Image(img) => image_content_hash(img),
        }
    }
}

/// What copying an item puts on the clipboard.
fn item_payload(item: Item) -> Result<ClipboardPayload, String> {
    if item.kind == ItemKind::Image {
        if let Some(path) = item.image_path.as_deref().map(Path::new) {
            if path.exists() {
                let img =
                    image::open(path).map_err(|e| format!("could not read the image: {e}"))?;
                return Ok(ClipboardPayload::Image(img.to_rgba8().into()));
            }
        }
    }
    [item.content_text, item.ocr_text]
        .into_iter()
        .flatten()
        .find(|text| !text.is_empty())
        .map(ClipboardPayload::Text)
        .ok_or_else(|| "this item has nothing to copy".to_owned())
}

/// Writes to the clipboard, marked so that capture ignores it.
fn put_on_clipboard(state: &AppState, payload: ClipboardPayload) -> Result<(), String> {
    let failed = |error: arboard::Error| format!("could not write to the clipboard: {error}");
    let hash = payload.content_hash();
    let mut slot = lock(&state.clipboard);
    let clipboard = match &mut *slot {
        Some(clipboard) => clipboard,
        empty => empty.insert(arboard::Clipboard::new().map_err(failed)?),
    };
    // Before writing, so that capture cannot see the content unmarked.
    state.capture.mark_internal_copy(&hash);
    match payload {
        ClipboardPayload::Text(text) => clipboard.set_text(text),
        ClipboardPayload::Image(img) => {
            let rgba = img.into_rgba8();
            let (width, height) = (rgba.width() as usize, rgba.height() as usize);
            clipboard.set_image(arboard::ImageData {
                width,
                height,
                bytes: rgba.into_raw().into(),
            })
        }
    }
    .map_err(failed)
}

fn validate_minutes(minutes: u64) -> Result<u64, String> {
    if (1..=MAX_MINUTES).contains(&minutes) {
        Ok(minutes)
    } else {
        Err(format!("minutes must be from 1 to {MAX_MINUTES}"))
    }
}

/// Deletes recent captures and tells the frontend.
pub fn purge(app: &AppHandle, state: &AppState, minutes: u64) -> Result<u64, String> {
    let minutes = validate_minutes(minutes)?;
    let purged = state.db.purge_last_minutes(minutes);
    // Items may be gone even if compaction failed afterwards.
    window::emit(app, window::DATA_CHANGED_EVENT);
    purged.map_err(|e| e.to_string())
}

fn web_url(url: &str) -> Result<Url, String> {
    Url::parse(url)
        .ok()
        .filter(|parsed| matches!(parsed.scheme(), "http" | "https") && parsed.has_host())
        .ok_or_else(|| "only http and https links can be opened".to_owned())
}

/// The path `--mcp` uses when the environment does not redirect it.
fn standard_db_path() -> Option<PathBuf> {
    resolve_db_path(&PathOverrides::default(), &|name| {
        (name != DB_PATH_ENV && name != DATA_DIR_ENV)
            .then(|| std::env::var_os(name))
            .flatten()
    })
    .ok()
}

/// The configuration that makes an MCP client start this app's server. The
/// database is named only if the client would not find it by itself.
fn mcp_config(
    executable: &Path,
    db_path: &Path,
    standard_db: Option<&Path>,
    http_enabled: bool,
    http_url: Option<String>,
) -> Result<McpConfigDto, String> {
    let executable_path = executable.to_string_lossy().into_owned();
    let db_path_text = db_path.to_string_lossy().into_owned();
    let mut args = vec!["--mcp".to_owned()];
    if standard_db != Some(db_path) {
        args.extend(["--db".to_owned(), db_path_text.clone()]);
    }
    let snippet = json!({
        "mcpServers": { "echoclip": { "command": executable_path, "args": args } }
    });
    Ok(McpConfigDto {
        json_snippet: serde_json::to_string_pretty(&snippet).map_err(|e| e.to_string())?,
        executable_path,
        db_path: db_path_text,
        http_enabled,
        http_url,
    })
}

async fn blocking<T: Send + 'static>(
    app: AppHandle,
    job: impl FnOnce(&AppHandle, &AppState) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || job(&app, &app.state::<AppState>()))
        .await
        .map_err(|error| format!("the command failed: {error}"))?
}

#[tauri::command]
pub async fn search_items(
    app: AppHandle,
    query: String,
    kind: Option<String>,
    pinned_only: Option<bool>,
    limit: Option<usize>,
) -> Result<SearchResponseDto, String> {
    blocking(app, move |_, state| {
        search(
            &state.db,
            state.worker.active_provider().as_ref(),
            &query,
            kind.as_deref(),
            pinned_only.unwrap_or(false),
            limit,
        )
    })
    .await
}

#[tauri::command]
pub async fn copy_item_to_clipboard(app: AppHandle, id: String) -> Result<(), String> {
    blocking(app, move |_, state| {
        put_on_clipboard(state, item_payload(find_item(&state.db, &id)?)?)
    })
    .await
}

#[tauri::command]
pub async fn copy_ocr_text(app: AppHandle, id: String) -> Result<(), String> {
    blocking(app, move |_, state| {
        let text = find_item(&state.db, &id)?
            .ocr_text
            .filter(|text| !text.is_empty())
            .ok_or_else(|| "this item has no recognized text".to_owned())?;
        put_on_clipboard(state, ClipboardPayload::Text(text))
    })
    .await
}

#[tauri::command]
pub async fn toggle_pin(app: AppHandle, id: String) -> Result<bool, String> {
    blocking(app, move |_, state| {
        state
            .db
            .toggle_pin(&id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "item not found".to_owned())
    })
    .await
}

#[tauri::command]
pub async fn delete_item(app: AppHandle, id: String) -> Result<bool, String> {
    blocking(app, move |_, state| {
        state.db.delete_item(&id).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn purge_recent(app: AppHandle, minutes: u64) -> Result<u64, String> {
    blocking(app, move |app, state| purge(app, state, minutes)).await
}

#[tauri::command]
pub async fn get_stats(app: AppHandle) -> Result<AppStatsDto, String> {
    blocking(app, |_, state| stats(state)).await
}

fn stats(state: &AppState) -> Result<AppStatsDto, String> {
    let (active_provider, active_model, active_dimensions) =
        describe(state.worker.active_provider().as_ref());
    let mcp_http_addr = lock(&state.mcp_http)
        .as_ref()
        .map(|server| server.addr().to_string());
    Ok(AppStatsDto {
        memory: state.db.get_stats().map_err(|e| e.to_string())?,
        firewall_blocked_count: state.firewall.blocked_count(),
        capture_paused: state.capture.is_paused(),
        paused_until: state.capture.paused_until(),
        active_provider,
        active_model,
        active_dimensions,
        mcp_http_enabled: load_settings(&state.db).mcp_http_enabled,
        mcp_http_addr,
        db_path: state
            .db
            .db_path()
            .map(|path| path.to_string_lossy().into_owned()),
        active_shortcut: lock(&state.active_shortcut).clone(),
    })
}

#[tauri::command]
pub async fn get_settings(app: AppHandle) -> Result<AppSettings, String> {
    blocking(app, |_, state| Ok(load_settings(&state.db))).await
}

#[tauri::command]
pub async fn update_settings(app: AppHandle, settings: AppSettings) -> Result<AppSettings, String> {
    blocking(app, move |app, state| state.update_settings(&settings, app)).await
}

#[tauri::command]
pub fn set_capture_paused(
    app: AppHandle,
    state: State<'_, AppState>,
    paused: bool,
    minutes: Option<u64>,
) -> Result<CaptureStatusDto, String> {
    match minutes {
        Some(minutes) if paused => state.capture.pause_for_minutes(validate_minutes(minutes)?),
        _ => state.capture.set_paused(paused),
    }
    tray::sync(&app);
    Ok(CaptureStatusDto {
        paused: state.capture.is_paused(),
        paused_until: state.capture.paused_until(),
    })
}

fn provider_status(
    mode: EmbeddingMode,
    ollama_url: &str,
    ollama_model: &str,
) -> Result<ProviderStatus, String> {
    Ok(match mode {
        EmbeddingMode::Ollama => OllamaProvider::new(
            validate_ollama_url(ollama_url)?,
            model_or_default(ollama_model),
        )
        .health_check(),
        EmbeddingMode::LocalNgram => LocalNgramProvider.health_check(),
        EmbeddingMode::LexicalOnly => ProviderStatus {
            provider: "none".to_owned(),
            model: String::new(),
            dimensions: 0,
            available: true,
            detail: "Text search only".to_owned(),
        },
    })
}

#[tauri::command]
pub async fn test_embedding_provider(
    app: AppHandle,
    mode: EmbeddingMode,
    ollama_url: String,
    ollama_model: String,
) -> Result<ProviderStatus, String> {
    blocking(app, move |_, _| {
        provider_status(mode, &ollama_url, &ollama_model)
    })
    .await
}

#[tauri::command]
pub async fn reindex_embeddings(app: AppHandle) -> Result<usize, String> {
    blocking(app, |_, state| reindex_all(&state.worker)).await
}

#[tauri::command]
pub async fn get_mcp_config_snippet(app: AppHandle) -> Result<McpConfigDto, String> {
    blocking(app, |_, state| {
        // An AppImage runs from a temporary mount; clients need the file itself.
        let executable = match std::env::var_os("APPIMAGE") {
            Some(path) => PathBuf::from(path),
            None => std::env::current_exe().map_err(|e| e.to_string())?,
        };
        let db_path = state
            .db
            .db_path()
            .ok_or_else(|| "the database is not stored in a file".to_owned())?;
        let http_url = lock(&state.mcp_http)
            .as_ref()
            .map(|server| format!("http://{}/mcp", server.addr()));
        mcp_config(
            &executable,
            db_path,
            standard_db_path().as_deref(),
            load_settings(&state.db).mcp_http_enabled,
            http_url,
        )
    })
    .await
}

#[tauri::command]
pub fn set_settings_open(state: State<'_, AppState>, open: bool) -> Result<(), String> {
    state.settings_open.store(open, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
pub fn hide_window(app: AppHandle) -> Result<(), String> {
    app.get_webview_window(window::MAIN_WINDOW)
        .ok_or_else(|| "the window is gone".to_owned())?
        .hide()
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn open_external_url(url: String) -> Result<(), String> {
    let url = web_url(&url)?;
    // Hands the URL to the system opener without going through a shell.
    tauri_plugin_opener::open_url(url.as_str(), None::<&str>)
        .map_err(|e| format!("could not open the link: {e}"))
}

#[cfg(test)]
mod tests {
    use echoclip_core::NewItem;
    use serde_json::Value;

    use super::*;
    use crate::state::tests::state;

    fn insert(db: &Database, kind: ItemKind, text: &str) -> String {
        db.insert_item(NewItem {
            content_text: Some(text.to_owned()),
            source_app: Some("editor".to_owned()),
            ..NewItem::new(kind, text_content_hash(text))
        })
        .expect("insert")
        .id
    }

    fn local() -> Arc<dyn EmbeddingProvider> {
        Arc::new(LocalNgramProvider)
    }

    #[test]
    fn search_maps_results_and_reports_the_mode() {
        let db = Database::open_in_memory().expect("database");
        let id = insert(&db, ItemKind::Text, "quarterly budget notes");
        insert(&db, ItemKind::Code, "fn budget() {}");

        let response =
            search(&db, Some(&local()), "budget", Some("text"), false, Some(10)).expect("search");

        assert_eq!(response.search_mode, "hybrid");
        assert_eq!(response.active_provider, "local-ngram");
        assert_eq!(response.active_model, "local-ngram-v1");
        let [result] = response.results.as_slice() else {
            panic!("expected one result: {:?}", response.results);
        };
        assert_eq!(result.id, id);
        assert_eq!(result.source_app.as_deref(), Some("editor"));
        let value = serde_json::to_value(result).expect("serialize");
        assert_eq!(value["kind"], "text");
        assert_eq!(value["content_text"], "quarterly budget notes");
    }

    #[test]
    fn search_is_lexical_without_a_usable_provider() {
        let db = Database::open_in_memory().expect("database");
        insert(&db, ItemKind::Text, "quarterly budget notes");

        let none = search(&db, None, "budget", None, false, None).expect("search");
        assert_eq!(
            (none.search_mode, none.active_provider.as_str()),
            ("lexical", "none")
        );
        assert_eq!(none.results.len(), 1);

        // Nothing listens on port 9, so embedding fails.
        let unreachable: Arc<dyn EmbeddingProvider> =
            Arc::new(OllamaProvider::new("http://127.0.0.1:9", "model"));
        let failed = search(&db, Some(&unreachable), "budget", None, false, None).expect("search");
        assert_eq!(failed.search_mode, "lexical");
        assert_eq!(failed.results.len(), 1);

        assert!(search(&db, None, "", Some("video"), false, None).is_err());
    }

    #[test]
    fn copied_text_is_hashed_as_capture_hashes_it() {
        let db = Database::open_in_memory().expect("database");
        let id = insert(&db, ItemKind::Text, "one\r\ntwo");
        let payload = item_payload(find_item(&db, &id).expect("item")).expect("payload");

        assert_eq!(payload.content_hash(), text_content_hash("one\ntwo"));
        assert!(matches!(payload, ClipboardPayload::Text(text) if text == "one\r\ntwo"));
        assert!(find_item(&db, "missing").is_err());
    }

    #[test]
    fn copied_images_are_read_from_the_cache() {
        let path = std::env::temp_dir().join(format!("echoclip-copy-{}.png", std::process::id()));
        let img = DynamicImage::from(image::RgbImage::from_pixel(3, 2, image::Rgb([1, 2, 3])));
        img.save(&path).expect("save");
        let db = Database::open_in_memory().expect("database");
        let id = db
            .insert_item(NewItem {
                image_path: Some(path.to_string_lossy().into_owned()),
                ocr_text: Some("words".to_owned()),
                ..NewItem::new(ItemKind::Image, "hash")
            })
            .expect("insert")
            .id;

        let item = find_item(&db, &id).expect("item");
        let payload = item_payload(item.clone()).expect("payload");
        assert!(matches!(payload, ClipboardPayload::Image(_)));
        assert_eq!(payload.content_hash(), image_content_hash(&img));

        // With the file gone, the recognized text is all there is to copy.
        std::fs::remove_file(&path).expect("remove");
        let fallback = item_payload(item).expect("payload");
        assert!(matches!(fallback, ClipboardPayload::Text(text) if text == "words"));
    }

    #[test]
    fn only_web_links_are_opened() {
        for url in ["https://example.com", "http://example.com/a?b=1&c=2"] {
            assert!(web_url(url).is_ok(), "rejected {url}");
        }
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "cmd://calc",
            "example.com",
            "https://",
            "",
        ] {
            assert!(web_url(url).is_err(), "accepted {url}");
        }
    }

    #[test]
    fn mcp_snippet_runs_the_app_in_mcp_mode() {
        let exe = Path::new(r"C:\Program Files\EchoClip\echoclip.exe");
        let db = Path::new("data/echoclip.db");
        let parse = |standard| -> Value {
            let config = mcp_config(exe, db, standard, false, None).expect("config");
            serde_json::from_str(&config.json_snippet).expect("valid JSON")
        };

        let value = parse(Some(db));
        let server = &value["mcpServers"]["echoclip"];
        assert_eq!(server["command"], exe.to_string_lossy().as_ref());
        assert_eq!(server["args"], json!(["--mcp"]));

        let elsewhere = parse(None);
        assert_eq!(
            elsewhere["mcpServers"]["echoclip"]["args"],
            json!(["--mcp", "--db", "data/echoclip.db"])
        );
    }

    #[test]
    fn stats_report_the_running_state() {
        let state = state();
        insert(&state.db, ItemKind::Text, "note");
        state.capture.pause_for_minutes(5);

        let value = serde_json::to_value(stats(&state).expect("stats")).expect("serialize");

        assert_eq!(value["total_items"], 1);
        assert_eq!(value["capture_paused"], true);
        assert_eq!(value["active_provider"], "local-ngram");
        assert_eq!(value["active_dimensions"], 384);
        assert_eq!(value["mcp_http_addr"], Value::Null);
    }

    #[test]
    fn purge_window_is_bounded() {
        assert!(validate_minutes(0).is_err());
        assert!(validate_minutes(MAX_MINUTES + 1).is_err());
        assert_eq!(validate_minutes(15), Ok(15));
    }
}
