use std::fs;
use tempfile::TempDir;

mod common;
use common::sasurahime;

#[test]
fn cargo_detect_reports_registry_cache_size() {
    let tmp = TempDir::new().unwrap();
    let reg = tmp.path().join(".cargo/registry/cache/index.crates.io-xxx");
    fs::create_dir_all(&reg).unwrap();
    fs::write(reg.join("dummy.crate"), b"x".repeat(4096)).unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "cargo", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("registry"), "stdout: {stdout}");
}

#[test]
fn cargo_dry_run_does_not_delete() {
    let tmp = TempDir::new().unwrap();
    let reg = tmp.path().join(".cargo/registry/cache/pkg");
    fs::create_dir_all(&reg).unwrap();
    fs::write(reg.join("dummy.crate"), b"x").unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "cargo", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(reg.join("dummy.crate").exists(), "dry-run must not delete");
}

#[test]
fn cargo_dry_run_prints_the_plan_without_claiming_a_deletion() {
    for mode_args in [&["--permanent"][..], &[]] {
        let tmp = TempDir::new().unwrap();
        let reg = tmp.path().join(".cargo/registry/cache/pkg");
        fs::create_dir_all(&reg).unwrap();
        fs::write(reg.join("dummy.crate"), b"x".repeat(4096)).unwrap();

        let output = sasurahime(tmp.path())
            .args(mode_args)
            .args(["clean", "cargo", "--dry-run"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("[dry-run]"), "stdout: {stdout}");
        for claim in ["Freed:", "Logical freed", "Permanently deleted", "Restore"] {
            assert!(!stdout.contains(claim), "{claim:?} in stdout: {stdout}");
        }
    }
}
