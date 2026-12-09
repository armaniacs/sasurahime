use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

mod common;
use common::{sasurahime, system_root};

fn make_container(home: &Path, sub: &str, name: &str) -> PathBuf {
    let dir = home.join("Library").join(sub).join(name);
    fs::create_dir_all(dir.join("Data")).unwrap();
    fs::write(dir.join("Data/blob.bin"), vec![1u8; 8192]).unwrap();
    dir
}

#[test]
fn clean_orphan_containers_dry_run_lists_orphans_and_keeps_files() {
    let tmp = TempDir::new().unwrap();
    let gone = make_container(tmp.path(), "Containers", "com.example.sasurahimetest.gone");
    let group = make_container(
        tmp.path(),
        "Group Containers",
        "ZZZZZ99999.group.com.example.sasurahimetest.gone",
    );
    make_container(tmp.path(), "Containers", "com.apple.sasurahimetest");

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "orphan-containers", "--dry-run"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("com.example.sasurahimetest.gone"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("ZZZZZ99999.group.com.example.sasurahimetest.gone"),
        "stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains("com.apple.sasurahimetest"),
        "com.apple.* must be excluded:\n{stdout}"
    );
    assert!(gone.exists() && group.exists(), "dry-run must not delete");
}

#[test]
fn clean_orphan_containers_without_library_exits_zero() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "orphan-containers", "--dry-run"])
        .output()
        .unwrap();
    assert!(output.status.success());
}

#[test]
fn targets_lists_orphan_containers() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path()).arg("targets").output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("orphan-containers"), "stdout:\n{stdout}");
}

#[test]
fn clean_orphan_containers_rejects_all_flag() {
    let tmp = TempDir::new().unwrap();
    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "orphan-containers", "--all"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

const SECRET_URL_SCHEME: &str = "sasurahime-secret-url-scheme-7f3a";
const SECRET_VALUE: &str = "SasurahimeSecretValue7f3a";

#[test]
fn info_plist_values_other_than_identity_never_reach_output_or_logs() {
    let tmp = TempDir::new().unwrap();
    let contents = tmp.path().join("Applications/Keeper.app/Contents");
    fs::create_dir_all(&contents).unwrap();
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLSchemes</key>
            <array>
                <string>{SECRET_URL_SCHEME}</string>
            </array>
        </dict>
    </array>
    <key>SasurahimeDummyKey</key>
    <string>{SECRET_VALUE}</string>
    <key>CFBundleIdentifier</key>
    <string>com.example.sasurahimetest.keeper</string>
    <key>CFBundleName</key>
    <string>Keeper</string>
</dict>
</plist>
"#
    );
    fs::write(contents.join("Info.plist"), plist).unwrap();
    let keeper = make_container(
        tmp.path(),
        "Containers",
        "com.example.sasurahimetest.keeper",
    );
    let gone = make_container(tmp.path(), "Containers", "com.example.sasurahimetest.gone");

    let output = sasurahime(tmp.path())
        .env("RUST_LOG", "trace")
        .args(["--permanent", "clean", "orphan-containers", "--dry-run"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("com.example.sasurahimetest.gone"),
        "stdout:\n{stdout}"
    );
    // Proves that ~/Applications/Keeper.app/Contents/Info.plist was actually read.
    assert!(
        !stdout.contains("com.example.sasurahimetest.keeper"),
        "installed app's container must not be listed:\n{stdout}"
    );
    for secret in [SECRET_URL_SCHEME, SECRET_VALUE] {
        assert!(
            !stdout.contains(secret),
            "stdout leaked a forbidden test-secret value:\n{stdout}"
        );
        assert!(
            !stderr.contains(secret),
            "stderr or log leaked a forbidden test-secret value:\n{stderr}"
        );
    }
    assert!(keeper.exists() && gone.exists(), "dry-run must not delete");
}

/// Builds `~/Applications/<name>.app` and ad-hoc signs it with the given
/// application groups, so the real `codesign` output is what gets parsed.
fn make_signed_app(home: &Path, name: &str, groups: &[&str]) {
    let contents = home.join(format!("Applications/{name}.app/Contents"));
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    fs::write(
        contents.join("Info.plist"),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>CFBundleIdentifier</key><string>com.example.sasurahimetest.{name}</string>\
             <key>CFBundleExecutable</key><string>{name}</string></dict></plist>\n"
        ),
    )
    .unwrap();
    fs::copy("/usr/bin/true", contents.join("MacOS").join(name)).unwrap();
    let strings: String = groups
        .iter()
        .map(|g| format!("<string>{g}</string>"))
        .collect();
    let entitlements = home.join(format!("{name}.entitlements"));
    fs::write(
        &entitlements,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>com.apple.security.application-groups</key><array>{strings}</array>\
             </dict></plist>\n"
        ),
    )
    .unwrap();
    let status = std::process::Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--entitlements"])
        .arg(&entitlements)
        .arg(contents.parent().unwrap())
        .status()
        .unwrap();
    assert!(status.success(), "fixture signing failed");
}

