# Review guide

- Severe: a secret or captured content reaching disk, embeddings, logs or MCP output before or despite `PrivacyFirewall`; an image loaded or OCR'd before the app/window check, or kept after OCR fails.
- Severe: user data lost or made unreadable (migrations, purge, expiry), or the MCP server exposed beyond localhost or without its `Origin`/`Host` checks.
- Severe: a regression in clipboard exclusion formats, pause, active-window detection or WinRT OCR. Linux CI cannot catch these, so read `cfg(windows)` code closely and check the `windows-latest` jobs.
- Every finding cites file and line and says which input or state triggers the failure. If you could not confirm it, say so.
- When a bug is a pattern, search for its other occurrences and report them together.
- Flag tests that would still pass without the change, and mocks that replace the behavior under test.
- Skip lockfiles, generated code (`src-tauri/gen/`, `dist/`) and anything CI already checks (types, clippy, build).
- Style and naming are a Nit. Report five of those at most.
