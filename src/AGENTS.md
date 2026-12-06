# AGENTS.md — src/

Guidance for AI agents editing `src/`. Repo-wide contract: `../AGENTS.md`. PBI process: `../pbi/AGENTS.md`.

## Structure

- `src/cleaner.rs` — the `Cleaner` trait. Every method, its contract doc (detect is read-only; one `clean` per cleaner honouring `opts`; only `Risk::Safe` runs under `--yes`), and the default predicates live there and are updated together with the code. Do not summarize the trait anywhere else.
- `src/registry.rs` — the single point of target registration (`define_cleaners!`). How to add a target (plugin / generic / standard / special dispatch): `docs/HOWTO-ADD-target.md` — follow it.
- `src/trash.rs` / `src/safety.rs` — the only owners of deletion, scope checks and `uchg` clearing. External tools delete themselves outside this seam via `src/command.rs` (`CommandRunner`). `tests/arch_seams.rs` fails CI on violations and names the seam to use.

## Cleaners

`src/cleaners/` holds one module per target family (~28 modules; some host several constructors). `sasurahime targets` / `docs/SUPPORTED.md` is the authoritative list — do not enumerate cleaners here.

## Web UI (deprecated)

`src/web/` (`sasurahime web`) is deprecated in favor of the Tauri GUI and will be removed in a future release (deprecation warning in `src/main.rs`). Until removal, its invariants stay pinned: web history writes go through `batch::write_history_entry_if_needed` (pin in `src/batch.rs`), and static assets through the `ASSET_TABLE` in `src/web/assets.rs` (disk↔table pin in the same file).
