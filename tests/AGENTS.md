# AGENTS.md — tests/

Guidance for AI agents editing `tests/`. Repo-wide contract: `../AGENTS.md`. PBI process (branch/commit/archive): `../pbi/AGENTS.md`.

## Outside-In TDD (canonical — other docs point here)

Start each PBI with an E2E test using a `tempdir` fixture, then add integration and unit tests inward.

- **E2E**: spawn the binary or call the top-level function with a `tempdir` as `HOME`; assert on exit code and stdout.
- **Integration**: construct a `Cleaner` with a fake root path; call `detect()` / `clean(dry_run, reporter, opts)` and assert on `ScanResult`.
- **Unit**: pure functions like `parse_size_str`, `version_matches_spec`, `is_older_than`.

Mock external commands by injecting a `CommandRunner` trait rather than calling `Command` directly (`tests/arch_seams.rs` rejects direct `Command::new` in production code). For real-`HOME` manual verification, pin trash mode to `--permanent` so the host `~/.Trash` is never touched.

## Conventions pinned by code — read the test, not this file, for details

- **Cache-dir resolution (PBI 88)**: env-dependent cleaners resolve their cache dir **once in the constructor** via `crate::safety::resolve_env_dir`; the resolver's env matrix is unit-pinned in `src/safety.rs`. Cleaner unit tests must not steer resolution with `std::env::set_var` — use the `#[cfg(test)]` factory (e.g. `HuggingFaceCleaner::with_cache_dir`).
- **History isolation**: real cleans record history under `HOME`; swap `HOME` via `context::TEST_LOCK` + `EnvGuard` (lib), `HomeGuard` (bin/GUI), or `.env("HOME", ..)` on spawned binaries. The `history-guard` feature makes `append_history` panic on leaks into the passwd home; for launch-`HOME` leaks run the suite once with an empty temporary `HOME` and check nothing appears under it.
- **App-root isolation**: `SASURAHIME_TEST_SYSTEM_ROOT` (feature `test-system-root`) replaces `/` for system app folders; the `common` spawn builders set it, in-process tests inject via `with_app_dirs` / `with_app_roots`.
- **Select-port injection (PBI 102)**: interactive selection is E2E-walkable via a mock `PromptPort` + `CleanPrompt::with_port(port)` (thread-local guard). Port contracts carry `Vec<usize>`/`bool` only — dialoguer types never cross the seam; production call sites keep ambient resolution.

## Source pins (`include_str!` greps) — policy

A pin greps `include_str!` source for a structural property. Reach for one only as the last resort: when the guarded drift cannot surface as behavior and a behavior test would not catch it. When justified:

- Anchor the grep on the **definition line** of the pinned item (`pub(crate) fn safe_delete(`, `fn delete_selected(`), never a call site.
- Keep the pinned literal out of the pin's own source by assembling it with `split` / `format` (precedents: the ledger-bypass pin in `src/trash.rs`, the tool-failure wording pin in `src/command.rs`).

Workspace-wide seam pins (macOS-only, deletion seam, CommandRunner seam) live in `tests/arch_seams.rs`; PBI filename conventions in `tests/pbi_conventions.rs`.

## Shared fixtures (`common/mod.rs`)

Cross-file test fixtures (E2E spawn builders `sasurahime` / `sasurahime_std` with the PATH pin, fake-tool installers, config/policy writers, debris and mtime helpers, PBI-102 seam mocks) live in `tests/common/mod.rs` (`mod common;` + `use common::…`). Do not re-inline a fixture that common already owns. Unit-level helpers stay in `src/test_helpers.rs`. Per-test statics and web.rs's HTTP harness stay local by convention.
