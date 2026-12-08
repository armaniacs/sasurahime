# Agent Safety Contract Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 4契約（--yes=Safeのみ、dry-run→confirm、exit code、Unavailable）を文書化しテストで固定する

**Architecture:** PBI-01はコード変更なしの文書追加＋リンクのみ。PBI-02は既存unattended/cleaner/batch/trashの単体テスト拡張＋E2E追加＋Safe+quits非対称の決着。文書とテストの文言突き合わせを最後に行う。

**Tech Stack:** Rust (cargo test --workspace, nextest), Markdown docs (en/ja), E2E spawned-binary tests, history-guard/test-system-root features

---
### Task 1: 契約文書スケルトン作成

**Files:**
- Create: `docs/AGENT-CONTRACT.md`
- Modify: none
- Test: none (file existence check)

- [ ] **Step 1: 文書スケルトンを書く**

`docs/AGENT-CONTRACT.md` を以下で新規作成する（中身は見出しのみ、本文はTask 2で埋める。プレースホルダ本文は書かない）：

```markdown
# Agent Safety Contract

> Scope: external AI agents + unattended flows (`auto` / `clean all` / `--yes`).
> Spec: `docs/superpowers/specs/2026-12-08-agent-contract-design.md`.

## 1. Recommended call order

## 2. The four contracts

## 3. Status table

## 4. SkipReason table

## 5. Exit code table

## 6. Caveats (`clean caches`, `--yes` has no opt-in)
```

- [ ] **Step 2: 存在確認をする**

Run: `ls -l docs/AGENT-CONTRACT.md`
Expected: ファイルが存在し、6つの見出しがある

- [ ] **Step 3: Commit**

```bash
git add docs/AGENT-CONTRACT.md
git commit -m "docs: scaffold AGENT-CONTRACT.md"
```

### Task 2: 4契約の本文を埋める

**Files:**
- Modify: `docs/AGENT-CONTRACT.md`
- Test: `tests/agent_contract_doc.rs` は作らない（目視E2Eで代替しPRに記載）

- [ ] **Step 1: §2 The four contracts を書く**

`docs/AGENT-CONTRACT.md` の `## 2. The four contracts` 直下に以下を追記する：

```markdown
### 2.1 `--yes` = Safe only

- `UnattendedPolicy::Yes` runs only `ScanStatus::Pruneable` + `auto_clean_allowed()` (`risk == Safe`) + `!quits_running_apps()`.
- Non-qualifying with bytes > 0 → `NeedsExplicitSelection`. Bytes == 0 / non-Pruneable → neither list.
- Code: `src/unattended.rs:193-226`.

### 2.2 `dry-run → confirm`

- Single `clean <target> --dry-run` deletes nothing and writes no history.
- Web jobs: `dry_run` preview then confirm. Hint flow prompts nothing under `dry_run`.
- Code: `src/main.rs:run_hint_flow`, `src/batch.rs` BatchOptions dry_run.

### 2.3 Exit code

- Single-target: `CleanResult::exit_code() != 0 → exit 1` via `run_and_exit` (`src/main.rs:256-272`).
- `bytes == 0 + failed skip → 1`, else `0`. `SkipCause::Planned` is not failure (`src/cleaner.rs:309-316`).
- Batch (`clean all` / `clean caches` / `auto`) is report-only, always exit 0 (intentional asymmetry, `src/batch.rs:73`).

### 2.4 `Unavailable`

- Unmeasurable (permission / command failure) is excluded from total, never 0 B.
- `--yes` puts it in neither run nor skipped. `scan` annotates it.
- Code: `src/scanner.rs` measured_bytes/counts_toward_total.
```

- [ ] **Step 2: §3-§6 表を書く**

同じファイルに以下を追記する：

