# AGENTS.md — tests/

Guidance for AI agents editing `tests/`. Repo-wide contract: `../AGENTS.md`. PBI process (branch/commit/archive): `../pbi/AGENTS.md`.

## Outside-In TDD

Start each PBI with an E2E test using a `tempdir` fixture, then add integration and unit tests inward.

- **E2E**: spawn the binary or call the top-level function with a `tempdir` as `HOME`; assert on exit code and stdout.
- **Integration**: construct a `Cleaner` with a fake root path; call `detect()` / `clean(dry_run, reporter, opts)` and assert on `ScanResult`.
- **Unit**: pure functions like `parse_size_str`, `version_matches_spec`, `is_older_than`.

Mock external commands by injecting a `CommandRunner` trait rather than calling `Command` directly.

## Cache-dir resolution convention (PBI 88)

Cache directories are resolved **once, in the cleaner's constructor**. Every env-dependent cleaner (huggingface, pre-commit, flutter, terraform, act) calls `crate::safety::resolve_env_dir` from its constructor and passes the resolved `PathBuf` into the shared adapter, so `detect`/`clean` reuse the resolved value and never re-read the process environment.

- Cleaner unit tests must NOT steer cache-dir resolution with `std::env::set_var` or an `EnvGuard`: build the cleaner through the `#[cfg(test)]` test factory (e.g. `HuggingFaceCleaner::with_cache_dir`) and pass the resolved cache dir explicitly, so the test has no process-env dependency.
- The resolver's env-value → result matrix (unsafe / root / unset / escaping / joined) is pinned at the unit level in `src/safety.rs` using a test-only var name; production env behaviour is pinned by the E2E spawn pins (`.env()` on the child process).
- A new env-dependent cleaner follows the generic constructor-resolution shape (`let cache = resolve_env_dir(...);` in its constructor), never a per-call resolver closure.

## History isolation

A real (non-dry) clean records a history row under env `HOME`. A test that reaches that path swaps `HOME` to a tempdir under the test binary's one HOME lock (`context::TEST_LOCK` + `EnvGuard` in lib tests, `HomeGuard` in bin and GUI tests), or passes `.env("HOME", ..)` to the spawned binary.

Test builds carry the `history-guard` feature (self dev-dependency): `history::append_history` panics when the target is the history directory under the account's passwd home. It cannot see a leak into a temporary launch `HOME`; to find those, run the suite with an empty temporary `HOME` (`CARGO_HOME` / `RUSTUP_HOME` pointing at the real ones) and check that no `.local/share/sasurahime/history.json` appears directly under it.

## App-root isolation

`default_app_roots` never depends on `CI` or any other variable a user may have set. Test builds carry the `test-system-root` feature: `SASURAHIME_TEST_SYSTEM_ROOT` replaces `/` for the system app folders, and the `common` spawn builders set it so spawned tests never walk the host's apps. In-process tests inject roots (`with_app_dirs` / `with_app_roots`).

## Source pins (include_str! greps)

A pin greps `include_str!` source for a structural property; reach for one only as the last resort, when the guarded drift cannot surface as behaviour and a behavior test would not catch it. When a pin is justified:

- Anchor the grep on the **definition line** of the pinned item (`pub(crate) fn safe_delete(`, `fn delete_selected(`), never a call site.
- Keep the pinned literal out of the pin's own source by assembling it with `split` / `format` (precedents: the ledger-bypass pin in `src/trash.rs`, the tool-failure wording pin in `src/command.rs`).

## Shared fixtures (`common/mod.rs`)

Cross-file test fixtures (E2E spawn builders `sasurahime` / `sasurahime_std`
with the PATH pin, fake-tool installers, config/policy writers, debris and
mtime helpers, PBI-102 seam mocks) live in `tests/common/mod.rs` and are
referenced as `mod common;` + `use common::…`. Do not re-inline a fixture
that common already owns; add a new helper there instead of a local copy.
Per-test statics and web.rs's HTTP harness stay local by convention.

## Select-port injection (PBI 102)

The interactive selection path is E2E-walkable through the prompt seam, not through a real terminal. Tests inject a mock `PromptPort` with `CleanPrompt::with_port(port)` (a thread-local guard: it installs the mock for the current thread and restores the ambient TTY resolution on drop), then call the top-level `Cleaner::clean()` of an interactive-gated cleaner with a `tempdir` as `HOME`.

- A mock port's `multi_select` may grow the fixture before returning its selection, which pins the freed-at-delete-time contract across the real interactive path (PBI 97 / 102).
- The port contract carries selection results only (`Vec<usize>` / `bool`); dialoguer types never cross the seam.
- `with_port` is `#[doc(hidden)]` test support; production call sites keep the ambient `CleanPrompt::for_current_run()` resolution and must not be parameterized.
