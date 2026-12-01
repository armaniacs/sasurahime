//! E2E/integration tests for the `ai-agents` cleaner — the BDD acceptance
//! scenarios of PBI 2026-12-02-01 pinned from the outside (PBI Task 2).
//!
//! Layer split (tests/AGENTS.md):
//!
//! - **E2E**: the binary spawned with a tempdir as `HOME` — `scan --json`,
//!   `clean ai-agents --dry-run`, `clean ai-agents`, `--yes`, `clean all`,
//!   `targets` — asserting on exit codes, stdout and the surviving files.
//! - **Interactive selection**: the binary cannot be spawned with a mock
//!   port, and on a non-TTY stdin the shared select ritual skips, so the
//!   multi-select deletion is walked in-process through the prompt seam
//!   (`CleanPrompt::with_port`, the PBI 102 shape of tests/select_port.rs).
//!
//! Deletion rides `Permanent` mode in the in-process test (the
//! select_port.rs precedent: std::fs deletion, no real-Trash contact); the
//! trash-vs-permanent contract itself is pinned by tests/trash.rs and the
//! cleaner's unit tests. The Web UI `selected_items` route (the other
//! explicit-selection path) is pinned by the ai-agents web test in
//! tests/web.rs.

use std::fs;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

use sasurahime::cleaner::{CleanOptions, Cleaner};
use sasurahime::cleaners::ai_agents::AiAgentsCleaner;
use sasurahime::command::CommandRunner;
use sasurahime::format::dir_size;
use sasurahime::progress::ProgressReporter;
use sasurahime::prompt::{CleanPrompt, PromptPort};
use sasurahime::trash::TrashMode;

// ── fixtures ────────────────────────────────────────────────────────────────

/// A session-bearing encoded project dir name (the shape Claude Code uses;
/// the cleaner depends on no encoding rule).
const ENC: &str = "-Users-yaar-Documents-proj-a";
/// Two session stems, uuid-shaped like production.
const S1: &str = "11111111-2222-3333-4444-555555555555";
const S2: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

/// 4 KiB payloads: `format::dir_size` measures blocks×512, so a smaller
/// dummy would report 0 bytes (the physical-block floor).
const PAYLOAD: usize = 4096;

fn sasurahime(home: &Path) -> Command {
    let bin = env!("CARGO_BIN_EXE_sasurahime");
    let mut cmd = Command::new(bin);
    cmd.env("HOME", home);
    cmd.env("PATH", "/usr/bin:/bin");
    cmd
}

fn combined_output(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn set_mtime(path: &Path, mtime: SystemTime) {
    let f = if path.is_dir() {
        fs::File::open(path)
    } else {
        fs::File::options().write(true).open(path)
    }
    .unwrap_or_else(|e| panic!("fixture {path:?} must open for set_times: {e}"));
    f.set_times(fs::FileTimes::new().set_modified(mtime))
        .unwrap_or_else(|e| panic!("set_times failed on {path:?}: {e}"));
}

fn aged(days_old: u64) -> SystemTime {
    SystemTime::now() - Duration::from_secs(days_old * 86_400)
}

/// Writes `~/.claude/<rel>` with the payload size, aged `days_old` days.
fn put_aged(home: &Path, rel: &str, days_old: u64) -> PathBuf {
    let p = home.join(".claude").join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, vec![b'x'; PAYLOAD]).unwrap();
    set_mtime(&p, aged(days_old));
    p
}

/// One session candidate: `projects/<ENC>/<uuid>.jsonl` plus, when
/// `with_sibling`, the `<uuid>/` sibling directory holding one file.
fn session_fixture(
    home: &Path,
    uuid: &str,
    days_old: u64,
    with_sibling: bool,
) -> (PathBuf, Option<PathBuf>) {
    let jsonl = put_aged(home, &format!("projects/{ENC}/{uuid}.jsonl"), days_old);
    let sibling = if with_sibling {
        let d = home.join(".claude/projects").join(ENC).join(uuid);
        fs::create_dir_all(d.join("subagents")).unwrap();
        fs::write(d.join("subagents/a.json"), b"x").unwrap();
        Some(d)
    } else {
        None
    };
    (jsonl, sibling)
}

