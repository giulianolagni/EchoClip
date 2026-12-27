# CLAUDE.md — EchoClip Engineering Guide

EchoClip is an open-source, intent-driven local semantic memory desktop app for Windows and Linux built with **Tauri v2** (Rust backend + React/TypeScript/Tailwind CSS frontend). It captures clipboard events and screenshots (never continuous screen recording), filters secrets in memory via a Privacy Firewall, extracts text with local OCR, indexes everything in a single SQLite WAL database (`FTS5` + normalized `Vec<f32>` embeddings fused with Reciprocal Rank Fusion), and exposes a local embedded **MCP (Model Context Protocol)** server.

## Repository Architecture

Cargo workspace at repository root (`Cargo.toml`):

- `crates/echoclip-core/` — Pure Rust core library (no Tauri/UI dependency; shared by desktop app, `--mcp` CLI mode, and benchmarks):
  - `src/lib.rs` — Public re-exports and shared types
  - `src/privacy.rs` — In-memory Privacy Firewall (regex secret detectors, Luhn credit card check, Shannon entropy detector, process/window blocklist, atomic session block counter)
  - `src/db.rs` — Single-file SQLite WAL database (`rusqlite` bundled), versioned migrations (`PRAGMA user_version`), `items`, `items_fts` (`FTS5` with `unicode61 remove_diacritics 2`), `settings`, deduplication, `hybrid_search` (BM25 + cosine dot product fused via RRF `1/(60+rank)`), `purge_last_minutes`, `cleanup_expired`
  - `src/embeddings.rs` — Pluggable `EmbeddingProvider` trait, `OllamaProvider`, `LocalNgramProvider` (offline deterministic 384-dim embedder hashing words and character 3/4-grams; measures shared spelling, not meaning), and `EmbeddingWorker` (background thread fed by a queue)
  - `src/ocr.rs` — Local OCR (`Windows.Media.Ocr` via WinRT on Windows, `tesseract` CLI on Linux), 64-bit `dHash`, compressed image storage
  - `src/capture.rs` — Cross-platform clipboard listener (`arboard` + Windows exclusion formats + active window detection), `notify` screenshot folder watcher, item classifier (`link` | `code` | `text` | `image`), pause & anti-loop guard
  - `src/mcp.rs` — Embedded JSON-RPC 2.0 MCP server (stdio for `--mcp`, optional localhost HTTP on `127.0.0.1:47821`); tools: `search_memory`, `get_recent_items`, `get_item_by_id`, `memory_stats`, `purge_recent`
  - `src/paths.rs` — Data directory and database path resolution shared by the app and `--mcp` (`--db`, `--data-dir`, `ECHOCLIP_DB_PATH`, `ECHOCLIP_DATA_DIR`)
  - `tests/qa_benchmark.rs` — Search benchmark and adversarial privacy tests
- `src-tauri/` — Tauri v2 desktop binary (`echoclip`):
  - `src/main.rs` — Checks `--mcp` BEFORE Tauri GUI initialization to run stdio MCP with zero stdout pollution
  - `src/lib.rs` — App setup, IPC command registration, hourly maintenance thread, shutdown
  - `src/commands.rs` — Typed IPC commands
  - `src/settings.rs` — App settings and supported shortcuts
  - `src/shortcut.rs` — Global shortcut registration with fallback (`Alt+Space` / `Ctrl+Shift+V`)
  - `src/state.rs` — `AppState`, background services and reindexing
  - `src/tray.rs` — System tray
  - `src/window.rs` — Spotlight floating window and frontend events
  - `tests/mcp_e2e.rs` — End-to-end MCP test
  - `tauri.conf.json`, `capabilities/default.json`, `icons/`
- `src/` — Minimalist dark-mode React + TypeScript + Tailwind CSS frontend (Spotlight search, split list + inspector, OCR view, Settings drawer), tested with Vitest + `@testing-library/react`.
- `scripts/run-claude.mjs` — Headless Claude Code runner used by the orchestrator (retries after usage limits; state in the git-ignored `.agent/`).
- `.github/workflows/ci.yml` — CI: core tests and Tauri clippy/tests on Windows and Linux; frontend typecheck, tests and build on Linux.

## Hard Engineering Rules

1. **Zero shortcuts:** Never leave `todo!()`, `unimplemented!()`, fake mocks replacing real behavior, or commented-out tests.
2. **Zero compiler/linter warnings:** All Rust code must pass `cargo clippy --workspace --all-targets -- -D warnings`. All TypeScript must pass `npm run typecheck`.
3. **Privacy Firewall invariants:**
   - Every captured text, app name, and window title MUST pass through `PrivacyFirewall` in memory **before** embedding generation or any disk/SQLite write.
   - For images, app name and window title MUST be checked **before** the image is loaded or OCR runs, and the OCR text **before** anything is written. If OCR fails with an error, drop the image.
   - **NEVER** log, print, return, or store the raw content of a blocked secret. Only record `BlockReason` and increment the in-memory `AtomicU64` counter.
4. **Single-file SQLite:** Use `rusqlite` with `bundled` feature and WAL mode. No external `.dll`/`.so` vector extensions. Embeddings are L2-normalized `f32` slices stored as little-endian `BLOB`s and scored via dot product in Rust.
5. **MCP stdout cleanliness:** In `--mcp` mode, `stdout` is strictly for JSON-RPC 2.0 messages. All diagnostic logs must go to `stderr`.
6. **Embeddings portability:** `EmbeddingProvider` is pluggable (supports Ollama HTTP, local offline `LocalNgramProvider`, and future ONNX/fastembed backends without changing storage or search). `LocalNgramProvider` guarantees zero-DLL offline reliability on Windows MSVC.
7. **Testing:** Every new module/feature must include meaningful automated tests. Do not run `git commit`; the orchestrator (`agy`) audits `git diff`, runs all checks, and commits.

## Rust & TypeScript Conventions

- Rust edition 2021, idiomatic error handling (`thiserror` — no `.unwrap()` in production code paths; `.expect()` only with invariant justification).
- Keep pure domain logic inside `crates/echoclip-core` with minimal coupling to Tauri.
- TypeScript strict mode (`strict: true`, `noUnusedLocals`, `noUnusedParameters`).
- Frontend styling: dark mode (`#0B0D10` / `#12151B`), crisp `1px` borders, sans + monospace fonts, minimal visual clutter, 100% keyboard operable.
- Conventional Commits: `chore:`, `feat(scope):`, `fix(scope):`, `test(scope):`, `docs:`, `refactor(scope):`.

## Exact Commands

```powershell
# Frontend dependencies & checks
npm install
npm run typecheck
npm test
npm run build

# Rust workspace checks
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# Search benchmark (release)
cargo test -p echoclip-core --test qa_benchmark --release -- --nocapture

# Desktop dev / release build
npm run tauri dev
npm run tauri build

# Run embedded MCP server over stdio
.\target\release\echoclip.exe --mcp
```
