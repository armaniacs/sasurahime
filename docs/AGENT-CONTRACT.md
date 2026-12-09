# Agent Safety Contract

> Scope: external AI agents + unattended flows (`auto` / `clean all` / `--yes`).
> Spec: `docs/superpowers/specs/2026-12-08-agent-contract-design.md`.

## 1. Recommended call order

## 2. The four contracts

### 2.1 `--yes` = Safe only

- `UnattendedPolicy::Yes` runs only `ScanStatus::Pruneable` + `auto_clean_allowed()` (`risk == Safe`) + `!quits_running_apps()`.
- Non-qualifying with bytes > 0 → `NeedsExplicitSelection`. Bytes == 0 / non-Pruneable → neither list.
- Code: `src/unattended.rs:193-226`.

### 2.2 `dry-run → confirm`

- Single `clean <target> --dry-run` deletes nothing and writes no history.
- Web jobs: `dry_run` preview then confirm. Hint flow prompts nothing under `dry_run`.
- Code: `src/main.rs:run_hint_flow`, `src/batch.rs` BatchOptions dry_run.

### 2.3 Exit code

- Single-target: `CleanResult::exit_code() != 0 → exit 1` via `run_and_exit` (`src/main.rs:257-272`).
- `bytes == 0 + failed skip → 1`, else `0`. `SkipCause::Planned` is not failure (`src/cleaner.rs:309-316`).
- Batch (`clean all` / `clean caches` / `auto`) is report-only, always exit 0 (intentional asymmetry, `src/batch.rs:73`).

### 2.4 `Unavailable`

- Unmeasurable (permission / command failure) is excluded from total, never 0 B.
- `--yes` puts it in neither run nor skipped. `scan` annotates it.
- Where the cause is known, the row carries it: `scan --json` gains a `reason`
  key (absent otherwise, so old documents are unchanged) and verbose `scan`
  lists `name: reason` lines. Agents should use the reason to choose between
  retrying with elevation, installing the missing tool, or filing a bug.
- Code: `src/scanner.rs` measured_bytes/counts_toward_total, `ScanResult::reason`.

## 3. Status table

| Status | Meaning | Counted in total | `--yes` |
|---|---|---|---|
| `Pruneable(n)` | reclaimable bytes | yes (except hints row, netted) | run iff Safe + auto_clean_allowed() + !quits |
| `Clean` | nothing to do | n/a | neither |
| `NotFound` | tool/target absent | n/a | neither |
| `Unavailable` | cannot measure | no, annotated | neither |
| `Unknown` | scan could not classify | no | neither |

## 4. SkipReason table

| Reason | Meaning | Flows |
|---|---|---|
| `NeverUnattended` | no opt-in unlocks | auto Risky/Manual + quits-based (non-Safe only; Safe+quits set is currently empty) |
| `NeedsOptIn` | flag unlocks | auto `[policy] include_manual` (Moderate only); all `--include-manual` |
| `NeedsExplicitSelection` | explicit `clean <target>` or TUI only | `--yes` leftovers with bytes |

- Safe + quits asymmetry (kept by design): registry flows (`auto` / `clean all`) would run a Safe quit-based target, `--yes` never decides a quit; no Safe+quits cleaner exists today (only `hints`, Moderate, quits per `src/hint/cleaner.rs:419`), so nothing is changed.

## 5. Exit code table

| Entry | Condition | Exit |
|---|---|---|
| single `clean <t>` | `bytes>0` or clean success | 0 |
| single `clean <t>` | all-skipped (`bytes==0` + failed skip) | 1 |
| `clean all` / `auto` / `clean caches` | partial success | 0 report-only |
| `--yes --permanent` declined confirm / closed stdin | aborted | non-zero |

## 6. Caveats

- `clean caches` runs its seven Moderate caches unconditionally (policy-exempt by design, `src/unattended.rs:54-55`).
- `--yes` has no `--include-manual` flag; scan results decide.
- Recommended: `sasurahime scan --json` → `sasurahime clean <target> --dry-run` → confirm → `sasurahime clean <target>`.