```markdown
## 3. Status table

| Status | Meaning | Counted in total | `--yes` |
|---|---|---|---|
| `Pruneable(n)` | reclaimable bytes | yes (except hints row, netted) | run iff Safe + !quits |
| `Clean` | nothing to do | n/a | neither |
| `NotFound` | tool/target absent | n/a | neither |
| `Unavailable` | cannot measure | no, annotated | neither |
| `Unknown` | scan could not classify | no | neither |

## 4. SkipReason table

| Reason | Meaning | Flows |
|---|---|---|
| `NeverUnattended` | no opt-in unlocks | auto Risky/Manual + quits-based |
| `NeedsOptIn` | flag unlocks | auto `[policy] include_manual` (Moderate only); all `--include-manual` |
| `NeedsExplicitSelection` | explicit `clean <target>` or TUI only | `--yes` leftovers with bytes |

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
```

- [ ] **Step 3: 目視E2Eで文言一致を確認する**

Run: `cargo run -q -- scan --help 2>&1 | head -20`
Expected: `--json` の説明が文書§6の推奨呼び出しと矛盾しない

Run: `cargo run -q -- --help 2>&1 | grep -A2 "\-\-yes"`
Expected: `--yes` の説明が文書§2.1と矛盾しない

- [ ] **Step 4: Commit**

```bash
git add docs/AGENT-CONTRACT.md
git commit -m "docs: fill agent safety contract four items"
```

### Task 3: 既存文書からリンクする

**Files:**
- Modify: `README.md:1-30`
- Modify: `docs/_includes/howto-use-en.md:1-40`
- Modify: `docs/_includes/howto-use-ja.md:1-40`
- Test: `grep -rn AGENT-CONTRACT README.md docs/_includes/howto-use-en.md docs/_includes/howto-use-ja.md`

- [ ] **Step 1: リンク1行を追加する**

`README.md` のUsage章の直前（`## Usage` の上）に以下1行を足す。既存文は変えない：

```markdown
See [Agent Safety Contract](docs/AGENT-CONTRACT.md) for `--yes`/exit-code/`Unavailable` rules agents must follow.
```

`docs/_includes/howto-use-en.md` と `docs/_includes/howto-use-ja.md` の先頭付近に各1行足す（英語／日本語で同義）：

```markdown
See [Agent Safety Contract](../AGENT-CONTRACT.md).
```

```markdown
エージェント利用の安全契約は [Agent Safety Contract](../AGENT-CONTRACT.md) を参照。
```

- [ ] **Step 2: リンク切れがないことを確認する**

Run: `grep -rn "AGENT-CONTRACT" README.md docs/_includes/howto-use-en.md docs/_includes/howto-use-ja.md`
Expected: 3行ヒットする

- [ ] **Step 3: Commit**

```bash
git add README.md docs/_includes/howto-use-en.md docs/_includes/howto-use-ja.md
git commit -m "docs: link agent safety contract from entry points"
```

### Task 4: Yes全Status×全Riskの単体テスト

**Files:**
- Modify: `src/unattended.rs:306-330`
- Test: `src/unattended.rs` unit tests (`cargo test -p sasurahime unattended`)

- [ ] **Step 1: 失敗するテストを書く**

`src/unattended.rs` の `mod tests` に以下を追加する（既存StubCleanerを再利用）：

```rust
#[test]
fn yes_puts_unavailable_notfound_clean_in_neither_list_for_every_risk() {
    use crate::cleaner::{ScanResult, ScanStatus};
    for risk in [Risk::Safe, Risk::Moderate, Risk::Risky, Risk::Manual] {
        for status in [
            ScanStatus::Unavailable,
            ScanStatus::NotFound,
            ScanStatus::Clean,
            ScanStatus::Unknown,
        ] {
            let s = selection_for(Variant::Yes, risk, false, &status, false);
            assert!(s.run.is_empty(), "risk {risk:?} status {status:?} must not run");
            assert!(s.skipped.is_empty(), "risk {risk:?} status {status:?} must not report");
        }
    }
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test -p sasurahime --lib unattended::tests::yes_puts_unavailable_notfound_clean_in_neither_list_for_every_risk -- --nocapture`
Expected: FAIL（テストが存在しない→コンパイル後の初回は新テストが通る可能性がある。その場合は既存 `yes_excludes_unavailable_targets_from_both_lists` と重複することを確認し、本タスクは拡張版として残す）

