//! Single-file SQLite storage with FTS5 and vector search fused by RRF.
//!
//! Callers must pass captured data through the Privacy Firewall before it
//! reaches this module.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SCHEMA_VERSION: i64 = 1;
/// Rank offset of Reciprocal Rank Fusion.
const RRF_K: f64 = 60.0;
/// Cosine similarity a vector match must exceed to be a candidate.
const MIN_SIMILARITY: f32 = 0.15;
/// Largest dHash distance at which two images count as the same.
const MAX_IMAGE_HAMMING: u32 = 4;
/// Set while VACUUM may have left the FTS index pointing at stale rowids.
const FTS_DIRTY_KEY: &str = "internal.fts_dirty";

const MIGRATION_1: &str = "
CREATE TABLE items (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('text','code','link','image')),
    content_text TEXT,
    ocr_text TEXT,
    image_path TEXT,
    content_hash TEXT NOT NULL,
    perceptual_hash INTEGER,
    source_app TEXT,
    window_title TEXT,
    pinned INTEGER NOT NULL DEFAULT 0,
    embedding BLOB,
    embedding_model TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER
);
CREATE INDEX idx_items_created_at ON items(created_at);
CREATE INDEX idx_items_content_hash ON items(content_hash);
CREATE INDEX idx_items_perceptual_hash ON items(perceptual_hash);
CREATE INDEX idx_items_kind ON items(kind);
CREATE INDEX idx_items_expires_at ON items(expires_at);

CREATE VIRTUAL TABLE items_fts USING fts5(
    content_text, ocr_text, source_app,
    content='items', content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid, content_text, ocr_text, source_app)
    VALUES (new.rowid, new.content_text, new.ocr_text, new.source_app);
END;
CREATE TRIGGER items_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, content_text, ocr_text, source_app)
    VALUES ('delete', old.rowid, old.content_text, old.ocr_text, old.source_app);
END;
CREATE TRIGGER items_au AFTER UPDATE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, content_text, ocr_text, source_app)
    VALUES ('delete', old.rowid, old.content_text, old.ocr_text, old.source_app);
    INSERT INTO items_fts(rowid, content_text, ocr_text, source_app)
    VALUES (new.rowid, new.content_text, new.ocr_text, new.source_app);
END;

CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

const ITEM_COLUMNS: &str = "id, kind, content_text, ocr_text, image_path, content_hash, \
     perceptual_hash, source_app, window_title, pinned, embedding IS NOT NULL, \
     embedding_model, created_at, expires_at";

/// Filter clause binding `?1` to the kind and `?2` to "pinned only".
const FILTER: &str = "(?1 IS NULL OR items.kind = ?1) AND (?2 = 0 OR items.pinned = 1)";

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("file error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unknown item kind")]
    InvalidKind,
    #[error("embedding must be a non-empty vector")]
    EmptyEmbedding,
    #[error("item not found")]
    NotFound,
    #[error("database schema version {0} is newer than this build supports")]
    UnsupportedSchema(i64),
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ItemKind {
    Text,
    Code,
    Link,
    Image,
}

impl ItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Code => "code",
            Self::Link => "link",
            Self::Image => "image",
        }
    }
}

