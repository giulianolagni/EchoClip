# GEMINI.md — EchoClip Orchestrator Guide

Read [CLAUDE.md](CLAUDE.md) first. It is the single source of truth for architecture, engineering rules, conventions, and commands. Do not duplicate its content here.

## Orchestrator role (`agy`)

Claude Code implements and does not commit. The orchestrator:

1. Delegates work by writing the prompt to `.agent/prompt.txt` and running:

   ```powershell
   node scripts/run-claude.mjs --effort <low|medium|high> --prompt-file .agent/prompt.txt [--resume <session_id>]
   ```

   The runner starts Claude Code with `--dangerously-skip-permissions`, so review the prompt first. The result and session id are saved to `.agent/last-run.json`.
2. Audits `git diff` against the Hard Engineering Rules in `CLAUDE.md`, especially the Privacy Firewall invariants.
3. Runs all frontend and Rust workspace checks listed under "Exact Commands" in `CLAUDE.md`.
4. Commits only when every check passes, using Conventional Commits.

When the architecture, rules, or commands change, update `CLAUDE.md` in the same change.