fn write_config(home: &Path, config: &str) {
    let dir = home.join(".config/sasurahime");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config.toml"), config).unwrap();
}

// ── scan --json helpers ─────────────────────────────────────────────────────

fn scan_json(home: &Path) -> serde_json::Value {
    let output = sasurahime(home).args(["scan", "--json"]).output().unwrap();
    assert!(output.status.success(), "scan --json must exit 0");
    serde_json::from_slice(&output.stdout).expect("scan --json must print one JSON document")
}

fn ai_agents_entry(doc: &serde_json::Value) -> &serde_json::Value {
    doc["targets"]
        .as_array()
        .expect("targets array")
        .iter()
        .find(|t| t["name"] == "ai-agents")
        .expect("scan --json must list the ai-agents target")
}

// ── BDD: Claude Code の残骸を検出してサイズを報告する ───────────────────────

#[test]
fn scan_reports_the_candidate_sum_and_the_allowlist_keeps_settings_out() {
    let tmp = TempDir::new().unwrap();
    let (jsonl, _) = session_fixture(tmp.path(), S1, 40, false);
    let snap = put_aged(tmp.path(), "shell-snapshots/old.sh", 40);
    fs::write(tmp.path().join(".claude/settings.json"), b"{}").unwrap();

    let doc = scan_json(tmp.path());
    let entry = ai_agents_entry(&doc);
    assert_eq!(entry["status"], "pruneable", "{entry}");
    assert_eq!(entry["risk"], "Moderate", "{entry}");
    let bytes = entry["size_bytes"]
        .as_u64()
        .expect("a pruneable target is estimable");
    assert!(
        bytes >= dir_size(&jsonl) + dir_size(&snap),
        "the reported sum must include both candidates, got {bytes}"
    );

    // The dry-run plan names exactly the allowlisted candidates: both
    // families appear, `settings.json` (outside the allowlist) never does.
    let output = sasurahime(tmp.path())
        .args(["clean", "ai-agents", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains(S1) && combined.contains(".jsonl"),
        "the session candidate must be named, got:\n{combined}"
    );
    assert!(
        combined.contains("shell-snapshots/old.sh"),
        "the cache candidate must be named, got:\n{combined}"
    );
    assert!(
        !combined.contains("settings.json"),
        "a file outside the allowlist must never become a candidate, got:\n{combined}"
    );
}

// ── the select-port mock (the PBI 102 seam shape) ───────────────────────────

/// A runner whose external calls (only `chflags`, under Permanent mode)
/// succeed; the deletion itself is std::fs under Permanent.
struct TestRunner;

impl CommandRunner for TestRunner {
    fn run(&self, program: &str, _args: &[&str]) -> anyhow::Result<std::process::Output> {
        Ok(std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: format!("{program} ok\n").into_bytes(),
            stderr: vec![],
        })
    }

    fn exists(&self, _program: &str) -> bool {
        true
    }
}

/// A reporter without live rendering: the mock port never asks for a screen.
struct QuietReporter;

impl ProgressReporter for QuietReporter {
    fn show_spinner(&self) -> bool {
        false
    }
    fn progress_init(&self, _label: &str, _total: usize) {}
    fn progress_tick(&self, _path: &Path, _current: usize, _size: u64) {}
    fn progress_finish(&self) {}
}

/// The select mock: records the (items, defaults) it is shown, then picks
/// exactly the s1 session item.
struct PickS1Port;

static SELECT_CALLS: Mutex<Vec<(Vec<String>, Vec<bool>)>> = Mutex::new(Vec::new());

impl PromptPort for PickS1Port {
    fn confirm(&self, _reporter: &dyn ProgressReporter, _prompt: &str) -> anyhow::Result<bool> {
        anyhow::bail!("the confirm path is not part of the select-port seam")
    }