impl FromStr for ItemKind {
    type Err = DbError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "text" => Ok(Self::Text),
            "code" => Ok(Self::Code),
            "link" => Ok(Self::Link),
            "image" => Ok(Self::Image),
            _ => Err(DbError::InvalidKind),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub kind: ItemKind,
    pub content_text: Option<String>,
    pub ocr_text: Option<String>,
    pub image_path: Option<String>,
    pub content_hash: String,
    pub perceptual_hash: Option<u64>,
    pub source_app: Option<String>,
    pub window_title: Option<String>,
    pub pinned: bool,
    pub has_embedding: bool,
    pub embedding_model: Option<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct NewItem {
    pub kind: ItemKind,
    pub content_text: Option<String>,
    pub ocr_text: Option<String>,
    pub image_path: Option<String>,
    pub content_hash: String,
    pub perceptual_hash: Option<u64>,
    pub source_app: Option<String>,
    pub window_title: Option<String>,
    pub pinned: bool,
    /// Unix epoch milliseconds; `None` means now.
    pub created_at: Option<i64>,
    pub expires_at: Option<i64>,
}

impl NewItem {
    /// An item with the given kind and hash and every optional field empty.
    pub fn new(kind: ItemKind, content_hash: impl Into<String>) -> Self {
        Self {
            kind,
            content_text: None,
            ocr_text: None,
            image_path: None,
            content_hash: content_hash.into(),
            perceptual_hash: None,
            source_app: None,
            window_title: None,
            pinned: false,
            created_at: None,
            expires_at: None,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct InsertOutcome {
    pub id: String,
    pub deduplicated: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    Exact,
    Semantic,
    Hybrid,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SearchFilters {
    pub kind: Option<ItemKind>,
    pub pinned_only: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SearchResult {
    pub item: Item,
    pub score: f64,
    pub match_kind: MatchKind,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct KindCounts {
    pub text: u64,
    pub code: u64,
    pub link: u64,
    pub image: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MemoryStats {
    pub total_items: u64,
    pub items_with_embeddings: u64,
    pub pinned_items: u64,
    pub db_size_bytes: u64,
    pub counts_by_kind: KindCounts,
}

/// Lowercase hexadecimal SHA-256 digest.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Scales `vec` to unit length. Zero and non-finite vectors are left unchanged.
pub fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm.is_finite() && norm > 0.0 {
        vec.iter_mut().for_each(|x| *x /= norm);
    }
}

/// L2-normalizes a copy of `vec` and serializes it as little-endian `f32`s.
pub fn encode_embedding(vec: &[f32]) -> Vec<u8> {
    let mut normalized = vec.to_vec();
    l2_normalize(&mut normalized);
    normalized.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn blob_values(blob: &[u8]) -> impl Iterator<Item = f32> + '_ {
    blob.as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
}

/// Deserializes a stored embedding, ignoring any trailing partial value.
pub fn decode_embedding(blob: &[u8]) -> Vec<f32> {
    blob_values(blob).collect()
}

/// Dot product over the common length of `a` and `b`.
pub fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub fn hamming_distance_u64(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Turns arbitrary user input into an FTS5 query of quoted prefix terms that
/// must all match. Returns `None` if the input has nothing searchable.
pub fn build_fts_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw
        .split(|c: char| !(c.is_alphanumeric() || ('\u{0300}'..='\u{036f}').contains(&c)))
        .filter(|term| !term.is_empty())
        .map(|term| format!("\"{term}\"*"))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" "))
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn item_from_row(row: &Row<'_>) -> rusqlite::Result<Item> {
    let kind: String = row.get(1)?;
    let kind = kind.parse().map_err(|e: DbError| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(Item {
        id: row.get(0)?,
        kind,
        content_text: row.get(2)?,
        ocr_text: row.get(3)?,
        image_path: row.get(4)?,
        content_hash: row.get(5)?,
        // Stored bit-for-bit as i64.
        perceptual_hash: row.get::<_, Option<i64>>(6)?.map(|h| h as u64),
        source_app: row.get(7)?,
        window_title: row.get(8)?,
        pinned: row.get(9)?,
        has_embedding: row.get(10)?,
        embedding_model: row.get(11)?,
        created_at: row.get(12)?,
        expires_at: row.get(13)?,
    })
}

fn fetch_item(conn: &Connection, id: &str) -> Result<Option<Item>, DbError> {
    let sql = format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ?1");
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([id], item_from_row)
        .optional()?)
}

fn recent_items(
    conn: &Connection,
    filters: &SearchFilters,
    limit: usize,
) -> Result<Vec<Item>, DbError> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM items WHERE {FILTER} ORDER BY created_at DESC LIMIT ?3"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(
        params![
            filters.kind.map(ItemKind::as_str),
            filters.pinned_only,
            sql_limit(limit)
        ],
        item_from_row,
    )?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ids of full-text matches, best first.
fn lexical_candidates(
    conn: &Connection,
    query: &str,
    filters: &SearchFilters,
    limit: usize,
) -> Result<Vec<String>, DbError> {
    let Some(fts_query) = build_fts_query(query) else {
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT items.id FROM items_fts JOIN items ON items.rowid = items_fts.rowid \
         WHERE items_fts MATCH ?3 AND {FILTER} \
         ORDER BY bm25(items_fts), items.created_at DESC LIMIT ?4"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(
        params![
            filters.kind.map(ItemKind::as_str),
            filters.pinned_only,
            fts_query,
            sql_limit(limit)
        ],
        |row| row.get(0),
    )?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ids of vector matches, most similar first.
fn vector_candidates(
    conn: &Connection,
    query: &[f32],
    filters: &SearchFilters,
    limit: usize,
) -> Result<Vec<String>, DbError> {
    let mut query = query.to_vec();
    l2_normalize(&mut query);
    let sql = format!(
        "SELECT items.id, items.embedding FROM items \
         WHERE length(items.embedding) = ?3 AND {FILTER} ORDER BY items.created_at DESC"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params![
        filters.kind.map(ItemKind::as_str),
        filters.pinned_only,
        sql_limit(query.len().saturating_mul(4)),
    ])?;
    let mut scored: Vec<(f32, String)> = Vec::new();
    while let Some(row) = rows.next()? {
        let blob = row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
        let similarity: f32 = blob_values(blob).zip(&query).map(|(a, b)| a * b).sum();
        if similarity > MIN_SIMILARITY {
            scored.push((similarity, row.get(0)?));
        }
    }
    // Stable sort: equal similarities stay newest first.
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(scored.into_iter().take(limit).map(|(_, id)| id).collect())
}

/// Deletes the rows matching `condition`, returning their count and image paths.
fn delete_where(
    conn: &Connection,
    condition: &str,
    param: &dyn rusqlite::ToSql,
) -> Result<(u64, Vec<String>), DbError> {
    let sql = format!("DELETE FROM items WHERE {condition} RETURNING image_path");
    let mut stmt = conn.prepare(&sql)?;
    let paths = stmt
        .query_map([param], |row| row.get::<_, Option<String>>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let count = paths.len() as u64;
    Ok((count, paths.into_iter().flatten().collect()))
}

/// Removes image files that no remaining row refers to. Every path is tried;
/// the first failure is returned.
fn remove_images(conn: &Connection, paths: &[String]) -> Result<(), DbError> {
    let mut first_error = None;
    for path in paths {
        let in_use: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM items WHERE image_path = ?1)",
            [path],
            |row| row.get(0),
        )?;
        if in_use {
            continue;
        }
        if let Err(error) = std::fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(()), |e| Err(e.into()))
}

fn rebuild_fts(conn: &Connection) -> Result<(), DbError> {
    conn.execute("INSERT INTO items_fts(items_fts) VALUES('rebuild')", [])?;
    Ok(())
}

/// Reclaims space and truncates the WAL so deleted content leaves the disk.
/// VACUUM may renumber rowids, so the FTS index is rebuilt around it.
fn compact(conn: &Connection) -> Result<(), DbError> {
    conn.execute(
        "INSERT OR REPLACE INTO settings(key, value) VALUES (?1, '1')",
        [FTS_DIRTY_KEY],
    )?;
    rebuild_fts(conn)?;
    conn.execute_batch("VACUUM")?;
    rebuild_fts(conn)?;
    conn.execute("DELETE FROM settings WHERE key = ?1", [FTS_DIRTY_KEY])?;
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<(), DbError> {
    // Immediate, so two processes opening a new database do not both migrate.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(DbError::UnsupportedSchema(version));
    }
    if version < 1 {
        tx.execute_batch(MIGRATION_1)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.commit()?;
    Ok(())
}

/// Thread-safe handle to the EchoClip database.
pub struct Database {
    conn: Mutex<Connection>,
    path: Option<PathBuf>,
}

impl Database {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DbError> {
        let path = path.as_ref().to_path_buf();
        let conn = Connection::open(&path)?;
        Self::initialize(conn, Some(path))
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        Self::initialize(Connection::open_in_memory()?, None)
    }

    fn initialize(mut conn: Connection, path: Option<PathBuf>) -> Result<Self, DbError> {
        conn.busy_timeout(Duration::from_millis(5000))?;
        if path.is_some() {
            conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        }
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")?;
        migrate(&mut conn)?;
        let dirty: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key = ?1)",
            [FTS_DIRTY_KEY],
            |row| row.get(0),
        )?;
        if dirty {
            // A compaction was interrupted before its final rebuild.
            rebuild_fts(&conn)?;
            conn.execute("DELETE FROM settings WHERE key = ?1", [FTS_DIRTY_KEY])?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
            path,
        })
    }

    /// The database file, or `None` for an in-memory database.
    pub fn db_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn lock(&self) -> MutexGuard<'_, Connection> {
        // A panic while locked rolls its transaction back, so the connection
        // remains usable.
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Inserts an item, or refreshes the existing one with the same content
    /// hash (or, for images, a near-identical perceptual hash and the same OCR
    /// text). When deduplicated, the incoming image file is removed.
    pub fn insert_item(&self, new_item: NewItem) -> Result<InsertOutcome, DbError> {
        let created_at = new_item.created_at.unwrap_or_else(now_ms);
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut existing: Option<String> = tx
            .query_row(
                "SELECT id FROM items WHERE content_hash = ?1 LIMIT 1",
                [&new_item.content_hash],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_none() && new_item.kind == ItemKind::Image {
            if let Some(phash) = new_item.perceptual_hash {
                // Screenshots of different text in the same window look alike
                // to a perceptual hash, so their text must match too.
                let mut stmt = tx.prepare(
                    "SELECT id, perceptual_hash FROM items \
                     WHERE kind = 'image' AND perceptual_hash IS NOT NULL \
                       AND ocr_text IS ?1 \
                     ORDER BY created_at DESC",
                )?;
                let mut rows = stmt.query([&new_item.ocr_text])?;
                while let Some(row) = rows.next()? {
                    let other = row.get::<_, i64>(1)? as u64;
                    if hamming_distance_u64(other, phash) <= MAX_IMAGE_HAMMING {
                        existing = Some(row.get(0)?);
                        break;
                    }
                }
            }
        }

        if let Some(id) = existing {
            // New OCR text invalidates the embedding computed without it.
            tx.execute(
                "UPDATE items SET created_at = ?2, \
                     expires_at = COALESCE(?3, expires_at), \
                     embedding = CASE WHEN ocr_text IS NULL AND ?4 IS NOT NULL \
                         THEN NULL ELSE embedding END, \
                     ocr_text = COALESCE(ocr_text, ?4), \
                     image_path = COALESCE(image_path, ?5) \
                 WHERE id = ?1",
                params![
                    id,
                    created_at,
                    new_item.expires_at,
                    new_item.ocr_text,
                    new_item.image_path
                ],
            )?;
            tx.commit()?;
            if let Some(path) = new_item.image_path {
                remove_images(&conn, &[path])?;
            }
            return Ok(InsertOutcome {
                id,
                deduplicated: true,
            });
        }

        let id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO items (id, kind, content_text, ocr_text, image_path, content_hash, \
                 perceptual_hash, source_app, window_title, pinned, created_at, expires_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                id,
                new_item.kind.as_str(),
                new_item.content_text,
                new_item.ocr_text,
                new_item.image_path,
                new_item.content_hash,
                new_item.perceptual_hash.map(|h| h as i64),
                new_item.source_app,
                new_item.window_title,
                new_item.pinned,
                created_at,
                new_item.expires_at,
            ],
        )?;
        tx.commit()?;
        Ok(InsertOutcome {
            id,
            deduplicated: false,
        })
    }

    pub fn update_embedding(
        &self,
        id: &str,
        embedding: &[f32],
        model: &str,
    ) -> Result<(), DbError> {
        if embedding.is_empty() {
            return Err(DbError::EmptyEmbedding);
        }
        let changed = self.lock().execute(
            "UPDATE items SET embedding = ?2, embedding_model = ?3 WHERE id = ?1",
            params![id, encode_embedding(embedding), model],
        )?;
        if changed == 0 {
            return Err(DbError::NotFound);
        }
        Ok(())
    }

    /// Newest items with text but no embedding from `model`.
    pub fn get_items_pending_embedding(
        &self,
        model: &str,
        limit: usize,
    ) -> Result<Vec<Item>, DbError> {
        let conn = self.lock();
        let sql = format!(
            "SELECT {ITEM_COLUMNS} FROM items \
             WHERE (embedding IS NULL OR embedding_model IS NOT ?1) \
               AND (COALESCE(content_text, '') <> '' OR COALESCE(ocr_text, '') <> '') \
             ORDER BY created_at DESC LIMIT ?2"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![model, sql_limit(limit)], item_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn get_item_by_id(&self, id: &str) -> Result<Option<Item>, DbError> {
        fetch_item(&self.lock(), id)
    }

    pub fn get_recent_items(
        &self,
        filters: &SearchFilters,
        limit: usize,
    ) -> Result<Vec<Item>, DbError> {
        recent_items(&self.lock(), filters, limit)
    }

    /// Full-text and vector search fused by Reciprocal Rank Fusion. A blank
    /// query lists recent items.
    pub fn hybrid_search(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        filters: &SearchFilters,
        limit: usize,
    ) -> Result<Vec<SearchResult>, DbError> {
        let conn = self.lock();
        if query.trim().is_empty() {
            return Ok(recent_items(&conn, filters, limit)?
                .into_iter()
                .map(|item| SearchResult {
                    item,
                    score: 0.0,
                    match_kind: MatchKind::Exact,
                })
                .collect());
        }

        let pool = limit.max(50).saturating_mul(4);
        let mut fused: HashMap<String, (f64, MatchKind)> = HashMap::new();
        for (index, id) in lexical_candidates(&conn, query, filters, pool)?
            .into_iter()
            .enumerate()
        {
            let score = 1.0 / (RRF_K + (index + 1) as f64);
            fused.insert(id, (score, MatchKind::Exact));
        }
        if let Some(vector) = query_embedding.filter(|v| !v.is_empty()) {
            for (index, id) in vector_candidates(&conn, vector, filters, pool)?
                .into_iter()
                .enumerate()
            {
                let score = 1.0 / (RRF_K + (index + 1) as f64);
                fused
                    .entry(id)
                    .and_modify(|entry| *entry = (entry.0 + score, MatchKind::Hybrid))
                    .or_insert((score, MatchKind::Semantic));
            }
        }

        let mut results = Vec::with_capacity(fused.len());
        for (id, (score, match_kind)) in fused {
            if let Some(item) = fetch_item(&conn, &id)? {
                results.push(SearchResult {
                    item,
                    score,
                    match_kind,
                });
            }
        }
        results.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.item.created_at.cmp(&a.item.created_at))
        });
        results.truncate(limit);
        Ok(results)
    }

    /// Flips the pin and returns the new state, or `None` if there is no item.
    pub fn toggle_pin(&self, id: &str) -> Result<Option<bool>, DbError> {
        Ok(self
            .lock()
            .query_row(
                "UPDATE items SET pinned = 1 - pinned WHERE id = ?1 RETURNING pinned",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn delete_item(&self, id: &str) -> Result<bool, DbError> {
        let conn = self.lock();
        let (count, paths) = delete_where(&conn, "id = ?1", &id)?;
        remove_images(&conn, &paths)?;
        Ok(count > 0)
    }

    /// Deletes everything captured in the last `minutes`, pinned items included.
    pub fn purge_last_minutes(&self, minutes: u64) -> Result<u64, DbError> {
        let window = i64::try_from(minutes)
            .unwrap_or(i64::MAX)
            .saturating_mul(60_000);
        let cutoff = now_ms().saturating_sub(window);
        let conn = self.lock();
        let (count, paths) = delete_where(&conn, "created_at >= ?1", &cutoff)?;
        let removed = remove_images(&conn, &paths);
        if self.path.is_some() {
            compact(&conn)?;
        }
        removed?;
        Ok(count)
    }

    /// Deletes expired items that are not pinned.
    pub fn cleanup_expired(&self) -> Result<u64, DbError> {
        let conn = self.lock();
        let (count, paths) = delete_where(
            &conn,
            "expires_at IS NOT NULL AND expires_at <= ?1 AND pinned = 0",
            &now_ms(),
        )?;
        remove_images(&conn, &paths)?;
        Ok(count)
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, DbError> {
        Ok(self
            .lock()
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), DbError> {
        self.lock().execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    pub fn get_all_settings(&self) -> Result<HashMap<String, String>, DbError> {
        let conn = self.lock();
        let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn get_stats(&self) -> Result<MemoryStats, DbError> {
        let conn = self.lock();
        let count = |row: &Row<'_>, i: usize| row.get::<_, i64>(i).map(|n| n.max(0) as u64);
        let mut stats = conn.query_row(
            "SELECT COUNT(*), COUNT(embedding), \
                 COUNT(*) FILTER (WHERE pinned = 1), \
                 COUNT(*) FILTER (WHERE kind = 'text'), \
                 COUNT(*) FILTER (WHERE kind = 'code'), \
                 COUNT(*) FILTER (WHERE kind = 'link'), \
                 COUNT(*) FILTER (WHERE kind = 'image') \
             FROM items",
            [],
            |row| {
                Ok(MemoryStats {
                    total_items: count(row, 0)?,
                    items_with_embeddings: count(row, 1)?,
                    pinned_items: count(row, 2)?,
                    db_size_bytes: 0,
                    counts_by_kind: KindCounts {
                        text: count(row, 3)?,
                        code: count(row, 4)?,
                        link: count(row, 5)?,
                        image: count(row, 6)?,
                    },
                })
            },
        )?;
        stats.db_size_bytes = conn.query_row(
            "SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()",
            [],
            |row| count(row, 0),
        )?;
        Ok(stats)
    }

    /// Drops every embedding, for use when switching models.
    pub fn clear_embeddings(&self) -> Result<(), DbError> {
        self.lock().execute(
            "UPDATE items SET embedding = NULL, embedding_model = NULL",
            [],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const MINUTE: i64 = 60_000;

    fn db() -> Database {
        Database::open_in_memory().expect("open")
    }

    fn text_item(text: &str) -> NewItem {
        NewItem {
            content_text: Some(text.to_owned()),
            ..NewItem::new(ItemKind::Text, sha256_hex(text.as_bytes()))
        }
    }

    fn image_item(dir: &TempDir, name: &str, phash: u64) -> (NewItem, PathBuf) {
        let path = dir.path().join(name);
        std::fs::write(&path, name).expect("write image");
        let item = NewItem {
            image_path: Some(path.to_string_lossy().into_owned()),
            perceptual_hash: Some(phash),
            ..NewItem::new(ItemKind::Image, sha256_hex(name.as_bytes()))
        };
        (item, path)
    }

    fn add(db: &Database, item: NewItem) -> String {
        db.insert_item(item).expect("insert").id
    }

    fn get(db: &Database, id: &str) -> Option<Item> {
        db.get_item_by_id(id).expect("get")
    }

    fn search(db: &Database, query: &str, vector: Option<&[f32]>) -> Vec<SearchResult> {
        db.hybrid_search(query, vector, &SearchFilters::default(), 10)
            .expect("search")
    }

    fn ids(results: &[SearchResult]) -> Vec<&str> {
        results.iter().map(|r| r.item.id.as_str()).collect()
    }

    #[test]
    fn migration_is_idempotent() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("echo.db");
        let id = add(
            &Database::open(&path).expect("open"),
            text_item("persisted"),
        );
        let db = Database::open(&path).expect("reopen");
        assert_eq!(db.db_path(), Some(path.as_path()));
        assert!(get(&db, &id).is_some());
        let conn = db.lock();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .expect("mode");
        assert_eq!((version, mode.as_str()), (1, "wal"));
    }

    #[test]
    fn newer_schema_is_rejected() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("echo.db");
        Connection::open(&path)
            .expect("open")
            .pragma_update(None, "user_version", 99)
            .expect("set version");
        assert!(matches!(
            Database::open(&path),
            Err(DbError::UnsupportedSchema(99))
        ));
    }

    #[test]
    fn same_content_hash_bumps_instead_of_duplicating() {
        let db = db();
        let first = db
            .insert_item(NewItem {
                created_at: Some(1_000),
                ..text_item("hello")
            })
            .expect("insert");
        let second = db
            .insert_item(NewItem {
                created_at: Some(2_000),
                expires_at: Some(9_000),
                ocr_text: Some("recognized".into()),
                ..text_item("hello")
            })
            .expect("insert");
        assert!(!first.deduplicated);
        assert!(second.deduplicated);
        assert_eq!(first.id, second.id);
        let item = get(&db, &first.id).expect("item");
        assert_eq!((item.created_at, item.expires_at), (2_000, Some(9_000)));
        assert_eq!(item.ocr_text.as_deref(), Some("recognized"));
        assert_eq!(db.get_stats().expect("stats").total_items, 1);
        assert_eq!(ids(&search(&db, "recognized", None)), [first.id.as_str()]);
    }

    #[test]
    fn near_identical_images_are_deduplicated() {
        let dir = TempDir::new().expect("tempdir");
        let db = db();
        let high = 1u64 << 63;
        let (first, first_path) = image_item(&dir, "a.png", high);
        let (near, near_path) = image_item(&dir, "b.png", high | 0b1111);
        let (far, far_path) = image_item(&dir, "c.png", high | 0b1_1111_0000);
        let id = add(&db, first);
        let outcome = db.insert_item(near).expect("insert");
        assert_eq!(
            (outcome.id.as_str(), outcome.deduplicated),
            (id.as_str(), true)
        );
        assert!(!db.insert_item(far).expect("insert").deduplicated);
        assert!(first_path.exists() && far_path.exists());
        assert!(!near_path.exists());
        assert_eq!(get(&db, &id).expect("item").perceptual_hash, Some(high));
    }

    #[test]
    fn look_alike_images_with_different_text_are_kept() {
        let dir = TempDir::new().expect("tempdir");
        let db = db();
        let capture = |name: &str, text: Option<&str>| {
            let (item, path) = image_item(&dir, name, 7);
            let item = NewItem {
                ocr_text: text.map(str::to_owned),
                ..item
            };
            (db.insert_item(item).expect("insert"), path)
        };
        let (first, first_path) = capture("a.png", Some("total: 1.5"));
        let (second, second_path) = capture("b.png", Some("total: 15"));
        let (textless, _) = capture("c.png", None);
        assert!(!second.deduplicated && !textless.deduplicated);
        assert!(first_path.exists() && second_path.exists());
        assert_eq!(ids(&search(&db, "15", None)), [second.id.as_str()]);

        // The older match is found past the newer, different ones.
        let (repeat, repeat_path) = capture("d.png", Some("total: 1.5"));
        assert_eq!((repeat.id, repeat.deduplicated), (first.id, true));
        assert!(!repeat_path.exists());
    }

    #[test]
    fn recapturing_the_same_file_keeps_it() {
        let dir = TempDir::new().expect("tempdir");
        let db = db();
        let (item, path) = image_item(&dir, "a.png", 7);
        add(&db, item.clone());
        assert!(db.insert_item(item).expect("insert").deduplicated);
        assert!(path.exists());
    }

    #[test]
    fn portuguese_search_ignores_accents() {
        let db = db();
        let accented = add(&db, text_item("configuração do coração em ação"));
        let plain = add(&db, text_item("revisao da instalacao"));
        for query in ["configuracao", "coracao", "acao", "configura"] {
            assert_eq!(
                ids(&search(&db, query, None)),
                [accented.as_str()],
                "{query}"
            );
        }
        for query in ["revisão", "instalação"] {
            assert_eq!(ids(&search(&db, query, None)), [plain.as_str()], "{query}");
        }
    }

    #[test]
    fn nasty_queries_never_fail() {
        let db = db();
        add(
            &db,
            text_item(r"see C:\foo\bar and https://example.com?a=1&b=2"),
        );
        for query in [
            r"C:\foo\bar",
            "SELECT * FROM (x:y)",
            "https://example.com?a=1&b=2",
            "\"unclosed",
            "a AND OR NOT NEAR(",
            "-^*+",
        ] {
            search(&db, query, None);
        }
        assert_eq!(search(&db, r"C:\foo\bar", None).len(), 1);
        assert_eq!(build_fts_query("-^*"), None);
        assert_eq!(
            build_fts_query("a:b \"c").as_deref(),
            Some("\"a\"* \"b\"* \"c\"*")
        );
    }

    #[test]
    fn vector_only_matches_are_semantic() {
        let db = db();
        let near = add(&db, text_item("feline"));
        let unrelated = add(&db, text_item("spreadsheet"));
        let other_size = add(&db, text_item("other model"));
        db.update_embedding(&near, &[2.0, 0.0, 0.0], "m")
            .expect("embed");
        db.update_embedding(&unrelated, &[0.0, 1.0, 0.0], "m")
            .expect("embed");
        db.update_embedding(&other_size, &[1.0, 0.0], "m")
            .expect("embed");
        let results = search(&db, "cat", Some(&[5.0, 0.0, 0.0]));
        assert_eq!(ids(&results), [near.as_str()]);
        assert_eq!(results[0].match_kind, MatchKind::Semantic);
    }

    #[test]
    fn fusion_ranks_double_matches_first() {
        let db = db();
        let both = add(&db, text_item("rust database notes"));
        let lexical = add(&db, text_item("rust"));
        let semantic = add(&db, text_item("sqlite storage"));
        db.update_embedding(&both, &[0.8, 0.6], "m").expect("embed");
        db.update_embedding(&semantic, &[1.0, 0.0], "m")
            .expect("embed");
        let results = search(&db, "rust", Some(&[1.0, 0.0]));
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].item.id, both);
        assert_eq!(results[0].match_kind, MatchKind::Hybrid);
        let kind_of = |id: &str| {
            results
                .iter()
                .find(|r| r.item.id == id)
                .map(|r| r.match_kind)
        };
        assert_eq!(kind_of(&lexical), Some(MatchKind::Exact));
        assert_eq!(kind_of(&semantic), Some(MatchKind::Semantic));
    }

    #[test]
    fn filters_and_blank_query() {
        let db = db();
        let old = add(
            &db,
            NewItem {
                created_at: Some(1),
                pinned: true,
                ..text_item("alpha one")
            },
        );
        let new = add(
            &db,
            NewItem {
                created_at: Some(2),
                kind: ItemKind::Code,
                ..text_item("alpha two")
            },
        );
        let recent = search(&db, "  ", None);
        assert_eq!(ids(&recent), [new.as_str(), old.as_str()]);
        assert!(recent
            .iter()
            .all(|r| r.score == 0.0 && r.match_kind == MatchKind::Exact));
        let code = SearchFilters {
            kind: Some(ItemKind::Code),
            pinned_only: false,
        };
        let pinned = SearchFilters {
            kind: None,
            pinned_only: true,
        };
        for (filters, expected) in [(code, &new), (pinned, &old)] {
            let found = db
                .hybrid_search("alpha", None, &filters, 10)
                .expect("search");
            assert_eq!(ids(&found), [expected.as_str()]);
            let listed = db.get_recent_items(&filters, 10).expect("recent");
            assert_eq!(listed.len(), 1);
        }
        assert!(db
            .hybrid_search("alpha", None, &SearchFilters::default(), 0)
            .expect("search")
            .is_empty());
    }

    #[test]
    fn purge_removes_recent_rows_and_files_and_keeps_search_intact() {
        let dir = TempDir::new().expect("tempdir");
        let db = Database::open(dir.path().join("echo.db")).expect("open");
        let now = now_ms();
        let at = |minutes: i64, item: NewItem| NewItem {
            created_at: Some(now - minutes * MINUTE),
            ..item
        };
        // A deleted first row leaves a rowid gap for VACUUM to close.
        let gap = add(&db, at(60, text_item("gap")));
        let (old_image, old_path) = image_item(&dir, "old.png", 0);
        let (new_image, new_path) = image_item(&dir, "new.png", u64::MAX);
        let old = add(&db, at(60, old_image));
        let kept = add(&db, at(30, text_item("survivor keyword")));
        let other = add(&db, at(30, text_item("another entry")));
        let new = add(&db, at(1, new_image));
        let secret = add(
            &db,
            at(
                2,
                NewItem {
                    pinned: true,
                    ..text_item("recent keyword")
                },
            ),
        );
        assert!(db.delete_item(&gap).expect("delete"));

        assert_eq!(db.purge_last_minutes(15).expect("purge"), 2);
        assert!(get(&db, &new).is_none() && get(&db, &secret).is_none());
        assert!(get(&db, &old).is_some());
        assert!(old_path.exists());
        assert!(!new_path.exists());
        assert_eq!(ids(&search(&db, "keyword", None)), [kept.as_str()]);
        assert_eq!(ids(&search(&db, "another", None)), [other.as_str()]);
        db.lock()
            .execute(
                "INSERT INTO items_fts(items_fts, rank) VALUES('integrity-check', 1)",
                [],
            )
            .expect("index matches table");
        assert_eq!(db.get_setting(FTS_DIRTY_KEY).expect("setting"), None);
    }

    #[test]
    fn cleanup_removes_expired_unpinned_items_only() {
        let dir = TempDir::new().expect("tempdir");
        let db = db();
        let (expired, expired_path) = image_item(&dir, "expired.png", 0);
        let (pinned, pinned_path) = image_item(&dir, "pinned.png", u64::MAX);
        let expired = add(
            &db,
            NewItem {
                expires_at: Some(1),
                ..expired
            },
        );
        let pinned = add(
            &db,
            NewItem {
                expires_at: Some(1),
                pinned: true,
                ..pinned
            },
        );
        let future = add(
            &db,
            NewItem {
                expires_at: Some(now_ms() + 60 * MINUTE),
                ..text_item("future")
            },
        );
        assert_eq!(db.cleanup_expired().expect("cleanup"), 1);
        assert!(get(&db, &expired).is_none());
        assert!(get(&db, &pinned).is_some() && get(&db, &future).is_some());
        assert!(!expired_path.exists());
        assert!(pinned_path.exists());
    }

    #[test]
    fn pin_delete_settings_and_stats() {
        let dir = TempDir::new().expect("tempdir");
        let db = db();
        let (image, path) = image_item(&dir, "a.png", 1);
        let image = add(&db, image);
        let text = add(&db, text_item("note"));

        assert_eq!(db.toggle_pin(&text).expect("pin"), Some(true));
        assert_eq!(db.toggle_pin(&text).expect("pin"), Some(false));
        assert_eq!(db.toggle_pin(&text).expect("pin"), Some(true));
        assert_eq!(db.toggle_pin("missing").expect("pin"), None);

        // The image has no text yet, so only the note awaits an embedding.
        let pending = db.get_items_pending_embedding("m", 10).expect("pending");
        assert_eq!(pending.len(), 1);
        db.update_embedding(&text, &[1.0], "m").expect("embed");
        assert!(db
            .get_items_pending_embedding("m", 10)
            .expect("pending")
            .is_empty());
        assert_eq!(
            db.get_items_pending_embedding("n", 10)
                .expect("pending")
                .len(),
            1
        );
        assert!(matches!(
            db.update_embedding("missing", &[1.0], "m"),
            Err(DbError::NotFound)
        ));
        assert!(matches!(
            db.update_embedding(&text, &[], "m"),
            Err(DbError::EmptyEmbedding)
        ));

        let stats = db.get_stats().expect("stats");
        assert_eq!(
            (
                stats.total_items,
                stats.items_with_embeddings,
                stats.pinned_items
            ),
            (2, 1, 1)
        );
        assert_eq!(
            stats.counts_by_kind,
            KindCounts {
                text: 1,
                image: 1,
                ..KindCounts::default()
            }
        );
        assert!(stats.db_size_bytes > 0);
        db.clear_embeddings().expect("clear");
        assert!(!get(&db, &text).expect("item").has_embedding);

        db.set_setting("theme", "dark").expect("set");
        db.set_setting("theme", "black").expect("set");
        assert_eq!(
            db.get_setting("theme").expect("get").as_deref(),
            Some("black")
        );
        assert_eq!(db.get_setting("none").expect("get"), None);
        assert_eq!(db.get_all_settings().expect("all").len(), 1);

        assert!(db.delete_item(&image).expect("delete"));
        assert!(!db.delete_item(&image).expect("delete"));
        assert!(!path.exists());
    }

    #[test]
    fn helpers() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let decoded = decode_embedding(&encode_embedding(&[3.0, 4.0]));
        assert!((dot_product(&decoded, &decoded) - 1.0).abs() < 1e-6);
        assert_eq!(decode_embedding(&encode_embedding(&[0.0])), [0.0]);
        assert_eq!(hamming_distance_u64(0, u64::MAX), 64);
        for kind in [
            ItemKind::Text,
            ItemKind::Code,
            ItemKind::Link,
            ItemKind::Image,
        ] {
            assert_eq!(kind.as_str().parse::<ItemKind>().expect("parse"), kind);
        }
        assert!("video".parse::<ItemKind>().is_err());
        fn assert_thread_safe<T: Send + Sync>() {}
        assert_thread_safe::<Database>();
    }
}
