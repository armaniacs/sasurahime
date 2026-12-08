//! PBI 2026-12-06-07: generational retention (graphify-out latest-1 generation)
//! plus video-project regenerable caches.
//!
//! E2E through the spawned binary with HOME pointed at a tempdir (the
//! default `[project-artifacts]` roots resolve to `~/Playground`, which the
//! retention cleaner reuses — no config file needed).
//!
//! Fixture (`$HOME/Playground/proj`):
//! - `graphify-out/` with three `YYYY-MM-DD` generations, root artifacts
//!   (`graph.json`, `report.html`), a protected `cache/` dir, a protected
//!   `.graphify_state` file and a protected non-date `notes/` dir.
//! - `video/` (a fake video project) with gitignore-confirmed regenerable
//!   caches (`.browsers`, `.npm-cache`, `.work`, `tmp-profile-*`,
//!   `node_modules`), protected outputs (`output/`, `remotion/src`,
//!   `public/`, manuscript, stills) and gitignore-confirmed reports
//!   (`reports/mutation`, `coverage`) next to a protected
//!   `reports/summary.md`.
//! - `plain/` (no `.gitignore`): a `.browsers` dir that must survive because
//!   the gitignore confirmation is missing (fail-closed).

use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

mod common;
use common::{combined_output, sasurahime_std as sasurahime, set_old_mtime as make_old};

fn write_sized(path: &Path) {
    fs::write(path, [0u8; 4096]).unwrap();
}

/// `$HOME/Playground/proj/graphify-out` with three generations plus protected
/// root artifacts. The newest *name* (`2026-03-15`) gets the oldest mtime on
/// purpose: name order — not mtime — decides the latest generation.
fn make_graphify_out(project: &Path) -> PathBuf {
    let root = project.join("graphify-out");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("graph.json"), b"{}").unwrap();
    fs::write(root.join("report.html"), b"<html></html>").unwrap();
    fs::write(root.join(".graphify_state"), b"state").unwrap();
    fs::create_dir_all(root.join("cache")).unwrap();
    write_sized(&root.join("cache/blob.bin"));
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::write(root.join("notes/memo.md"), b"keep me").unwrap();
    for date in ["2026-01-01", "2026-02-01", "2026-03-15"] {
        let dir = root.join(date);
        fs::create_dir_all(&dir).unwrap();
        write_sized(&dir.join("gen.bin"));
    }
    // Pin the precedence: the latest NAME has the oldest mtime, the oldest
    // name the newest mtime. A correct implementation still keeps 2026-03-15.
    make_old(&root.join("2026-03-15"));
    make_old(&root.join("2026-03-15/gen.bin"));
    root
}

/// A fake video project. Regenerable caches are gitignore-confirmed via the
/// `.gitignore` written here; everything else is allowlist-protected.
fn make_video_project(project: &Path) -> PathBuf {
    let video = project.join("video");
    fs::create_dir_all(video.join(".browsers/chrome")).unwrap();
    write_sized(&video.join(".browsers/chrome/lib.bin"));
    fs::create_dir_all(video.join(".npm-cache")).unwrap();
    write_sized(&video.join(".npm-cache/blob.bin"));
    fs::create_dir_all(video.join(".work/tmp")).unwrap();
    write_sized(&video.join(".work/tmp/blob.bin"));
    fs::create_dir_all(video.join("tmp-profile-abc123")).unwrap();
    write_sized(&video.join("tmp-profile-abc123/prefs.bin"));
    fs::create_dir_all(video.join("node_modules/pkg")).unwrap();
    fs::write(video.join("package.json"), b"{}").unwrap();
    write_sized(&video.join("node_modules/pkg/lib.js"));
    fs::create_dir_all(video.join("reports/mutation")).unwrap();
    write_sized(&video.join("reports/mutation/report.txt"));
    fs::write(video.join("reports/summary.md"), b"keep me").unwrap();
    fs::create_dir_all(video.join("coverage")).unwrap();
    write_sized(&video.join("coverage/lcov.info"));
    // Protected: outputs, sources, stills, manuscripts.
    fs::create_dir_all(video.join("output")).unwrap();
    write_sized(&video.join("output/final.mp4"));
    fs::create_dir_all(video.join("remotion/src")).unwrap();
    fs::write(video.join("remotion/src/index.ts"), b"export {}").unwrap();
    fs::create_dir_all(video.join("public")).unwrap();
    write_sized(&video.join("public/logo.png"));
    fs::create_dir_all(video.join("src")).unwrap();
    fs::write(video.join("src/main.ts"), b"export {}").unwrap();
    fs::write(video.join("script.md"), b"# manuscript").unwrap();
    write_sized(&video.join("still-01.png"));
    fs::write(
        video.join(".gitignore"),
        ".browsers\n.npm-cache/\n.work/\ntmp-profile*\nnode_modules\nreports/mutation\ncoverage\n",
    )
    .unwrap();
    video
}

