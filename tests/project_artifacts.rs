use std::fs;
use tempfile::TempDir;

mod common;
use common::{combined_output, sasurahime_std as sasurahime, set_old_mtime as make_old};

fn make_old_project(home: &std::path::Path, name: &str) -> std::path::PathBuf {
    let project = home.join("Playground").join(name);
    fs::create_dir_all(project.join("node_modules/pkg")).unwrap();
    fs::write(project.join("package.json"), b"{}").unwrap();
    fs::write(project.join("node_modules/pkg/lib.js"), [0u8; 4096]).unwrap();
    fs::write(project.join("src.js"), b"console.log(1)").unwrap();
    // The newest source update must be older than the recency window.
    make_old(&project.join("src.js"));
    make_old(&project.join("package.json"));
    project
}

fn make_recent_project(home: &std::path::Path, name: &str) -> std::path::PathBuf {
    let project = home.join("Playground").join(name);
    fs::create_dir_all(project.join("node_modules")).unwrap();
    fs::write(project.join("package.json"), b"{}").unwrap();
    fs::write(project.join("node_modules/lib.js"), [0u8; 4096]).unwrap();
    fs::write(project.join("src.js"), b"console.log(2)").unwrap();
    project
}

#[test]
fn scan_detects_stale_project_artifacts() {
    let tmp = TempDir::new().unwrap();
    let project = make_old_project(tmp.path(), "old-app");

    let output = sasurahime(tmp.path()).arg("scan").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find(|l| l.contains("project-artifacts"))
        .expect("project-artifacts row in the scan table");
    assert!(
        row.contains("pruneable"),
        "stale artifacts must be pruneable: {row}"
    );
    assert!(
        project.join("node_modules").exists(),
        "scan must never delete"
    );
}

#[test]
fn clean_project_artifacts_dry_run_reports_without_deleting() {
    let tmp = TempDir::new().unwrap();
    let project = make_old_project(tmp.path(), "old-app");

    let output = sasurahime(tmp.path())
        .args(["clean", "project-artifacts", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("[dry-run] would remove:"),
        "the dry-run plan must be shown, got:\n{combined}"
    );
    assert!(
        combined.contains("old-app/node_modules"),
        "the artifact path must be in the plan, got:\n{combined}"
    );
    assert!(
        project.join("node_modules").exists(),
        "dry-run must not delete"
    );
}

#[test]
fn clean_project_artifacts_removes_stale_artifacts() {
    let tmp = TempDir::new().unwrap();
    let project = make_old_project(tmp.path(), "old-app");

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "project-artifacts"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        !project.join("node_modules").exists(),
        "stale artifacts must be removed, got:\n{combined}"
    );
    assert!(
        project.join("package.json").exists(),
        "the manifest must be kept"
    );
    assert!(project.join("src.js").exists(), "the source must be kept");
    assert!(
        combined.contains("Permanently deleted: no Trash copy was kept."),
        "the audit trail must be shown, got:\n{combined}"
    );
}

#[test]
fn recent_projects_are_excluded_with_a_reason() {
    let tmp = TempDir::new().unwrap();
    let recent = make_recent_project(tmp.path(), "active-app");
    let _ = make_old_project(tmp.path(), "old-app");

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "project-artifacts"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        recent.join("node_modules").exists(),
        "recent projects must not be touched, got:\n{combined}"
    );
}

#[test]
fn artifact_without_manifest_is_not_detected() {
    let tmp = TempDir::new().unwrap();
    let orphan = tmp.path().join("Playground").join("not-a-project");
    fs::create_dir_all(orphan.join("node_modules")).unwrap();
    fs::write(orphan.join("node_modules/lib.js"), [0u8; 4096]).unwrap();
    // No package.json next to node_modules.

    let output = sasurahime(tmp.path()).arg("scan").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout.lines().find(|l| l.contains("project-artifacts"));
    let not_detected = match row {
        None => true,
        Some(l) => l.contains("not found"),
    };
    assert!(
        not_detected,
        "an artifact without a manifest must not be detected, got: {:?}",
        row
    );
    assert!(orphan.join("node_modules").exists());
}

