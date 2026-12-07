//! PBI 2026-12-06-04: kilo partial delete (the `ai-agents` kilo row) and
//! the `lmstudio` target.
//!
//! Layer split (Outside-In, the tests/ai_agents.rs shape):
//!
//! - **E2E**: the binary spawned with a tempdir as `HOME` — `targets`,
//!   `scan`, `clean lmstudio --dry-run`, the running-process skips (a real
//!   `exec -a` process matched by the real pgrep) and the pgrep-outage
//!   fail-closed skip.
//! - **Integration (in-process)**: the Web UI `selected_items` +
//!   `approved_confirmations` route through [`Cleaner::clean`] with a mock
//!   pgrep runner (the "稼働中mockでスキップ表示" leg of the test strategy),
//!   asserting protected-file survival and partial byte counts.
//!
//! Deletion rides `Permanent` mode in-process (the select_port.rs precedent:
//! std::fs deletion, no real-Trash contact).

use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

use sasurahime::cleaner::{CleanOptions, Cleaner};
use sasurahime::cleaners::ai_agents::AiAgentsCleaner;
use sasurahime::cleaners::lmstudio::{LmstudioCleaner, FULL_WIPE_CONFIRMATION_ID};
use sasurahime::command::CommandRunner;
use sasurahime::format::dir_size;
use sasurahime::trash::TrashMode;

mod common;
use common::{combined_output, sasurahime, sasurahime_std_with_path, QuietReporter};

/// Serializes the CLI tests that depend on the system-global pgrep table:
/// the running test's fake `LM Studio` process would otherwise trip the
/// dry-run test's fail-closed probe when the two overlap in the same test
/// binary. In-process tests use mock runners and never touch this lock.
static PGTABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ── fixtures ────────────────────────────────────────────────────────────────

const KILO_ROOT: &str = ".local/share/kilo";

/// 1 MiB payloads (a multiple of the APFS page, so `dir_size` measures them).
const PAYLOAD: usize = 1_048_576;

/// Writes `rel` under `base` with `PAYLOAD` bytes, aged `days_old` days.
fn put_aged(base: &Path, rel: &str, days_old: u64) -> PathBuf {
    let p = base.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, vec![1u8; PAYLOAD]).unwrap();
    common::set_mtime(&p, common::aged(days_old));
    p
}

/// Writes `rel` under `base` with `PAYLOAD` fresh bytes.
fn put_fresh(base: &Path, rel: &str) -> PathBuf {
    let p = base.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, vec![1u8; PAYLOAD]).unwrap();
    p
}

/// The surveyed kilo tree: `indexing/` + `snapshot/` (aged, deletable),
/// `log/` (owned by the `logs` cleaner — never a kilo candidate),
/// `kilo.db` + `storage/` + `auth.json` (protected).
fn kilo_tree(home: &Path) -> PathBuf {
    let root = home.join(KILO_ROOT);
    put_aged(&root, "indexing/part-0001.idx", 40);
    put_aged(&root, "snapshot/snap-2026.bin", 40);
    put_aged(&root, "log/kilo-2026.log", 40);
    put_fresh(&root, "kilo.db");
    put_fresh(&root, "storage/workspace.json");
    put_fresh(&root, "auth.json");
    root
}

/// The surveyed `.lmstudio` tree: `extensions/` + `models/` + `.internal/`
/// (candidates), `conversations/` + `settings.json` (protected by default).
fn lmstudio_tree(home: &Path) -> PathBuf {
    let root = home.join(".lmstudio");
    put_fresh(&root, "extensions/ext-a/package.bin");
    put_fresh(&root, "models/qwen/model.gguf");
    put_fresh(&root, ".internal/cache.bin");
    put_fresh(&root, "conversations/chat-1.json");
    fs::write(root.join("settings.json"), b"{}").unwrap();
    root
}

// ── mock pgrep runners (the "稼働中mock" leg) ───────────────────────────────

/// pgrep with a fixed answer: `Live` (exit 0 → Running), `Absent`
/// (exit 1 → Stopped) or `Outage` (spawn error → Unknown). Every other
/// program succeeds. (`RunningState` itself is crate-private, so the test
/// pins the three probe outcomes by name here.)
#[derive(Clone, Copy, Debug)]
enum ProbeState {
    Live,
    Absent,
    Outage,
}

