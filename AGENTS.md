# AGENTS.md

Guidance for AI coding agents (Claude Code, Codex, Cursor, Gemini CLI, etc.) working in this repository. `CLAUDE.md` is a symlink to this file. Area-specific guidance lives in nested `AGENTS.md` files (`src/`, `tests/`, `pbi/`) and loads automatically when working in those directories.

## Project overview

sasurahime is a macOS developer cache cleaner written in Rust. See `README.md` for the user-facing description and `docs/SUPPORTED.md` for the supported tools.

## Commands

```bash
make test            # everyday loop: cargo test --workspace (covers the gui/ member too)
make ci              # canonical gate (fmt + clippy + tests + e2e — what CI runs)
make test-nextest    # per-test timing + retries 2 for flake attribution (also runs doc-tests)
```

Plain `cargo test` at the root misses the `gui/src-tauri` workspace member; go through `make`.

## Safety rules

Deletion safety is enforced by tests, not prose. `tests/arch_seams.rs` fails CI on direct `fs` removals outside the `src/trash.rs` / `src/safety.rs` seam, direct `Command::new` spawns outside `src/command.rs`, and non-macOS `cfg` gates; route through the seam the error message names instead of editing a pin. Safety-critical behavior (mise pin cross-check, `uchg` clearing, `NotFound` for missing tools) is pinned by the unit/E2E tests of the owning modules — trust the tests, not prose summaries.

## Implementation workflow (subagent-driven)

Implementation must always be subagent-driven (サブエージェント駆動). The orchestrating session never writes PBI implementation code directly: it decomposes the work into independent tasks, dispatches one subagent per task, and reviews and integrates the results. When the executing environment offers a plan-execution mode or skill, always select the subagent-driven variant (e.g., `subagent-driven-development`).

## Where to look

| Topic | File |
|---|---|
| Tauri GUI (thin IPC layer, zero-build frontend) | `gui/src-tauri/` (backend), `gui/dist/` (frontend) |