#[test]
fn yes_does_not_run_project_artifacts() {
    let tmp = TempDir::new().unwrap();
    let project = make_old_project(tmp.path(), "old-app");

    // PBI 69: the run must answer the permanent-deletion confirmation,
    // otherwise an EOF abort exits non-zero before the skip notice this
    // test pins. The helper's Command has no write_stdin, so the answer
    // is piped from a file.
    let stdin_file = tmp.path().join("yes_stdin.txt");
    fs::write(&stdin_file, "y\n").unwrap();
    let stdin = std::process::Stdio::from(fs::File::open(&stdin_file).unwrap());

    let output = sasurahime(tmp.path())
        .args(["--permanent", "--yes"])
        .stdin(stdin)
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("project-artifacts (Manual)"),
        "--yes must list project-artifacts as skipped with its classification, got:\n{combined}"
    );
    assert!(
        project.join("node_modules").exists(),
        "--yes must not run the Manual cleaner"
    );
}

#[test]
fn config_roots_and_recency_are_honored() {
    let tmp = TempDir::new().unwrap();
    let custom_root = tmp.path().join("Code");
    let project = custom_root.join("old-app");
    fs::create_dir_all(project.join("node_modules")).unwrap();
    fs::write(project.join("package.json"), b"{}").unwrap();
    fs::write(project.join("node_modules/lib.js"), [0u8; 4096]).unwrap();
    fs::write(project.join("src.js"), b"x").unwrap();
    make_old(&project.join("src.js"));
    make_old(&project.join("package.json"));
    let config_dir = tmp.path().join(".config/sasurahime");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[project-artifacts]\nroots = [\"~/Code\"]\nmax_depth = 3\nrecency_days = 7\n",
    )
    .unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "project-artifacts"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        !project.join("node_modules").exists(),
        "the configured root must be scanned, got:\n{combined}"
    );
}

// ── PBI 2026-12-06-01: worktree / TMPDIR detection + git gate ──

/// Whether `git` is runnable in this environment (PATH is pinned to
/// /usr/bin:/bin by the helper; macOS ships git there).
fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must run");
    assert!(
        output.status.success(),
        "git {args:?} failed in {}:\n{}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

/// Recursively sets every mtime under `root` (files and dirs, dotfiles
/// included) to 2020-01-01, so the whole checkout counts as stale.
fn age_tree(root: &std::path::Path) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).unwrap();
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path.clone());
            }
            make_old(&path);
        }
    }
    make_old(root);
}

fn write_rust_project(dir: &std::path::Path, name: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
    )
    .unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
}

fn write_target_with_bytes(dir: &std::path::Path, bytes: usize) {
    let target = dir.join("target/debug");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("app.bin"), vec![7u8; bytes]).unwrap();
}

/// A committed git repo with a linked worktree at `.worktrees/w1`, both
/// checkouts carrying a stale `target/` each. `.gitignore` covers
/// `target/` (and `.worktrees/`) so `git status --porcelain` is empty.
fn linked_worktree_repo(home: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let repo = home.join("Playground/foo");
    write_rust_project(&repo, "foo");
    fs::write(repo.join(".gitignore"), "/target/\n/.worktrees/\n").unwrap();
    git(&repo, &["init", "-b", "main", "-q"]);
    git(
        &repo,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "add",
            "-A",
        ],
    );
    git(
        &repo,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=test",
            "commit",
            "-qm",
            "init",
        ],
    );
    let wt = repo.join(".worktrees/w1");
    git(
        &repo,
        &["worktree", "add", "--detach", wt.to_str().unwrap(), "HEAD"],
    );
    write_target_with_bytes(&repo, 4096);
    write_target_with_bytes(&wt, 4096);
    age_tree(&repo);
    (repo, wt)
}

fn write_tmpdir_run(fake_tmp: &std::path::Path) -> std::path::PathBuf {
    let run = fake_tmp.join("opencode/aca2-runs/a");
    write_rust_project(&run, "a");
    write_target_with_bytes(&run, 4096);
    age_tree(&run);
    run
}

