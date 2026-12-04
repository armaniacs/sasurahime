use std::fs;
use tempfile::TempDir;

mod common;
use common::{install_fake_tool, recorded_calls, sasurahime};

#[test]
fn clean_npm_calls_cache_clean_force() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    install_fake_tool(&bin_dir, "npm", true);

    let original_path = std::env::var("PATH").unwrap_or_default();
    let output = sasurahime(tmp.path())
        .env("PATH", format!("{}:{original_path}", bin_dir.display()))
        .args(["--permanent", "clean", "npm"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let calls = recorded_calls(&bin_dir, "npm");
    assert!(
        calls.contains("cache clean"),
        "expected 'cache clean', got: {calls}"
    );
    assert!(
        calls.contains("--force"),
        "expected '--force', got: {calls}"
    );
}

#[test]
fn clean_yarn_calls_cache_clean() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    install_fake_tool(&bin_dir, "yarn", true);

    let original_path = std::env::var("PATH").unwrap_or_default();
    let output = sasurahime(tmp.path())
        .env("PATH", format!("{}:{original_path}", bin_dir.display()))
        .args(["--permanent", "clean", "yarn"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let calls = recorded_calls(&bin_dir, "yarn");
    assert!(
        calls.contains("cache clean"),
        "expected 'cache clean', got: {calls}"
    );
}

#[test]
fn clean_pnpm_calls_store_prune() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    install_fake_tool(&bin_dir, "pnpm", true);

    let original_path = std::env::var("PATH").unwrap_or_default();
    let output = sasurahime(tmp.path())
        .env("PATH", format!("{}:{original_path}", bin_dir.display()))
        .args(["--permanent", "clean", "pnpm"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let calls = recorded_calls(&bin_dir, "pnpm");
    assert!(
        calls.contains("store prune"),
        "expected 'store prune', got: {calls}"
    );
}

#[test]
fn clean_npm_not_found_exits_zero() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path())
        .env("PATH", "/usr/bin:/bin")
        .args(["--permanent", "clean", "npm"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("not found") || stdout.contains("skipping"));
}