    fn multi_select(
        &self,
        _name: &str,
        _reporter: &dyn ProgressReporter,
        _prompt: Option<&str>,
        items: &[String],
        defaults: &[bool],
    ) -> anyhow::Result<Option<Vec<usize>>> {
        SELECT_CALLS
            .lock()
            .unwrap()
            .push((items.to_vec(), defaults.to_vec()));
        let pick = items
            .iter()
            .position(|l| l.contains(S1))
            .expect("the s1 session item must reach the select screen");
        Ok(Some(vec![pick]))
    }
}

fn permanent_opts() -> CleanOptions {
    CleanOptions {
        trash_mode: TrashMode::Permanent,
        ..Default::default()
    }
}

// ── BDD: セッション履歴は対話選択したものだけ ───────────────────────────────

#[test]
fn interactive_select_deletes_only_the_chosen_session_with_its_sibling_dir() {
    let tmp = TempDir::new().unwrap();
    let (s1_jsonl, s1_sibling) = session_fixture(tmp.path(), S1, 40, true);
    let s1_sibling = s1_sibling.expect("the fixture requested a sibling dir");
    let (s2_jsonl, _) = session_fixture(tmp.path(), S2, 40, false);
    let snap = put_aged(tmp.path(), "shell-snapshots/old.sh", 40);

    let _port = CleanPrompt::with_port(&PickS1Port);
    let result = AiAgentsCleaner::new(tmp.path(), Box::new(TestRunner))
        .clean(false, &QuietReporter, &permanent_opts())
        .expect("the interactive clean succeeds");

    {
        let calls = SELECT_CALLS.lock().unwrap();
        assert_eq!(calls.len(), 1, "the select must be consulted exactly once");
        let (labels, defaults) = &calls[0];
        // One select screen carries both candidate families...
        assert!(
            labels.iter().any(|l| l.contains("shell-snapshots/old.sh")),
            "the cache item must reach the select screen: {labels:?}"
        );
        // ...with the defaults contract: cache items pre-selected, sessions
        // never (the explicit-selection-only rule).
        for (label, default) in labels.iter().zip(defaults.iter()) {
            if label.contains(S1) || label.contains(S2) {
                assert!(!default, "a session must default to unselected: {label}");
            } else {
                assert!(default, "a cache item must default to selected: {label}");
            }
        }
    }

    // The chosen unit is gone — the jsonl AND its sibling `<uuid>/` dir —
    // and everything unselected is untouched.
    assert!(
        !s1_jsonl.exists(),
        "the selected session jsonl must be deleted"
    );
    assert!(
        !s1_sibling.exists(),
        "the sibling dir must be deleted with the selected session"
    );
    assert!(s2_jsonl.exists(), "the unselected session must survive");
    assert!(snap.exists(), "the unselected cache entry must survive");
    assert!(result.bytes_freed > 0, "freed must report the deletion");
}

// ── BDD: キャッシュ系は年齢条件を満たすものだけ自動で候補になる ─────────────

