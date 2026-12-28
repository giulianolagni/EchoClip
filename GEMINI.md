# GEMINI.md — EchoClip Orchestrator Guide

Read [CLAUDE.md](CLAUDE.md) first. It is the single source of truth for engineering rules, design decisions, and commands. Do not duplicate its content here.

## Orchestrator role (`agy`)

Claude Code implements and may commit on a feature branch, never on `main`. The orchestrator:

1. Creates a feature branch, then delegates work by writing the prompt to `.agent/prompt.txt` and running:

   ```powershell
   node scripts/run-claude.mjs --effort <low|medium|high> --prompt-file .agent/prompt.txt [--resume <session_id>]
   ```

   The runner starts Claude Code with `--permission-mode auto`: risky actions are blocked rather than prompted, and a blocked run may end with an error. Still review the prompt first. The result and session id are saved to `.agent/last-run.json`.
2. Audits `git diff main...HEAD` plus uncommitted and untracked files (`git status`, `git diff HEAD`) against `CLAUDE.md`, especially the Privacy Firewall invariants.
3. Runs all frontend and Rust workspace checks listed under "Done means" in `CLAUDE.md`.
4. Commits anything still pending on the feature branch once every check passes, using Conventional Commits. The maintainer pushes and merges to `main`.

When the rules, design decisions, or commands change, update `CLAUDE.md` in the same change.
