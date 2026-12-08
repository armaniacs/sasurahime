//! PBI 2026-12-06-08: large Manual targets (aerials壁紙＋Claude
//! VM＋Code WebStorage＋ONNXモデル).
//!
//! Layer split (Outside-In, the tests/kilo_lmstudio.rs shape):
//!
//! - **E2E**: the binary spawned with a tempdir as `HOME` — `targets`,
//!   `scan` (rows + Pros/Cons + 最終更新 + Tier2注記 + 壁紙リマインド),
//!   `clean aerials --dry-run` (numbered listing + Tier2 baseline, nothing
//!   deleted) and the non-TTY refuse (`clean aerials` without approval
//!   deletes nothing). Only the probe-less targets (`aerials`,
//!   `onnx-models`) run through the binary: `claude-vm` / `code-webstorage`
//!   carry a live-process probe that the developer machine itself could
//!   trip, so their hold legs stay in-process with mock runners.
//! - **Integration (in-process)**: the Web UI `selected_items` +
//!   `approved_confirmations` route through [`Cleaner::clean`] —
//!   approved-only deletion, the bare-selection refuse, forged-id skips,
//!   the keep-choice survival, the Running/Unknown fail-closed holds, and
//!   the Tier-2 `df` re-measurement behind a canned `df` runner.
//! - **Unit** (in `src/cleaners/large_manual.rs`): allowlist shapes, `df`
//!   parsing, Tier-2 wording, the reminder firing rule, advisory content,
//!   Manual risk, the confirmation gate.
//!
//! Deletion rides `Permanent` mode in-process (the select_port.rs
//! precedent: std::fs deletion, no real-Trash contact).

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

use sasurahime::cleaner::{CleanOptions, Cleaner};
use sasurahime::cleaners::large_manual::{LargeManualCleaner, AERIALS_REDOWNLOAD_REMINDER};
use sasurahime::cleaners::lmstudio::{LmstudioCleaner, FULL_WIPE_CONFIRMATION_ID};
use sasurahime::command::CommandRunner;
use sasurahime::format::dir_size;
use sasurahime::trash::TrashMode;

mod common;
use common::{combined_output, sasurahime, QuietReporter};

// ── fixtures ────────────────────────────────────────────────────────────────

/// 1 MiB payloads (a multiple of the APFS page, so `dir_size` measures them).
const PAYLOAD: usize = 1_048_576;

/// Writes `rel` under `base` with `PAYLOAD` fresh bytes.
fn put(base: &Path, rel: &str) -> PathBuf {
    let p = base.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, vec![1u8; PAYLOAD]).unwrap();
    p
}

fn aerials_tree(home: &Path) -> PathBuf {
    let root = home.join("Library/Application Support/com.apple.idleassetsd");
    put(&root, "videos/aerial-4k-01.mov");
    put(&root, "videos/aerial-4k-02.mov");
    fs::write(root.join("com.apple.idleassetsd.plist"), b"settings").unwrap();
    root
}

fn claude_vm_tree(home: &Path) -> PathBuf {
    let root = home.join(".claude");
    put(&root, "vm_bundles/bundle-01.qcow2");
    fs::write(root.join("settings.json"), b"{}").unwrap();
    root
}

fn code_webstorage_tree(home: &Path) -> PathBuf {
    let root = home.join("Library/Application Support/Code");
    put(&root, "WebStorage/blob-storage/blob-01");
    fs::write(root.join("settings.json"), b"{}").unwrap();
    root
}

fn onnx_tree(home: &Path) -> PathBuf {
    let root = home.join(".cache/onnx");
    put(&root, "models/model.onnx");
    put(&root, "models/model.onnx_data");
    fs::write(root.join("config.json"), b"{}").unwrap();
    root
}

fn lmstudio_tree(home: &Path) -> PathBuf {
    let root = home.join(".lmstudio");
    put(&root, "extensions/ext-a/package.bin");
    put(&root, "models/qwen/model.gguf");
    put(&root, ".internal/cache.bin");
    put(&root, "conversations/chat-1.json");
    fs::write(root.join("settings.json"), b"{}").unwrap();
    root
}

/// All four large-manual trees at once (the PBI's "大型候補11件" stand-in:
/// one numbered candidate per target, compared side by side).
fn all_trees(home: &Path) {
    aerials_tree(home);
    claude_vm_tree(home);
    code_webstorage_tree(home);
    onnx_tree(home);
}

fn approved_opts(ids: &[&str], approval: &str) -> CleanOptions {
    CleanOptions {
        trash_mode: TrashMode::Permanent,
        selected_items: Some(ids.iter().map(|s| s.to_string()).collect()),
        approved_confirmations: vec![approval.to_string()],
        ..Default::default()
    }
}