fn make_fixture(home: &Path) -> PathBuf {
    let project = home.join("Playground").join("proj");
    make_graphify_out(&project);
    make_video_project(&project);
    // No .gitignore here: the .browsers dir below must survive (fail-closed).
    let plain = home.join("Playground").join("plain");
    fs::create_dir_all(plain.join(".browsers")).unwrap();
    write_sized(&plain.join(".browsers/blob.bin"));
    project
}

#[test]
fn scan_lists_retention_as_pruneable() {
    let tmp = TempDir::new().unwrap();
    make_fixture(tmp.path());

    let output = sasurahime(tmp.path()).arg("scan").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let row = stdout
        .lines()
        .find(|l| l.contains("retention"))
        .expect("retention row in the scan table");
    assert!(
        row.contains("pruneable"),
        "retention must be pruneable with generations present: {row}"
    );
}

#[test]
fn targets_lists_retention() {
    let tmp = TempDir::new().unwrap();

    let output = sasurahime(tmp.path()).arg("targets").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.lines().any(|l| l.contains("retention")),
        "`targets` must list retention, got:\n{stdout}"
    );
}

#[test]
fn clean_retention_dry_run_reports_without_deleting() {
    let tmp = TempDir::new().unwrap();
    let project = make_fixture(tmp.path());

    let output = sasurahime(tmp.path())
        .args(["clean", "retention", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);
    assert!(
        combined.contains("[dry-run] would remove:"),
        "the dry-run plan must be shown, got:\n{combined}"
    );
    assert!(
        combined.contains("2026-01-01"),
        "the older generation must be in the plan, got:\n{combined}"
    );
    assert!(
        project.join("graphify-out/2026-01-01").exists(),
        "dry-run must not delete"
    );
    assert!(
        project.join("video/.browsers").exists(),
        "dry-run must not delete video caches"
    );
}

#[test]
fn clean_retention_keeps_latest_generation_and_root_artifacts() {
    let tmp = TempDir::new().unwrap();
    let project = make_fixture(tmp.path());

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "retention"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);

    let root = project.join("graphify-out");
    assert!(
        !root.join("2026-01-01").exists(),
        "the oldest generation must go, got:\n{combined}"
    );
    assert!(
        !root.join("2026-02-01").exists(),
        "the middle generation must go, got:\n{combined}"
    );
    assert!(
        root.join("2026-03-15/gen.bin").exists(),
        "the latest generation must survive even with the oldest mtime, got:\n{combined}"
    );
    for kept in [
        "graph.json",
        "report.html",
        ".graphify_state",
        "cache/blob.bin",
        "notes/memo.md",
    ] {
        assert!(
            root.join(kept).exists(),
            "root artifact {kept} must survive, got:\n{combined}"
        );
    }
}

#[test]
fn clean_retention_removes_video_caches_but_protects_outputs_and_manuscripts() {
    let tmp = TempDir::new().unwrap();
    let project = make_fixture(tmp.path());

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "retention"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let combined = combined_output(&output);

    let video = project.join("video");
    for gone in [
        ".browsers",
        ".npm-cache",
        ".work",
        "tmp-profile-abc123",
        "node_modules",
        "reports/mutation",
        "coverage",
    ] {
        assert!(
            !video.join(gone).exists(),
            "regenerable {gone} must go, got:\n{combined}"
        );
    }
    for kept in [
        "output/final.mp4",
        "remotion/src/index.ts",
        "public/logo.png",
        "src/main.ts",
        "script.md",
        "still-01.png",
        "reports/summary.md",
        "package.json",
        ".gitignore",
    ] {
        assert!(
            video.join(kept).exists(),
            "protected {kept} must survive, got:\n{combined}"
        );
    }
}

#[test]
fn unconfirmed_caches_are_never_candidates() {
    let tmp = TempDir::new().unwrap();
    make_fixture(tmp.path());

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "retention"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let unconfirmed = tmp.path().join("Playground/plain/.browsers/blob.bin");
    assert!(
        unconfirmed.exists(),
        "a cache without .gitignore confirmation must survive, got:\n{}",
        combined_output(&output)
    );
}

#[test]
fn single_generation_is_kept() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("Playground").join("solo");
    let root = project.join("graphify-out");
    fs::create_dir_all(root.join("2026-05-01")).unwrap();
    write_sized(&root.join("2026-05-01/gen.bin"));
    fs::write(root.join("graph.json"), b"{}").unwrap();

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "retention"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(
        root.join("2026-05-01/gen.bin").exists(),
        "a lone generation is the latest and must survive"
    );
}
