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
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tempfile::TempDir;

use sasurahime::cleaner::Cleaner;
use sasurahime::cleaners::ai_agents::AiAgentsCleaner;
use sasurahime::format::dir_size;
use sasurahime::progress::ProgressReporter;
use sasurahime::prompt::{CleanPrompt, PromptPort};

mod common;
use common::{
    aged, combined_output, permanent_opts, sasurahime_std as sasurahime, set_mtime, write_config,
    QuietReporter, TestRunner,
};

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

// ── BDD: OpenCode / Codex CLI / Gemini CLI 追加 (PBI 2026-12-02-02) ────────
//
// The agent table's new rows walk the same cleaner, so the assertions ride
// the same surfaces as the Claude scenarios above: `scan --json` for the
// aggregate, `clean ai-agents --dry-run` for the per-candidate paths (the
// dry-run names exactly the candidates, so a protected path's absence from
// that output is the fail-closed pin).

/// The new rows' roots under HOME (mirrors the table; the unit pins in
/// `src/cleaners/ai_agents.rs` pin the table itself).
const OPENCODE_ROOT: &str = ".local/share/opencode";
const CODEX_ROOT: &str = ".codex";
const GEMINI_ROOT: &str = ".gemini";

/// Writes `<home>/<root>/<rel>` with the payload size, aged `days_old`
/// days. Works for the multi-component OpenCode root and for the file
/// deep inside a two-level snapshot hash.
fn put_aged_under(home: &Path, root: &str, rel: &str, days_old: u64) -> PathBuf {
    let p = home.join(root).join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, vec![b'x'; PAYLOAD]).unwrap();
    set_mtime(&p, aged(days_old));
    p
}

/// The dry-run plan of `clean ai-agents` for `home`.
fn ai_agents_dry_run(home: &Path) -> String {
    let output = sasurahime(home)
        .args(["clean", "ai-agents", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success(), "the dry run must exit 0");
    combined_output(&output)
}

// シナリオ 1: OpenCode の堆積データだけが候補になる

#[test]
fn opencode_candidates_come_only_from_the_cache_dirs() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    // snapshot is two hash levels deep: newest_mtime must judge the whole
    // subtree from the inner files' mtimes.
    put_aged_under(
        home,
        OPENCODE_ROOT,
        "snapshot/abc123/abc123def/payload.bin",
        60,
    );
    put_aged_under(home, OPENCODE_ROOT, "shell/def456/snap.json", 60);
    put_aged_under(home, OPENCODE_ROOT, "tool-output/tool_1/out.txt", 60);
    // protected content, present and old — its age must be irrelevant
    put_aged_under(home, OPENCODE_ROOT, "worktree/d563dc/tree.file", 60);
    put_aged_under(home, OPENCODE_ROOT, "storage/migration", 60);
    put_aged_under(home, OPENCODE_ROOT, "project/config.json", 60);
    put_aged_under(home, OPENCODE_ROOT, "bin/opencode", 60);
    put_aged_under(home, OPENCODE_ROOT, "logs/run-2026.log", 40);
    let root = home.join(OPENCODE_ROOT);
    fs::write(root.join("opencode.db"), vec![b'x'; PAYLOAD]).unwrap();
    fs::write(root.join("opencode.db-wal"), b"x").unwrap();
    fs::write(root.join("opencode.db-shm"), b"x").unwrap();
    fs::write(root.join("auth.json"), b"{}").unwrap();
    fs::write(root.join("account.json"), b"{}").unwrap();

    let doc = scan_json(home);
    let entry = ai_agents_entry(&doc);
    assert_eq!(entry["status"], "pruneable", "{entry}");

    let combined = ai_agents_dry_run(home);
    for candidate in [
        ".local/share/opencode/shell",
        ".local/share/opencode/tool-output",
        ".local/share/opencode/snapshot",
    ] {
        assert!(
            combined.contains(candidate),
            "the deposition dir must be a candidate, missing {candidate}:\n{combined}"
        );
    }
    for protected in [
        "opencode.db",
        "opencode/worktree",
        "opencode/storage",
        "opencode/project",
        "opencode/bin",
        "opencode/auth.json",
        "opencode/account.json",
        "opencode/logs",
    ] {
        assert!(
            !combined.contains(protected),
            "protected {protected} must never be a candidate:\n{combined}"
        );
    }
}

// シナリオ 2: Codex CLI は未導入でもエラーにならず、導入時は log だけ

#[test]
fn codex_absent_is_silent_and_present_scans_only_the_log_dir() {
    // Part A: no ~/.codex and no other agent root — the target reports
    // "not found" and the scan exits 0 (never an error).
    let absent = TempDir::new().unwrap();
    let doc = scan_json(absent.path());
    assert_eq!(ai_agents_entry(&doc)["status"], "not found", "{doc}");

    // Part B: an installed-looking ~/.codex — only `log/` is a candidate;
    // auth.json and config.toml never are.
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    put_aged_under(home, CODEX_ROOT, "log/agent-20261201.log", 40);
    fs::write(home.join(CODEX_ROOT).join("auth.json"), b"{}").unwrap();
    fs::write(home.join(CODEX_ROOT).join("config.toml"), b"x").unwrap();

    let doc = scan_json(home);
    assert_eq!(ai_agents_entry(&doc)["status"], "pruneable", "{doc}");

    let combined = ai_agents_dry_run(home);
    assert!(
        combined.contains(".codex/log"),
        "codex/log must be the only candidate:\n{combined}"
    );
    assert!(
        !combined.contains("auth.json") && !combined.contains("config.toml"),
        "codex credentials/config must never be candidates:\n{combined}"
    );
}

