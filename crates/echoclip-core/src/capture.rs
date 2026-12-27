//! Clipboard monitor, screenshot watcher and the ingestion pipeline.
//!
//! Every capture goes through [`CaptureController`], which applies the Privacy
//! Firewall before anything is written to disk or embedded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use image::DynamicImage;
use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::{now_ms, sha256_hex, Database, DbError, InsertOutcome, ItemKind, NewItem};
use crate::embeddings::{embedding_text, EmbeddingWorker};
use crate::ocr::{self, compute_dhash, save_compressed_image, OcrError};
use crate::privacy::{BlockReason, FirewallDecision, PrivacyFirewall};

const DEFAULT_POLL_INTERVAL_MS: u64 = 350;
const MIN_POLL_INTERVAL_MS: u64 = 50;
const DEFAULT_RETENTION_DAYS: u32 = 30;
const DAY_MS: i64 = 86_400_000;
/// How long a copy made by EchoClip itself is expected to take to show up.
const INTERNAL_COPY_TTL: Duration = Duration::from_secs(10);
/// Quiet time after the last write to a screenshot before it is read.
const SETTLE_DELAY: Duration = Duration::from_millis(250);
/// Longest the watcher thread sleeps before checking whether to stop.
const WATCHER_IDLE: Duration = Duration::from_millis(250);
/// Tries for a screenshot that is locked or still incomplete.
const MAX_FILE_ATTEMPTS: u32 = 20;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error(transparent)]
    Ocr(#[from] OcrError),
    #[error("folder watcher error: {0}")]
    Watch(#[from] notify::Error),
    #[error("could not start a capture thread: {0}")]
    Thread(#[from] std::io::Error),
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum IngestOutcome {
    Stored { id: String, deduplicated: bool },
    Blocked(BlockReason),
    IgnoredPaused,
    IgnoredInternalCopy,
    IgnoredEmpty,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CaptureConfig {
    pub clipboard_enabled: bool,
    pub screenshot_dirs: Vec<PathBuf>,
    pub poll_interval_ms: u64,
    /// `None` keeps captures forever.
    pub retention_days: Option<u32>,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            clipboard_enabled: true,
            screenshot_dirs: platform::screenshots_dir()
                .filter(|dir| dir.is_dir())
                .into_iter()
                .collect(),
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
            retention_days: Some(DEFAULT_RETENTION_DAYS),
        }
    }
}

/// The hash under which copied text is stored and recognized. Line endings are
/// ignored, since the clipboard may convert them.
pub fn text_content_hash(text: &str) -> String {
    sha256_hex(text.replace("\r\n", "\n").as_bytes())
}

/// The hash under which an image is stored and recognized. It covers the pixels
/// because a clipboard round trip changes the encoded bytes.
pub fn image_content_hash(img: &DynamicImage) -> String {
    let rgba = img.to_rgba8();
    let mut hasher = Sha256::new();
    hasher.update(rgba.width().to_le_bytes());
    hasher.update(rgba.height().to_le_bytes());
    hasher.update(rgba.as_raw());
    hex::encode(hasher.finalize())
}

/// Compiles a pattern that is a literal in this file.
fn pattern(source: &str) -> Regex {
    // Invariant: every pattern is a constant exercised by the unit tests.
    Regex::new(source).expect("built-in classifier pattern must compile")
}

static STACK_TRACE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?m)Traceback \(most recent call last\)",
        r"|thread '[^'\n]*'(?: \(\d+\))? panicked",
        r"|^\s+at .+:\d+(?::\d+)?\)?\s*$",
        r#"|^\s*File "[^"\n]+", line \d+"#,
    ))
});

static DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?m)^\s*(?:(?:pub(?:\([a-z]+\))?|export(?:\s+default)?|public|private",
        r"|protected|static|async)\s+)*",
        // Named items must be followed by syntax, not by more prose.
        r"(?:(?:fn|def|class|struct|enum|trait|interface|function\*?)\s+",
        r"[A-Za-z_]\w*(?:\(|<|\s*\{|;|:\s*$)",
        r"|impl\b.*\{|function\s*\(",
        r"|(?:const|let|var)\s+(?:mut\s+)?(?:[A-Za-z_$][\w$]*|\{[^}\n]*\}",
        r"|\[[^\]\n]*\])\s*(?::[^=\n]+)?=)",
    ))
});

static IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r#"(?m)^\s*(?:import\s+(?:[^\n]*\sfrom\s+)?['"]"#,
        r"|from\s+[\w.]+\s+import\s|import\s+[\w.]+\s*;",
        r"|use\s+\w+::[\w:{}, *]*;",
        r#"|#include\s*[<"]|export\s+(?:\{|\*\s|default\s))"#,
    ))
});

static SQL: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?s)^\s*(?:SELECT\s.+\sFROM\s|INSERT\s+INTO\s|UPDATE\s+\S+\s+SET\s",
        r"|DELETE\s+FROM\s|CREATE\s+(?:TABLE|INDEX|VIEW|TRIGGER)\s",
        // Lowercase queries need more shape, to leave English prose alone.
        r"|(?i:select\s+(?:\*|[\w.]+(?:\s*,\s*[\w.]+)*)\s+from\s+[\w.]+",
        r"\s*(?:;|$|where\b|join\b|order\s+by\b|limit\b)))",
    ))
});

/// Syntax that makes a line ending in `;` more than a list item.
static STATEMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"\w\(|=|::|->"));

static BARE_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^import [a-z_][\w.]*(?: as \w+)?$"));

fn is_code_line(line: &str) -> bool {
    line.ends_with('{')
        || line.starts_with('}')
        || (line.ends_with(';') && STATEMENT.is_match(line))
        || BARE_IMPORT.is_match(line)
}

