//! PBI 2026-12-06-03: Python toolchain recovery (.venv detection +
//! venv-first uv prune order) and the sccache target.
//!
//! BDD scenarios (red first, Outside-In):
//! - stale `.venv` (pyvenv.cfg-paired) projects are detected as
//!   project-artifacts and only the `.venv` dir is removed (sources +
//!   `.git` kept);
//! - `clean python-toolchain` deletes the venvs BEFORE `uv cache prune
//!   --force` runs (prune-first is forbidden: it leaves ~1.5G behind);
//! - `~/Library/Caches/Mozilla.sccache` shows in scan/targets and cleans
//!   as one directory unit.

use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

mod common;
use common::{combined_output, install_script, recorded_calls, sasurahime, set_old_mtime};

/// A stale Python project: old sources next to a `.venv` carrying the
/// `pyvenv.cfg` marker a real venv always has.
fn make_old_venv_project(home: &Path, name: &str) -> PathBuf {
    let project = home.join("Playground").join(name);
    let venv = project.join(".venv");
    fs::create_dir_all(venv.join("lib/python3.12/site-packages")).unwrap();
    fs::write(
        venv.join("pyvenv.cfg"),
        "home = /usr/local/bin\nversion = 3.12.0\n",
    )
    .unwrap();
    fs::write(
        venv.join("lib/python3.12/site-packages/mod.py"),
        vec![0u8; 4096],
    )
    .unwrap();
    fs::write(project.join("main.py"), b"print('hi')\n").unwrap();
    // The venv tree itself is machine-generated: only the project sources
    // age the project.
    set_old_mtime(&project.join("main.py"));
    project
}

/// A fake `uv` that records its args AND pins the venv-first order: if the
/// venv still exists when prune runs, the prune ran first (forbidden) and
/// the marker records it.
fn install_order_pinning_uv(bin_dir: &Path, venv: &Path) {
    let body = format!(
        "if [ -e \"{venv}\" ]; then echo PRUNE_FIRST >> \"{calls}\"; fi\necho \"$@\" >> \"{calls}\"\nexit 0\n",
        venv = venv.display(),
        calls = bin_dir.join("calls_uv.txt").display()
    );
    install_script(bin_dir, "uv", &body);
}

fn path_with(bin_dir: &Path) -> String {
    let original = std::env::var("PATH").unwrap_or_default();
    format!("{}:{original}", bin_dir.display())
}

#[test]
fn scan_detects_stale_venv_as_project_artifact() {
    let tmp = TempDir::new().unwrap();
    let project = make_old_venv_project(tmp.path(), "old-py");

    let output = sasurahime(tmp.path()).arg("scan").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find(|l| l.contains("project-artifacts"))
        .expect("project-artifacts row in the scan table");
    assert!(
        row.contains("pruneable"),
        "a stale .venv project must be pruneable: {row}"
    );
    assert!(project.join(".venv").exists(), "scan must never delete");
}

#[test]
fn clean_project_artifacts_removes_only_the_venv() {
    let tmp = TempDir::new().unwrap();
    let project = make_old_venv_project(tmp.path(), "old-py");

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "project-artifacts"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        !project.join(".venv").exists(),
        "the stale .venv must be removed, got:\n{combined}"
    );
    assert!(project.join("main.py").exists(), "sources must be kept");
}

#[test]
fn venv_without_pyvenv_cfg_is_not_detected() {
    // Boundary pin: a `.venv` dir without the marker is not a venv (a
    // hand-made dir, a partial download) and must survive.
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("Playground").join("bare-py");
    let venv = project.join(".venv");
    fs::create_dir_all(&venv).unwrap();
    fs::write(venv.join("stray.bin"), vec![0u8; 4096]).unwrap();
    fs::write(project.join("main.py"), b"print('hi')\n").unwrap();
    set_old_mtime(&project.join("main.py"));

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "project-artifacts"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        venv.exists(),
        "a .venv without pyvenv.cfg must survive the clean"
    );
}