- [ ] **Step 3: 最小実装をする**

振る舞いは既に正しい（`src/unattended.rs:216-225` はPruneable以外を両リストから除外）。コード変更は不要。変更不要であることをコメントで残す：

```rust
// PBI 2026-12-08-02: Yes ignores every non-Pruneable status by construction;
// this test pins NotFound/Clean alongside Unavailable/Unknown.
```

- [ ] **Step 4: 成功を確認する**

Run: `cargo test -p sasurahime --lib unattended -- --nocapture`
Expected: PASS（全マトリクス含む）

- [ ] **Step 5: Commit**

```bash
git add src/unattended.rs
git commit -m "test: pin Yes neither-list for all non-Pruneable statuses"
```

### Task 5: exit_code 3条件の単体テスト

**Files:**
- Modify: `src/cleaner.rs:308-340`
- Test: `src/cleaner.rs` + `src/trash.rs:1091` 既存テスト

- [ ] **Step 1: 失敗するテストを書く**

`src/cleaner.rs` の tests に以下を追加する：

```rust
#[test]
fn exit_code_ignores_planned_and_requires_failed_skip_with_zero_bytes() {
    use crate::cleaner::{CleanResult, Removal, SkipCause, SkippedEntry};
    let planned = CleanResult {
        name: "t",
        bytes_freed: 0,
        uses_trash: false,
        removal: Removal::Nothing,
        skipped: vec![SkippedEntry {
            path: std::path::PathBuf::from("p"),
            reason: SkipCause::Planned("predicted skip".to_string()),
        }],
    };
    assert_eq!(planned.exit_code(), 0, "Planned must not fail");
}
```

既存 `delete_entries_all_skipped_reports_exit_code_one`（`src/trash.rs:1091`）と合わせて3条件を網羅する。

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test -p sasurahime --lib cleaner::tests::exit_code_ignores_planned_and_requires_failed_skip_with_zero_bytes`
Expected: FAIL（初回）またはPASS（既に正しい場合）。PASSならピンとして残す。

- [ ] **Step 3: 成功を確認する**

Run: `cargo test -p sasurahime --lib cleaner trash batch -- --nocapture`
Expected: PASS

- [ ] **Step 4: Commit**

```bash
git add src/cleaner.rs
git commit -m "test: pin exit_code Planned exclusion"
```

### Task 6: 単発/bッチ非対称のE2E

**Files:**
- Create: `tests/agent_contract.rs`
- Test: `tests/agent_contract.rs`

- [ ] **Step 1: 失敗するE2Eを書く**

`tests/agent_contract.rs` を新規作成する。パターンは `tests/clean_all.rs:8-32`（temp HOME＋`sasurahime(tmp.path())`＋`combined_output`）を流用する：

```rust
mod common;
use common::{combined_output, sasurahime_std as sasurahime};
use tempfile::TempDir;

#[test]
fn batch_partial_success_still_exits_zero() {
    let tmp = TempDir::new().unwrap();
    let spm_cache = tmp.path().join("Library/Caches/org.swift.swiftpm");
    std::fs::create_dir_all(&spm_cache).unwrap();
    std::fs::write(spm_cache.join("manifest.db"), [0u8; 4096]).unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "all"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(output.status.success(), "clean all partial success must exit 0, got:\n{combined}");
    assert!(combined.contains("Skipped spm (Moderate)"), "Moderate must be reported skipped, got:\n{combined}");
}

#[test]
fn single_all_skipped_exits_one() {
    let tmp = TempDir::new().unwrap();
    // ios-backup with no backups: every entry skipped → exit 1.
    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "ios-backup"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "all-skipped single must exit 1");
}
```

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test --test agent_contract -- --nocapture`
Expected: FAIL（初回。`ios-backup` の空HOME時のexit codeが0ならテストが赤になり、仕様との差分が可視化される）

