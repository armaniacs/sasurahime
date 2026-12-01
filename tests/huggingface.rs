use assert_cmd::Command;
use std::fs;
use tempfile::TempDir;

fn sasurahime(home: &std::path::Path) -> Command {
    let mut cmd = Command::cargo_bin("sasurahime").unwrap();
    cmd.env("HOME", home);
    cmd.env("PATH", "/usr/bin:/bin");
    cmd
}

#[test]
fn clean_huggingface_dry_run_does_not_delete() {
    let tmp = TempDir::new().unwrap();
    let hub = tmp.path().join(".cache/huggingface/hub");
    fs::create_dir_all(&hub).unwrap();
    fs::write(hub.join("model.bin"), b"dummy").unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "huggingface", "--dry-run"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(hub.exists(), "dry-run must not delete hub/");
    assert!(
        hub.join("model.bin").exists(),
        "dry-run must not delete files"
    );
}

#[test]
fn clean_huggingface_fallback_deletes_hub_contents() {
    let tmp = TempDir::new().unwrap();
    let hub = tmp.path().join(".cache/huggingface/hub");
    fs::create_dir_all(&hub).unwrap();
    fs::write(hub.join("model.bin"), b"dummy").unwrap();

    // PATH restriction keeps external tools out of the run; under
    // InteractiveOnly the clean deletes hub/ directly regardless of PATH.
    let output = sasurahime(tmp.path())
        .env("PATH", "/usr/bin:/bin")
        .args(["--permanent", "clean", "huggingface"])
        .output()
        .unwrap();

    assert!(output.status.success());
    // hub/ should exist (recreated) but contents removed
    assert!(hub.exists(), "hub/ should be recreated");
    assert!(
        !hub.join("model.bin").exists(),
        "contents should be removed"
    );
}

#[test]
fn clean_huggingface_succeeds_even_with_the_cli_installed() {
    // delete-cache is an interactive-only TUI command with no
    // non-interactive mode: the stub mimics the real CLI's refusal of the
    // unknown --yes flag (exit 2). The cleaner must still succeed by
    // deleting the hub/ directory directly instead of running the CLI.
    let tmp = TempDir::new().unwrap();
    let stub_bin = tmp.path().join("bin");
    fs::create_dir_all(&stub_bin).unwrap();
    let stub = stub_bin.join("huggingface-cli");
    fs::write(
        &stub,
        "#!/bin/sh\necho \"unrecognized arguments: --yes\" >&2\nexit 2\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();

    let hub = tmp.path().join(".cache/huggingface/hub");
    fs::create_dir_all(&hub).unwrap();
    fs::write(hub.join("model.bin"), b"dummy").unwrap();

    let output = sasurahime(tmp.path())
        .env("PATH", format!("{}:/usr/bin:/bin", stub_bin.display()))
        .args(["--permanent", "clean", "huggingface"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "the clean must succeed without the CLI: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(hub.exists(), "hub/ should be recreated");
    assert!(
        !hub.join("model.bin").exists(),
        "contents should be removed"
    );
}

#[test]
fn clean_huggingface_rejects_unsafe_hf_home_and_falls_back() {
    let tmp = TempDir::new().unwrap();
    // Create default hub/ so the fallback path has something to clean
    let hub = tmp.path().join(".cache/huggingface/hub");
    fs::create_dir_all(&hub).unwrap();
    fs::write(hub.join("model.bin"), b"dummy").unwrap();

    // HF_HOME=/etc is blocked by is_safe_delete_target → falls back to default
    let output = sasurahime(tmp.path())
        .env("HF_HOME", "/etc")
        .env("PATH", "/usr/bin:/bin")
        .args(["--permanent", "clean", "huggingface"])
        .output()
        .unwrap();

    assert!(output.status.success());
    // fallback should have cleaned the default hub/ path
    assert!(hub.exists(), "hub/ should be recreated");
    assert!(
        !hub.join("model.bin").exists(),
        "contents should be removed via fallback"
    );
}

#[test]
fn clean_huggingface_not_found_exits_zero() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "huggingface"])
        .output()
        .unwrap();
    assert!(output.status.success());
}
