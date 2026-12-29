//! End-to-end test of `echoclip --mcp`: the real binary, real pipes and a real
//! database file.
//!
//! Only the core library is used here. Linking the Tauri library into a test
//! executable is not needed, since the server runs in the child process.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use echoclip_core::db::sha256_hex;
use echoclip_core::{Database, EmbeddingProvider, ItemKind, LocalNgramProvider, NewItem};
use serde_json::{json, Value};
use tempfile::TempDir;

/// Generous, so that only a real hang fails.
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);
const MINUTE_MS: i64 = 60_000;

const NOTE: &str = "Release checklist: tag the build and publish the notes";
const CODE: &str = "fn parse_frame(input: &[u8]) -> Option<Frame> { None }";
const ACCENTED: &str = "Configuração do coração da aplicação: atenção às exceções";
const RECENT: &str = "Rascunho copiado agora há pouco";

struct Seeded {
    note: String,
    code: String,
    accented: String,
    recent: String,
}

/// Stores one item captured `minutes_ago`, embedded as the app would.
fn seed_item(db: &Database, kind: ItemKind, text: &str, minutes_ago: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after 1970")
        .as_millis() as i64;
    let id = db
        .insert_item(NewItem {
            content_text: Some(text.to_owned()),
            source_app: Some("Code".to_owned()),
            created_at: Some(now - minutes_ago * MINUTE_MS),
            ..NewItem::new(kind, sha256_hex(text.as_bytes()))
        })
        .expect("insert")
        .id;
    let embedder = LocalNgramProvider;
    let vector = embedder.embed(text).expect("embed");
    db.update_embedding(&id, &vector, embedder.model_id())
        .expect("store embedding");
    id
}

/// The database is closed on return, so the server is its only user.
fn seed(path: &Path) -> Seeded {
    let db = Database::open(path).expect("open");
    Seeded {
        note: seed_item(&db, ItemKind::Text, NOTE, 180),
        code: seed_item(&db, ItemKind::Code, CODE, 120),
        accented: seed_item(&db, ItemKind::Text, ACCENTED, 90),
        recent: seed_item(&db, ItemKind::Text, RECENT, 0),
    }
}

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut output = String::new();
        pipe.read_to_string(&mut output).expect("UTF-8 output");
        output
    })
}

/// Sends the messages to the server, closes its input and waits for it to exit.
fn run_server(db_path: &Path, messages: &[Value]) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_echoclip"))
        .arg("--mcp")
        .arg("--db")
        .arg(db_path)
        .env("ECHOCLIP_MCP_ALLOW_PURGE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start echoclip --mcp");
    // Both pipes are read while writing, so neither side can block.
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let mut stdin = child.stdin.take().expect("piped stdin");
    for message in messages {
        writeln!(stdin, "{message}").expect("write request");
    }
    drop(stdin);

    let deadline = Instant::now() + EXIT_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().expect("kill child");
            panic!("the server did not exit after its input closed");
        }
        thread::sleep(Duration::from_millis(20));
    };
    Run {
        status,
        stdout: stdout.join().expect("read stdout"),
        stderr: stderr.join().expect("read stderr"),
    }
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn call(id: u64, tool: &str, arguments: Value) -> Value {
    request(
        id,
        "tools/call",
        json!({ "name": tool, "arguments": arguments }),
    )
}

/// The JSON payload of a successful tool call.
fn payload(response: &Value) -> Value {
    let result = &response["result"];
    assert_eq!(result["isError"], json!(false), "{response}");
    assert_eq!(result["content"][0]["type"], "text", "{response}");
    let text = result["content"][0]["text"].as_str().expect("text content");
    serde_json::from_str(text).expect("JSON payload")
}

fn ids(items: &Value) -> Vec<&str> {
    items
        .as_array()
        .expect("list")
        .iter()
        .map(|item| item["id"].as_str().expect("id"))
        .collect()
}

