# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- GitHub Actions CI: core tests and Tauri app check, clippy and tests on Windows and Linux, plus frontend typecheck, tests and build.
- CI and Releases badges in the README.

## [0.1.0] - 2026-12-27

### Added

- Capture of clipboard text and images and of new screenshots, with `link`, `code`, `text` and `image` classification and deduplication.
- Local OCR: `Windows.Media.Ocr` on Windows, `tesseract` CLI on Linux.
- Single-file SQLite (WAL) storage with hybrid search: accent-insensitive FTS5 and vector similarity fused by Reciprocal Rank Fusion.
- Embedding providers: offline 384-dimension `LocalNgramProvider` (default), optional `OllamaProvider`, and a lexical-only mode.
- Frameless dark-mode Spotlight window with inspector, filters, pinning, global shortcut, system tray and Settings drawer (interface in Brazilian Portuguese).
- Embedded MCP server over stdio (`--mcp`) and optional localhost HTTP, with `search_memory`, `get_recent_items`, `get_item_by_id`, `memory_stats` and `purge_recent`.

### Security

- In-memory Privacy Firewall applied before persistence and embedding: secret regexes, Luhn card check, Shannon entropy and an app/window blocklist.
- Windows clipboard exclusion flags are honored.
- Panic purge removes rows and cached images, then runs `VACUUM` and truncates the WAL.
- Retention cleanup never removes pinned items.
- HTTP MCP is off by default, bound to `127.0.0.1`, and rejects non-local `Origin`/`Host` headers.
- No telemetry.

### Performance

- `hybrid_search` over 5,000 items (384-dimension vectors, 30 queries, release build): p50 12.09 ms, p95 12.84 ms, average 12.04 ms, max 12.98 ms. Query embedding is not included.
- Database size for that corpus: 11.04 MB (11,575,296 bytes, excluding WAL).

### Known Limitations

- Secret detection is heuristic: ordinary passwords can pass, the entropy check skips URLs and file paths, and OCR misreads can hide a secret.
- Without an OCR engine, images are stored with their pixels unscanned.
- Clipboard exclusion flags are not honored on Linux, where the blocklist also needs Hyprland or X11 with `xdotool` to identify windows.
- Private windows whose title matches no blocklist entry (such as Firefox Private Browsing, by default) are captured.
- The default embedder matches spelling, not meaning.
- The database is not encrypted.
- HTTP MCP has no authentication.
- There is no single-instance guard.
- Over stdio MCP, `memory_stats` does not report the desktop app's block count.
- `Ctrl+Delete` deletes the selected item even while editing the query.
- Linux has not been validated at runtime.
