//! Pluggable text embeddings and the background worker that stores them.
//!
//! [`EmbeddingProvider`] is the seam for backends: storage and search only see
//! normalized `f32` slices, so an ONNX or `fastembed` provider can be added
//! without touching either. [`LocalNgramProvider`] needs no model file or native
//! library, which keeps offline search reliable on Windows MSVC.
//!
//! Text given to a provider must already have passed the Privacy Firewall.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use crate::db::{l2_normalize, Database, DbError, Item};
use crate::privacy::fold;

pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_OLLAMA_MODEL: &str = "nomic-embed-text";
pub const LOCAL_NGRAM_DIMENSIONS: usize = 384;
/// Stored with each vector. Bump it whenever the features or hashing change, so
/// that old vectors are recomputed.
pub const LOCAL_NGRAM_MODEL: &str = "local-ngram-v1";

/// Output size of [`DEFAULT_OLLAMA_MODEL`], reported before the first request.
const DEFAULT_OLLAMA_DIMENSIONS: usize = 768;
const EMBED_TIMEOUT: Duration = Duration::from_secs(5);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const WORD_WEIGHT: f32 = 2.0;
const GRAM_WEIGHT: f32 = 1.0;
/// Captures waiting for the worker; overflow is left to `reindex_pending`.
const QUEUE_CAPACITY: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum EmbeddingError {
    #[error("embedding request failed: {0}")]
    Http(reqwest::Error),
    #[error("embedding server answered with HTTP status {0}")]
    Status(u16),
    #[error("invalid embedding response: {0}")]
    InvalidResponse(&'static str),
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("could not start an embedding thread: {0}")]
    Thread(#[from] std::io::Error),
    #[error("an embedding thread panicked")]
    ThreadPanicked,
}

impl From<reqwest::Error> for EmbeddingError {
    fn from(error: reqwest::Error) -> Self {
        // A configured URL may carry credentials.
        Self::Http(error.without_url())
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbeddingMode {
    Ollama,
    LocalNgram,
    LexicalOnly,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ProviderStatus {
    pub provider: String,
    pub model: String,
    pub dimensions: usize,
    pub available: bool,
    pub detail: String,
}

/// A text embedding backend.
///
/// The methods block. They are safe to call from any thread, but async callers
/// should wrap them in `spawn_blocking` to keep their executor responsive.
pub trait EmbeddingProvider: Send + Sync {
    fn name(&self) -> &str;
    /// Identifies the vector space; stored next to every embedding.
    fn model_id(&self) -> &str;
    fn dimensions(&self) -> usize;
    /// Returns an L2-normalized vector.
    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError>;
    fn health_check(&self) -> ProviderStatus;
}

#[derive(Serialize)]
struct EmbedRequest<'a> {
    model: &'a str,
    input: &'a str,
}

#[derive(Deserialize)]
struct EmbedResponse {
    embeddings: Vec<Vec<f32>>,
}

#[derive(Deserialize)]
struct TagsResponse {
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
struct TagModel {
    name: String,
}

/// Embeddings from a local [Ollama](https://ollama.com) server.
#[derive(Debug)]
pub struct OllamaProvider {
    base_url: String,
    model: String,
    dimensions: AtomicUsize,
    client: OnceLock<Client>,
}

impl Default for OllamaProvider {
    fn default() -> Self {
        Self::new(DEFAULT_OLLAMA_URL, DEFAULT_OLLAMA_MODEL)
    }
}

impl OllamaProvider {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        let model = model.into();
        let dimensions = if model == DEFAULT_OLLAMA_MODEL {
            DEFAULT_OLLAMA_DIMENSIONS
        } else {
            0
        };
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            model,
            dimensions: AtomicUsize::new(dimensions),
            client: OnceLock::new(),
        }
    }

    fn client(&self) -> Result<Client, EmbeddingError> {
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        // No proxy and no redirects: captured text must only reach the
        // configured server.
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(self.client.get_or_init(|| client).clone())
    }

    /// Runs `job` on a plain thread, because the blocking HTTP client panics
    /// when built or used inside an async runtime.
    fn on_own_thread<T: Send>(
        &self,
        job: impl FnOnce(&Client) -> Result<T, EmbeddingError> + Send,
    ) -> Result<T, EmbeddingError> {
        thread::scope(|scope| {
            thread::Builder::new()
                .name("echoclip-ollama".into())
                .spawn_scoped(scope, || job(&self.client()?))?
                .join()
                .map_err(|_| EmbeddingError::ThreadPanicked)?
        })
    }

    fn installed_models(&self) -> Result<Vec<String>, EmbeddingError> {
        self.on_own_thread(|client| {
            let response = client
                .get(format!("{}/api/tags", self.base_url))
                .timeout(HEALTH_TIMEOUT)
                .send()?;
            if !response.status().is_success() {
                return Err(EmbeddingError::Status(response.status().as_u16()));
            }
            let tags: TagsResponse = response.json()?;
            Ok(tags.models.into_iter().map(|m| m.name).collect())
        })
    }

    /// Ollama lists an untagged model as `name:latest`.
    fn is_configured_model(&self, installed: &str) -> bool {
        installed == self.model
            || (!self.model.contains(':')
                && installed.strip_suffix(":latest") == Some(self.model.as_str()))
    }
}

impl EmbeddingProvider for OllamaProvider {
    fn name(&self) -> &str {
        "ollama"
    }

    fn model_id(&self) -> &str {
        &self.model
    }

    /// Zero until the first successful request, for models other than the default.
    fn dimensions(&self) -> usize {
        self.dimensions.load(Ordering::Relaxed)
    }

    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        let mut vector = self.on_own_thread(|client| {
            let response = client
                .post(format!("{}/api/embed", self.base_url))
                .timeout(EMBED_TIMEOUT)
                .json(&EmbedRequest {
                    model: &self.model,
                    input: text,
                })
                .send()?;
            if !response.status().is_success() {
                return Err(EmbeddingError::Status(response.status().as_u16()));
            }
            let body: EmbedResponse = response.json()?;
            body.embeddings
                .into_iter()
                .next()
                .ok_or(EmbeddingError::InvalidResponse("no embedding returned"))
        })?;
        if vector.is_empty() || !vector.iter().all(|x| x.is_finite()) {
            return Err(EmbeddingError::InvalidResponse(
                "empty or non-finite vector",
            ));
        }
        l2_normalize(&mut vector);
        self.dimensions.store(vector.len(), Ordering::Relaxed);
        Ok(vector)
    }

    fn health_check(&self) -> ProviderStatus {
        let (available, detail) = match self.installed_models() {
            Ok(models) if models.iter().any(|m| self.is_configured_model(m)) => (
                true,
                format!("Ollama reachable, model '{}' installed", self.model),
            ),
            Ok(_) => (
                false,
                format!("Ollama reachable, model '{}' not pulled", self.model),
            ),
            Err(error) => (false, format!("Ollama unavailable: {error}")),
        };
        ProviderStatus {
            provider: self.name().to_owned(),
            model: self.model.clone(),
            dimensions: self.dimensions(),
            available,
            detail,
        }
    }
}

/// FNV-1a with a final avalanche step. Written out because stored vectors need a
/// hash that never changes between Rust releases.
fn feature_hash(namespace: u8, feature: &[char]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut feed = |byte: u8| hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    feed(namespace);
    let mut buffer = [0; 4];
    for c in feature {
        c.encode_utf8(&mut buffer).bytes().for_each(&mut feed);
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^ (hash >> 33)
}

/// Adds `weight` to the feature's bucket, with a hash-derived sign so that
/// collisions cancel out on average.
fn add_feature(vector: &mut [f32], namespace: u8, feature: &[char], weight: f32) {
    let hash = feature_hash(namespace, feature);
    let index = (hash % vector.len() as u64) as usize;
    vector[index] += if hash >> 63 == 0 { weight } else { -weight };
}

/// Offline, deterministic embeddings from hashed words and character n-grams.
///
/// Accents and case are ignored, and the n-grams tolerate typos. It measures
/// shared spelling, not meaning.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalNgramProvider;

impl EmbeddingProvider for LocalNgramProvider {
    fn name(&self) -> &str {
        "local-ngram"
    }

    fn model_id(&self) -> &str {
        LOCAL_NGRAM_MODEL
    }

    fn dimensions(&self) -> usize {
        LOCAL_NGRAM_DIMENSIONS
    }

    /// Text without letters or digits yields the zero vector, which matches
    /// nothing.
    fn embed(&self, text: &str) -> Result<Vec<f32>, EmbeddingError> {
        let mut vector = vec![0.0; LOCAL_NGRAM_DIMENSIONS];
        let folded = fold(text);
        for word in folded
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
        {
            // The markers distinguish prefixes and suffixes from inner grams.
            let marked: Vec<char> = std::iter::once('<')
                .chain(word.chars())
                .chain(std::iter::once('>'))
                .collect();
            add_feature(&mut vector, b'w', &marked, WORD_WEIGHT);
            for size in [3, 4] {
                for gram in marked.windows(size) {
                    add_feature(&mut vector, b'g', gram, GRAM_WEIGHT);
                }
            }
        }
        l2_normalize(&mut vector);
        Ok(vector)
    }

    fn health_check(&self) -> ProviderStatus {
        ProviderStatus {
            provider: self.name().to_owned(),
            model: LOCAL_NGRAM_MODEL.to_owned(),
            dimensions: LOCAL_NGRAM_DIMENSIONS,
            available: true,
            detail: "Built in, works offline".to_owned(),
        }
    }
}

/// The text of an item that gets embedded.
pub(crate) fn embedding_text(item: &Item) -> String {
    [item.content_text.as_deref(), item.ocr_text.as_deref()]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

type SharedProvider = Arc<RwLock<Option<Arc<dyn EmbeddingProvider>>>>;

struct Job {
    item_id: String,
    text: String,
}

fn current(provider: &SharedProvider) -> Option<Arc<dyn EmbeddingProvider>> {
    provider
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Embeds and stores one item. `provider` is a snapshot, so the vector and the
/// model id stay consistent even if the provider is swapped meanwhile.
fn store_embedding(
    db: &Database,
    provider: &dyn EmbeddingProvider,
    item_id: &str,
    text: &str,
) -> Result<bool, EmbeddingError> {
    let vector = provider.embed(text)?;
    match db.update_embedding(item_id, &vector, provider.model_id()) {
        Ok(()) => Ok(true),
        // Deleted while we were embedding it.
        Err(DbError::NotFound) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn run_worker(db: &Database, provider: &SharedProvider, jobs: Receiver<Job>, stop: &AtomicBool) {
    for job in jobs {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Some(active) = current(provider) else {
            continue;
        };
        if let Err(error) = store_embedding(db, active.as_ref(), &job.item_id, &job.text) {
            // The item stays pending and `reindex_pending` retries it.
            eprintln!("echoclip: embedding failed: {error}");
        }
    }
}

/// Computes embeddings on a background thread, so that capture never waits.
pub struct EmbeddingWorker {
    db: Arc<Database>,
    provider: SharedProvider,
    sender: Option<SyncSender<Job>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl EmbeddingWorker {
    /// Starts the worker. Without a provider, search stays lexical.
    pub fn new(
        db: Arc<Database>,
        provider: Option<Arc<dyn EmbeddingProvider>>,
    ) -> Result<Self, EmbeddingError> {
        let provider: SharedProvider = Arc::new(RwLock::new(provider));
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let thread = thread::Builder::new()
            .name("echoclip-embeddings".into())
            .spawn({
                let (db, provider, stop) = (db.clone(), provider.clone(), stop.clone());
                move || run_worker(&db, &provider, receiver, &stop)
            })?;
        Ok(Self {
            db,
            provider,
            sender: Some(sender),
            stop,
            thread: Some(thread),
        })
    }

    /// Queues an item without blocking. Returns `false` if it was not queued,
    /// in which case [`Self::reindex_pending`] picks it up later.
    pub fn enqueue(&self, item_id: String, text: String) -> bool {
        self.sender
            .as_ref()
            .is_some_and(|sender| sender.try_send(Job { item_id, text }).is_ok())
    }

    pub fn set_provider(&self, provider: Option<Arc<dyn EmbeddingProvider>>) {
        *self
            .provider
            .write()
            .unwrap_or_else(PoisonError::into_inner) = provider;
    }

    pub fn active_provider(&self) -> Option<Arc<dyn EmbeddingProvider>> {
        current(&self.provider)
    }

    /// Embeds up to `batch_size` items lacking a vector from the active model,
    /// on the calling thread. Returns how many were updated, or the first error
    /// if none could be.
    pub fn reindex_pending(&self, batch_size: usize) -> Result<usize, EmbeddingError> {
        let Some(provider) = self.active_provider() else {
            return Ok(0);
        };
        let pending = self
            .db
            .get_items_pending_embedding(provider.model_id(), batch_size)?;
        let mut updated = 0;
        let mut first_error = None;
        for item in pending {
            match store_embedding(
                &self.db,
                provider.as_ref(),
                &item.id,
                &embedding_text(&item),
            ) {
                Ok(stored) => updated += usize::from(stored),
                Err(error) => {
                    // An unreachable server would fail every remaining item
                    // too. Other failures, such as a timeout, may be specific
                    // to this item and must not starve the older ones.
                    let unreachable =
                        matches!(&error, EmbeddingError::Http(http) if http.is_connect());
                    first_error.get_or_insert(error);
                    if unreachable {
                        break;
                    }
                }
            }
        }
        match first_error {
            Some(error) if updated == 0 => Err(error),
            _ => Ok(updated),
        }
    }
}

impl Drop for EmbeddingWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Closing the channel wakes the thread; this must precede the join.
        self.sender = None;
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                eprintln!("echoclip: embedding worker panicked");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::Instant;

    use super::*;
    use crate::db::{dot_product, sha256_hex, ItemKind, NewItem};

    fn local(text: &str) -> Vec<f32> {
        LocalNgramProvider.embed(text).expect("embed")
    }

    fn norm(vector: &[f32]) -> f32 {
        dot_product(vector, vector).sqrt()
    }

    #[test]
    fn local_vectors_are_normalized_and_deterministic() {
        let vector = local("Configuração do servidor");
        assert_eq!(vector.len(), LOCAL_NGRAM_DIMENSIONS);
        assert!((norm(&vector) - 1.0).abs() < 1e-5);
        assert_eq!(vector, local("Configuração do servidor"));
        assert_eq!(vector, local("CONFIGURACAO DO SERVIDOR"));
    }

    #[test]
    fn local_embeddings_tolerate_typos() {
        let query = local("configuracao servidor");
        let typo = dot_product(&query, &local("configuração servdor"));
        let unrelated = dot_product(&query, &local("receita bolo chocolate"));
        assert!(typo > 0.6, "{typo}");
        assert!(unrelated < 0.15, "{unrelated}");
    }

    #[test]
    fn text_without_features_is_a_zero_vector() {
        for text in ["", "   \n", "?!—"] {
            let vector = local(text);
            assert_eq!(vector.len(), LOCAL_NGRAM_DIMENSIONS);
            assert!(vector.iter().all(|x| *x == 0.0), "{text:?}");
        }
    }

    /// Serves one canned JSON response per request on a free local port.
    fn serve(responses: Vec<&'static str>) -> (String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let server = thread::spawn(move || {
            responses
                .into_iter()
                .map(|body| {
                    let (stream, _) = listener.accept().expect("accept");
                    let mut reader = BufReader::new(stream);
                    let mut request = String::new();
                    let mut length = 0;
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).expect("header");
                        if let Some(value) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            length = value.trim().parse().expect("length");
                        }
                        request.push_str(&line);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    let mut payload = vec![0; length];
                    reader.read_exact(&mut payload).expect("body");
                    request.push_str(&String::from_utf8_lossy(&payload));
                    write!(
                        reader.get_mut(),
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .expect("respond");
                    request
                })
                .collect()
        });
        (url, server)
    }

    #[test]
    fn ollama_embeds_and_reports_health() {
        let (url, server) = serve(vec![
            r#"{"embeddings":[[3.0,4.0]]}"#,
            r#"{"models":[{"name":"nomic-embed-text:latest"}]}"#,
            r#"{"models":[{"name":"llama3:latest"}]}"#,
            r#"{"embeddings":[]}"#,
        ]);
        let provider = OllamaProvider::new(format!("{url}/"), DEFAULT_OLLAMA_MODEL);
        assert_eq!(provider.embed("olá").expect("embed"), [0.6, 0.8]);
        assert_eq!(provider.dimensions(), 2);
        assert!(provider.health_check().available);
        let missing = provider.health_check();
        assert!(!missing.available);
        assert_eq!(
            missing.detail,
            "Ollama reachable, model 'nomic-embed-text' not pulled"
        );
        assert!(matches!(
            provider.embed("x"),
            Err(EmbeddingError::InvalidResponse(_))
        ));
        let requests = server.join().expect("server");
        assert!(requests[0].starts_with("POST /api/embed "));
        assert!(requests[0].ends_with(r#"{"model":"nomic-embed-text","input":"olá"}"#));
        assert!(requests[1].starts_with("GET /api/tags "));
    }

    /// A URL on which nothing is listening.
    fn closed_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        format!("http://{}", listener.local_addr().expect("address"))
    }

    #[test]
    fn unreachable_ollama_fails_without_panicking() {
        let provider = OllamaProvider::new(closed_url(), DEFAULT_OLLAMA_MODEL);
        assert!(matches!(
            provider.embed("text"),
            Err(EmbeddingError::Http(_))
        ));
        let status = provider.health_check();
        assert!(!status.available);
        assert!(status.detail.starts_with("Ollama unavailable"));
    }

    #[tokio::test]
    async fn ollama_is_safe_to_call_inside_an_async_runtime() {
        let provider = OllamaProvider::new(closed_url(), DEFAULT_OLLAMA_MODEL);
        assert!(provider.embed("text").is_err());
        assert!(!provider.health_check().available);
        drop(provider);
    }

    fn add(db: &Database, text: &str) -> String {
        db.insert_item(NewItem {
            content_text: Some(text.to_owned()),
            ..NewItem::new(ItemKind::Text, sha256_hex(text.as_bytes()))
        })
        .expect("insert")
        .id
    }

    fn embedding_model(db: &Database, id: &str) -> Option<String> {
        db.get_item_by_id(id)
            .expect("get")
            .expect("item")
            .embedding_model
    }

    #[test]
    fn worker_embeds_queued_items_and_reindexes_the_rest() {
        let db = Arc::new(Database::open_in_memory().expect("open"));
        let queued = add(&db, "queued note");
        let missed = add(&db, "missed note");
        let worker =
            EmbeddingWorker::new(db.clone(), Some(Arc::new(LocalNgramProvider))).expect("worker");

        assert!(worker.enqueue("deleted".into(), "gone".into()));
        assert!(worker.enqueue(queued.clone(), "queued note".into()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while embedding_model(&db, &queued).is_none() {
            assert!(Instant::now() < deadline, "worker did not finish");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(embedding_model(&db, &missed), None);

        assert_eq!(worker.reindex_pending(10).expect("reindex"), 1);
        assert_eq!(
            embedding_model(&db, &missed).as_deref(),
            Some(LOCAL_NGRAM_MODEL)
        );
        assert_eq!(worker.reindex_pending(10).expect("reindex"), 0);
    }

    #[test]
    fn worker_provider_can_be_swapped() {
        let db = Arc::new(Database::open_in_memory().expect("open"));
        let id = add(&db, "note");
        let worker = EmbeddingWorker::new(db.clone(), None).expect("worker");
        assert!(worker.active_provider().is_none());
        assert_eq!(worker.reindex_pending(10).expect("lexical only"), 0);

        let offline = OllamaProvider::new(closed_url(), DEFAULT_OLLAMA_MODEL);
        worker.set_provider(Some(Arc::new(offline)));
        assert!(worker.reindex_pending(10).is_err());

        worker.set_provider(Some(Arc::new(LocalNgramProvider)));
        assert_eq!(worker.reindex_pending(10).expect("reindex"), 1);
        assert!(embedding_model(&db, &id).is_some());
    }
}
