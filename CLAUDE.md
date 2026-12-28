# EchoClip

Local semantic memory for the clipboard and screenshots: Tauri v2 desktop app (Rust + React/TypeScript) with an embedded MCP server. It handles whatever users copy, including passwords, so a privacy mistake is worse than a missing feature.

## Privacy Firewall

- Captured text, app names and window titles pass through `PrivacyFirewall` in memory before embedding or any disk/SQLite write. A secret that is written stays on disk, searchable and readable by MCP clients, until someone notices and purges it.
- For images, check app name and window title before loading the image or running OCR, and check the OCR text before writing anything. If OCR fails, drop the image: its content could not be checked.
- Don't log, print, return or store the content of a blocked secret, including in error messages. Record only the `BlockReason` and the in-memory counter; logs outlive the block.

## Design decisions

- `crates/echoclip-core` has no Tauri or UI dependency, because the app, `--mcp` mode and the benchmarks share it.
- `src-tauri/src/main.rs` handles `--mcp` before Tauri starts. In that mode stdout carries only JSON-RPC, since any other byte breaks the client; diagnostics go to stderr.
- Storage is one SQLite file through bundled `rusqlite`, with vectors scored in Rust. Native vector extensions would add a DLL/.so to ship per platform.
- `EmbeddingProvider` stays pluggable, and `LocalNgramProvider` keeps search working offline with no native dependency. It measures shared spelling, not meaning.

## Working safely

- `echoclip --mcp` without `--db` or `--data-dir` normally opens the user's real database, and its `purge_recent` tool is irreversible. Pass a temporary `--db` when testing.
- `npm run tauri dev` captures the real clipboard. Point `ECHOCLIP_DATA_DIR` at a temporary directory first; `ECHOCLIP_DB_PATH` alone still leaves images in the real one.
- WinRT OCR, clipboard exclusion formats and active-window detection are behind `cfg(windows)`. A green Linux run says nothing about them: rely on a Windows machine or the `windows-latest` CI jobs, and don't try to build them on Linux.

## Git & Commits

- Write commit messages, PR titles and descriptions, and documentation in English, using Conventional Commits (`feat:`, `fix:`, `chore:`, `ci:`, `docs:`, `refactor:`, `test:`).
- This applies going forward: never rewrite existing history to translate old commits.
- Never add `Co-Authored-By` trailers or AI tool footers.
- Never commit or push directly to `main`. Changes reach it only through a PR with green CI: the repository is public and nobody else reviews it.

## Autonomous delivery

- Complete tasks end-to-end on a feature branch: run the local checks, commit, push, open a PR (`gh pr create`), wait for CI (`gh pr checks --watch`), merge once it is green (`gh pr merge --merge --delete-branch`), then sync local `main` (`git switch main && git pull origin main`).
- Don't stop and hand the user a list of `!` shell commands for routine git, PR, merge or release steps that `.claude/settings.json` allows. Stop and ask only when CI still fails after fix attempts, a destructive operation is genuinely needed, or an explicit safety rule blocks the action.

## Done means

- The behavior works, with tests that would fail without the change. No stubs (`todo!()`, `unimplemented!()`), mocks standing in for real behavior, or disabled tests: they make unfinished work look finished.
- Production Rust returns errors (`thiserror`) instead of calling `.unwrap()`, since a panic stops capture silently. `.expect()` is fine when it states the invariant.
- The checks below pass. If some could not run, such as Windows code on Linux, say which.

```sh
npm ci
npm run typecheck
npm test
npm run build    # before the Rust checks: Tauri embeds dist/
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The search benchmark enforces a latency limit, so run it alone:

```sh
cargo test -p echoclip-core --test qa_benchmark --release -- --nocapture
```