- [ ] **Step 3: 実装を直して緑にする**

赤の内容で分岐する。`ios-backup` が空HOMEでexit 0を返すなら、`src/cleaners/ios_backup.rs` の ledger集約（`src/main.rs:run_and_exit` 経由の `exit_code()`）を確認し、all-skipped時に `exit 1` を返すよう既存 `src/trash.rs:1091` と同じ契約に寄せる。`clean all` 側は触らない（exit 0維持）。

- [ ] **Step 4: 成功を確認する**

Run: `cargo test --test agent_contract -- --nocapture`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add tests/agent_contract.rs
git commit -m "test: add agent contract exit code E2E"
```

### Task 7: dry-run無副作用ピン＋Safe+quits決着

**Files:**
- Modify: `src/unattended.rs:631-655`
- Test: `tests/dry_run.rs`, `tests/history.rs`

- [ ] **Step 1: dry-runのhistoryなしを既存テストに足す**

既存 `tests/history.rs:122 dry_run_does_not_record_history` は `clean caches` 系のみ。`hint` フロー未カバーなので、同ファイルのパターン（temp HOME＋`sasurahime(tmp.path())`＋`history.json` 不在確認）で `clean hints --dry-run` 相当のケースを1件追加する。`hint` は対話必須のため、非TTYでは `gate_skipped` でスキップされることを前提に「history.jsonが作られない」ことだけをassertする：

```rust
#[test]
fn hints_dry_run_writes_no_history() {
    let tmp = tempfile::TempDir::new().unwrap();
    let output = common::sasurahime(tmp.path())
        .args(["clean", "hints", "--dry-run"])
        .output()
        .unwrap();
    let _ = common::combined_output(&output);
    let history_path = tmp.path().join(".local/share/sasurahime/history.json");
    assert!(!history_path.exists(), "hint dry-run must not write history");
}
```

- [ ] **Step 2: 実行して結果を見る**

Run: `cargo test --test history hints_dry_run -- --nocapture`
Expected: PASS（既に正しければピンとして残す）／ FAIL（書いていれば修正対象。`src/main.rs:run_hint_flow` のdry_run到達を確認する）

- [ ] **Step 3: Safe+quits非対称を決着させる**

`src/unattended.rs:631-655` のコメント（Safe quitsはregistry駆動でrun維持、Yesでは除外）を読み、以下どちらかに決める：

A. 直さず明記（デフォルト）：`docs/AGENT-CONTRACT.md` §4に1行追記する。
B. 修正する：`UnattendedPolicy::Auto/All` でもSafe quitsを `NeverUnattended` にする（テスト更新＋CHANGELOG追記）。

判断基準：実際にSafe+quitsなクリーナーが存在しない（現在0件）ならA。存在するならB。

- [ ] **Step 4: Commit**

```bash
git add tests/history.rs docs/AGENT-CONTRACT.md src/unattended.rs
git commit -m "test: pin dry-run side-effect free, settle Safe-quits asymmetry"
```

### Task 8: 最終突き合わせとCI

**Files:**
- Modify: `docs/AGENT-CONTRACT.md`
- Test: full suite

- [ ] **Step 1: 文書とテストの文言を突き合わせる**

Run: `grep -rn "NeedsExplicitSelection\|NeverUnattended\|NeedsOptIn" docs/AGENT-CONTRACT.md src/unattended.rs | head -20`
Expected: 3種の名称が両方に存在する

- [ ] **Step 2: フルゲートを通す**

Run: `make ci`
Expected: PASS（fmt + clippy + tests + e2e）

- [ ] **Step 3: Commit（差分があれば）**

```bash
git add -A
git commit -m "docs: align agent contract wording with pinned behavior" || echo "nothing to commit"
```
