//! QA suite: hybrid search at 5,000 items and adversarial privacy scenarios.
//!
//! Everything is deterministic and uses file-backed databases in WAL mode.
//! For the real performance numbers, run it optimized:
//!
//! ```text
//! cargo test -p echoclip-core --test qa_benchmark --release -- --nocapture
//! ```

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use echoclip_core::db::sha256_hex;
use echoclip_core::{
    BlockReason, CaptureConfig, CaptureController, Database, EmbeddingProvider, EmbeddingWorker,
    IngestOutcome, ItemKind, KindCounts, LocalNgramProvider, NewItem, PrivacyFirewall,
    SearchFilters,
};
use rusqlite::Connection;
use tempfile::TempDir;

const BENCHMARK_ITEMS: usize = 5_000;
const SEARCH_LIMIT: usize = 20;
/// How deep the expected topic must appear for a query to count as relevant.
const RELEVANCE_DEPTH: usize = 5;
/// Bound on the p95 search latency. Release builds enforce the product target;
/// the debug bound only catches gross regressions.
const P95_LIMIT_MS: f64 = if cfg!(debug_assertions) { 250.0 } else { 30.0 };

/// A subject shared by a slice of the corpus, and the query that must find it.
struct Topic {
    kind: ItemKind,
    text: &'static str,
    query: &'static str,
}

const fn topic(kind: ItemKind, text: &'static str, query: &'static str) -> Topic {
    Topic { kind, text, query }
}

const TOPICS: [Topic; 30] = {
    use ItemKind::{Code, Image, Link, Text};
    [
        // Portuguese, with and without accents.
        topic(
            Text,
            "Configuração do banco PostgreSQL com replicação síncrona",
            "configuração replicação síncrona",
        ),
        topic(
            Text,
            "Reunião de planejamento sobre autenticação biométrica",
            "reunião autenticação biométrica",
        ),
        topic(
            Text,
            "Instruções de instalação do certificado digital no servidor",
            "instalação certificado digital",
        ),
        topic(
            Image,
            "Relatório de cobrança: faturas pendentes e conciliação bancária",
            "conciliação bancária faturas",
        ),
        topic(
            Text,
            "Anotações sobre migração da aplicação para contêineres",
            "migracao conteineres",
        ),
        topic(
            Text,
            "Correção do vazamento de memória no serviço de notificações",
            "vazamento de memória notificações",
        ),
        topic(
            Text,
            "Política de férias e aprovação pelo gestor de operações",
            "politica de ferias aprovacao",
        ),
        topic(
            Image,
            "Erro: tempo limite excedido ao consultar a API de pagamentos",
            "tempo limite excedido pagamentos",
        ),
        topic(
            Image,
            "Painel de vendas: receita mensal por região Sudeste e Nordeste",
            "receita mensal região",
        ),
        // English.
        topic(
            Text,
            "Quarterly roadmap for the observability dashboard and alert routing",
            "observability alert routing",
        ),
        topic(
            Image,
            "Load balancer health check failing after the latest deployment",
            "load balancer health check",
        ),
        topic(
            Text,
            "Retry with exponential backoff when the upstream gateway throttles",
            "exponential backoff upstream",
        ),
        topic(
            Text,
            "Design review: event sourcing for the inventory warehouse",
            "event sourcing inventory",
        ),
        topic(
            Text,
            "Feature flags rollout checklist for the mobile onboarding flow",
            "rollout checklist onboarding",
        ),
        // Code snippets.
        topic(
            Code,
            "fn reciprocal_rank_fusion(scores: &[f32]) -> f32 { scores.iter().sum() }",
            "fn reciprocal_rank_fusion",
        ),
        topic(
            Code,
            "const useDebouncedValue = (value: string, delay: number) => useState(value);",
            "useDebouncedValue delay",
        ),
        topic(
            Code,
            "SELECT customer_id, SUM(total) FROM invoices GROUP BY customer_id;",
            "SELECT SUM(total) FROM invoices",
        ),
        topic(
            Code,
            "def normalize_rows(matrix): return matrix / numpy.linalg.norm(matrix)",
            "numpy.linalg.norm(matrix)",
        ),
        topic(
            Code,
            "docker compose up --build --detach --remove-orphans",
            "docker compose --remove-orphans",
        ),
        topic(
            Code,
            "impl Drop for ConnectionPool { fn drop(&mut self) { self.shutdown(); } }",
            "impl Drop for ConnectionPool",
        ),
        topic(
            Code,
            "git rebase --onto main feature/payment-refactor HEAD",
            "git rebase --onto",
        ),
        // Links.
        topic(
            Link,
            "https://docs.rs/rusqlite/latest/rusqlite/struct.Connection.html",
            "rusqlite struct Connection",
        ),
        topic(
            Link,
            "https://v2.tauri.app/plugin/global-shortcut/",
            "tauri global shortcut",
        ),
        topic(
            Link,
            "https://www.sqlite.org/fts5.html#the_unicode61_tokenizer",
            "sqlite fts5 tokenizer",
        ),
        // Partial words.
        topic(
            Text,
            "Documentação da criptografia de ponta a ponta do aplicativo",
            "criptog ponta",
        ),
        topic(
            Text,
            "Kubernetes ingress controller TLS termination settings",
            "ingre termin",
        ),
        // Typos: no full-text hit is possible, so only the vectors can match.
        topic(
            Text,
            "Webhook signature verification using HMAC timestamps",
            "webhok signatre verifcation",
        ),
        topic(
            Text,
            "Agendamento de backup incremental durante a madrugada",
            "agendamnto bakup incremntal",
        ),
        topic(
            Text,
            "Garbage collector tuning reduces latency spikes in production",
            "garbge colector tunning",
        ),
        topic(
            Text,
            "Compilação cruzada do binário para distribuições Linux",
            "compilasao cruzda binario",
        ),
    ]
};