#[test]
fn venv_project_with_git_dir_is_fail_closed() {
    // A `.git` dir whose state cannot be verified must skip the venv
    // (fail-closed): deleting under an unknown git state risks sources.
    let tmp = TempDir::new().unwrap();
    let project = make_old_venv_project(tmp.path(), "git-py");
    fs::create_dir_all(project.join(".git/refs")).unwrap();
    fs::write(project.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "project-artifacts"])
        .output()
        .unwrap();
    // An all-skipped clean exits 1 through the single-target exit-code
    // contract (the skip channel is the signal, not a failure).
    assert_eq!(
        output.status.code(),
        Some(1),
        "an all-skipped clean exits 1"
    );
    let combined = combined_output(&output);
    assert!(
        project.join(".venv").exists(),
        "an unverifiable git checkout must keep its .venv, got:\n{combined}"
    );
    assert!(
        combined.contains("fail-closed"),
        "the skip must name the fail-closed gate, got:\n{combined}"
    );
}

#[test]
fn clean_python_toolchain_prunes_only_after_venv_deletion() {
    // The order pin: venv deletion first, `uv cache prune --force` after.
    // The fake uv records PRUNE_FIRST if the venv still exists at prune
    // time, so a prune-first regression fails here, not silently in prod.
    let tmp = TempDir::new().unwrap();
    let project = make_old_venv_project(tmp.path(), "old-py");
    let venv = project.join(".venv");
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    install_order_pinning_uv(&bin_dir, &venv);

    let output = sasurahime(tmp.path())
        .env("PATH", path_with(&bin_dir))
        .args(["--permanent", "clean", "python-toolchain"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    let calls = recorded_calls(&bin_dir, "uv");
    assert!(
        calls.contains("cache prune --force"),
        "uv cache prune --force must run, got calls:\n{calls}\ncombined:\n{combined}"
    );
    assert!(
        !calls.contains("PRUNE_FIRST"),
        "prune must never run before the venv is deleted, got calls:\n{calls}"
    );
    assert!(
        !venv.exists(),
        "the stale .venv must be deleted, got:\n{combined}"
    );
    assert!(
        project.join("main.py").exists(),
        "sources must survive the ordered clean"
    );
}

#[test]
fn clean_python_toolchain_without_uv_still_cleans_the_venv() {
    // uv missing: the venv phase still runs (fail-closed on the prune
    // half only), exit 0.
    let tmp = TempDir::new().unwrap();
    let project = make_old_venv_project(tmp.path(), "old-py");

    let output = sasurahime(tmp.path())
        .env("PATH", "/usr/bin:/bin")
        .args(["--permanent", "clean", "python-toolchain"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        !project.join(".venv").exists(),
        "the venv phase must not depend on uv, got:\n{combined}"
    );
    assert!(
        combined.contains("not found") || combined.contains("skipping"),
        "the missing uv must be reported, got:\n{combined}"
    );
}

#[test]
fn targets_lists_python_toolchain_and_sccache() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path()).arg("targets").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("python-toolchain"), "stdout: {stdout}");
    assert!(stdout.contains("sccache"), "stdout: {stdout}");
}

#[test]
fn scan_detects_sccache_cache_dir() {
    let tmp = TempDir::new().unwrap();
    let sccache = tmp.path().join("Library/Caches/Mozilla.sccache");
    fs::create_dir_all(&sccache).unwrap();
    fs::write(sccache.join("cache.bin"), vec![0u8; 4096]).unwrap();

    let output = sasurahime(tmp.path()).arg("scan").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find(|l| l.contains("sccache"))
        .expect("sccache row in the scan table");
    assert!(
        row.contains("pruneable"),
        "sccache must be pruneable: {row}"
    );
    assert!(sccache.exists(), "scan must never delete");
}

#[test]
fn clean_sccache_removes_the_dir_unit_and_keeps_siblings() {
    let tmp = TempDir::new().unwrap();
    let sccache = tmp.path().join("Library/Caches/Mozilla.sccache");
    let sibling = tmp.path().join("Library/Caches/OtherApp");
    fs::create_dir_all(&sccache).unwrap();
    fs::write(sccache.join("cache.bin"), vec![0u8; 4096]).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    fs::write(sibling.join("keep.bin"), b"x").unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "sccache"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!sccache.exists(), "the sccache dir unit must be removed");
    assert!(sibling.join("keep.bin").exists(), "siblings must survive");
}

#[test]
fn clean_sccache_dry_run_deletes_nothing() {
    let tmp = TempDir::new().unwrap();
    let sccache = tmp.path().join("Library/Caches/Mozilla.sccache");
    fs::create_dir_all(&sccache).unwrap();
    fs::write(sccache.join("cache.bin"), vec![0u8; 4096]).unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "sccache", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        sccache.join("cache.bin").exists(),
        "dry-run must not delete"
    );
}