// シナリオ 3: Gemini CLI の tmp だけが候補になる

#[test]
fn gemini_tmp_is_the_only_candidate() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    put_aged_under(home, GEMINI_ROOT, "tmp/abc123/session.json", 40);
    fs::write(home.join(GEMINI_ROOT).join("settings.json"), b"{}").unwrap();
    fs::write(home.join(GEMINI_ROOT).join("oauth_creds.json"), b"{}").unwrap();

    let doc = scan_json(home);
    assert_eq!(ai_agents_entry(&doc)["status"], "pruneable", "{doc}");

    let combined = ai_agents_dry_run(home);
    assert!(
        combined.contains(".gemini/tmp"),
        "gemini/tmp must be a candidate:\n{combined}"
    );
    assert!(
        !combined.contains("settings.json") && !combined.contains("oauth_creds.json"),
        "gemini settings/credentials must never be candidates:\n{combined}"
    );
}

// シナリオ 4: SQLite 単一 DB は部分削除せず候補から除外

#[test]
fn opencode_sqlite_db_is_never_a_candidate() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let root = home.join(OPENCODE_ROOT);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("opencode.db"), vec![b'x'; PAYLOAD]).unwrap();
    fs::write(root.join("opencode.db-wal"), b"x").unwrap();
    fs::write(root.join("opencode.db-shm"), b"x").unwrap();

    // The root exists with only the db family in it: no candidates at all
    // (Clean, not an error), and no dry-run line ever names the db.
    let doc = scan_json(home);
    assert_eq!(ai_agents_entry(&doc)["status"], "clean", "{doc}");
    let combined = ai_agents_dry_run(home);
    assert!(
        !combined.contains("opencode.db"),
        "the SQLite store must never be a candidate:\n{combined}"
    );
}

// 統合: logs クリーナーとの二重計上がない

#[test]
fn logs_and_ai_agents_never_double_count_opencode_logs() {
    // The logs cleaner owns `~/.local/share/opencode/logs` (a builtin
    // target in `src/cleaners/log.rs`); the opencode row's shapes must not
    // also cover it, so one path never appears in both targets' plans.
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    put_aged_under(home, OPENCODE_ROOT, "logs/run-2026.log", 40);
    put_aged_under(home, OPENCODE_ROOT, "shell/def456/snap.json", 60);

    let logs = sasurahime(home)
        .args(["clean", "logs", "--dry-run"])
        .output()
        .unwrap();
    assert!(logs.status.success());
    let logs_out = combined_output(&logs);
    assert!(
        logs_out.contains("[opencode]") && logs_out.contains("opencode/logs"),
        "the logs target must own opencode/logs:\n{logs_out}"
    );

    let agents_out = ai_agents_dry_run(home);
    assert!(
        !agents_out.contains("opencode/logs"),
        "ai-agents must not double-count opencode/logs:\n{agents_out}"
    );
    assert!(
        agents_out.contains("opencode/shell"),
        "the opencode cache candidates must still be there:\n{agents_out}"
    );
}

// 統合: --yes (無人実行) は 3 ツール分も決して実行しない

#[test]
fn unattended_runs_never_execute_the_three_new_agents() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let shell = put_aged_under(home, OPENCODE_ROOT, "shell/def456/snap.json", 60);
    let snapshot = put_aged_under(
        home,
        OPENCODE_ROOT,
        "snapshot/abc123/abc123def/payload.bin",
        60,
    );
    let tool = put_aged_under(home, OPENCODE_ROOT, "tool-output/tool_1/out.txt", 60);
    let codex_log = put_aged_under(home, CODEX_ROOT, "log/agent-20261201.log", 40);
    let gemini_tmp = put_aged_under(home, GEMINI_ROOT, "tmp/abc123/session.json", 40);

    let output = sasurahime(home).arg("--yes").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("ai-agents (Moderate): needs an explicit selection"),
        "--yes must skip ai-agents with the new rows installed, got:\n{stdout}"
    );
    for p in [&shell, &snapshot, &tool, &codex_log, &gemini_tmp] {
        assert!(
            p.exists(),
            "--yes must delete nothing from ai-agents: {p:?}"
        );
    }

    let output = sasurahime(home)
        .args(["--permanent", "clean", "all"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("Skipped ai-agents (Moderate): needs --include-manual"),
        "clean all must skip ai-agents, got:\n{combined}"
    );
    for p in [&shell, &snapshot, &tool, &codex_log, &gemini_tmp] {
        assert!(
            p.exists(),
            "clean all must delete nothing from ai-agents: {p:?}"
        );
    }
}