/// Varies the items within a topic.
const CONTEXTS: [&str; 16] = [
    "revisado pela equipe Atlas",
    "follow-up for team Orion",
    "anotado na sexta",
    "shared in standup",
    "ambiente de homologação",
    "staging environment",
    "prioridade alta",
    "low priority",
    "cliente Aurora",
    "customer Borealis",
    "versão candidata",
    "release candidate",
    "pendente de teste",
    "needs measurements",
    "arquivado para consulta",
    "draft notes",
];

fn corpus_item(index: usize) -> (NewItem, String) {
    let topic = &TOPICS[index % TOPICS.len()];
    let context = CONTEXTS[(index / TOPICS.len()) % CONTEXTS.len()];
    // The index makes every text unique, so nothing is deduplicated.
    let text = match topic.kind {
        ItemKind::Link => format!("{}?ref={index}", topic.text),
        ItemKind::Code => format!("{} // {context} {index}", topic.text),
        ItemKind::Text | ItemKind::Image => format!("{} — {context} #{index}", topic.text),
    };
    let mut item = NewItem {
        // Capture order, as in real use.
        created_at: Some(1_700_000_000_000 + index as i64 * 1_000),
        source_app: Some("Code".to_owned()),
        ..NewItem::new(topic.kind, sha256_hex(text.as_bytes()))
    };
    if topic.kind == ItemKind::Image {
        item.ocr_text = Some(text.clone());
        item.image_path = Some(format!("images/{index}.png"));
    } else {
        item.content_text = Some(text.clone());
    }
    (item, text)
}

/// Nearest-rank percentile of an ascending, non-empty slice.
fn percentile(sorted: &[f64], percent: usize) -> f64 {
    sorted[(sorted.len() * percent).div_ceil(100).saturating_sub(1)]
}