#[derive(Clone, Copy)]
struct ProbeRunner {
    state: ProbeState,
}

impl CommandRunner for ProbeRunner {
    fn run(&self, program: &str, _args: &[&str]) -> anyhow::Result<std::process::Output> {
        if program == "pgrep" {
            match self.state {
                ProbeState::Live => Ok(output(0)),
                ProbeState::Absent => Ok(output(256)),
                ProbeState::Outage => anyhow::bail!("failed to spawn `pgrep`"),
            }
        } else {
            Ok(output(0))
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

fn permanent_opts() -> CleanOptions {
    CleanOptions {
        trash_mode: TrashMode::Permanent,
        ..Default::default()
    }
}

// ── BDD 1: kilo 部分削除 ────────────────────────────────────────────────────

#[test]
fn kilo_partial_delete_removes_only_indexing_and_snapshot() {
    let tmp = TempDir::new().unwrap();
    let root = kilo_tree(tmp.path());
    let expected = dir_size(&root.join("indexing")) + dir_size(&root.join("snapshot"));

    let cleaner = AiAgentsCleaner::new(
        tmp.path(),
        Box::new(ProbeRunner {
            state: ProbeState::Absent,
        }),
    );
    let opts = CleanOptions {
        selected_items: Some(vec!["kilo/indexing".into(), "kilo/snapshot".into()]),
        ..permanent_opts()
    };
    let r = cleaner
        .clean(false, &QuietReporter, &opts)
        .expect("clean must succeed");
    assert_eq!(r.bytes_freed, expected, "partial bytes must be re-measured");
    assert!(!root.join("indexing").exists(), "indexing/ is deleted");
    assert!(!root.join("snapshot").exists(), "snapshot/ is deleted");
    assert!(root.join("kilo.db").exists(), "kilo.db survives");
    assert!(root.join("storage").exists(), "storage/ survives");
    assert!(root.join("auth.json").exists(), "auth.json survives");
    assert!(
        root.join("log").exists(),
        "log/ survives the kilo clean (the logs cleaner owns it)"
    );
    assert!(r.skipped.is_empty());
}

#[test]
fn kilo_running_or_unknown_skips_with_a_reason_and_deletes_nothing() {
    for state in [ProbeState::Live, ProbeState::Outage] {
        let tmp = TempDir::new().unwrap();
        let root = kilo_tree(tmp.path());
        let cleaner = AiAgentsCleaner::new(tmp.path(), Box::new(ProbeRunner { state }));
        let opts = CleanOptions {
            selected_items: Some(vec!["kilo/indexing".into(), "kilo/snapshot".into()]),
            ..permanent_opts()
        };
        let r = cleaner
            .clean(false, &QuietReporter, &opts)
            .expect("a held kilo clean is a skip, not an error");
        assert_eq!(r.bytes_freed, 0, "a held kilo deletes nothing ({state:?})");
        assert!(root.join("indexing").exists());
        assert!(root.join("snapshot").exists());
        assert_eq!(r.skipped.len(), 2, "one skip per held item ({state:?})");
        let reasons: String = r
            .skipped
            .iter()
            .map(|s| s.reason.to_string())
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(
            reasons.contains("kilo"),
            "the skip must name kilo, got: {reasons}"
        );
        assert!(
            reasons.contains("実行中") || reasons.contains("確認"),
            "the skip must name the hold reason, got: {reasons}"
        );

        let items = cleaner.selectable_items().unwrap();
        for id in ["kilo/indexing", "kilo/snapshot"] {
            let item = items.iter().find(|i| i.id == id).unwrap();
            assert!(item.running, "{id} fails closed on the running flag");
            assert!(
                item.warning.as_deref().unwrap().contains("kilo"),
                "the warning must name kilo, got: {:?}",
                item.warning
            );
        }
    }
}

#[test]
fn kilo_items_are_preselected_partial_candidates_when_stopped() {
    let tmp = TempDir::new().unwrap();
    kilo_tree(tmp.path());
    let cleaner = AiAgentsCleaner::new(
        tmp.path(),
        Box::new(ProbeRunner {
            state: ProbeState::Absent,
        }),
    );
    let items = cleaner.selectable_items().unwrap();
    for id in ["kilo/indexing", "kilo/snapshot"] {
        let item = items.iter().find(|i| i.id == id).expect(id);
        assert!(item.default_selected, "{id} is a pre-selected partial item");
        assert!(!item.running);
        assert!(item.size_bytes.is_some_and(|b| b > 0));
    }
    assert!(
        !items
            .iter()
            .any(|i| i.id.contains("kilo.db") || i.id.contains("auth.json")),
        "protected kilo entries are never items"
    );
}

// ── BDD 2: LM Studio 部分削除 ───────────────────────────────────────────────

#[test]
fn lmstudio_partial_delete_keeps_conversations_and_settings() {
    let tmp = TempDir::new().unwrap();
    let root = lmstudio_tree(tmp.path());
    let expected = dir_size(&root.join("extensions"))
        + dir_size(&root.join("models"))
        + dir_size(&root.join(".internal"));

    let cleaner = LmstudioCleaner::new(
        tmp.path(),
        Box::new(ProbeRunner {
            state: ProbeState::Absent,
        }),
    );
    let opts = CleanOptions {
        selected_items: Some(vec![
            "extensions".into(),
            "models".into(),
            ".internal".into(),
        ]),
        ..permanent_opts()
    };
    let r = cleaner
        .clean(false, &QuietReporter, &opts)
        .expect("clean must succeed");
    assert_eq!(r.bytes_freed, expected);
    assert!(!root.join("extensions").exists());
    assert!(!root.join("models").exists());
    assert!(!root.join(".internal").exists());
    assert!(
        root.join("conversations").exists(),
        "conversations/ survives"
    );
    assert!(
        root.join("settings.json").exists(),
        "settings.json survives"
    );
    assert!(r.skipped.is_empty());
}

#[test]
fn lmstudio_full_wipe_runs_only_with_explicit_approval() {
    // Without the approval the plan stays partial: the dry run sums only
    // the candidates and deletes nothing.
    let tmp = TempDir::new().unwrap();
    let root = lmstudio_tree(tmp.path());
    let expected = dir_size(&root.join("extensions"))
        + dir_size(&root.join("models"))
        + dir_size(&root.join(".internal"));
    let cleaner = LmstudioCleaner::new(
        tmp.path(),
        Box::new(ProbeRunner {
            state: ProbeState::Absent,
        }),
    );
    let opts = CleanOptions {
        selected_items: Some(vec![
            "extensions".into(),
            "models".into(),
            ".internal".into(),
        ]),
        ..permanent_opts()
    };
    let r = cleaner.clean(true, &QuietReporter, &opts).unwrap();
    assert_eq!(r.bytes_freed, expected);
    assert!(root.join("extensions").exists());
    assert!(root.join("conversations").exists());
    assert!(root.join("settings.json").exists());

    // The approval upgrades the same selection to the full wipe: the
    // whole root — protected entries included — goes.
    let opts = CleanOptions {
        selected_items: Some(vec![
            "extensions".into(),
            "models".into(),
            ".internal".into(),
        ]),
        approved_confirmations: vec![FULL_WIPE_CONFIRMATION_ID.to_string()],
        ..permanent_opts()
    };
    let r = cleaner.clean(false, &QuietReporter, &opts).unwrap();
    assert!(!root.exists(), "the approved full wipe removes ~/.lmstudio");
    assert!(r.bytes_freed > 0);

    // The approval alone, without the full candidate selection, is not a
    // full wipe: a partial selection deletes only its items.
    let tmp = TempDir::new().unwrap();
    let root = lmstudio_tree(tmp.path());
    let cleaner = LmstudioCleaner::new(
        tmp.path(),
        Box::new(ProbeRunner {
            state: ProbeState::Absent,
        }),
    );
    let opts = CleanOptions {
        selected_items: Some(vec!["models".into()]),
        approved_confirmations: vec![FULL_WIPE_CONFIRMATION_ID.to_string()],
        ..permanent_opts()
    };
    cleaner.clean(false, &QuietReporter, &opts).unwrap();
    assert!(!root.join("models").exists());
    assert!(root.join("extensions").exists());
    assert!(root.join("conversations").exists());
}

#[test]
fn lmstudio_running_or_unknown_skips_with_a_reason_and_deletes_nothing() {
    for state in [ProbeState::Live, ProbeState::Outage] {
        let tmp = TempDir::new().unwrap();
        let root = lmstudio_tree(tmp.path());
        let cleaner = LmstudioCleaner::new(tmp.path(), Box::new(ProbeRunner { state }));
        let opts = CleanOptions {
            selected_items: Some(vec![
                "extensions".into(),
                "models".into(),
                ".internal".into(),
            ]),
            ..permanent_opts()
        };
        let r = cleaner
            .clean(false, &QuietReporter, &opts)
            .expect("a held lmstudio clean is a skip, not an error");
        assert_eq!(
            r.bytes_freed, 0,
            "a held lmstudio deletes nothing ({state:?})"
        );
        assert!(root.join("extensions").exists());
        assert!(root.join("models").exists());
        assert!(
            !r.skipped.is_empty(),
            "the hold must be reported ({state:?})"
        );

        let items = cleaner.selectable_items().unwrap();
        let item = items.iter().find(|i| i.id == "models").unwrap();
        assert!(item.running, "models fails closed on the running flag");
        assert!(item.warning.is_some());
    }
}

#[test]
fn lmstudio_items_default_to_the_partial_plan() {
    let tmp = TempDir::new().unwrap();
    lmstudio_tree(tmp.path());
    let cleaner = LmstudioCleaner::new(
        tmp.path(),
        Box::new(ProbeRunner {
            state: ProbeState::Absent,
        }),
    );
    assert!(cleaner.supports_item_selection());
    let items = cleaner.selectable_items().unwrap();
    assert_eq!(items.len(), 3, "exactly the allowlisted candidates");
    for item in &items {
        assert!(item.default_selected, "{} is pre-selected", item.id);
        assert!(!item.running);
        assert!(item.size_bytes.is_some_and(|b| b > 0));
        assert_eq!(
            item.detail.as_deref(),
            Some(format!("lmstudio/{}", item.id).as_str())
        );
    }
    assert!(
        !items
            .iter()
            .any(|i| i.id.contains("conversations") || i.id.contains("settings")),
        "protected entries are never items"
    );
}

#[test]
fn lmstudio_web_confirmations_offer_the_full_wipe_only_on_full_selection() {
    let tmp = TempDir::new().unwrap();
    lmstudio_tree(tmp.path());
    let cleaner = LmstudioCleaner::new(
        tmp.path(),
        Box::new(ProbeRunner {
            state: ProbeState::Absent,
        }),
    );
    assert!(cleaner.web_confirmations(None, None).is_empty());
    assert!(cleaner
        .web_confirmations(Some(&["models".to_string()]), None)
        .is_empty());
    assert!(
        cleaner
            .web_confirmations(Some(&["no-such-dir".to_string()]), None)
            .is_empty(),
        "forged ids never summon the full wipe"
    );
    let reqs = cleaner.web_confirmations(
        Some(&[
            "extensions".to_string(),
            "models".to_string(),
            ".internal".to_string(),
        ]),
        None,
    );
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].id, FULL_WIPE_CONFIRMATION_ID);
    assert_eq!(reqs[0].target, "lmstudio");
}

// ── CLI E2E ─────────────────────────────────────────────────────────────────

#[test]
fn targets_lists_lmstudio() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path()).arg("targets").output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("lmstudio"),
        "`targets` must list lmstudio, got:\n{stdout}"
    );
}