fn looks_like_code(text: &str) -> bool {
    if [&STACK_TRACE, &DECLARATION, &IMPORT, &SQL]
        .iter()
        .any(|re| re.is_match(text))
    {
        return true;
    }
    if (text.starts_with('{') || text.starts_with("[{"))
        && serde_json::from_str::<serde_json::Value>(text).is_ok()
    {
        return true;
    }
    if text.starts_with('<') && text.ends_with('>') && text.contains("</") {
        return true;
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    match lines.as_slice() {
        [line] => line.ends_with(");") && STATEMENT.is_match(line),
        _ => lines.iter().filter(|line| is_code_line(line)).count() * 5 >= lines.len() * 2,
    }
}

/// Sorts copied text into links, code and plain text.
pub fn classify_text(text: &str) -> ItemKind {
    let text = text.trim();
    let is_link = ["http://", "https://"].iter().any(|scheme| {
        text.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
            && text.len() > scheme.len()
    }) && !text.contains(char::is_whitespace);
    if is_link {
        ItemKind::Link
    } else if looks_like_code(text) {
        ItemKind::Code
    } else {
        ItemKind::Text
    }
}

/// The application and window that have focus.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveWindowInfo {
    pub app_name: Option<String>,
    pub window_title: Option<String>,
}

impl ActiveWindowInfo {
    /// Best effort: fields that cannot be determined are `None`.
    pub fn current() -> Self {
        platform::active_window()
    }
}