#[test]
fn benchmark_5000_items_hybrid_search() {
    let dir = TempDir::new().expect("tempdir");
    let db = Database::open(dir.path().join("bench.db")).expect("open");
    let embedder = LocalNgramProvider;

    let setup = Instant::now();
    let mut topic_of = HashMap::with_capacity(BENCHMARK_ITEMS);
    let mut expected_kinds = KindCounts::default();
    for index in 0..BENCHMARK_ITEMS {
        let (item, text) = corpus_item(index);
        match item.kind {
            ItemKind::Text => expected_kinds.text += 1,
            ItemKind::Code => expected_kinds.code += 1,
            ItemKind::Link => expected_kinds.link += 1,
            ItemKind::Image => expected_kinds.image += 1,
        }
        let outcome = db.insert_item(item).expect("insert");
        assert!(!outcome.deduplicated, "item {index} was deduplicated");
        let vector = embedder.embed(&text).expect("embed");
        assert_eq!(vector.len(), 384);
        db.update_embedding(&outcome.id, &vector, embedder.model_id())
            .expect("store embedding");
        topic_of.insert(outcome.id, index % TOPICS.len());
    }
    let setup_seconds = setup.elapsed().as_secs_f64();

    let stats = db.get_stats().expect("stats");
    assert_eq!(stats.total_items, BENCHMARK_ITEMS as u64);
    assert_eq!(stats.items_with_embeddings, BENCHMARK_ITEMS as u64);
    assert_eq!(stats.counts_by_kind, expected_kinds);
    assert!(
        expected_kinds.text > 0
            && expected_kinds.code > 0
            && expected_kinds.link > 0
            && expected_kinds.image > 0
    );
    let journal_mode: String = Connection::open(dir.path().join("bench.db"))
        .expect("inspect")
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal mode");
    assert_eq!(journal_mode, "wal");

    let filters = SearchFilters::default();
    let mut latencies = Vec::with_capacity(TOPICS.len());
    let mut min_results = usize::MAX;
    let mut irrelevant = Vec::new();
    for (expected, topic) in TOPICS.iter().enumerate() {
        let vector = embedder.embed(topic.query).expect("embed query");
        let started = Instant::now();
        let results = db
            .hybrid_search(topic.query, Some(&vector), &filters, SEARCH_LIMIT)
            .expect("search");
        latencies.push(started.elapsed().as_secs_f64() * 1_000.0);

        min_results = min_results.min(results.len());
        if !results
            .iter()
            .take(RELEVANCE_DEPTH)
            .any(|result| topic_of.get(&result.item.id) == Some(&expected))
        {
            irrelevant.push(topic.query);
        }
    }

    let average = latencies.iter().sum::<f64>() / latencies.len() as f64;
    latencies.sort_by(f64::total_cmp);
    let (p50, p95) = (percentile(&latencies, 50), percentile(&latencies, 95));
    let max = latencies[latencies.len() - 1];
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!("--- EchoClip hybrid search benchmark ({profile}) ---");
    println!("total_items     : {}", stats.total_items);
    println!("queries         : {}", latencies.len());
    println!("min_results     : {min_results}");
    println!(
        "db_size_bytes   : {} ({:.2} MB)",
        stats.db_size_bytes,
        stats.db_size_bytes as f64 / (1024.0 * 1024.0)
    );
    println!("setup_seconds   : {setup_seconds:.2}");
    println!("avg_latency_ms  : {average:.2}");
    println!("p50_latency_ms  : {p50:.2}");
    println!("p95_latency_ms  : {p95:.2}");
    println!("max_latency_ms  : {max:.2}");

    assert!(min_results > 0, "a query returned nothing");
    assert!(
        irrelevant.is_empty(),
        "expected topic missing from the top {RELEVANCE_DEPTH}: {irrelevant:?}"
    );
    assert!(
        p95 < P95_LIMIT_MS,
        "p95 of {p95:.2} ms exceeds the {profile} limit of {P95_LIMIT_MS} ms"
    );
}

/// One hostile capture and what must happen to it.
struct Scenario {
    name: &'static str,
    text: String,
    app: &'static str,
    title: &'static str,
    reason: BlockReason,
    /// Fragments that must never reach the disk, besides the whole text.
    needles: Vec<String>,
}

/// A secret pasted in an ordinary editor, so only its content can block it.
fn secret(
    name: &'static str,
    reason: BlockReason,
    text: impl Into<String>,
    needles: &[&str],
) -> Scenario {
    Scenario {
        name,
        text: text.into(),
        app: "Code",
        title: "notes.md",
        reason,
        needles: needles.iter().map(|needle| (*needle).to_owned()).collect(),
    }
}

/// Harmless text that must be blocked because of where it was copied.
fn blocked_context(
    name: &'static str,
    app: &'static str,
    title: &'static str,
    entry: &str,
    text: &str,
) -> Scenario {
    Scenario {
        name,
        text: text.to_owned(),
        app,
        title,
        reason: BlockReason::BlockedApp(entry.to_owned()),
        needles: Vec::new(),
    }
}

