use std::fs;
use tempfile::TempDir;

mod common;
use common::{combined_output, make_hint_debris, sasurahime_std as sasurahime, set_old_mtime};

#[test]
fn clean_all_skips_moderate_targets_without_include_manual() {
    let tmp = TempDir::new().unwrap();
    let spm_cache = tmp.path().join("Library/Caches/org.swift.swiftpm");
    fs::create_dir_all(&spm_cache).unwrap();
    fs::write(spm_cache.join("manifest.db"), [0u8; 4096]).unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "clean all must exit 0");
    let combined = combined_output(&output);
    assert!(
        combined.contains("Skipped spm (Moderate)"),
        "Moderate targets must be skipped with their classification, got:\n{combined}"
    );
    assert!(
        combined.contains("needs --include-manual"),
        "the skip reason must be shown, got:\n{combined}"
    );
    assert!(
        spm_cache.exists(),
        "the Moderate target must not be deleted without --include-manual"
    );
}

#[test]
fn clean_all_include_manual_cleans_moderate_targets() {
    let tmp = TempDir::new().unwrap();
    let spm_cache = tmp.path().join("Library/Caches/org.swift.swiftpm");
    fs::create_dir_all(&spm_cache).unwrap();
    fs::write(spm_cache.join("manifest.db"), [0u8; 4096]).unwrap();
    set_old_mtime(&spm_cache);

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "all", "--include-manual"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        !spm_cache.exists(),
        "--include-manual must clean the Moderate target, got:\n{combined}"
    );
    assert!(
        combined.contains("Permanently deleted: no Trash copy was kept."),
        "the audit trail must be shown, got:\n{combined}"
    );
}

#[test]
fn global_older_than_filter_skips_fresh_entries_with_a_reason() {
    let tmp = TempDir::new().unwrap();
    let spm_cache = tmp.path().join("Library/Caches/org.swift.swiftpm");
    fs::create_dir_all(&spm_cache).unwrap();
    fs::write(spm_cache.join("manifest.db"), [0u8; 4096]).unwrap();

    let output = sasurahime(tmp.path())
        .args([
            "--permanent",
            "clean",
            "all",
            "--include-manual",
            "--older-than",
            "30",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("younger than 30 day(s)"),
        "out-of-condition entries must be shown with a skip reason, got:\n{combined}"
    );
    assert!(
        spm_cache.exists(),
        "the fresh entry must not be deleted by the global filter"
    );
}

#[test]
fn global_older_than_filter_passes_old_entries() {
    let tmp = TempDir::new().unwrap();
    let spm_cache = tmp.path().join("Library/Caches/org.swift.swiftpm");
    fs::create_dir_all(&spm_cache).unwrap();
    fs::write(spm_cache.join("manifest.db"), [0u8; 4096]).unwrap();
    set_old_mtime(&spm_cache);

    let output = sasurahime(tmp.path())
        .args([
            "--permanent",
            "clean",
            "all",
            "--include-manual",
            "--older-than",
            "30",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        !spm_cache.exists(),
        "old entries must be cleaned under the global filter, got:\n{combined}"
    );
}

#[test]
fn clean_all_without_include_manual_reports_skipped_target_count() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path())
        .args(["clean", "all"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("Skipped") && combined.contains("--include-manual"),
        "the summary must report skipped targets, got:\n{combined}"
    );
    assert!(
        combined.contains("Total freed:"),
        "the total must be printed, got:\n{combined}"
    );
}

#[test]
fn clean_all_skip_lines_stream_to_stdout_and_the_count_to_stderr() {
    // Stream parity pin (PBI 2026-11-20-02, added before the flow
    // extraction): the per-target skip lines print on stdout while the
    // trailing "Skipped N target(s) that need --include-manual." count goes
    // to stderr — an arm-internal asymmetry the auto arm does not share
    // (auto renders its whole skip block on stderr). The arm's extraction
    // must not move either stream.
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path())
        .args(["clean", "all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "clean all must exit 0");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("Skipped spm (Moderate): needs --include-manual"),
        "per-target skip lines must stream to stdout, got stdout:\n{stdout}"
    );
    assert!(
        stderr.contains("target(s) that need --include-manual."),
        "the skipped-count summary must stream to stderr, got stderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Total freed:"),
        "the total must stay on stdout, got stdout:\n{stdout}"
    );
}

#[test]
fn per_cleaner_config_filters_apply_in_clean_all() {
    let tmp = TempDir::new().unwrap();
    let spm_cache = tmp.path().join("Library/Caches/org.swift.swiftpm");
    fs::create_dir_all(&spm_cache).unwrap();
    fs::write(spm_cache.join("manifest.db"), [0u8; 4096]).unwrap();
    let config_dir = tmp.path().join(".config/sasurahime");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[cleaner.spm]\nolder_than_days = 30\n",
    )
    .unwrap();

    // Fresh entry + config filter: the setting must actually apply.
    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "all", "--include-manual"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("younger than 30 day(s)"),
        "the [cleaner.*] setting must apply in clean --all, got:\n{combined}"
    );
    assert!(
        spm_cache.exists(),
        "the fresh entry must not be deleted under the config filter"
    );

    // And the ineffective-settings warning must not fire for spm anymore.
    let scan = sasurahime(tmp.path()).arg("scan").output().unwrap();
    let scan_out = format!(
        "{}{}",
        String::from_utf8_lossy(&scan.stdout),
        String::from_utf8_lossy(&scan.stderr)
    );
    assert!(
        !scan_out.contains("have no effect"),
        "effective settings must not be warned about, got:\n{scan_out}"
    );
}

#[test]
fn clean_all_include_manual_never_runs_hints() {
    // BDD (PBI 87): clean all --include-manual も hints を選ばない. The
    // opt-in that frees every other non-Safe risk cannot unlock a cleaner
    // whose clean() quits and relaunches running apps; the debris survives
    // untouched.
    let tmp = TempDir::new().unwrap();
    let debris = make_hint_debris(tmp.path());

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "all", "--include-manual"])
        .output()
        .unwrap();
    assert!(output.status.success(), "clean all must exit 0");
    let combined = combined_output(&output);
    assert!(
        combined.contains("Skipped hints (Moderate): never runs unattended"),
        "the skipped hints target must be reported with the quit-based guidance, got:\n{combined}"
    );
    assert!(
        debris.exists(),
        "the hints debris must survive --include-manual, got:\n{combined}"
    );
}