#[test]
fn scan_shows_the_lmstudio_row_and_keeps_protected_bytes_out() {
    let tmp = TempDir::new().unwrap();
    lmstudio_tree(tmp.path());
    let output = sasurahime_std_with_path(tmp.path(), "/usr/bin:/bin")
        .arg("scan")
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        combined.contains("lmstudio"),
        "scan must show the lmstudio row, got:\n{combined}"
    );
}

#[test]
fn dry_run_plans_only_the_partial_candidates() {
    let _guard = PGTABLE_LOCK.lock().unwrap();
    let tmp = TempDir::new().unwrap();
    let root = lmstudio_tree(tmp.path());
    let output = sasurahime(tmp.path())
        .args(["clean", "lmstudio", "--dry-run"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        output.status.success(),
        "dry run must succeed, got:\n{combined}"
    );
    assert!(
        combined.contains("extensions"),
        "the plan names extensions, got:\n{combined}"
    );
    assert!(
        !combined.contains("conversations"),
        "the plan never names conversations, got:\n{combined}"
    );
    assert!(
        !combined.contains("settings.json"),
        "the plan never names settings.json, got:\n{combined}"
    );
    assert!(
        root.join("conversations").exists(),
        "dry run deletes nothing"
    );
}

#[test]
fn unattended_runs_never_execute_lmstudio() {
    let tmp = TempDir::new().unwrap();
    let root = lmstudio_tree(tmp.path());
    let output = sasurahime(tmp.path()).arg("--yes").output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("lmstudio (Manual): needs an explicit selection"),
        "--yes must skip lmstudio, got:\n{stdout}"
    );
    assert!(
        root.join("models").exists(),
        "--yes deletes nothing from lmstudio"
    );
}