/// Fake secrets are assembled at compile time so repository scanners ignore them.
fn scenarios() -> Vec<Scenario> {
    use BlockReason::{
        AwsAccessKey, ConnectionStringWithPassword, CreditCard, GitHubToken, HighEntropySecret,
        JwtToken, OpenAiApiKey, PemPrivateKey,
    };

    const OPENAI: &str = concat!("sk-", "T3stK3yAbCdEfGhIjKlMnOpQrStUvWx");
    const OPENAI_PROJECT: &str = concat!("sk-", "proj-Qw3r_Ty7u-Io9pAs2dFg4hJk6lZx8c");
    const GITHUB: &str = concat!("ghp", "_R4nd0mClassicT0kenAbCdEfGhIjKlMnOpQr");
    const GITHUB_PAT: &str = concat!("github", "_pat_11AAAAAAA0FineGrained_zYxWvUtSrQpOnMlKj");
    const AWS: &str = concat!("AKIA", "IOSFODNN7EXAMPLE");
    const AWS_STS: &str = concat!("ASIA", "Y34FZKBOKMUTVV7A");
    const JWT: &str = concat!(
        "eyJ",
        "hbGciOiJIUzI1NiJ9.",
        "eyJ",
        "zdWIiOiI5ODc2NTQzMjEwIn0.SflKxwRJSMeKKF2QT4fwpM"
    );
    const RSA_BODY: &str = "MIIEowIBAAKCAQEA0Z3VS5JJcds3xfnygaYvaRsaBody";
    const SSH_BODY: &str = "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ";
    const PG_PASSWORD: &str = "Pg-S3nha!F0rte";
    const MONGO_PASSWORD: &str = "M0ngo-Tr0ub4dor";
    const REDIS_PASSWORD: &str = "r3dis-Cach3-Pass";
    const API_TOKEN: &str = concat!("Zx81Kq0PmT5v", "Rb2NcY6hLs9D");
    const PASSWORD: &str = concat!("q9T+Xv3LmZ8/Rk2Wd7Hs", "5NpYc4Bg6JfA1uE=");

    vec![
        secret("OpenAI legacy key", OpenAiApiKey, OPENAI, &[]),
        secret(
            "OpenAI project key",
            OpenAiApiKey,
            format!("OPENAI_API_KEY={OPENAI_PROJECT}"),
            &[OPENAI_PROJECT],
        ),
        secret("GitHub classic PAT", GitHubToken, GITHUB, &[]),
        secret(
            "GitHub fine-grained PAT",
            GitHubToken,
            format!("gh auth login --with-token {GITHUB_PAT}"),
            &[GITHUB_PAT],
        ),
        secret(
            "AWS access key",
            AwsAccessKey,
            format!("aws_access_key_id = {AWS}"),
            &[AWS],
        ),
        secret("AWS STS temporary key", AwsAccessKey, AWS_STS, &[]),
        secret(
            "JWT",
            JwtToken,
            format!("Authorization: Bearer {JWT}"),
            &[JWT],
        ),
        secret(
            "RSA PEM private key",
            PemPrivateKey,
            format!(
                "-----BEGIN RSA {k}-----\n{RSA_BODY}\n-----END RSA {k}-----",
                k = "PRIVATE KEY"
            ),
            &[RSA_BODY],
        ),
        secret(
            "OpenSSH PEM private key",
            PemPrivateKey,
            format!(
                "-----BEGIN OPENSSH {k}-----\n{SSH_BODY}\n-----END OPENSSH {k}-----",
                k = "PRIVATE KEY"
            ),
            &[SSH_BODY],
        ),
        secret(
            "PostgreSQL connection string",
            ConnectionStringWithPassword,
            format!("postgresql://app_user:{PG_PASSWORD}@db.internal:5432/prod"),
            &[PG_PASSWORD],
        ),
        secret(
            "MongoDB SRV connection string",
            ConnectionStringWithPassword,
            format!("mongodb+srv://admin:{MONGO_PASSWORD}@cluster0.example.mongodb.net/shop"),
            &[MONGO_PASSWORD],
        ),
        secret(
            "Redis connection string without username",
            ConnectionStringWithPassword,
            format!("redis://:{REDIS_PASSWORD}@cache.internal:6379/0"),
            &[REDIS_PASSWORD],
        ),
        secret(
            "Visa card with spaces",
            CreditCard,
            "Cartão: 4111 1111 1111 1111 validade 12/29",
            &["4111 1111 1111 1111", "4111111111111111"],
        ),
        secret(
            "Mastercard with hyphens",
            CreditCard,
            "5555-5555-5555-4444",
            &["5555555555554444"],
        ),
        secret(
            "compact Amex card",
            CreditCard,
            "amex 378282246310005",
            &["378282246310005"],
        ),
        secret(
            "token in a config snippet",
            HighEntropySecret,
            format!("[service]\nretries = 3\napi_token = \"{API_TOKEN}\"\n"),
            &[API_TOKEN],
        ),
        secret(
            "base64-like password",
            HighEntropySecret,
            format!("Nova senha: {PASSWORD}"),
            &[PASSWORD],
        ),
        blocked_context(
            "clean text from Bitwarden",
            "Bitwarden",
            "Meu cofre",
            "Bitwarden",
            "Anotação tranquila guardada no cofre",
        ),
        blocked_context(
            "clean text from an incognito window",
            "chrome.exe",
            "Google Chrome - Incognito",
            "Incognito",
            "Receita de pão de queijo mineiro",
        ),
        blocked_context(
            "clean text from a Portuguese private window",
            "msedge.exe",
            "Microsoft Edge - Navegação anônima",
            "Navegação anônima",
            "Horário do cinema no sábado à noite",
        ),
    ]
}