#[test]
fn mcp_stdio_session_against_the_real_binary() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("e2e.db");
    let seeded = seed(&db_path);

    let messages = [
        request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "e2e", "version": "0" }
            }),
        ),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        request(2, "tools/list", json!({})),
        // No accents, while the stored text has them.
        call(
            3,
            "search_memory",
            json!({ "query": "configuracao coracao excecoes" }),
        ),
        call(4, "get_recent_items", json!({ "limit": 10 })),
        call(5, "get_item_by_id", json!({ "id": seeded.code })),
        call(6, "memory_stats", json!({})),
        call(7, "purge_recent", json!({ "minutes": 15 })),
    ];
    let run = run_server(&db_path, &messages);

    assert!(run.status.success(), "{}: {}", run.status, run.stderr);
    assert_eq!(run.stderr, "", "unexpected diagnostics");

    // Every line of stdout is a JSON-RPC 2.0 response, and nothing else.
    assert!(run.stdout.ends_with('\n'));
    let responses: Vec<Value> = run
        .stdout
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("not JSON ({error}): {line:?}"));
            assert_eq!(value["jsonrpc"], "2.0", "{line}");
            assert!(value.get("result").is_some(), "{line}");
            assert!(value.get("error").is_none(), "{line}");
            value
        })
        .collect();
    // Seven requests and seven answers in order: the notification got none.
    let answered: Vec<Option<u64>> = responses.iter().map(|r| r["id"].as_u64()).collect();
    assert_eq!(answered, (1..=7).map(Some).collect::<Vec<_>>());
    let [initialize, list, search, recent, by_id, stats, purge] = responses.as_slice() else {
        panic!("expected 7 responses");
    };

    let info = &initialize["result"];
    assert_eq!(info["protocolVersion"], "2024-11-05");
    assert_eq!(info["serverInfo"]["name"], "echoclip");
    assert_eq!(info["serverInfo"]["version"], echoclip_core::version());
    assert!(info["capabilities"]["tools"].is_object());

    let tools: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        tools,
        [
            "search_memory",
            "get_recent_items",
            "get_item_by_id",
            "memory_stats",
            "purge_recent"
        ]
    );

    let search = payload(search);
    let best = &search["results"][0];
    assert_eq!(best["id"], seeded.accented.as_str());
    assert_eq!(best["content_text"], ACCENTED);
    assert_eq!(best["match_kind"], "Hybrid");

    let recent = payload(recent);
    assert_eq!(
        ids(&recent["items"]),
        [&seeded.recent, &seeded.accented, &seeded.code, &seeded.note]
    );

    let item = payload(by_id);
    assert_eq!(item["id"], seeded.code.as_str());
    assert_eq!(item["kind"], "code");
    assert_eq!(item["content_text"], CODE);
    assert_eq!(item["source_app"], "Code");
    assert_eq!(item["has_embedding"], json!(true));
    assert_eq!(item["embedding_model"], LocalNgramProvider.model_id());

    let stats = payload(stats);
    assert_eq!(stats["total_items"], 4);
    assert_eq!(stats["items_with_embeddings"], 4);
    assert_eq!(stats["pinned_items"], 0);
    assert_eq!(
        stats["counts_by_kind"],
        json!({ "text": 3, "code": 1, "link": 0, "image": 0 })
    );
    assert_eq!(stats["firewall_blocked_count"], 0);
    assert_eq!(stats["embedding_provider"]["name"], "local-ngram");
    assert!(stats["db_size_bytes"].as_u64().expect("size") > 0);

    assert_eq!(payload(purge), json!({ "deleted_count": 1, "minutes": 15 }));

    // The purge reached the file, and only the recent item is gone.
    let db = Database::open(&db_path).expect("reopen");
    assert_eq!(db.get_item_by_id(&seeded.recent).expect("get"), None);
    for id in [&seeded.note, &seeded.code, &seeded.accented] {
        assert!(db.get_item_by_id(id).expect("get").is_some());
    }
}
