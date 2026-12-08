# Agent Safety Contract — Design (2026-12-08)

Bikeshed-free record of the brainstorming approval (3 sections).
Intel Mac support was explicitly dropped in review: out of scope.

## §1 Scope (approved)

Agent = both external AI callers (Claude Code / OpenCode calling the CLI)
and the unattended flows (`auto` / `clean all` / `--yes`).
Depth = docs + test pins + CLI fixes where holes are found (A2).

Four contract items, matching current code:

1. `--yes` = Safe only: `UnattendedPolicy::Yes` runs only
   `ScanStatus::Pruneable` + `auto_clean_allowed()` (`risk == Safe`)
   + `!quits_running_apps()` (`src/unattended.rs:193-226`).
   Non-qualifying with bytes > 0 → `NeedsExplicitSelection`;
   bytes == 0 / non-Pruneable → in neither list.
2. `dry-run → confirm`: single `clean <target> --dry-run` deletes nothing
   and writes no history. Web jobs run `dry_run` preview then confirm.
   Hint flow prompts nothing and deletes nothing under `dry_run`.
3. Exit code: single-target goes through `CleanResult::exit_code()`
   (`src/cleaner.rs:309-316`, `src/main.rs:run_and_exit`):
   `bytes == 0 + failed skip → 1`, else 0 (`Planned` is not failure).
   Batch (`clean all` / `clean caches` / `auto`) is report-only and always
   exits 0 — intentional asymmetry (`src/batch.rs:73`, deep-dig ruling 2).
   Single-target all-skipped exits 1.
4. `Unavailable`: unmeasurable (permission / command failure) is excluded
   from the total, never counted as 0 B. `--yes` puts it in neither run nor
   skipped. `scan` annotates it so the total never looks silently small.

Location: new `docs/AGENT-CONTRACT.md` (en/ja split follows existing HOWTO
pattern), linked from README / HOWTO-USE and the agent entry point.
Existing docs edits stay minimal (links only).

## §2 Test pins (approved)

Keep existing assets; add only the gaps:

- Selection matrix: `src/unattended.rs` already pins Auto/All/Yes x Risk x
  include_manual x Pruneable/Unknown x quits. Add full Status coverage for
  Yes (`Pruneable(0)`, `Unavailable` / `NotFound` / `Clean`): `Unavailable`
  lands in neither list for every Risk.
- Exit-code table: pin `CleanResult::exit_code()` three conditions plus the
  single→1 / batch→0 asymmetry in E2E. Contrast `clean all` partial-success
  exit 0 vs single all-skipped exit 1.
- `dry-run` side-effect-free: pin no-deletion + no-history across cleaners
  including the hint flow (PBI 80 regression guard).
- CLI fix candidate (only one known): registry-driven Auto/All still run a
  hypothetical `Safe + quits_running_apps` target
  (`src/unattended.rs:632-654`, commented as intentional). Default: document
  the asymmetry; fix only if a test exposes a hole.

## §3 Document shape (approved)

`docs/AGENT-CONTRACT.md`:

1. Audience: external AI agents + unattended users. Recommended order
   `scan → dry-run → clean`.
2. Four-contract table: do / do-not per item, including caveats
   (`--yes` has no `--include-manual`; `clean caches` unconditionally runs
   its seven Moderate caches by design).
3. Status table: `Pruneable / Clean / NotFound / Unavailable / Unknown`
   meanings + total-inclusion rule.
4. SkipReason table: `NeverUnattended / NeedsOptIn / NeedsExplicitSelection`
   + per-flow wording differences.
5. Exit-code table: single vs batch asymmetry, all-skipped = 1.
6. Recommended agent calls: `scan --json` → `clean <target> --dry-run` →
   confirm → `clean <target>`; use `--yes` knowing it is Safe-only.