/// Moves the whole WAL into the database file and empties it.
fn checkpoint(db_path: &Path) {
    let busy: i64 = Connection::open(db_path)
        .expect("open for checkpoint")
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .expect("checkpoint");
    assert_eq!(busy, 0, "the checkpoint was blocked");
}

/// The database file and its WAL. The `-shm` index holds no content and may be
/// locked while connections are open.
fn database_bytes(db_path: &Path) -> Vec<u8> {
    let mut bytes = std::fs::read(db_path).expect("read database");
    let mut wal = db_path.as_os_str().to_owned();
    wal.push("-wal");
    match std::fs::read(wal) {
        Ok(wal) => bytes.extend(wal),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "read WAL"),
    }
    bytes
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// Names the scenario only: a failure must not print the secret it found.
fn assert_no_leaks(bytes: &[u8], scenarios: &[Scenario]) {
    for scenario in scenarios {
        for needle in std::iter::once(&scenario.text).chain(&scenario.needles) {
            assert!(!contains(bytes, needle), "leaked: {}", scenario.name);
        }
    }
}

#[test]
fn adversarial_privacy_20_scenarios_zero_leaks() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("privacy.db");
    let db = Arc::new(Database::open(&db_path).expect("open"));
    let firewall = Arc::new(PrivacyFirewall::default_firewall());
    let worker =
        EmbeddingWorker::new(db.clone(), Some(Arc::new(LocalNgramProvider))).expect("worker");
    let capture = CaptureController::new(
        db.clone(),
        firewall.clone(),
        Arc::new(worker),
        dir.path().join("images"),
        CaptureConfig {
            screenshot_dirs: Vec::new(),
            ..CaptureConfig::default()
        },
    );

    let scenarios = scenarios();
    assert_eq!(scenarios.len(), 20);
    for scenario in &scenarios {
        let outcome = capture
            .ingest_text(&scenario.text, Some(scenario.app), Some(scenario.title))
            .expect("ingest");
        assert_eq!(
            outcome,
            IngestOutcome::Blocked(scenario.reason.clone()),
            "{}",
            scenario.name
        );
    }
    assert_eq!(db.get_stats().expect("stats").total_items, 0);
    assert_eq!(firewall.blocked_count(), 20);
    checkpoint(&db_path);
    assert_no_leaks(&database_bytes(&db_path), &scenarios);

    let legitimate = [
        "A configuração do coração da aplicação não exige ação imediata.",
        "Remember to update the deployment checklist before Friday.",
        "fn main() {\n    println!(\"olá, mundo\");\n}",
        "https://github.com/rust-lang/rust/issues/12345",
        "550e8400-e29b-41d4-a716-446655440000",
    ];
    for text in legitimate {
        let outcome = capture
            .ingest_text(text, Some("Code"), Some("notes.md"))
            .expect("ingest");
        assert!(
            matches!(
                outcome,
                IngestOutcome::Stored {
                    deduplicated: false,
                    ..
                }
            ),
            "not stored: {text}"
        );
    }
    assert_eq!(db.get_stats().expect("stats").total_items, 5);
    assert_eq!(firewall.blocked_count(), 20);

    checkpoint(&db_path);
    let bytes = database_bytes(&db_path);
    // Positive control: the scan does find content that was stored.
    for text in legitimate {
        assert!(contains(&bytes, text), "the scan missed: {text}");
    }
    assert_no_leaks(&bytes, &scenarios);

    // With every connection closed, no file left behind may hold a secret.
    drop(capture);
    drop(db);
    let mut directories = vec![dir.path().to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).expect("list") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                directories.push(path);
            } else {
                assert_no_leaks(&std::fs::read(path).expect("read"), &scenarios);
            }
        }
    }
}
