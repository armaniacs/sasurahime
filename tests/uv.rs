use std::fs;
use tempfile::TempDir;

mod common;
use common::{install_fake_tool, sasurahime};

#[test]
fn clean_uv_spares_regular_file_named_simple_index() {
    // PBI-85: a regular file named simple-vN in ~/.cache/uv must never
    // become a deletion candidate — on the pre-fix code it entered the
    // candidates and was deleted by `--permanent clean uv`.
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    install_fake_tool(&bin_dir, "uv", false);

    let uv_cache = tmp.path().join(".cache/uv");
    fs::create_dir_all(uv_cache.join("simple-v16")).unwrap();
    fs::create_dir_all(uv_cache.join("simple-v21")).unwrap();
    fs::write(uv_cache.join("simple-v17"), b"not a dir").unwrap();

    let original_path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{}", bin_dir.display(), original_path);

    let output = sasurahime(tmp.path())
        .env("PATH", &new_path)
        .args(["--permanent", "clean", "uv"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(
        !uv_cache.join("simple-v16").exists(),
        "simple-v16 (old index) should have been deleted"
    );
    assert!(
        uv_cache.join("simple-v21").exists(),
        "simple-v21 (newest index) should remain"
    );
    assert!(
        uv_cache.join("simple-v17").exists(),
        "the regular file simple-v17 must never be deleted"
    );
}

#[test]
fn clean_uv_dry_run_does_not_delete_old_indexes() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    install_fake_tool(&bin_dir, "uv", false);

    let uv_cache = tmp.path().join(".cache/uv");
    fs::create_dir_all(uv_cache.join("simple-v16")).unwrap();
    fs::create_dir_all(uv_cache.join("simple-v21")).unwrap();

    // Prepend our fake bin dir to PATH
    let original_path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{}", bin_dir.display(), original_path);

    let output = sasurahime(tmp.path())
        .env("PATH", &new_path)
        .args(["--permanent", "clean", "uv", "--dry-run"])
        .output()
        .unwrap();

    assert!(output.status.success());
    // Files must still exist after dry-run
    assert!(
        uv_cache.join("simple-v16").exists(),
        "simple-v16 was deleted during dry-run"
    );
    assert!(
        uv_cache.join("simple-v21").exists(),
        "simple-v21 was deleted during dry-run"
    );
}

#[test]
fn clean_uv_removes_old_simple_indexes() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    install_fake_tool(&bin_dir, "uv", false);

    let uv_cache = tmp.path().join(".cache/uv");
    fs::create_dir_all(uv_cache.join("simple-v16")).unwrap();
    fs::create_dir_all(uv_cache.join("simple-v17")).unwrap();
    fs::create_dir_all(uv_cache.join("simple-v21")).unwrap();

    let original_path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{}", bin_dir.display(), original_path);

    let output = sasurahime(tmp.path())
        .env("PATH", &new_path)
        .args(["--permanent", "clean", "uv"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(
        !uv_cache.join("simple-v16").exists(),
        "simple-v16 should have been deleted"
    );
    assert!(
        !uv_cache.join("simple-v17").exists(),
        "simple-v17 should have been deleted"
    );
    assert!(
        uv_cache.join("simple-v21").exists(),
        "simple-v21 (newest) should remain"
    );
}

#[test]
fn clean_uv_not_found_exits_zero() {
    let tmp = TempDir::new().unwrap();
    // PATH with no uv binary
    let output = sasurahime(tmp.path())
        .env("PATH", "/usr/bin:/bin")
        .args(["--permanent", "clean", "uv"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("not found") || stdout.contains("skipping"));
}