// ── mock runners (the Tier-2 df + pgrep legs) ───────────────────────────────

const DF_STDOUT: &str = "Filesystem   1024-blocks       Used  Available Capacity iused      ifree %iused  Mounted on\n/dev/disk3s1  488245288  400000000   80000000    84% 1234567 1234567890    1%   /System/Volumes/Data\n";

/// pgrep stopped (exit 1) + a canned `df -k` reading: the full Tier-2
/// re-measurement path without touching the developer machine's table.
#[derive(Clone, Copy)]
struct StoppedRunner;

impl CommandRunner for StoppedRunner {
    fn run(&self, program: &str, _args: &[&str]) -> anyhow::Result<std::process::Output> {
        match program {
            "pgrep" => Ok(output(256)),
            "df" => Ok(stdout_output(DF_STDOUT)),
            _ => anyhow::bail!("unexpected program `{program}`"),
        }
    }

    fn exists(&self, _: &str) -> bool {
        true
    }
}

fn output(code: i32) -> std::process::Output {
    std::process::Output {
        status: std::process::ExitStatus::from_raw(code),
        stdout: vec![],
        stderr: vec![],
    }
}

fn stdout_output(s: &str) -> std::process::Output {
    std::process::Output {
        status: std::process::ExitStatus::from_raw(0),
        stdout: s.as_bytes().to_vec(),
        stderr: vec![],
    }
}

// ── BDD 1 (E2E): 番号付き一覧に全候補が並ぶ ──────────────────────────────────

#[test]
fn scan_lists_all_large_manual_targets_with_notes() {
    let tmp = TempDir::new().unwrap();
    all_trees(tmp.path());

    let out = sasurahime(tmp.path())
        .arg("scan")
        .assert()
        .success()
        .get_output()
        .clone();
    let combined = combined_output(&out);
    for name in ["aerials", "claude-vm", "code-webstorage", "onnx-models"] {
        assert!(
            combined.contains(name),
            "scan must list {name}, got:\n{combined}"
        );
    }
    assert!(
        combined.contains("Manual"),
        "all four are Manual:\n{combined}"
    );
    assert!(
        combined.contains("Pros"),
        "scan carries Pros/Cons:\n{combined}"
    );
    assert!(
        combined.contains("最終更新"),
        "scan carries mtime notes:\n{combined}"
    );
    assert!(
        combined.contains("Tier2注記"),
        "scan carries the Tier-2 warning:\n{combined}"
    );
    assert!(
        combined.contains(AERIALS_REDOWNLOAD_REMINDER),
        "the wallpaper re-download reminder rides the scan advisory:\n{combined}"
    );
}

#[test]
fn targets_lists_the_four_new_names() {
    let tmp = TempDir::new().unwrap();
    let out = sasurahime(tmp.path())
        .arg("targets")
        .assert()
        .success()
        .get_output()
        .clone();
    let combined = combined_output(&out);
    for name in ["aerials", "claude-vm", "code-webstorage", "onnx-models"] {
        assert!(
            combined.contains(name),
            "targets must list {name}, got:\n{combined}"
        );
    }
}

// ── BDD 2 (E2E dry-run): 番号付き一覧＋壁紙リマインド、削除なし ──────────────

