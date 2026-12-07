//! Colima ordered full delete (PBI 2026-12-06-06).
//!
//! Outside-In pins for the ordered teardown: the running-state probe runs
//! before the prune, the prune runs before fstrim, and no competing
//! stop/delete/uninstall ever runs without the double-confirmed fallback.
//! The fallback whole-tree delete refuses on a non-TTY stdin, and
//! `Risk::Risky` keeps colima out of every unattended run.

use std::fs;
use std::path::Path;
use tempfile::TempDir;

mod common;
use common::{combined_output, install_script, recorded_calls, sasurahime};

/// A recording `colima` fake: appends its args to `calls_colima.txt`, then
/// answers `status` with `status_exit` and everything else with 0.
fn install_colima(bin_dir: &Path, status_exit: i32) {
    let body = format!(
        "echo \"$@\" >> \"{calls}\"\nif [ \"$1\" = \"status\" ]; then exit {status_exit}; fi\nexit 0\n",
        calls = bin_dir.join("calls_colima.txt").display(),
    );
    install_script(bin_dir, "colima", &body);
}

/// A `.colima` tree with one measurable file (the prune delta is measured
/// over the tree, so the fixture must be non-empty).
fn make_colima_tree(home: &Path) {
    let dir = home.join(".colima/_lima/colima");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("keep.bin"), vec![0u8; 4096]).unwrap();
}

/// PATH with `bin_dir` first: fakes win, `/usr/bin:/bin` stays for `sh`.
fn path_with(bin_dir: &Path) -> String {
    format!("{}:/usr/bin:/bin", bin_dir.display())
}

#[test]
fn colima_ordered_calls_run_status_before_prune_before_fstrim() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    install_colima(&bin_dir, 0);
    install_script(&bin_dir, "brew", "exit 0\n");
    make_colima_tree(tmp.path());

    let output = sasurahime(tmp.path())
        .env("PATH", path_with(&bin_dir))
        .args(["--permanent", "clean", "colima"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        output.status.success(),
        "a healthy running VM must clean successfully, got:\n{combined}"
    );
    let calls = recorded_calls(&bin_dir, "colima");
    let lines: Vec<&str> = calls.lines().collect();
    let pos = |needle: &str| {
        lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or(usize::MAX)
    };
    assert!(
        lines.iter().any(|l| l.contains("status")),
        "a status probe must run before anything else, got:\n{calls}"
    );
    assert!(
        pos("status") < pos("prune --all --force"),
        "probe before prune, got:\n{calls}"
    );
    assert!(
        pos("prune --all --force") < pos("ssh -- sudo fstrim -av"),
        "prune before fstrim, got:\n{calls}"
    );
    for line in &lines {
        let first = line.split_whitespace().next().unwrap_or("");
        assert!(
            !["stop", "delete", "uninstall"].contains(&first),
            "no competing stop/delete/uninstall without the double-confirmed fallback, got: {line}"
        );
    }
}

#[test]
fn colima_stopped_vm_runs_prune_only_and_marks_the_fstrim_skip() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    install_colima(&bin_dir, 1);
    // Deterministic stopped state whatever the host runs: pgrep finds nothing.
    install_script(&bin_dir, "pgrep", "exit 1\n");
    install_script(&bin_dir, "brew", "exit 0\n");
    make_colima_tree(tmp.path());

    let output = sasurahime(tmp.path())
        .env("PATH", path_with(&bin_dir))
        .args(["--permanent", "clean", "colima"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    let calls = recorded_calls(&bin_dir, "colima");
    assert!(
        calls.contains("prune --all --force"),
        "prune still runs against a stopped VM, got:\n{calls}"
    );
    assert!(
        !calls.contains("ssh"),
        "fstrim must not run against a stopped VM, got:\n{calls}"
    );
    assert!(
        combined.contains("fstrim"),
        "the prune-only result must name the fstrim skip, got:\n{combined}"
    );
    assert!(
        !output.status.success(),
        "a prune-without-fstrim run must not look like a clean success, got:\n{combined}"
    );
}

#[test]
fn colima_brew_running_service_is_recorded_not_raced() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    install_colima(&bin_dir, 0);
    install_script(
        &bin_dir,
        "brew",
        "if [ \"$1\" = \"services\" ]; then echo \"colima started user ~/Library/LaunchAgents/homebrew.mxcl.colima.plist\"; fi\nexit 0\n",
    );
    make_colima_tree(tmp.path());

    let output = sasurahime(tmp.path())
        .env("PATH", path_with(&bin_dir))
        .args(["--permanent", "clean", "colima"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    let calls = recorded_calls(&bin_dir, "colima");
    assert!(
        calls.contains("prune --all --force"),
        "prune still runs past the racing-service warning, got:\n{calls}"
    );
    assert!(
        combined.contains("brew services"),
        "the racing service must be named, got:\n{combined}"
    );
    assert!(
        combined.contains("skipped"),
        "the racing service must ride the skip channel, got:\n{combined}"
    );
}

#[test]
fn colima_fallback_full_delete_refuses_on_a_non_tty() {
    // No colima on PATH: the fallback whole-tree delete is the only path,
    // and a non-TTY stdin cannot answer even the first confirm.
    let tmp = TempDir::new().unwrap();
    let disk = tmp.path().join(".colima/_lima/colima/disk");
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    fs::write(&disk, b"vm disk bytes").unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "colima"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        output.status.success(),
        "a refusal is a skip, not a failure, got:\n{combined}"
    );
    assert!(
        combined.contains("[colima] not a terminal"),
        "the standard remedy must print, got:\n{combined}"
    );
    assert!(disk.exists(), "the VM disk must survive the refusal");
}

#[test]
fn colima_never_runs_under_yes() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    install_colima(&bin_dir, 0);
    make_colima_tree(tmp.path());

    let output = sasurahime(tmp.path())
        .env("PATH", path_with(&bin_dir))
        .args(["--permanent", "--yes"])
        .write_stdin("y\n")
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        !bin_dir.join("calls_colima.txt").exists(),
        "Risky colima must never run unattended, got:\n{combined}"
    );
    assert!(
        combined.contains("colima"),
        "the skip must name colima, got:\n{combined}"
    );
}

#[test]
fn colima_fallback_dry_run_names_the_double_confirmation() {
    let tmp = TempDir::new().unwrap();
    let disk = tmp.path().join(".colima/_lima/colima/disk");
    fs::create_dir_all(disk.parent().unwrap()).unwrap();
    fs::write(&disk, b"vm disk bytes").unwrap();

    let output = sasurahime(tmp.path())
        .args(["clean", "colima", "--dry-run"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(output.status.success());
    assert!(
        combined.contains("two confirmations"),
        "the dry-run plan must name the double gate, got:\n{combined}"
    );
    assert!(disk.exists(), "dry-run must not delete");
}