#[test]
fn scan_detects_worktree_and_tmpdir_targets() {
    assert!(git_available(), "git is required for the worktree fixture");
    let tmp = TempDir::new().unwrap();
    let (repo, wt) = linked_worktree_repo(tmp.path());
    let fake_tmp = tmp.path().join("fake-tmp");
    let run = write_tmpdir_run(&fake_tmp);

    let output = sasurahime(tmp.path())
        .env("TMPDIR", &fake_tmp)
        .arg("scan")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find(|l| l.contains("project-artifacts"))
        .expect("project-artifacts row in the scan table");
    assert!(
        row.contains("pruneable"),
        "worktree + TMPDIR artifacts must be pruneable: {row}"
    );
    assert!(
        stdout.contains("worktree"),
        "the scan Notes must mention worktree coverage, got:\n{stdout}"
    );

    // The dry-run plan names both artifact dirs; the worktree body and
    // its .git pointer are never listed as removals.
    let dry = sasurahime(tmp.path())
        .env("TMPDIR", &fake_tmp)
        .args(["clean", "project-artifacts", "--dry-run"])
        .output()
        .unwrap();
    assert!(dry.status.success());
    let combined = combined_output(&dry);
    assert!(
        combined.contains(&wt.join("target").display().to_string()),
        "the worktree target must be planned, got:\n{combined}"
    );
    assert!(
        combined.contains(&run.join("target").display().to_string()),
        "the TMPDIR target must be planned, got:\n{combined}"
    );
    assert!(
        !combined.contains(".git"),
        "worktree metadata must never be a removal candidate, got:\n{combined}"
    );
    assert!(repo.join("target").exists() && wt.join("target").exists());
    assert!(run.join("target").exists(), "dry-run must not delete");
}

#[test]
fn clean_skips_dirty_worktree_but_removes_clean_checkout() {
    assert!(git_available(), "git is required for the worktree fixture");
    let tmp = TempDir::new().unwrap();
    let (repo, wt) = linked_worktree_repo(tmp.path());
    // Uncommitted change in the worktree only: the main checkout stays clean.
    // Re-aged afterwards so the worktree is stale-but-dirty (the BDD Given:
    // mtimes older than the recency window plus uncommitted changes).
    fs::write(wt.join("src/main.rs"), "fn main() { dirty }\n").unwrap();
    make_old(&wt.join("src/main.rs"));
    let before = git(&repo, &["worktree", "list", "--porcelain"]);

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "project-artifacts"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "a partial skip must still exit 0 when another entry was freed"
    );
    let combined = combined_output(&output);
    assert!(
        combined.contains("file(s) skipped"),
        "the dirty worktree must be reported as skipped, got:\n{combined}"
    );
    assert!(
        combined.contains("dirty"),
        "the skip must name the dirty-worktree reason, got:\n{combined}"
    );
    assert!(
        combined.contains("git status"),
        "the skip must point at `git status`, got:\n{combined}"
    );
    assert!(
        wt.join("target").exists(),
        "the dirty worktree target must survive, got:\n{combined}"
    );
    assert!(
        !repo.join("target").exists(),
        "the clean checkout target must be removed, got:\n{combined}"
    );
    assert_eq!(
        git(&repo, &["worktree", "list", "--porcelain"]),
        before,
        "`git worktree list` must be intact after the clean"
    );
}

#[test]
fn scan_json_lists_project_artifacts_as_pruneable() {
    let tmp = TempDir::new().unwrap();
    let _ = make_old_project(tmp.path(), "old-app");
    let fake_tmp = tmp.path().join("fake-tmp");
    let run = write_tmpdir_run(&fake_tmp);

    let output = sasurahime(tmp.path())
        .env("TMPDIR", &fake_tmp)
        .args(["scan", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let doc: serde_json::Value =
        serde_json::from_str(&stdout).expect("scan --json must be valid JSON");
    let entry = doc["targets"]
        .as_array()
        .expect("targets array")
        .iter()
        .find(|t| t["name"] == "project-artifacts")
        .expect("project-artifacts entry in scan --json");
    assert_eq!(entry["status"], "pruneable");
    let root_artifact = tmp.path().join("Playground/old-app/node_modules");
    let tmpdir_artifact = run.join("target");
    let expected_min = sasurahime::format::dir_size(&root_artifact)
        + sasurahime::format::dir_size(&tmpdir_artifact);
    assert!(
        entry["size_bytes"].as_u64().unwrap_or(0) >= expected_min,
        "root + TMPDIR artifacts must both be measured: {entry} (expected at least {expected_min})"
    );
    assert!(run.join("target").exists(), "scan must never delete");
}
