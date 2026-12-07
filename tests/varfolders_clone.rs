// PBI 2026-12-06-02: the `varfolders-clone` target for Chrome
// `code_sign_clone.*` APFS-clone remnants under /private/var/folders, with
// honest two-axis freed reporting (logical du-sum vs physical df-delta).
//
// These E2E tests pin the CLI surface against the real binary in a tempdir
// base (SASURAHIME_VAR_FOLDERS), never the real /private/var/folders:
//
// - fake `X/com.google.Chrome.code_sign_clone/code_sign_clone.{0..2}`
//   debris plus the parent X dir and a sibling T dir;
// - `clean --dry-run` predicts without deleting;
// - `clean --permanent` (pgrep shadowed to "stopped") deletes ONLY the
//   clone files: X, T, the clone dir itself and every sibling survive, and
//   the two-axis display (Logical freed / Physical df delta + purgeable
//   note) is shown;
// - a live `Google Chrome` process fails closed: nothing is deleted and the
//   skip names Chrome;
// - a pgrep outage (PATH without pgrep) fails closed with the Unknown
//   warning;
// - `targets` lists `varfolders-clone`, `scan` shows its row.
//
// Self-contained: the spawn helper lives in this file (tests/common is
// read-only for this PBI — usable, not editable — and it pins PATH without
// a var-folders override).

use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// 1 MiB of debris per clone file (a multiple of the APFS page, so
/// `format::dir_size` — st_blocks × 512 — measures it exactly).
const CLONE_BYTES: usize = 1_048_576;

/// Spawns the crate binary with a tempdir HOME, a pinned PATH and the
/// var-folders base override, so the child never walks the real
/// /private/var/folders or the apps installed on this machine.
fn bin(home: &Path, base: &Path, path: &str) -> std::process::Command {
    let exe = env!("CARGO_BIN_EXE_sasurahime");
    let mut cmd = std::process::Command::new(exe);
    cmd.env("HOME", home);
    cmd.env("PATH", path);
    cmd.env("SASURAHIME_VAR_FOLDERS", base);
    cmd.env("SASURAHIME_TEST_SYSTEM_ROOT", home.join("test-system-root"));
    cmd
}