#[test]
fn dry_run_shows_numbered_list_and_deletes_nothing() {
    let tmp = TempDir::new().unwrap();
    let root = aerials_tree(tmp.path());

    let out = sasurahime(tmp.path())
        .args(["clean", "aerials", "--dry-run"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined = combined_output(&out);
    assert!(
        combined.contains("1. videos"),
        "the dry run numbers the candidates, got:\n{combined}"
    );
    assert!(
        combined.contains("Pros"),
        "the dry run shows Pros/Cons, got:\n{combined}"
    );
    assert!(
        combined.contains("Tier2実行直前再測定"),
        "the dry run re-measures the Tier-2 baseline, got:\n{combined}"
    );
    assert!(
        combined.contains("would remove"),
        "the dry run names the plan, got:\n{combined}"
    );
    assert!(root.join("videos").exists(), "a dry run deletes nothing");
}

// ── 非TTY refuse (E2E): 承認なし clean は何もしない ─────────────────────────

#[test]
fn clean_without_tty_selection_deletes_nothing() {
    let tmp = TempDir::new().unwrap();
    let root = aerials_tree(tmp.path());

    sasurahime(tmp.path())
        .args(["clean", "aerials"])
        .assert()
        .success();
    assert!(root.join("videos").exists());
    assert!(root.join("com.apple.idleassetsd.plist").exists());
}

// ── 統合: 承認分のみ一括実行 ─────────────────────────────────────────────────

#[test]
fn approved_clean_removes_only_videos_and_keeps_parent_settings() {
    let tmp = TempDir::new().unwrap();
    let root = aerials_tree(tmp.path());
    let expected = dir_size(&root.join("videos"));

    let cleaner = LargeManualCleaner::aerials(tmp.path(), Box::new(StoppedRunner));
    let result = cleaner
        .clean(
            false,
            &QuietReporter,
            &approved_opts(&["videos"], "aerials_approve"),
        )
        .unwrap();
    assert_eq!(result.bytes_freed, expected);
    assert!(!root.join("videos").exists());
    assert!(root.exists(), "the parent root is protected");
    assert!(root.join("com.apple.idleassetsd.plist").exists());
}

#[test]
fn bare_selection_without_approval_deletes_nothing() {
    let tmp = TempDir::new().unwrap();
    let root = aerials_tree(tmp.path());

    let cleaner = LargeManualCleaner::aerials(tmp.path(), Box::new(StoppedRunner));
    let opts = CleanOptions {
        trash_mode: TrashMode::Permanent,
        selected_items: Some(vec!["videos".to_string()]),
        ..Default::default()
    };
    let result = cleaner.clean(false, &QuietReporter, &opts).unwrap();
    assert_eq!(result.bytes_freed, 0);
    assert!(root.join("videos").exists());
}

#[test]
fn keep_choice_deletes_nothing() {
    // The PBI's "保持判断": an empty selection (every item kept) is a
    // no-op — the サブブラウザ-style keep decision survives the batch.
    let tmp = TempDir::new().unwrap();
    let root = onnx_tree(tmp.path());

    let cleaner = LargeManualCleaner::onnx_models(tmp.path(), Box::new(StoppedRunner));
    let opts = approved_opts(&[], "onnx_models_approve");
    let result = cleaner.clean(false, &QuietReporter, &opts).unwrap();
    assert_eq!(result.bytes_freed, 0);
    assert!(root.join("models").exists());
}

#[test]
fn forged_ids_become_skips_never_deletions() {
    let tmp = TempDir::new().unwrap();
    let root = code_webstorage_tree(tmp.path());

    struct HeldStopped;
    impl CommandRunner for HeldStopped {
        fn run(&self, program: &str, _args: &[&str]) -> anyhow::Result<std::process::Output> {
            match program {
                // Code is not running on the test machine's terms: the
                // mock says stopped so the approval gate is what is
                // pinned here, not the probe.
                "pgrep" => Ok(output(256)),
                "df" => Ok(stdout_output(DF_STDOUT)),
                _ => anyhow::bail!("unexpected program `{program}`"),
            }
        }
        fn exists(&self, _: &str) -> bool {
            true
        }
    }
    let cleaner = LargeManualCleaner::code_webstorage(tmp.path(), Box::new(HeldStopped));
    let result = cleaner
        .clean(
            false,
            &QuietReporter,
            &approved_opts(&["settings.json"], "code_webstorage_approve"),
        )
        .unwrap();
    assert_eq!(result.bytes_freed, 0);
    assert_eq!(result.skipped.len(), 1);
    assert!(root.join("WebStorage").exists());
    assert!(root.join("settings.json").exists());
}

// ── 統合: fail-closed probe (Running / Unknown → skip) ──────────────────────

/// pgrep with a fixed answer: `Live` (exit 0 → Running) or `Outage`
/// (spawn error → Unknown). Both must hold every candidate.
#[derive(Clone, Copy)]
enum ProbeState {
    Live,
    Outage,
}

#[derive(Clone, Copy)]
struct ProbeRunner {
    state: ProbeState,
}

impl CommandRunner for ProbeRunner {
    fn run(&self, program: &str, _args: &[&str]) -> anyhow::Result<std::process::Output> {
        match program {
            "pgrep" => match self.state {
                ProbeState::Live => Ok(output(0)),
                ProbeState::Outage => anyhow::bail!("failed to spawn `pgrep`"),
            },
            "df" => Ok(stdout_output(DF_STDOUT)),
            _ => anyhow::bail!("unexpected program `{program}`"),
        }
    }

    fn exists(&self, _: &str) -> bool {
        true
    }
}

#[test]
fn running_and_unknown_claude_vms_are_held() {
    for state in [ProbeState::Live, ProbeState::Outage] {
        let tmp = TempDir::new().unwrap();
        let root = claude_vm_tree(tmp.path());
        let cleaner = LargeManualCleaner::claude_vm(tmp.path(), Box::new(ProbeRunner { state }));
        let result = cleaner
            .clean(
                false,
                &QuietReporter,
                &approved_opts(&["vm_bundles"], "claude_vm_approve"),
            )
            .unwrap();
        assert_eq!(result.bytes_freed, 0, "held must free nothing");
        assert_eq!(result.skipped.len(), 1, "held must skip");
        assert!(root.join("vm_bundles").exists());
        assert!(root.join("settings.json").exists());
    }
}

#[test]
fn stopped_claude_vm_is_approved_only_deleted() {
    let tmp = TempDir::new().unwrap();
    let root = claude_vm_tree(tmp.path());
    let expected = dir_size(&root.join("vm_bundles"));

    let cleaner = LargeManualCleaner::claude_vm(tmp.path(), Box::new(StoppedRunner));
    let result = cleaner
        .clean(
            false,
            &QuietReporter,
            &approved_opts(&["vm_bundles"], "claude_vm_approve"),
        )
        .unwrap();
    assert_eq!(result.bytes_freed, expected);
    assert!(!root.join("vm_bundles").exists());
    assert!(root.join("settings.json").exists());
}

// ── 統合: selectable_items + web_confirmations の結合 ────────────────────────

#[test]
fn selection_and_approval_bind_end_to_end() {
    let tmp = TempDir::new().unwrap();
    onnx_tree(tmp.path());
    let cleaner = LargeManualCleaner::onnx_models(tmp.path(), Box::new(StoppedRunner));

    // The Web UI route: items listed, nothing pre-selected, the approval
    // offered for the selection, then the approved batch deletes.
    let items = cleaner.selectable_items().unwrap();
    assert_eq!(items.len(), 1);
    assert!(!items.iter().any(|i| i.default_selected));
    let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
    let reqs = cleaner.web_confirmations(Some(&ids), None);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].id, "onnx_models_approve");

    // The approval alone (no selection) offers nothing and deletes nothing.
    assert!(cleaner.web_confirmations(Some(&[]), None).is_empty());
    let empty_opts = approved_opts(&[], "onnx_models_approve");
    let kept = cleaner.clean(false, &QuietReporter, &empty_opts).unwrap();
    assert_eq!(kept.bytes_freed, 0);

    // The full selection + approval is the batch.
    let full_opts = CleanOptions {
        trash_mode: TrashMode::Permanent,
        selected_items: Some(ids),
        approved_confirmations: vec!["onnx_models_approve".to_string()],
        ..Default::default()
    };
    let done = cleaner.clean(false, &QuietReporter, &full_opts).unwrap();
    assert!(done.bytes_freed > 0);
}