#[test]
fn cache_age_gate_only_aged_entries_are_candidates() {
    let tmp = TempDir::new().unwrap();
    put_aged(tmp.path(), "shell-snapshots/old.sh", 40);
    put_aged(tmp.path(), "shell-snapshots/new.sh", 3);

    // The dry-run plan names the aged snapshot only: 40 days is past the
    // default keep_days = 30, 3 days is not (the boundary is strict >).
    let output = sasurahime(tmp.path())
        .args(["clean", "ai-agents", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("shell-snapshots/old.sh"),
        "the aged snapshot must be a candidate, got:\n{combined}"
    );
    assert!(
        !combined.contains("new.sh"),
        "a fresh snapshot must not be a candidate, got:\n{combined}"
    );

    // A HOME holding only fresh cache entries scans clean.
    let fresh = TempDir::new().unwrap();
    put_aged(fresh.path(), "shell-snapshots/new.sh", 3);
    let doc = scan_json(fresh.path());
    assert_eq!(ai_agents_entry(&doc)["status"], "clean");
}

// ── BDD: --yes (無人実行) では決して動かない ────────────────────────────────

#[test]
fn unattended_runs_never_execute_ai_agents() {
    let tmp = TempDir::new().unwrap();
    let (jsonl, _) = session_fixture(tmp.path(), S1, 40, false);
    let snap = put_aged(tmp.path(), "shell-snapshots/old.sh", 40);

    // `sasurahime --yes`: the scan-driven unattended run reports the target
    // as explicit-selection-only and deletes nothing.
    let output = sasurahime(tmp.path()).arg("--yes").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("ai-agents (Moderate): needs an explicit selection"),
        "--yes must report ai-agents as skipped, got:\n{stdout}"
    );
    assert!(
        jsonl.exists() && snap.exists(),
        "--yes must delete nothing from ai-agents"
    );

    // `sasurahime clean all`: the registry-driven run needs the opt-in and
    // likewise deletes nothing.
    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "all"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("Skipped ai-agents (Moderate): needs --include-manual"),
        "clean all must skip ai-agents without the opt-in, got:\n{combined}"
    );
    assert!(
        jsonl.exists() && snap.exists(),
        "clean all must delete nothing from ai-agents"
    );
}

#[test]
fn clean_ai_agents_without_a_tty_skips_and_deletes_nothing() {
    // The interactive select is the only deletion path, so a plain non-TTY
    // `clean ai-agents` prints the standard remedy and deletes nothing
    // (the Task 1 handover fact, pinned E2E).
    let tmp = TempDir::new().unwrap();
    let (jsonl, _) = session_fixture(tmp.path(), S1, 40, false);
    let snap = put_aged(tmp.path(), "shell-snapshots/old.sh", 40);

    let output = sasurahime(tmp.path())
        .args(["clean", "ai-agents"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("[ai-agents] not a terminal - skipping"),
        "the standard non-interactive remedy must be shown, got:\n{combined}"
    );
    assert!(jsonl.exists() && snap.exists());
}

// ── BDD: ~/.claude が存在しない ─────────────────────────────────────────────

#[test]
fn scan_reports_ai_agents_not_found_without_claude_dir() {
    let tmp = TempDir::new().unwrap();
    let doc = scan_json(tmp.path());
    let entry = ai_agents_entry(&doc);
    assert_eq!(entry["status"], "not found", "{entry}");
    assert!(
        entry["size_bytes"].is_null(),
        "a not-found target is not estimable: {entry}"
    );
}

// ── BDD: 設定上書き ([cleaner.ai-agents] older_than_days) ───────────────────

#[test]
fn per_cleaner_older_than_days_override_moves_the_age_gate() {
    // Default keep_days = 30: a 10-day-old snapshot is not a candidate.
    let default_home = TempDir::new().unwrap();
    put_aged(default_home.path(), "shell-snapshots/snap.sh", 10);
    let doc = scan_json(default_home.path());
    assert_eq!(ai_agents_entry(&doc)["status"], "clean");

    // `[cleaner.ai-agents] older_than_days = 7` lowers the gate: the same
    // fixture becomes a candidate (Task 1's chosen mechanism: the existing
    // per-cleaner filter key, not a new [ai_agents] section).
    let tuned_home = TempDir::new().unwrap();
    put_aged(tuned_home.path(), "shell-snapshots/snap.sh", 10);
    write_config(
        tuned_home.path(),
        "[cleaner.ai-agents]\nolder_than_days = 7\n",
    );
    let doc = scan_json(tuned_home.path());
    assert_eq!(ai_agents_entry(&doc)["status"], "pruneable");
}

// ── docs 契約: targets 一覧に ai-agents が現れる ──────────────────────────

#[test]
fn targets_lists_the_ai_agents_target() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path()).arg("targets").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find(|l| l.starts_with("ai-agents"))
        .expect("targets must list ai-agents");
    assert!(
        line.contains("Claude Code"),
        "the listing must carry the target description, got: {line}"
    );
}