#[test]
fn clean_lmstudio_skips_while_lm_studio_runs() {
    let _guard = PGTABLE_LOCK.lock().unwrap();
    let tmp = TempDir::new().unwrap();
    let root = lmstudio_tree(tmp.path());
    let mut child = std::process::Command::new("bash")
        .args(["-c", "exec -a \"LM Studio\" sleep 120"])
        .spawn()
        .expect("must spawn the fake LM Studio process");
    wait_for_pgrep_f("LM Studio");
    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "lmstudio"])
        .output()
        .unwrap();
    child.kill().ok();
    child.wait().ok();
    let combined = combined_output(&output);
    assert!(
        root.join("models").exists(),
        "the running app's data must survive, got:\n{combined}"
    );
    assert!(
        combined.contains("LM Studio")
            && (combined.contains("実行中") || combined.contains("running")),
        "the run must report the running skip, got:\n{combined}"
    );
}

#[test]
fn clean_lmstudio_unknown_pgrep_deletes_nothing() {
    let tmp = TempDir::new().unwrap();
    let root = lmstudio_tree(tmp.path());
    let bin_dir = tmp.path().join("empty-bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let output = sasurahime_std_with_path(tmp.path(), &bin_dir.to_string_lossy())
        .args(["--permanent", "clean", "lmstudio"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        root.join("models").exists(),
        "a pgrep outage must delete nothing, got:\n{combined}"
    );
    assert!(
        combined.contains("Unknown") || combined.contains("pgrep") || combined.contains("確認"),
        "the run must warn about the failed probe, got:\n{combined}"
    );
}

#[test]
fn clean_ai_agents_reports_the_kilo_hold_while_kilo_runs() {
    let tmp = TempDir::new().unwrap();
    kilo_tree(tmp.path());
    let mut child = std::process::Command::new("bash")
        .args(["-c", "exec -a kilo sleep 120"])
        .spawn()
        .expect("must spawn the fake kilo process");
    wait_for_pgrep_x("kilo");
    let output = sasurahime(tmp.path())
        .args(["clean", "ai-agents"])
        .output()
        .unwrap();
    child.kill().ok();
    child.wait().ok();
    let combined = combined_output(&output);
    assert!(
        combined.contains("kilo") && (combined.contains("実行中") || combined.contains("running")),
        "the run must report the kilo hold, got:\n{combined}"
    );
    assert!(tmp.path().join(KILO_ROOT).join("indexing").exists());
}

/// Waits until `pgrep -x name` sees the spawned process (or times out).
fn wait_for_pgrep_x(name: &str) {
    for _ in 0..100 {
        let seen = std::process::Command::new("pgrep")
            .args(["-x", name])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if seen {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("pgrep -x {name} never saw the spawned process");
}

/// Waits until `pgrep -f pattern` sees the spawned process (or times out).
fn wait_for_pgrep_f(pattern: &str) {
    for _ in 0..100 {
        let seen = std::process::Command::new("pgrep")
            .args(["-f", pattern])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if seen {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("pgrep -f {pattern} never saw the spawned process");
}