#[test]
fn declared_application_groups_are_not_listed_but_true_orphans_are() {
    let tmp = TempDir::new().unwrap();
    make_signed_app(tmp.path(), "declarer", &["group.sasurahimetest.shared"]);
    make_container(
        tmp.path(),
        "Group Containers",
        "group.sasurahimetest.shared",
    );
    make_container(tmp.path(), "Group Containers", "group.is.workflow.my.app");
    make_container(
        tmp.path(),
        "Group Containers",
        "group.is.workflow.shortcuts",
    );
    make_container(tmp.path(), "Group Containers", "group.sasurahimetest.gone");

    let output = sasurahime(tmp.path())
        .args(["--permanent", "clean", "orphan-containers", "--dry-run"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("group.sasurahimetest.gone"),
        "stdout:\n{stdout}"
    );
    for kept in ["group.sasurahimetest.shared", "group.is.workflow"] {
        assert!(!stdout.contains(kept), "{kept} was listed:\n{stdout}");
    }
}

fn make_app(apps_dir: &Path, name: &str, bundle_id: &str) {
    let contents = apps_dir.join(format!("{name}.app/Contents"));
    fs::create_dir_all(&contents).unwrap();
    fs::write(
        contents.join("Info.plist"),
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>CFBundleIdentifier</key><string>{bundle_id}</string></dict></plist>\n"
        ),
    )
    .unwrap();
}

#[test]
fn ci_variable_does_not_drop_the_system_app_folders() {
    let tmp = TempDir::new().unwrap();
    let apps = system_root(tmp.path()).join("Applications");
    make_app(&apps, "Owner", "com.example.sasurahimetest.owner");
    make_container(tmp.path(), "Containers", "com.example.sasurahimetest.owner");
    make_container(tmp.path(), "Containers", "com.example.sasurahimetest.gone");

    let output = sasurahime(tmp.path())
        .env("CI", "true")
        .args(["--permanent", "clean", "orphan-containers", "--dry-run"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("com.example.sasurahimetest.gone"),
        "stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains("com.example.sasurahimetest.owner"),
        "a system app's container was listed:\n{stdout}"
    );
}

#[test]
fn unlistable_system_app_folder_reports_no_candidates() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let apps = system_root(tmp.path()).join("Applications");
    fs::create_dir_all(&apps).unwrap();
    make_container(tmp.path(), "Containers", "com.example.sasurahimetest.gone");
    fs::set_permissions(&apps, fs::Permissions::from_mode(0o000)).unwrap();

    let output = sasurahime(tmp.path())
        .env("CI", "true")
        .args(["--permanent", "clean", "orphan-containers", "--dry-run"])
        .output()
        .unwrap();

    fs::set_permissions(&apps, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains("com.example.sasurahimetest.gone"),
        "stdout:\n{stdout}"
    );
    assert!(stderr.contains("were not reported"), "stderr:\n{stderr}");
}