/// Whether the clipboard owner asked monitors not to record its content.
///
/// Returns `false` if the clipboard is too busy to tell.
pub fn is_clipboard_excluded_by_os() -> bool {
    platform::clipboard_exclusion() == Exclusion::Excluded
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exclusion {
    Allowed,
    Excluded,
    /// The clipboard is locked; ask again later.
    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    Unknown,
}

#[derive(Clone)]
enum ClipContent {
    Text(String),
    Image(DynamicImage),
}

#[derive(Clone)]
enum ClipRead {
    Content(ClipContent),
    Empty,
    Busy,
}

/// What the clipboard loop needs from the system.
trait ClipboardSource {
    /// A counter that changes with the clipboard, if the system keeps one.
    fn sequence(&mut self) -> Option<u64>;
    fn exclusion(&mut self) -> Exclusion;
    fn read(&mut self) -> ClipRead;
    fn active_window(&mut self) -> ActiveWindowInfo;
}

/// The clipboard state already dealt with.
#[derive(PartialEq)]
enum Marker {
    Sequence(u64),
    Content(String),
    Empty,
}

#[derive(Default)]
struct SystemClipboard {
    handle: Option<arboard::Clipboard>,
}

impl ClipboardSource for SystemClipboard {
    fn sequence(&mut self) -> Option<u64> {
        platform::clipboard_sequence()
    }

    fn exclusion(&mut self) -> Exclusion {
        platform::clipboard_exclusion()
    }

    fn read(&mut self) -> ClipRead {
        if self.handle.is_none() {
            self.handle = arboard::Clipboard::new().ok();
        }
        let Some(clipboard) = self.handle.as_mut() else {
            return ClipRead::Busy;
        };
        match clipboard.get_text() {
            Ok(text) => return ClipRead::Content(ClipContent::Text(text)),
            Err(arboard::Error::ClipboardOccupied) => return ClipRead::Busy,
            Err(_) => {}
        }
        match clipboard.get_image() {
            Ok(data) => {
                let (width, height) = (data.width as u32, data.height as u32);
                image::RgbaImage::from_raw(width, height, data.bytes.into_owned())
                    .map_or(ClipRead::Empty, |img| {
                        ClipRead::Content(ClipContent::Image(img.into()))
                    })
            }
            Err(arboard::Error::ClipboardOccupied) => ClipRead::Busy,
            // Files and other formats that are not captured.
            Err(_) => ClipRead::Empty,
        }
    }

    fn active_window(&mut self) -> ActiveWindowInfo {
        ActiveWindowInfo::current()
    }
}

#[derive(Default)]
struct Pause {
    indefinite: bool,
    until_ms: Option<i64>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Owns the capture state shared by the clipboard loop and the folder watcher.
pub struct CaptureController {
    db: Arc<Database>,
    firewall: Arc<PrivacyFirewall>,
    worker: Arc<EmbeddingWorker>,
    cache_dir: PathBuf,
    config: RwLock<CaptureConfig>,
    pause: Mutex<Pause>,
    /// Content hashes EchoClip put on the clipboard, with their expiry.
    internal_copies: Mutex<HashMap<String, Instant>>,
    /// The clipboard and the watcher often receive the same screenshot at once.
    image_store: Mutex<()>,
    /// Bumped to stop the running clipboard loop.
    loop_generation: Mutex<u64>,
    loop_stopped: Condvar,
}

impl CaptureController {
    /// `cache_dir` receives the screenshot copies.
    pub fn new(
        db: Arc<Database>,
        firewall: Arc<PrivacyFirewall>,
        worker: Arc<EmbeddingWorker>,
        cache_dir: PathBuf,
        config: CaptureConfig,
    ) -> Self {
        Self {
            db,
            firewall,
            worker,
            cache_dir,
            config: RwLock::new(config),
            pause: Mutex::default(),
            internal_copies: Mutex::default(),
            image_store: Mutex::default(),
            loop_generation: Mutex::default(),
            loop_stopped: Condvar::new(),
        }
    }

    pub fn config(&self) -> CaptureConfig {
        self.config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Applies to later captures. A change of `screenshot_dirs` needs a new
    /// [`Self::start_screenshot_watcher`].
    pub fn update_config(&self, config: CaptureConfig) {
        *self.config.write().unwrap_or_else(PoisonError::into_inner) = config;
    }

    /// Pauses until resumed, or resumes and cancels any timed pause.
    pub fn set_paused(&self, paused: bool) {
        *lock(&self.pause) = Pause {
            indefinite: paused,
            until_ms: None,
        };
    }

    pub fn pause_for_minutes(&self, minutes: u64) {
        let duration = i64::try_from(minutes)
            .unwrap_or(i64::MAX)
            .saturating_mul(60_000);
        *lock(&self.pause) = Pause {
            indefinite: false,
            until_ms: Some(now_ms().saturating_add(duration)),
        };
    }

    pub fn is_paused(&self) -> bool {
        let indefinite = lock(&self.pause).indefinite;
        indefinite || self.paused_until().is_some()
    }

    /// When a timed pause ends, in Unix epoch milliseconds.
    pub fn paused_until(&self) -> Option<u64> {
        lock(&self.pause)
            .until_ms
            .filter(|until| *until > now_ms())
            .and_then(|until| u64::try_from(until).ok())
    }

    /// Call before putting a stored item on the clipboard, with
    /// [`text_content_hash`] or [`image_content_hash`] of exactly what is being
    /// put there. For images that can differ from `Item::content_hash`, since
    /// the cached copy of a very wide screenshot is downscaled.
    pub fn mark_internal_copy(&self, content_hash: &str) {
        let now = Instant::now();
        let mut copies = lock(&self.internal_copies);
        copies.retain(|_, expiry| *expiry > now);
        copies.insert(content_hash.to_owned(), now + INTERNAL_COPY_TTL);
    }

    /// Whether this content was marked. Each mark is used once.
    pub fn consume_internal_copy(&self, content_hash: &str) -> bool {
        lock(&self.internal_copies)
            .remove(content_hash)
            .is_some_and(|expiry| expiry > Instant::now())
    }

    fn expiry(&self) -> Option<i64> {
        self.config()
            .retention_days
            .map(|days| now_ms().saturating_add(i64::from(days).saturating_mul(DAY_MS)))
    }

    /// Queues the embedding of a stored item and reports the outcome.
    fn stored(&self, outcome: InsertOutcome) -> Result<IngestOutcome, CaptureError> {
        // Read back, because a duplicate keeps the text it already had.
        if let Some(item) = self.db.get_item_by_id(&outcome.id)? {
            let text = embedding_text(&item);
            if !item.has_embedding && !text.is_empty() {
                self.worker.enqueue(item.id, text);
            }
        }
        Ok(IngestOutcome::Stored {
            id: outcome.id,
            deduplicated: outcome.deduplicated,
        })
    }

    pub fn ingest_text(
        &self,
        text: &str,
        source_app: Option<&str>,
        window_title: Option<&str>,
    ) -> Result<IngestOutcome, CaptureError> {
        if self.is_paused() {
            return Ok(IngestOutcome::IgnoredPaused);
        }
        if text.trim().is_empty() {
            return Ok(IngestOutcome::IgnoredEmpty);
        }
        let content_hash = text_content_hash(text);
        if self.consume_internal_copy(&content_hash) {
            return Ok(IngestOutcome::IgnoredInternalCopy);
        }
        if let FirewallDecision::Blocked { reason } =
            self.firewall.inspect_text(text, source_app, window_title)
        {
            return Ok(IngestOutcome::Blocked(reason));
        }
        let outcome = self.db.insert_item(NewItem {
            content_text: Some(text.to_owned()),
            source_app: source_app.map(str::to_owned),
            window_title: window_title.map(str::to_owned),
            expires_at: self.expiry(),
            ..NewItem::new(classify_text(text), content_hash)
        })?;
        self.stored(outcome)
    }

    /// Accepts PNG, JPEG, WebP or BMP data.
    pub fn ingest_image_bytes(
        &self,
        png_bytes: &[u8],
        source_app: Option<&str>,
        window_title: Option<&str>,
    ) -> Result<IngestOutcome, CaptureError> {
        if png_bytes.is_empty() {
            return Ok(IngestOutcome::IgnoredEmpty);
        }
        self.ingest_image_with(
            || Ok(image::load_from_memory(png_bytes)?),
            source_app,
            window_title,
            ocr::ocr_image,
        )
    }

    /// The image pipeline. Nothing reaches the disk before both firewall checks.
    fn ingest_image_with(
        &self,
        load: impl FnOnce() -> Result<DynamicImage, CaptureError>,
        source_app: Option<&str>,
        window_title: Option<&str>,
        recognize: impl FnOnce(&DynamicImage) -> Result<Option<String>, OcrError>,
    ) -> Result<IngestOutcome, CaptureError> {
        if self.is_paused() {
            return Ok(IngestOutcome::IgnoredPaused);
        }
        // A blocked application is dropped without even being read.
        if let FirewallDecision::Blocked { reason } =
            self.firewall.inspect_context(source_app, window_title)
        {
            return Ok(IngestOutcome::Blocked(reason));
        }
        let img = load()?;
        let content_hash = image_content_hash(&img);
        if self.consume_internal_copy(&content_hash) {
            return Ok(IngestOutcome::IgnoredInternalCopy);
        }
        // An OCR failure drops the image: it could not be inspected.
        let ocr_text = recognize(&img)?;
        // Run even without text, since the window title is persisted too.
        if let FirewallDecision::Blocked { reason } = self.firewall.inspect_text(
            ocr_text.as_deref().unwrap_or_default(),
            source_app,
            window_title,
        ) {
            return Ok(IngestOutcome::Blocked(reason));
        }
        // OCR takes long enough for the user to have paused meanwhile.
        if self.is_paused() {
            return Ok(IngestOutcome::IgnoredPaused);
        }
        let perceptual_hash = compute_dhash(&img);

        let _storing = lock(&self.image_store);
        let existed = self.cache_dir.join(format!("{content_hash}.png")).exists();
        let path = save_compressed_image(&img, &self.cache_dir, &content_hash)?;
        // Removes the file itself if the database already has this image.
        let inserted = self.db.insert_item(NewItem {
            ocr_text,
            image_path: Some(path.to_string_lossy().into_owned()),
            perceptual_hash: Some(perceptual_hash),
            source_app: source_app.map(str::to_owned),
            window_title: window_title.map(str::to_owned),
            expires_at: self.expiry(),
            ..NewItem::new(ItemKind::Image, content_hash)
        });
        match inserted {
            Ok(outcome) => self.stored(outcome),
            Err(error) => {
                if !existed {
                    // Best effort: the database error is the one to report.
                    let _ = std::fs::remove_file(&path);
                }
                Err(error.into())
            }
        }
    }

    /// Watches the clipboard until [`Self::stop_clipboard_loop`]. Content that
    /// was already there, or copied while paused, is never captured.
    pub fn start_clipboard_loop(self: Arc<Self>) -> JoinHandle<()> {
        let generation = *lock(&self.loop_generation);
        thread::spawn(move || {
            let mut source = SystemClipboard::default();
            let mut last = None;
            loop {
                self.poll_clipboard(&mut source, &mut last);
                if !self.wait_for_next_poll(generation) {
                    break;
                }
            }
        })
    }

    pub fn stop_clipboard_loop(&self) {
        *lock(&self.loop_generation) += 1;
        self.loop_stopped.notify_all();
    }

    /// Sleeps one poll interval; returns `false` when the loop should end.
    fn wait_for_next_poll(&self, generation: u64) -> bool {
        let interval = self.config().poll_interval_ms.max(MIN_POLL_INTERVAL_MS);
        let (current, _) = self
            .loop_stopped
            .wait_timeout_while(
                lock(&self.loop_generation),
                Duration::from_millis(interval),
                |current| *current == generation,
            )
            .unwrap_or_else(PoisonError::into_inner);
        *current == generation
    }

    /// Captures the clipboard if it changed. While `last` is `None`, it only
    /// records what is already there.
    fn poll_clipboard(&self, source: &mut impl ClipboardSource, last: &mut Option<Marker>) {
        // Forgetting the marker makes the first poll after a pause only record,
        // so nothing copied meanwhile is picked up, or even read.
        if self.is_paused() || !self.config().clipboard_enabled {
            *last = None;
            return;
        }
        let sequence = source.sequence();
        if let Some(sequence) = sequence {
            let marker = Some(Marker::Sequence(sequence));
            if *last == marker {
                return;
            }
            if last.is_none() {
                *last = marker;
                return;
            }
        }
        // Flags are checked before the content is read.
        match source.exclusion() {
            Exclusion::Allowed => {}
            Exclusion::Excluded => {
                self.firewall
                    .record_external_block(&BlockReason::OsExclusionFlag);
                *last = sequence.map(Marker::Sequence);
                return;
            }
            Exclusion::Unknown => return,
        }
        let window = source.active_window();
        let content = match source.read() {
            ClipRead::Content(content) => Some(content),
            ClipRead::Empty => None,
            ClipRead::Busy => return,
        };
        if let Some(sequence) = sequence {
            // Changed while being read, so the flags may not apply to it.
            if source.sequence() != Some(sequence) {
                return;
            }
            *last = Some(Marker::Sequence(sequence));
        } else {
            // Without a counter, only the content tells whether it changed.
            let marker = Some(match &content {
                Some(ClipContent::Text(text)) => Marker::Content(text_content_hash(text)),
                Some(ClipContent::Image(img)) => Marker::Content(image_content_hash(img)),
                None => Marker::Empty,
            });
            if *last == marker {
                return;
            }
            let first = last.is_none();
            *last = marker;
            if first {
                return;
            }
        }

        let app = window.app_name.as_deref();
        let title = window.window_title.as_deref();
        let result = match content {
            Some(ClipContent::Text(text)) => self.ingest_text(&text, app, title),
            Some(ClipContent::Image(img)) => {
                self.ingest_image_with(|| Ok(img), app, title, ocr::ocr_image)
            }
            None => return,
        };
        if let Err(error) = result {
            eprintln!("echoclip: clipboard capture failed: {error}");
        }
    }

    /// Captures images that appear in `dirs` (not their subfolders) until the
    /// returned watcher is dropped. The image cache itself is never watched.
    pub fn start_screenshot_watcher(
        self: Arc<Self>,
        dirs: Vec<PathBuf>,
    ) -> Result<ScreenshotWatcher, CaptureError> {
        let (sender, events) = mpsc::channel();
        let controller = self.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let event = match event {
                    Ok(event) => event,
                    Err(error) => {
                        eprintln!("echoclip: folder watcher failed: {error}");
                        return;
                    }
                };
                let is_new = match event.kind {
                    EventKind::Create(_)
                    | EventKind::Modify(ModifyKind::Name(RenameMode::To | RenameMode::Any)) => true,
                    EventKind::Modify(_) => false,
                    _ => return,
                };
                if is_new && controller.is_paused() {
                    return;
                }
                for path in event.paths.into_iter().filter(|path| is_image_file(path)) {
                    // Read now: focus may move before the file settles.
                    let window = is_new.then(ActiveWindowInfo::current);
                    // Fails only while the watcher is shutting down.
                    let _ = sender.send(FileEvent { path, window });
                }
            })?;
        let cache_dir = self.cache_dir.canonicalize().ok();
        for dir in &dirs {
            if cache_dir.is_some() && dir.canonicalize().ok() == cache_dir {
                continue;
            }
            watcher.watch(dir, RecursiveMode::NonRecursive)?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new()
            .name("echoclip-screenshots".into())
            .spawn({
                let stop = stop.clone();
                move || self.process_files(&events, &stop)
            })?;
        Ok(ScreenshotWatcher {
            watcher: Some(watcher),
            stop,
            thread: Some(thread),
        })
    }

    /// Ingests each new file once it has stopped changing.
    fn process_files(&self, events: &Receiver<FileEvent>, stop: &AtomicBool) {
        let mut pending: HashMap<PathBuf, PendingFile> = HashMap::new();
        while !stop.load(Ordering::Acquire) {
            let now = Instant::now();
            let wait = pending
                .values()
                .map(|file| file.due.saturating_duration_since(now))
                .fold(WATCHER_IDLE, Duration::min);
            match events.recv_timeout(wait) {
                Ok(FileEvent { path, window }) => {
                    let due = Instant::now() + SETTLE_DELAY;
                    if let Some(file) = pending.get_mut(&path) {
                        file.due = due;
                    } else if let Some(window) = window {
                        // Later writes to an old file are not a new screenshot.
                        pending.insert(
                            path,
                            PendingFile {
                                due,
                                attempts: 0,
                                window,
                            },
                        );
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let now = Instant::now();
            let due: Vec<PathBuf> = pending
                .iter()
                .filter(|(_, file)| file.due <= now)
                .map(|(path, _)| path.clone())
                .collect();
            for path in due {
                let Some(mut file) = pending.remove(&path) else {
                    continue;
                };
                file.attempts += 1;
                if !self.try_ingest_file(&path, &file.window) && file.attempts < MAX_FILE_ATTEMPTS {
                    file.due = Instant::now() + SETTLE_DELAY;
                    pending.insert(path, file);
                }
            }
        }
    }

    /// Returns `false` if the file is not ready and worth another try.
    fn try_ingest_file(&self, path: &Path, window: &ActiveWindowInfo) -> bool {
        let bytes = match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => bytes,
            Ok(_) => return false,
            // Renamed or deleted: there is nothing to wait for.
            Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
        };
        let result = self.ingest_image_bytes(
            &bytes,
            window.app_name.as_deref(),
            window.window_title.as_deref(),
        );
        match result {
            Ok(_) => true,
            // Most likely still being written.
            Err(CaptureError::Image(_)) => false,
            Err(error) => {
                eprintln!("echoclip: screenshot capture failed: {error}");
                true
            }
        }
    }
}

fn is_image_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["png", "jpg", "jpeg", "webp"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

struct FileEvent {
    path: PathBuf,
    /// Set for files that just appeared, `None` for further writes.
    window: Option<ActiveWindowInfo>,
}

struct PendingFile {
    due: Instant,
    attempts: u32,
    window: ActiveWindowInfo,
}

/// Stops watching when dropped.
pub struct ScreenshotWatcher {
    watcher: Option<RecommendedWatcher>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for ScreenshotWatcher {
    fn drop(&mut self) {
        self.watcher = None;
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                eprintln!("echoclip: screenshot thread panicked");
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};

    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HGLOBAL, HWND};
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
        OpenClipboard, RegisterClipboardFormatW,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Shell::{FOLDERID_Screenshots, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
    };

    use super::{ActiveWindowInfo, Exclusion};

    pub(super) fn screenshots_dir() -> Option<PathBuf> {
        // Follows redirection, such as to OneDrive, and localized names.
        // SAFETY: the returned string is copied and then freed exactly once.
        unsafe {
            let path =
                SHGetKnownFolderPath(&FOLDERID_Screenshots, KF_FLAG_DEFAULT, HANDLE::default())
                    .ok()?;
            let owned = PathBuf::from(OsString::from_wide(path.as_wide()));
            CoTaskMemFree(Some(path.as_ptr().cast_const().cast()));
            Some(owned)
        }
    }

    /// The executable name of a process, without extension.
    fn process_name(process_id: u32) -> Option<String> {
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        // SAFETY: `length` holds the buffer size, and the handle is closed.
        let queried = unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
            let queried = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            );
            // Nothing to do if closing fails.
            let _ = CloseHandle(process);
            queried
        };
        queried.ok()?;
        let path = String::from_utf16_lossy(buffer.get(..length as usize)?);
        Some(Path::new(&path).file_stem()?.to_string_lossy().into_owned())
    }

    fn window_title(window: HWND) -> Option<String> {
        // SAFETY: the call writes at most `buffer.len()` units.
        unsafe {
            // Sized to fit: a truncated title could hide a blocklisted suffix.
            let length = usize::try_from(GetWindowTextLengthW(window)).ok()?;
            let mut buffer = vec![0u16; length + 1];
            let copied = usize::try_from(GetWindowTextW(window, &mut buffer)).ok()?;
            (copied > 0).then(|| String::from_utf16_lossy(&buffer[..copied]))
        }
    }

    pub(super) fn active_window() -> ActiveWindowInfo {
        // SAFETY: no arguments; the handle is only passed back to the system.
        let window = unsafe { GetForegroundWindow() };
        if window.0.is_null() {
            return ActiveWindowInfo::default();
        }
        let mut process_id = 0;
        // SAFETY: `process_id` outlives the call.
        unsafe { GetWindowThreadProcessId(window, Some(&mut process_id)) };
        ActiveWindowInfo {
            app_name: process_name(process_id),
            window_title: window_title(window),
        }
    }

    pub(super) fn clipboard_sequence() -> Option<u64> {
        // SAFETY: no arguments and no preconditions.
        Some(u64::from(unsafe { GetClipboardSequenceNumber() }))
    }

    fn register(name: PCWSTR) -> u32 {
        // SAFETY: `name` is a static, null-terminated string.
        unsafe { RegisterClipboardFormatW(name) }
    }

    fn is_available(format: u32) -> bool {
        // SAFETY: any format number is acceptable.
        unsafe { IsClipboardFormatAvailable(format) }.is_ok()
    }

    /// Reads a DWORD format, or `None` if the clipboard could not be read.
    fn read_dword(format: u32) -> Option<u32> {
        // SAFETY: the data is only read while the clipboard is open and the
        // block is locked, after checking that it holds four bytes.
        unsafe {
            OpenClipboard(HWND::default()).ok()?;
            let value = GetClipboardData(format).ok().and_then(|handle| {
                let block = HGLOBAL(handle.0);
                if GlobalSize(block) < size_of::<u32>() {
                    return None;
                }
                let data = GlobalLock(block).cast::<u32>();
                if data.is_null() {
                    return None;
                }
                let value = data.read_unaligned();
                // Reports an error when the lock count reaches zero.
                let _ = GlobalUnlock(block);
                Some(value)
            });
            // Nothing to do if closing fails.
            let _ = CloseClipboard();
            value
        }
    }

    pub(super) fn clipboard_exclusion() -> Exclusion {
        if is_available(register(w!("ExcludeClipboardContentFromMonitorProcessing"))) {
            return Exclusion::Excluded;
        }
        let history = register(w!("CanIncludeInClipboardHistory"));
        if !is_available(history) {
            return Exclusion::Allowed;
        }
        match read_dword(history) {
            Some(0) => Exclusion::Excluded,
            Some(_) => Exclusion::Allowed,
            None => Exclusion::Unknown,
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod platform {
    use std::path::PathBuf;

    use super::{ActiveWindowInfo, Exclusion};

    pub(super) fn screenshots_dir() -> Option<PathBuf> {
        std::env::var_os("XDG_PICTURES_DIR")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join("Pictures")))
            .map(|pictures| pictures.join("Screenshots"))
    }

    pub(super) fn clipboard_sequence() -> Option<u64> {
        None
    }

    pub(super) fn clipboard_exclusion() -> Exclusion {
        Exclusion::Allowed
    }

    /// The trimmed output of a successful command.
    #[cfg(target_os = "linux")]
    fn output_of(program: &str, args: &[&str]) -> Option<String> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (output.status.success() && !text.is_empty()).then_some(text)
    }

    #[cfg(target_os = "linux")]
    fn hyprland_window() -> Option<ActiveWindowInfo> {
        let json = output_of("hyprctl", &["activewindow", "-j"])?;
        let window: serde_json::Value = serde_json::from_str(&json).ok()?;
        let field = |name: &str| {
            window[name]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        Some(ActiveWindowInfo {
            app_name: field("class"),
            window_title: field("title"),
        })
    }

    #[cfg(target_os = "linux")]
    fn x11_window() -> Option<ActiveWindowInfo> {
        let window_title = output_of("xdotool", &["getactivewindow", "getwindowname"]);
        let app_name = output_of("xdotool", &["getactivewindow", "getwindowpid"])
            .and_then(|pid| pid.parse::<u32>().ok())
            .and_then(|pid| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok())
            .map(|name| name.trim().to_owned());
        (window_title.is_some() || app_name.is_some()).then_some(ActiveWindowInfo {
            app_name,
            window_title,
        })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn active_window() -> ActiveWindowInfo {
        hyprland_window().or_else(x11_window).unwrap_or_default()
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn active_window() -> ActiveWindowInfo {
        ActiveWindowInfo::default()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use tempfile::TempDir;

    use super::*;
    use crate::db::SearchFilters;
    use crate::embeddings::LocalNgramProvider;
    use crate::ocr::test_image;

    // Assembled at compile time so repository scanners ignore it.
    const SECRET: &str = concat!("sk-", "abcdefghijklmnopqrstuvwx1234");

    struct Fixture {
        db: Arc<Database>,
        firewall: Arc<PrivacyFirewall>,
        capture: Arc<CaptureController>,
        dir: TempDir,
    }

    fn fixture() -> Fixture {
        let db = Arc::new(Database::open_in_memory().expect("open"));
        let firewall = Arc::new(PrivacyFirewall::default_firewall());
        let worker =
            EmbeddingWorker::new(db.clone(), Some(Arc::new(LocalNgramProvider))).expect("worker");
        let dir = TempDir::new().expect("tempdir");
        let capture = Arc::new(CaptureController::new(
            db.clone(),
            firewall.clone(),
            Arc::new(worker),
            dir.path().join("cache"),
            CaptureConfig {
                screenshot_dirs: Vec::new(),
                ..CaptureConfig::default()
            },
        ));
        Fixture {
            db,
            firewall,
            capture,
            dir,
        }
    }

    impl Fixture {
        fn count(&self) -> u64 {
            self.db.get_stats().expect("stats").total_items
        }

        fn cached_files(&self) -> usize {
            std::fs::read_dir(self.dir.path().join("cache")).map_or(0, Iterator::count)
        }

        fn text(&self, text: &str) -> IngestOutcome {
            self.capture
                .ingest_text(text, Some("Code"), Some("notes"))
                .expect("ingest")
        }

        /// Ingests an image as if OCR had read `ocr_text` in it.
        fn image(&self, img: DynamicImage, title: &str, ocr_text: Option<&str>) -> IngestOutcome {
            self.capture
                .ingest_image_with(
                    || Ok(img),
                    Some("Code"),
                    Some(title),
                    |_| Ok(ocr_text.map(str::to_owned)),
                )
                .expect("ingest")
        }

        fn items(&self) -> Vec<crate::db::Item> {
            self.db
                .get_recent_items(&SearchFilters::default(), 100)
                .expect("items")
        }
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn stored_id(outcome: IngestOutcome) -> String {
        match outcome {
            IngestOutcome::Stored { id, .. } => id,
            other => panic!("not stored: {other:?}"),
        }
    }

    #[test]
    fn links_are_classified() {
        for text in [
            "https://example.com",
            "  HTTP://localhost:8080/a?b=1&c=2#d \n",
        ] {
            assert_eq!(classify_text(text), ItemKind::Link, "{text}");
        }
        for text in ["https://", "see https://example.com", "ftp://host/file"] {
            assert_ne!(classify_text(text), ItemKind::Link, "{text}");
        }
    }

    #[test]
    fn code_is_classified() {
        for text in [
            "fn main() {\n    println!(\"hi\");\n}",
            "pub struct Config;",
            "impl Drop for Guard {\n}",
            "use std::collections::HashMap;",
            "const total = items.reduce((a, b) => a + b, 0);",
            "export default function App() {\n  return null\n}",
            "import React from 'react';",
            "interface Props {\n  id: string\n}",
            "def add(a, b):\n    return a + b",
            "from pathlib import Path",
            "import os\nimport sys",
            "class Node:\n    pass",
            "SELECT id, name\nFROM users\nWHERE id = 1",
            "select * from items;",
            "UPDATE items SET pinned = 1",
            "console.log(value);",
            "{\"name\": \"echoclip\", \"ok\": true}",
            "<ul>\n  <li>one</li>\n</ul>",
            ".card {\n  color: red;\n}",
            "Traceback (most recent call last):\n  File \"a.py\", line 3, in <module>",
            "thread 'main' panicked at src/main.rs:4:5:\nboom",
            "Error: boom\n    at run (/app/index.js:10:15)",
        ] {
            assert_eq!(classify_text(text), ItemKind::Code, "{text}");
        }
    }

    #[test]
    fn prose_is_not_code() {
        for text in [
            "Olá, tudo bem? Vamos marcar a reunião; depois eu te ligo.",
            "Lista de compras:\n- pão;\n- leite;\n- café.",
            "Please let me know if you can import the files from the drive.",
            "Select a seat from the menu and confirm.",
            "The class reunion (class of 2010) is on Saturday",
            "Use less sugar; add more flour.",
            "Function follows form (sometimes).",
            "Nota {importante} para amanhã",
            "Meet at 10:30\nat the usual place",
        ] {
            assert_eq!(classify_text(text), ItemKind::Text, "{text}");
        }
    }

    #[test]
    fn secrets_are_never_stored() {
        let f = fixture();
        assert_eq!(
            f.text(SECRET),
            IngestOutcome::Blocked(BlockReason::OpenAiApiKey)
        );
        assert_eq!(f.count(), 0);
        assert_eq!(f.firewall.blocked_count(), 1);
    }

    #[test]
    fn pausing_stops_capture() {
        let f = fixture();
        f.capture.set_paused(true);
        assert!(f.capture.is_paused());
        assert_eq!(f.capture.paused_until(), None);
        assert_eq!(f.text("note"), IngestOutcome::IgnoredPaused);
        assert_eq!(
            f.image(test_image::text("HELLO"), "t", None),
            IngestOutcome::IgnoredPaused
        );
        f.capture.set_paused(false);
        assert!(!f.capture.is_paused());

        let before = now_ms();
        f.capture.pause_for_minutes(15);
        let until = f.capture.paused_until().expect("timed") as i64;
        assert!((until - before - 15 * 60_000).abs() < 5_000);
        assert_eq!(f.text("note"), IngestOutcome::IgnoredPaused);
        f.capture.set_paused(false);
        assert!(!f.capture.is_paused());
        f.capture.pause_for_minutes(0);
        assert!(!f.capture.is_paused());
        assert_eq!(f.count(), 0);
    }

    #[test]
    fn internal_copies_are_ignored_once() {
        let f = fixture();
        f.capture
            .mark_internal_copy(&text_content_hash("from\necho"));
        // The clipboard may hand back Windows line endings.
        assert_eq!(f.text("from\r\necho"), IngestOutcome::IgnoredInternalCopy);
        assert_eq!(f.count(), 0);
        assert!(matches!(f.text("from\necho"), IngestOutcome::Stored { .. }));

        let img = test_image::text("HELLO");
        f.capture.mark_internal_copy(&image_content_hash(&img));
        assert_eq!(f.image(img, "t", None), IngestOutcome::IgnoredInternalCopy);
        assert_eq!(f.cached_files(), 0);
    }

    #[test]
    fn text_is_stored_classified_embedded_and_deduplicated() {
        let f = fixture();
        assert_eq!(f.text(" \n "), IngestOutcome::IgnoredEmpty);
        let id = stored_id(f.text("https://example.com/page"));
        assert_eq!(
            f.text("https://example.com/page"),
            IngestOutcome::Stored {
                id: id.clone(),
                deduplicated: true
            }
        );
        assert_eq!(f.count(), 1);
        let item = f.db.get_item_by_id(&id).expect("get").expect("item");
        assert_eq!(item.kind, ItemKind::Link);
        assert_eq!(item.source_app.as_deref(), Some("Code"));
        let days = (item.expires_at.expect("expiry") - item.created_at) / DAY_MS;
        assert!((29..=30).contains(&days), "{days}");
        wait_until("the embedding", || {
            f.items().iter().all(|item| item.has_embedding)
        });

        f.capture.update_config(CaptureConfig {
            retention_days: None,
            ..f.capture.config()
        });
        let kept = stored_id(f.text("kept forever"));
        let kept = f.db.get_item_by_id(&kept).expect("get").expect("item");
        assert_eq!(kept.expires_at, None);
    }

    #[test]
    fn images_with_secrets_never_reach_the_disk() {
        let f = fixture();
        let secret_text = format!("token {SECRET}");
        assert_eq!(
            f.image(test_image::text("HELLO"), "t", Some(&secret_text)),
            IngestOutcome::Blocked(BlockReason::OpenAiApiKey)
        );
        // Without any OCR text, the title must still be inspected.
        assert_eq!(
            f.image(test_image::text("HELLO"), SECRET, None),
            IngestOutcome::Blocked(BlockReason::OpenAiApiKey)
        );
        assert_eq!((f.count(), f.cached_files()), (0, 0));
        assert_eq!(f.firewall.blocked_count(), 2);
    }

    #[test]
    fn blocked_apps_are_dropped_before_decoding() {
        let f = fixture();
        let png = test_image::png(&test_image::text("HELLO"));
        for bytes in [png.as_slice(), b"not an image"] {
            let outcome = f
                .capture
                .ingest_image_bytes(bytes, Some("Bitwarden"), None)
                .expect("ingest");
            assert_eq!(
                outcome,
                IngestOutcome::Blocked(BlockReason::BlockedApp("Bitwarden".into()))
            );
        }
        assert_eq!((f.count(), f.cached_files()), (0, 0));
        assert_eq!(f.firewall.blocked_count(), 2);
    }

    #[test]
    fn uninspected_images_are_not_stored() {
        let f = fixture();
        let result = f.capture.ingest_image_with(
            || Ok(test_image::text("HELLO")),
            None,
            None,
            |_| Err(OcrError::Io(std::io::Error::other("engine failed"))),
        );
        assert!(matches!(result, Err(CaptureError::Ocr(_))));
        assert!(matches!(
            f.capture.ingest_image_bytes(b"not an image", None, None),
            Err(CaptureError::Image(_))
        ));
        assert_eq!(
            f.capture
                .ingest_image_bytes(&[], None, None)
                .expect("empty"),
            IngestOutcome::IgnoredEmpty
        );
        assert_eq!((f.count(), f.cached_files()), (0, 0));
    }

    #[test]
    fn duplicate_images_keep_one_file_and_the_stored_text() {
        let f = fixture();
        let img = test_image::text("HELLO");
        let id = stored_id(f.image(img.clone(), "t", Some("first reading")));
        // The same pixels read differently, then a look-alike read the same.
        for (again, reading) in [
            (img.clone(), "second reading"),
            (img.brighten(-3), "first reading"),
        ] {
            assert_eq!(
                f.image(again, "t", Some(reading)),
                IngestOutcome::Stored {
                    id: id.clone(),
                    deduplicated: true
                }
            );
        }
        assert_eq!((f.count(), f.cached_files()), (1, 1));
        let item = f.items().remove(0);
        assert_eq!(item.ocr_text.as_deref(), Some("first reading"));
        assert!(Path::new(&item.image_path.expect("path")).exists());
        wait_until("the embedding", || f.items()[0].has_embedding);
        let expected =
            crate::embeddings::EmbeddingProvider::embed(&LocalNgramProvider, "first reading")
                .expect("embed");
        let results =
            f.db.hybrid_search("zzz", Some(&expected), &SearchFilters::default(), 1)
                .expect("search");
        assert_eq!(results.len(), 1);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn real_ocr_blocks_a_card_and_stores_a_clean_image() {
        let f = fixture();
        let card = test_image::png(&test_image::text("5555 5555 5555 4444"));
        assert_eq!(
            f.capture
                .ingest_image_bytes(&card, Some("Code"), None)
                .expect("ingest"),
            IngestOutcome::Blocked(BlockReason::CreditCard)
        );
        assert_eq!((f.count(), f.cached_files()), (0, 0));

        let clean = test_image::png(&test_image::text("ECHOCLIP 2026"));
        stored_id(
            f.capture
                .ingest_image_bytes(&clean, Some("Code"), None)
                .expect("ingest"),
        );
        assert_eq!((f.count(), f.cached_files()), (1, 1));
        let item = f.items().remove(0);
        assert!(item.ocr_text.expect("text").contains("ECHOCLIP"));
    }

    #[test]
    fn screenshot_watcher_indexes_new_files() {
        let f = fixture();
        let dir = f.dir.path().join("shots");
        std::fs::create_dir(&dir).expect("mkdir");
        let png = test_image::png(&test_image::text("ECHOCLIP 2026"));
        std::fs::write(dir.join("before.png"), &png).expect("write");
        let watcher = f
            .capture
            .clone()
            .start_screenshot_watcher(vec![dir.clone()])
            .expect("watch");
        std::fs::write(dir.join("notes.txt"), "ignored").expect("write");
        // Written in two parts, as a slow screenshot tool would.
        let path = dir.join("Screenshot.PNG");
        std::fs::write(&path, &png[..png.len() / 2]).expect("write");
        thread::sleep(SETTLE_DELAY * 2);
        std::fs::write(&path, &png).expect("write");
        wait_until("the screenshot", || f.count() == 1);
        assert_eq!(f.items()[0].kind, ItemKind::Image);
        assert_eq!(f.cached_files(), 1);
        drop(watcher);
    }

    #[test]
    fn watching_a_missing_folder_fails() {
        let f = fixture();
        let missing = f.dir.path().join("missing");
        assert!(matches!(
            f.capture.clone().start_screenshot_watcher(vec![missing]),
            Err(CaptureError::Watch(_))
        ));
    }

    /// A scripted clipboard, so that tests never touch the real one.
    struct FakeClipboard {
        sequence: Option<u64>,
        exclusion: Exclusion,
        content: ClipRead,
        /// Sequence numbers to report before settling on `sequence`.
        changes: VecDeque<u64>,
        reads: usize,
    }

    impl FakeClipboard {
        fn new(sequence: Option<u64>) -> Self {
            Self {
                sequence,
                exclusion: Exclusion::Allowed,
                content: ClipRead::Empty,
                changes: VecDeque::new(),
                reads: 0,
            }
        }

        fn copy(&mut self, text: &str) {
            self.content = ClipRead::Content(ClipContent::Text(text.to_owned()));
            self.sequence = self.sequence.map(|n| n + 1);
        }
    }

    impl ClipboardSource for FakeClipboard {
        fn sequence(&mut self) -> Option<u64> {
            self.changes.pop_front().or(self.sequence)
        }

        fn exclusion(&mut self) -> Exclusion {
            self.exclusion
        }

        fn read(&mut self) -> ClipRead {
            self.reads += 1;
            self.content.clone()
        }

        fn active_window(&mut self) -> ActiveWindowInfo {
            ActiveWindowInfo::default()
        }
    }

    #[test]
    fn clipboard_content_from_before_or_during_a_pause_is_skipped() {
        for sequence in [Some(1), None] {
            let f = fixture();
            let mut clipboard = FakeClipboard::new(sequence);
            let mut last = None;
            let mut poll = |clipboard: &mut FakeClipboard| {
                f.capture.poll_clipboard(clipboard, &mut last);
            };
            clipboard.copy("already there");
            poll(&mut clipboard);
            poll(&mut clipboard);
            assert_eq!(f.count(), 0);

            f.capture.set_paused(true);
            let reads = clipboard.reads;
            clipboard.copy("copied while paused");
            poll(&mut clipboard);
            assert_eq!(clipboard.reads, reads);
            f.capture.set_paused(false);
            poll(&mut clipboard);
            assert_eq!(f.count(), 0);

            let disabled = CaptureConfig {
                clipboard_enabled: false,
                ..f.capture.config()
            };
            f.capture.update_config(disabled.clone());
            clipboard.copy("copied while disabled");
            poll(&mut clipboard);
            f.capture.update_config(CaptureConfig {
                clipboard_enabled: true,
                ..disabled
            });
            poll(&mut clipboard);
            assert_eq!(f.count(), 0);

            clipboard.copy("fresh");
            poll(&mut clipboard);
            poll(&mut clipboard);
            assert_eq!(f.count(), 1);
            assert_eq!(f.items()[0].content_text.as_deref(), Some("fresh"));
        }
    }

    #[test]
    fn excluded_clipboard_content_is_never_read() {
        let f = fixture();
        let mut clipboard = FakeClipboard::new(Some(1));
        let mut last = None;
        f.capture.poll_clipboard(&mut clipboard, &mut last);

        clipboard.copy("password");
        clipboard.exclusion = Exclusion::Excluded;
        f.capture.poll_clipboard(&mut clipboard, &mut last);
        f.capture.poll_clipboard(&mut clipboard, &mut last);
        assert_eq!((f.count(), clipboard.reads), (0, 0));
        assert_eq!(f.firewall.blocked_count(), 1);
    }

    #[test]
    fn a_busy_or_changing_clipboard_is_retried() {
        let f = fixture();
        let mut clipboard = FakeClipboard::new(Some(1));
        let mut last = None;
        f.capture.poll_clipboard(&mut clipboard, &mut last);
        clipboard.copy("eventually");

        clipboard.exclusion = Exclusion::Unknown;
        f.capture.poll_clipboard(&mut clipboard, &mut last);
        assert_eq!(clipboard.reads, 0);
        clipboard.exclusion = Exclusion::Allowed;

        let content = std::mem::replace(&mut clipboard.content, ClipRead::Busy);
        f.capture.poll_clipboard(&mut clipboard, &mut last);
        clipboard.content = content;

        // Changes between the first and second look: the read is discarded.
        clipboard.changes = VecDeque::from([2, 3]);
        f.capture.poll_clipboard(&mut clipboard, &mut last);
        assert_eq!(f.count(), 0);

        f.capture.poll_clipboard(&mut clipboard, &mut last);
        assert_eq!(f.count(), 1);
    }

    #[test]
    fn the_clipboard_loop_stops_on_request() {
        let f = fixture();
        // Disabled, so the test never reads the real clipboard's content.
        f.capture.update_config(CaptureConfig {
            clipboard_enabled: false,
            poll_interval_ms: 60_000,
            ..f.capture.config()
        });
        let handle = f.capture.clone().start_clipboard_loop();
        f.capture.stop_clipboard_loop();
        wait_until("the loop to stop", || handle.is_finished());
        handle.join().expect("join");
    }
}
