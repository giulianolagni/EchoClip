# EchoClip

**Remember what you copied, not everything you saw.**

[![CI](https://github.com/giulianolagni/EchoClip/actions/workflows/ci.yml/badge.svg)](https://github.com/giulianolagni/EchoClip/actions/workflows/ci.yml)
[![Releases](https://img.shields.io/badge/Download-Releases-blue.svg)](https://github.com/giulianolagni/EchoClip/releases)
![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)
![Platform: Windows | Linux](https://img.shields.io/badge/Platform-Windows%20%7C%20Linux-lightgrey.svg)
![Stack: Tauri v2 · Rust · React](https://img.shields.io/badge/Stack-Tauri%20v2%20%C2%B7%20Rust%20%C2%B7%20React-orange.svg)
![Version: 0.1.0](https://img.shields.io/badge/Version-0.1.0-green.svg)
[![ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/giulianochiochetta)

EchoClip is an intent-driven, local semantic memory for your desktop: a lightweight, private alternative to continuous screen recorders. It **never records your screen continuously**. It captures only what you deliberately put on the clipboard and new screenshots, makes it searchable from a Spotlight-style window, and exposes it to AI coding agents through a local [MCP](https://modelcontextprotocol.io) server.

> The app interface and tray menu are currently in Brazilian Portuguese. Windows is the primary platform; Linux support has not yet been validated at runtime.

## Architecture

```text
   Clipboard                Screenshots folder
       |                            |
       +-------------+--------------+
                     v
     +-------------------------------+
     |  In-Memory Privacy Firewall   |--> blocked: counted, never stored
     |  app / window / text checks   |
     +---------------+---------------+
                     v
     +-------------------------------+
     |  Local OCR (images only)      |
     |  + Firewall pass on OCR text  |--> blocked: counted, never stored
     +---------------+---------------+
                     v
     +-------------------------------+
     |  Single-File SQLite (WAL)     |<--- background embedding worker
     |  FTS5 + vectors, fused by RRF |     (local n-gram or Ollama)
     +-------+---------------+-------+
             v               v
       Spotlight UI    Embedded MCP Server
                       (stdio / localhost HTTP)
```

Screenshot copies are cached as PNG files in the `images/` folder of the data directory.

## Features

- **Intentional capture:** clipboard text and images, plus new PNG, JPEG and WebP files in watched screenshot folders.
- **Automatic classification:** `link`, `code`, `text` and `image`.
- **Deduplication:** SHA-256 for exact content; perceptual hash plus matching OCR text for near-identical images.
- **Local OCR:** `Windows.Media.Ocr` on Windows, the `tesseract` CLI (`por+eng`, falling back to `eng`) on Linux.
- **Hybrid search:** SQLite FTS5 (accent-insensitive, so `configuracao` finds `configuração`) and vector similarity, combined with Reciprocal Rank Fusion (`1/(60+rank)`).
- **Pluggable embeddings:**
  - `LocalNgramProvider` (default): offline, deterministic, 384 dimensions, built from words and character 3/4-grams. It tolerates typos but measures shared spelling, **not meaning**.
  - `OllamaProvider` (optional): meaning-based search with a model you run, `nomic-embed-text` by default.
  - Lexical-only mode: FTS5 without vectors.
- **Spotlight window:** frameless, dark, keyboard-driven, with a result list, inspector, OCR text view and kind/pinned filters.
- **System tray:** open, pause (15 minutes or until resumed), purge the last 15 minutes, settings, quit.
- **Settings drawer:** retention (30 days by default), blocklist, entropy filter, screenshot folders, global shortcut, embedding provider and MCP setup.

## Privacy

| Guarantee | How it works | Limits |
| --- | --- | --- |
| Inspected before persistence | Captures are checked in memory before embedding or SQLite writes. For images, app and window are checked before OCR, and the OCR text before anything is written. | The original screenshot file stays where your screenshot tool saved it, even if blocked. |
| Secret detection | Regex detectors (OpenAI, GitHub and AWS keys, JWTs, PEM private keys, database/broker URLs with passwords), Luhn-checked card numbers, and Shannon entropy for tokens of 20+ characters. | Heuristic. Ordinary passwords can pass, and the entropy check skips URLs and file paths. |
| Blocked content is not logged | Nothing about the content is logged or stored; only an in-memory session counter is incremented. | |
| OS clipboard exclusion flags | Content marked `ExcludeClipboardContentFromMonitorProcessing`, or `CanIncludeInClipboardHistory = 0`, is not read. | Windows only. |
| App and window blocklist | Case- and accent-insensitive match on process name and window title. Defaults: Bitwarden, KeePass, 1Password, LastPass, InPrivate, Incognito, `Navegação anônima`. | Matches only if the name or title contains the term. Linux needs Hyprland (`hyprctl`) or X11 with `xdotool`. |
| OCR inspection | Recognized text goes through the same firewall. If OCR fails with an error, the image is dropped. | OCR can misread a secret so that no detector matches. **Without an OCR engine (e.g. Linux without `tesseract`), images are stored with their pixels unscanned.** |
| Panic purge | Deletes recent items **including pinned ones**, removes their cached images, runs `VACUUM` and truncates the WAL. | Does not delete your original screenshot files. Single deletes and retention cleanup do not compact the database. |
| Retention | Expired items are removed at startup and hourly. Pinned items are protected. | Changing the period affects later captures. |
| Local MCP only | Optional HTTP server is off by default, binds to `127.0.0.1` and rejects non-local `Origin`/`Host` headers. | **No authentication:** any local process can read, and purge, your memory. |
| Zero telemetry | No analytics or update pings. The app's only outbound requests go to the Ollama URL, when that provider is selected. | A non-local Ollama URL sends captured text and queries to that host. |

The database is **not encrypted**; anyone with access to your user account can read it. MCP clients receive whatever they query and may forward it to a cloud model.

## Performance

Release build, 5,000 synthetic items with 384-dimension vectors, 30 queries, top 20 results:

| Metric | Value |
| --- | --- |
| p50 latency | 12.09 ms |
| p95 latency | 12.84 ms |
| Average latency | 12.04 ms |
| Max latency | 12.98 ms |
| SQLite database size (excluding WAL) | 11.04 MB (11,575,296 bytes) |

Latency measures `hybrid_search` **only**, not query embedding. Each query ran once, and the hardware was not recorded, so treat the figures as indicative. Reproduce with:

```sh
cargo test -p echoclip-core --test qa_benchmark --release -- --nocapture
```

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| `Alt+Space` | Show or hide EchoClip (global). `Ctrl+Shift+V` is the alternative, used automatically if the preferred one is taken. |
| `↑` / `↓` | Move through results |
| `Enter` | Copy the selected item and hide the window |
| `Ctrl+Enter` | Open the selected link |
| `Ctrl+O` | Copy the OCR text of the selected image |
| `Ctrl+P` | Pin or unpin |
| `Delete` | Delete the item, when the cursor is at the end of the search field with nothing selected (`Shift+Delete` always deletes) |
| `Ctrl+Delete` | Delete the item, wherever the cursor is |
| `Tab` / `Shift+Tab` | Next or previous filter |
| `Ctrl+,` | Open settings |
| `Esc` | Close settings, else clear the query, else hide the window |

## MCP server

`echoclip --mcp` serves JSON-RPC 2.0 over stdio without starting the GUI. It reads the same database as the desktop app and does not capture anything itself.

| Tool | Arguments | Description |
| --- | --- | --- |
| `search_memory` | `query`, `kind?`, `limit?` (default 10, max 100) | Hybrid search; a blank query lists recent items |
| `get_recent_items` | `kind?`, `limit?` (default 20, max 100) | Newest items first |
| `get_item_by_id` | `id` | Full text, OCR text and metadata |
| `memory_stats` | none | Counts, database size, provider, and this process's firewall block count (not the desktop app's, over stdio) |
| `purge_recent` | `minutes` (1 to 10080) | **Irreversibly** delete recent items, including pinned ones |

### Client configuration

The easiest route is **Settings → MCP para Agentes → Copiar JSON de configuração MCP**, which fills in the executable path (and `--db` if needed).

**Claude Code** (`.mcp.json`), **Cursor** (`mcp.json`) and **Antigravity** (`mcp_config.json`):

```json
{
  "mcpServers": {
    "echoclip": {
      "command": "C:\\path\\to\\echoclip.exe",
      "args": ["--mcp"]
    }
  }
}
```

**VS Code** (`.vscode/mcp.json`) uses a different top-level key:

```json
{
  "servers": {
    "echoclip": {
      "type": "stdio",
      "command": "C:\\path\\to\\echoclip.exe",
      "args": ["--mcp"]
    }
  }
}
```

On Linux, use the absolute path to the `echoclip` binary.

### Optional HTTP transport

Disabled by default. Enable it in Settings to serve plain JSON-RPC on `POST http://127.0.0.1:47821/mcp`, with a health check at `GET /health`. The port is configurable. It runs only while the desktop app is open.

## Build and development

### Prerequisites

- **Rust:** current stable (developed with 1.100.1).
- **Node.js:** `^22.22.2`, `^24.15.0` or `>=26`.
- **Windows:** Visual Studio C++ Build Tools (MSVC) and the WebView2 runtime.
- **Linux** (Debian/Ubuntu):

  ```sh
  sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file \
    libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
  ```

  Optional at runtime: `tesseract-ocr`, `tesseract-ocr-por`, `tesseract-ocr-eng` for OCR, and `xdotool` for window detection on X11. The global shortcut may not work under Wayland, and tray left-click is not delivered on Linux; use the tray menu.

### Run and build

```sh
npm install
npm run tauri dev      # development
npm run tauri build    # release binary and installers, under target/release/
```

### Checks

```sh
npm run typecheck
npm test
npm run build
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

### Data location

Default: `%LOCALAPPDATA%\EchoClip` on Windows; `$XDG_DATA_HOME/echoclip` or `~/.local/share/echoclip` on Linux.

| Override | Applies to | Effect |
| --- | --- | --- |
| `--db <file>` | `--mcp` only | Database file |
| `--data-dir <dir>` | `--mcp` only | Uses `<dir>/echoclip.db` |
| `ECHOCLIP_DB_PATH` | App and `--mcp` | Database file only; images stay in the data directory |
| `ECHOCLIP_DATA_DIR` | App and `--mcp` | Data directory (database and image cache) |

Database path precedence: `--db`, `--data-dir`, `ECHOCLIP_DB_PATH`, `ECHOCLIP_DATA_DIR`, then the default. If the app and your MCP client run with different environments, pass `--db` to the client.

## Roadmap (v0.2.0)

- ONNX/`fastembed` multilingual embedding provider
- Bearer token authentication for HTTP MCP
- Single-instance guard
- Live frontend event for new captures (the UI currently polls every 3 seconds)
- Linux runtime validation
- Make `Ctrl+Delete` cursor-aware, so it deletes a word while editing the query

## License

[MIT](LICENSE)
