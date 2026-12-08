mod common;
use common::{combined_output, sasurahime_std as sasurahime};
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

#[test]
fn batch_partial_success_still_exits_zero() {
    let tmp = TempDir::new().unwrap();
    let spm_cache = tmp.path().join("Library/Caches/org.swift.swiftpm");
    std::fs::create_dir_all(&spm_cache).unwrap();
    std::fs::write(spm_cache.join("manifest.db"), [0u8; 4096]).unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "all"])
        .output()
        .unwrap();
    let combined = combined_output(&output);
    assert!(
        output.status.success(),
        "clean all partial success must exit 0, got:\n{combined}"
    );
    assert!(
        combined.contains("Skipped spm (Moderate)"),
        "Moderate must be reported skipped, got:\n{combined}"
    );
}

#[test]
fn single_all_skipped_exits_one() {
    // Fixture note (Task 6 Step 3 investigation): `clean ios-backup` on an
    // empty HOME is NOT an all-skipped run — the backup dir is absent, so
    // the cleaner returns `CleanResult::empty` (zero entries, zero skips)
    // and exits 0. That is the contract's "clean success → 0" row
    // (docs/AGENT-CONTRACT.md §5) and matches `clean spm` /
    // `clean device-support` on an empty HOME (all `[OK]` + `Freed: 0 B`).
    // A genuine all-skipped run needs entries whose every deletion fails
    // skippably, so this pins the contract with the node-gyp read-only
    // parent fixture (the tests/generic.rs precedent): EPERM on the locked
    // parent records a failed skip per entry, `bytes == 0 + failed skip`
    // reports `exit_code() == 1`, and `run_and_exit` exits 1.
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let cache = home.join(".cache");
    let node_gyp = cache.join("node-gyp");
    std::fs::create_dir_all(&node_gyp).unwrap();
    std::fs::write(node_gyp.join("dummy"), b"x").unwrap();

    struct ReadOnlyGuard(std::path::PathBuf);
    impl Drop for ReadOnlyGuard {
        fn drop(&mut self) {
            if let Ok(meta) = std::fs::metadata(&self.0) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = std::fs::set_permissions(&self.0, perms);
            }
        }
    }
    let _read_only = {
        let mut perms = std::fs::metadata(&cache).unwrap().permissions();
        perms.set_mode(0o555);
        std::fs::set_permissions(&cache, perms).unwrap();
        ReadOnlyGuard(cache.clone())
    };

    let output = sasurahime(&home)
        .args(["--permanent", "clean", "node-gyp"])
        .output()
        .unwrap();

    // Restore before the asserts so the tempdir can be dropped cleanly.
    drop(_read_only);

    let combined = combined_output(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "all-skipped single must exit 1, got:\n{combined}"
    );
    assert!(
        node_gyp.exists(),
        "the skipped entry must survive the run, got:\n{combined}"
    );
}