fn combined_output(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Fake var-folders tree: `base/<l1>/<l2>/X/com.google.Chrome.code_sign_clone/`
/// with three 1 MiB clone files, a sibling file in X, and a sibling T dir.
fn make_clone_tree(base: &Path) -> (PathBuf, PathBuf, PathBuf, Vec<PathBuf>) {
    let x = base.join("zz").join("hashdir").join("X");
    let t = base.join("zz").join("hashdir").join("T");
    let clone_dir = x.join("com.google.Chrome.code_sign_clone");
    fs::create_dir_all(&clone_dir).unwrap();
    fs::create_dir_all(&t).unwrap();
    let mut clones = Vec::new();
    for i in 0..3 {
        let f = clone_dir.join(format!("code_sign_clone.{i}"));
        fs::write(&f, vec![0u8; CLONE_BYTES]).unwrap();
        clones.push(f);
    }
    let sibling = x.join("sibling.txt");
    fs::write(&sibling, b"sibling survives").unwrap();
    let t_file = t.join("t-data.bin");
    fs::write(&t_file, vec![0u8; CLONE_BYTES]).unwrap();
    (x, t, clone_dir, clones)
}

/// Installs a `pgrep` shadow that always exits `code` (1 = nothing running).
fn install_pgrep_shadow(dir: &Path, code: i32) {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join("pgrep");
    fs::write(&path, format!("#!/bin/sh\nexit {code}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Spawns a process named `name` (`exec -a` sets argv[0], which `pgrep -x`
/// matches, exactly like the zed-agents E2E precedent).
fn spawn_named_process(name: &str) -> std::process::Child {
    std::process::Command::new("bash")
        .args(["-c", &format!("exec -a '{name}' sleep 120")])
        .spawn()
        .expect("must spawn the fake Chrome process")
}

/// Waits until `pgrep -x name` sees the process (or times out).
fn wait_for_pgrep(name: &str) {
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

#[test]
fn dry_run_predicts_without_deleting() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("var-folders");
    let (_x, _t, _clone_dir, clones) = make_clone_tree(&base);
    // Deterministic "Chrome stopped" probe: sibling tests may hold a fake
    // Chrome on the real process table (parallel E2E), so the real pgrep
    // would flake between "would remove" and "would skip" here.
    let shadow = tmp.path().join("shadow-bin");
    install_pgrep_shadow(&shadow, 1);
    let path = format!("{}:/usr/bin:/bin", shadow.to_string_lossy());

    let output = bin(tmp.path(), &base, &path)
        .args(["clean", "--dry-run", "varfolders-clone"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        output.status.success(),
        "dry-run must succeed, got:\n{combined}"
    );
    for f in &clones {
        assert!(f.exists(), "dry-run must delete nothing, got:\n{combined}");
    }
    assert!(
        combined.contains("would remove"),
        "dry-run must show the removal plan, got:\n{combined}"
    );
}

#[test]
fn clean_deletes_only_clone_files_and_keeps_parents_with_two_axis_display() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("var-folders");
    let (x, t, clone_dir, clones) = make_clone_tree(&base);
    let sibling = x.join("sibling.txt");
    let t_file = t.join("t-data.bin");
    // Deterministic "Chrome stopped" probe regardless of the real process
    // table: a pgrep shadow that always exits 1, ahead of /usr/bin:/bin so
    // chflags and friends still resolve.
    let shadow = tmp.path().join("shadow-bin");
    install_pgrep_shadow(&shadow, 1);
    let path = format!("{}:/usr/bin:/bin", shadow.to_string_lossy());

    let output = bin(tmp.path(), &base, &path)
        .args(["--permanent", "clean", "varfolders-clone"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        output.status.success(),
        "clean must succeed, got:\n{combined}"
    );
    for f in &clones {
        assert!(!f.exists(), "clone file must be deleted, got:\n{combined}");
    }
    assert!(
        x.exists(),
        "the parent X dir must survive, got:\n{combined}"
    );
    assert!(
        clone_dir.exists(),
        "the clone container dir itself must survive (only its files go), got:\n{combined}"
    );
    assert!(
        t.exists(),
        "the sibling T dir must survive, got:\n{combined}"
    );
    assert!(
        sibling.exists(),
        "sibling files in X must survive, got:\n{combined}"
    );
    assert!(t_file.exists(), "files in T must survive, got:\n{combined}");
    assert!(
        combined.contains("Logical freed:"),
        "the two-axis display must show the logical axis, got:\n{combined}"
    );
    assert!(
        combined.contains("Physical df delta:"),
        "the two-axis display must show the physical axis, got:\n{combined}"
    );
    assert!(
        combined.contains("purgeable"),
        "the two-axis display must carry the purgeable-delay note, got:\n{combined}"
    );
}

#[test]
fn running_chrome_skips_fail_closed() {
    // Any live "Google Chrome" (the fake here, a real one on a dev machine)
    // must hold every clone file: the skip — not a deletion — is asserted.
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("var-folders");
    let (_x, _t, _clone_dir, clones) = make_clone_tree(&base);

    let mut child = spawn_named_process("Google Chrome");
    wait_for_pgrep("Google Chrome");

    let output = bin(tmp.path(), &base, "/usr/bin:/bin")
        .args(["--permanent", "clean", "varfolders-clone"])
        .output()
        .unwrap();

    child.kill().ok();
    child.wait().ok();

    let combined = combined_output(&output);
    for f in &clones {
        assert!(
            f.exists(),
            "a running Chrome must hold every clone file, got:\n{combined}"
        );
    }
    assert!(
        combined.contains("Google Chrome") && combined.contains("skipping"),
        "the run must report the Chrome skip with its reason, got:\n{combined}"
    );
}

#[test]
fn unknown_pgrep_deletes_nothing() {
    // Fail-closed BDD: with pgrep off PATH the probe is Unknown, so every
    // candidate is skipped and the warning — not a deletion — is shown.
    // --permanent proves the fail-closed holds on the destructive path too:
    // the gate returns before any deletion is attempted.
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("var-folders");
    let (_x, _t, _clone_dir, clones) = make_clone_tree(&base);
    let empty_bin = tmp.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();

    let output = bin(tmp.path(), &base, &empty_bin.to_string_lossy())
        .args(["--permanent", "clean", "varfolders-clone"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    for f in &clones {
        assert!(
            f.exists(),
            "a pgrep outage must delete nothing, got:\n{combined}"
        );
    }
    assert!(
        combined.contains("Unknown") || combined.contains("pgrep"),
        "the run must warn about the failed probe, got:\n{combined}"
    );
}

#[test]
fn targets_lists_varfolders_clone() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("var-folders");
    let output = bin(tmp.path(), &base, "/usr/bin:/bin")
        .arg("targets")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("varfolders-clone"),
        "`targets` must list the varfolders-clone target, got:\n{stdout}"
    );
}

#[test]
fn scan_shows_the_varfolders_clone_row() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("var-folders");
    make_clone_tree(&base);

    let output = bin(tmp.path(), &base, "/usr/bin:/bin")
        .arg("scan")
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        combined.contains("varfolders-clone"),
        "scan must show the varfolders-clone row, got:\n{combined}"
    );
}