// ── ~/.lmstudio 全量: 04部分削除と排他 (既存設計のピン) ─────────────────────

#[test]
fn lmstudio_full_wipe_stays_exclusive_to_partial() {
    // Partial selection + full approval is still partial (fail-closed
    // against approval-only escalation): conversations survive.
    let tmp = TempDir::new().unwrap();
    let root = lmstudio_tree(tmp.path());

    let partial = LmstudioCleaner::new(tmp.path(), Box::new(StoppedRunner));
    let partial_opts = CleanOptions {
        trash_mode: TrashMode::Permanent,
        selected_items: Some(vec!["models".to_string()]),
        approved_confirmations: vec![FULL_WIPE_CONFIRMATION_ID.to_string()],
        ..Default::default()
    };
    partial.clean(false, &QuietReporter, &partial_opts).unwrap();
    assert!(!root.join("models").exists());
    assert!(root.exists(), "a partial selection never wipes the root");
    assert!(root.join("conversations/chat-1.json").exists());

    // Full selection + approval is the full wipe.
    let tmp2 = TempDir::new().unwrap();
    let root2 = lmstudio_tree(tmp2.path());
    let full = LmstudioCleaner::new(tmp2.path(), Box::new(StoppedRunner));
    let full_opts = CleanOptions {
        trash_mode: TrashMode::Permanent,
        selected_items: Some(vec![
            "extensions".to_string(),
            "models".to_string(),
            ".internal".to_string(),
        ]),
        approved_confirmations: vec![FULL_WIPE_CONFIRMATION_ID.to_string()],
        ..Default::default()
    };
    full.clean(false, &QuietReporter, &full_opts).unwrap();
    assert!(
        !root2.exists(),
        "the approved full wipe removes ~/.lmstudio"
    );
}

// ── E2E: onnx dry-run (probe-less target の Tier-2 経路) ─────────────────────

#[test]
fn onnx_dry_run_lists_partial_plan_and_keeps_files() {
    let tmp = TempDir::new().unwrap();
    let root = onnx_tree(tmp.path());

    let out = sasurahime(tmp.path())
        .args(["clean", "onnx-models", "--dry-run"])
        .assert()
        .success()
        .get_output()
        .clone();
    let combined = combined_output(&out);
    assert!(
        combined.contains("1. models"),
        "numbered listing, got:\n{combined}"
    );
    assert!(
        combined.contains("部分案"),
        "partial plan, got:\n{combined}"
    );
    assert!(root.join("models/model.onnx_data").exists());
}
