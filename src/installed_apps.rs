//! Owns everything the cleaners know about installed apps: `.app`
//! enumeration, `Info.plist` identity reads, the installed set, and the
//! canonical install roots. `orphan-containers` consumes the installed set
//! and the declared application groups
//! to spare owned containers; `app-support` consumes the identities to tell
//! leftovers of uninstalled apps from the data of installed apps. A cleaner
//! that needs installed apps must go through this module, not around it.

use crate::command::CommandRunner;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The only values taken from an app's `Info.plist`. README promises that
/// nothing else is read out of it, so do not add fields here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIdentity {
    pub bundle_id: String,
    pub name: Option<String>,
    pub display_name: Option<String>,
}

const PLIST_KEY_BUNDLE_ID: &str = "CFBundleIdentifier";
const PLIST_KEY_NAME: &str = "CFBundleName";
const PLIST_KEY_DISPLAY_NAME: &str = "CFBundleDisplayName";

/// Value of `<key>{key}</key>` when it is directly followed by a non-blank
/// `<string>`. A different `<key>` in between means the value is not a string.
fn xml_string_value(xml: &str, key: &str) -> Option<String> {
    const OPEN: &str = "<string>";
    const CLOSE: &str = "</string>";
    let key_tag = format!("<key>{key}</key>");
    let after = &xml[xml.find(&key_tag)? + key_tag.len()..];
    let open_at = after.find(OPEN)?;
    if after.find("<key>").is_some_and(|k| k < open_at) {
        return None;
    }
    let rest = &after[open_at + OPEN.len()..];
    let value = rest[..rest.find(CLOSE)?].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// `None` when `CFBundleIdentifier` is missing; the two names are optional.
pub fn parse_app_identity_from_xml(xml: &str) -> Option<AppIdentity> {
    Some(AppIdentity {
        bundle_id: xml_string_value(xml, PLIST_KEY_BUNDLE_ID)?,
        name: xml_string_value(xml, PLIST_KEY_NAME),
        display_name: xml_string_value(xml, PLIST_KEY_DISPLAY_NAME),
    })
}

/// Reads an `Info.plist`. Binary plists (magic `bplist00`) are turned into XML
/// on stdout by `plutil`, which ships with macOS, so no plist crate is needed.
/// `-o -` matters: without it `plutil -convert` rewrites the file in place.
pub fn read_app_identity(plist: &Path, runner: &dyn CommandRunner) -> Option<AppIdentity> {
    let bytes = fs::read(plist).ok()?;
    if bytes.starts_with(b"bplist00") {
        let path = plist.to_str()?;
        let out = runner
            .run("plutil", &["-convert", "xml1", "-o", "-", path])
            .ok()?;
        if !out.status.success() {
            return None;
        }
        return parse_app_identity_from_xml(std::str::from_utf8(&out.stdout).ok()?);
    }
    parse_app_identity_from_xml(std::str::from_utf8(&bytes).ok()?)
}

/// `.app` bundles directly under each root, plus one level of subfolders
/// (for example `/Applications/Setapp/*.app`). Symlinked folders are not
/// followed. Overlapping roots list each distinct bundle path once, so every
/// bundle is read once (the canonical root list makes a Utilities app visible
/// through two roots).
pub(crate) fn list_app_bundles(roots: &[PathBuf]) -> Vec<PathBuf> {
    walk_app_roots(roots, &mut Vec::new())
}

/// Like [`list_app_bundles`], also recording every path that exists but could
/// not be examined, so a caller can tell "no app there" from "unknown".
fn walk_app_roots(roots: &[PathBuf], unlisted: &mut Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for root in roots {
        for (path, is_real_dir) in list_entries(root, unlisted) {
            if is_app_named(&path) {
                match fs::metadata(&path) {
                    Ok(m) if m.is_dir() => {
                        if seen.insert(path.clone()) {
                            found.push(path);
                        }
                        continue;
                    }
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        unlisted.push(path);
                        continue;
                    }
                    _ => {}
                }
            }
            if !is_real_dir {
                // A symlinked folder may hold apps this walk cannot see;
                // record it so callers withhold instead of judging blind.
                // Plain files are not app holders and stay ignored.
                if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                    && fs::metadata(&path).is_ok_and(|m| m.is_dir())
                {
                    unlisted.push(path);
                }
                continue;
            }
            for (sub_path, _) in list_entries(&path, unlisted) {
                if !is_app_named(&sub_path) {
                    continue;
                }
                match fs::metadata(&sub_path) {
                    Ok(m) if m.is_dir() => {
                        if seen.insert(sub_path.clone()) {
                            found.push(sub_path);
                        }
                    }
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => unlisted.push(sub_path),
                    _ => {}
                }
            }
        }
    }
    found
}

/// Case-insensitive `.app` extension; callers still require a directory, so a
/// plain file named `Foo.app` is never treated as a bundle.
fn is_app_named(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

/// Entries of `dir` with a "real directory, not a symlink" flag. A missing
/// `dir` has no entries; any other failure is recorded in `unlisted`.
fn list_entries(dir: &Path, unlisted: &mut Vec<PathBuf>) -> Vec<(PathBuf, bool)> {
    let mut found = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                unlisted.push(dir.to_path_buf());
            }
            return found;
        }
    };
    for entry in entries {
        match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
            Ok((path, file_type)) => found.push((path, file_type.is_dir())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => unlisted.push(dir.to_path_buf()),
        }
    }
    found
}

/// Bundle file names still identify an app whose `Info.plist` cannot be read.
pub(crate) fn app_bundle_stems(roots: &[PathBuf]) -> Vec<String> {
    list_app_bundles(roots)
        .iter()
        .filter_map(|app| app.file_stem().and_then(|s| s.to_str()).map(str::to_string))
        .collect()
}

/// Identities of the apps found under `app_dirs`, in directory order.
/// Bundles whose `Info.plist` cannot be read are skipped.
pub fn collect_app_identities(
    app_dirs: &[PathBuf],
    runner: &dyn CommandRunner,
) -> Vec<AppIdentity> {
    list_app_bundles(app_dirs)
        .iter()
        .filter_map(|app| read_app_identity(&app.join("Contents/Info.plist"), runner))
        .collect()
}

/// Lowercase bundle IDs of the apps found under `app_dirs`, plus the bundles
/// whose `Info.plist` exists but could not be read. A missing plist means the
/// folder is not an app (a build leftover) and stays ignored; a present but
/// unreadable plist means the inventory is incomplete, so the caller must
/// treat the second list as unverified instead of judging blind.
pub fn collect_installed_ids(
    app_dirs: &[PathBuf],
    runner: &dyn CommandRunner,
) -> (HashSet<String>, Vec<PathBuf>) {
    let mut ids = HashSet::new();
    let mut unreadable = Vec::new();
    for app in list_app_bundles(app_dirs) {
        let plist = app.join("Contents/Info.plist");
        match read_app_identity(&plist, runner) {
            Some(app) => {
                ids.insert(app.bundle_id.to_ascii_lowercase());
            }
            None if fs::symlink_metadata(&plist).is_ok() => unreadable.push(app),
            None => {}
        }
    }
    unreadable.sort();
    unreadable.dedup();
    (ids, unreadable)
}

const APP_GROUPS_KEY: &str = "com.apple.security.application-groups";

/// Parses the XML that `codesign -d --entitlements - --xml` prints. Empty
/// output means the code carries no entitlements. `None` means the output is
/// not understood, which callers must not treat as "declares nothing".
pub fn parse_application_groups(xml: &str) -> Option<Vec<String>> {
    let xml = xml.trim();
    if xml.is_empty() {
        return Some(Vec::new());
    }
    if !xml.contains("<plist") || !xml.ends_with("</plist>") {
        return None;
    }
    let key_tag = format!("<key>{APP_GROUPS_KEY}</key>");
    let mut groups = Vec::new();
    for after in xml.split(&key_tag).skip(1) {
        let after = after.trim_start();
        if after.starts_with("<array/>") {
            continue;
        }
        if after.starts_with("<string>") {
            groups.push(take_string(after)?.0);
            continue;
        }
        let mut rest = after.strip_prefix("<array>")?.trim_start();
        while !rest.starts_with("</array>") {
            let (value, tail) = take_string(rest)?;
            groups.push(value);
            rest = tail.trim_start();
        }
    }
    Some(groups)
}

fn take_string(xml: &str) -> Option<(String, &str)> {
    let (value, tail) = xml.strip_prefix("<string>")?.split_once("</string>")?;
    // Entities are not decoded; group IDs cannot contain the escaped characters.
    if value.contains(['<', '&']) {
        return None;
    }
    Some((value.to_string(), tail))
}

/// Application groups claimed by installed apps.
#[derive(Debug, Default)]
pub struct DeclaredGroups {
    pub ids: HashSet<String>,
    /// Code (or folders) whose declarations are unknown. While this is
    /// non-empty, `ids` is incomplete.
    pub unverified: Vec<PathBuf>,
}

#[derive(Debug)]
pub struct CodeBundle {
    pub path: PathBuf,
    pub nested: bool,
}

/// Every installed app and every code bundle inside it.
#[derive(Debug, Default)]
pub struct CodeInventory {
    pub bundles: Vec<CodeBundle>,
    /// Paths that could not be examined. While this is non-empty, the
    /// inventory is incomplete.
    pub unlisted: Vec<PathBuf>,
}

/// Helpers and app extensions at any depth carry their own bundle IDs and
/// entitlements. Symlinks inside an app are not followed, so versioned
/// framework aliases are walked once.
///
/// The extension list is exactly the code types that run as their own
/// process and can therefore own a sandbox container (`Containers/<id>`):
/// in-process plugins (`.bundle`, `.plugin`, `.kext`, …) share the host
/// app's container, so a folder with any other extension is descended into
/// but never inventoried as a bundle.
pub fn list_code_bundles(app_dirs: &[PathBuf]) -> CodeInventory {
    const NESTED_EXTENSIONS: &[&str] = &["app", "appex", "xpc", "systemextension"];
    let mut inventory = CodeInventory::default();
    for app in walk_app_roots(app_dirs, &mut inventory.unlisted) {
        inventory.bundles.push(CodeBundle {
            path: app.clone(),
            nested: false,
        });
        let mut pending = vec![app];
        while let Some(dir) = pending.pop() {
            for (path, is_real_dir) in list_entries(&dir, &mut inventory.unlisted) {
                if !is_real_dir {
                    continue;
                }
                let is_bundle = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| NESTED_EXTENSIONS.iter().any(|n| e.eq_ignore_ascii_case(n)));
                if is_bundle {
                    inventory.bundles.push(CodeBundle {
                        path: path.clone(),
                        nested: true,
                    });
                }
                pending.push(path);
            }
        }
    }
    inventory.unlisted.sort();
    inventory.unlisted.dedup();
    inventory
}

/// Maps `items` on a few threads: a machine easily has several hundred bundles
/// and each one may spawn a tool.
fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if items.is_empty() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8);
    let f = &f;
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(items.len().div_ceil(workers))
            .map(|chunk| scope.spawn(move || chunk.iter().map(f).collect::<Vec<_>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| {
                h.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

/// Lowercase bundle IDs of the bundles nested inside apps, plus the nested
/// bundles whose plist exists but could not be read. A nested folder with no
/// plist at all is a build leftover, not code, and stays ignored; a present
/// but unreadable plist means the inventory is incomplete, so the caller must
/// treat the second list as unverified.
pub fn collect_nested_ids(
    code: &CodeInventory,
    runner: &dyn CommandRunner,
) -> (HashSet<String>, Vec<PathBuf>) {
    let nested: Vec<&CodeBundle> = code.bundles.iter().filter(|b| b.nested).collect();
    let results = parallel_map(&nested, |bundle| {
        // Wrapped iOS bundles have no `Contents` folder.
        let found = ["Contents/Info.plist", "Info.plist"]
            .iter()
            .find_map(|rel| read_app_identity(&bundle.path.join(rel), runner));
        let examined = ["Contents/Info.plist", "Info.plist"]
            .iter()
            .any(|rel| fs::symlink_metadata(bundle.path.join(rel)).is_ok());
        (found, examined)
    });
    let mut ids = HashSet::new();
    let mut unreadable = Vec::new();
    for (bundle, (found, examined)) in nested.iter().zip(results) {
        match found {
            Some(app) => {
                ids.insert(app.bundle_id.to_ascii_lowercase());
            }
            None if examined => unreadable.push(bundle.path.clone()),
            None => {}
        }
    }
    unreadable.sort();
    unreadable.dedup();
    (ids, unreadable)
}

/// `None` when the declarations of `bundle` cannot be determined.
fn read_application_groups(
    bundle: &Path,
    nested: bool,
    runner: &dyn CommandRunner,
) -> Option<Vec<String>> {
    let path = bundle.to_str()?;
    let out = runner
        .run("codesign", &["-d", "--entitlements", "-", "--xml", path])
        .ok()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        // Unsigned code has no entitlements. Some apps ship build leftovers
        // that only look like nested bundles; treating those as unknown would
        // disable the check for good on any machine that has one.
        let declares_nothing = stderr.contains("code object is not signed at all")
            || (nested && stderr.contains("bundle format unrecognized"));
        return declares_nothing.then(Vec::new);
    }
    let stdout = std::str::from_utf8(&out.stdout).ok()?;
    // codesign can exit 0 without output when it rejects the entitlements blob.
    // The `Executable=` line echoes the path, which may contain any word.
    // Otherwise empty stdout on success means the signed code declares no
    // entitlements (the normal "declares nothing" signal): only an
    // entitlements complaint marks the output as unreadable instead.
    // Note: the unsigned/broken matchers below read English stderr, but a
    // non-English failure simply misses them and returns `None` (withhold),
    // which is the fail-closed direction.
    let complains = stderr
        .lines()
        .any(|l| !l.starts_with("Executable=") && l.contains("entitlements"));
    if stdout.trim().is_empty() && complains {
        return None;
    }
    parse_application_groups(stdout)
}

/// Application groups declared in the code signatures of the inventoried
/// bundles. Read-only.
pub fn collect_declared_groups(code: &CodeInventory, runner: &dyn CommandRunner) -> DeclaredGroups {
    let mut declared = DeclaredGroups {
        ids: HashSet::new(),
        unverified: code.unlisted.clone(),
    };
    let results = parallel_map(&code.bundles, |bundle| {
        read_application_groups(&bundle.path, bundle.nested, runner)
    });
    for (bundle, groups) in code.bundles.iter().zip(results) {
        match groups {
            Some(groups) => declared.ids.extend(groups),
            None => declared.unverified.push(bundle.path.clone()),
        }
    }
    declared.unverified.sort();
    declared
}

/// The canonical install roots, shared by `orphan-containers` and
/// `app-support`, so the README read-scope promise and the installed set
/// agree. The list must not depend on the environment: a dropped root turns the
/// data of the apps in it into leftovers that can be deleted.
pub fn default_app_roots(home: &Path) -> Vec<PathBuf> {
    let system = system_root();
    vec![
        system.join("Applications"),
        system.join("Applications/Utilities"),
        system.join("System/Applications"),
        system.join("System/Applications/Utilities"),
        home.join("Applications"),
    ]
}

/// Test builds may move the system folders under a fixture directory: walking
/// the real ones costs minutes of cold metadata I/O on a fresh CI runner. The
/// override is compiled out of every build without debug assertions.
fn system_root() -> PathBuf {
    #[cfg(all(debug_assertions, any(test, feature = "test-system-root")))]
    if let Some(dir) = std::env::var_os("SASURAHIME_TEST_SYSTEM_ROOT").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    PathBuf::from("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{EnvGuard, MockRunner};
    use std::os::unix::process::ExitStatusExt;
    use std::sync::Mutex;
    use tempfile::TempDir;

    const SECRET_URL_SCHEME: &str = "sasurahime-secret-url-scheme-7f3a";
    const SECRET_VALUE: &str = "SasurahimeSecretValue7f3a";

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    /// Answers every `plutil` call with the same stdout and records the arguments.
    struct PlutilStub {
        stdout: String,
        exit_code: i32,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl PlutilStub {
        fn new(stdout: &str, exit_code: i32) -> Self {
            Self {
                stdout: stdout.to_string(),
                exit_code,
                calls: Mutex::new(vec![]),
            }
        }
    }

    impl CommandRunner for PlutilStub {
        fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            if program != "plutil" {
                anyhow::bail!("unexpected program {program}");
            }
            self.calls
                .lock()
                .unwrap()
                .push(args.iter().map(|s| s.to_string()).collect());
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(self.exit_code << 8),
                stdout: self.stdout.as_bytes().to_vec(),
                stderr: vec![],
            })
        }

        fn exists(&self, program: &str) -> bool {
            program == "plutil"
        }
    }

    fn plist_xml(bundle_id: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>CFBundleName</key>\n\t<string>X</string>\n\t<key>CFBundleIdentifier</key>\n\t<string>{bundle_id}</string>\n</dict>\n</plist>\n"
        )
    }

    /// A plist whose other keys hold values that must never come out of the
    /// reader. They are placed before the three keys on purpose.
    fn plist_xml_with_other_keys(bundle_id: &str) -> String {
        format!(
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
    <string>{bundle_id}</string>
    <key>CFBundleName</key>
    <string>Keeper</string>
    <key>CFBundleDisplayName</key>
    <string>Keeper Display</string>
</dict>
</plist>
"#
        )
    }

    fn write_app(apps_dir: &Path, rel: &str, bundle_id: &str) {
        let contents = apps_dir.join(rel).join("Contents");
        fs::create_dir_all(&contents).unwrap();
        fs::write(contents.join("Info.plist"), plist_xml(bundle_id)).unwrap();
    }

    /// An app whose `Info.plist` is binary, so every identity read goes
    /// through `plutil`.
    fn write_binary_app(apps_dir: &Path, rel: &str) {
        let contents = apps_dir.join(rel).join("Contents");
        fs::create_dir_all(&contents).unwrap();
        fs::write(contents.join("Info.plist"), b"bplist00\x00\x01\x02").unwrap();
    }

    fn entitlements(body: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"https://www.apple.com/DTDs/PropertyList-1.0.dtd\"><plist version=\"1.0\"><dict>{body}</dict></plist>"
        )
    }

    const GROUPS_KEY: &str = "<key>com.apple.security.application-groups</key>";

    #[test]
    fn parse_application_groups_reads_arrays_and_single_strings() {
        let xml = entitlements(&format!(
            "<key>a</key><true/>{GROUPS_KEY}<array><string>group.a</string>\n\t<string>TEAM123456.b</string></array><key>z</key><array><string>no</string></array>"
        ));
        assert_eq!(
            parse_application_groups(&xml),
            Some(vec!["group.a".to_string(), "TEAM123456.b".to_string()])
        );
        let single = entitlements(&format!("{GROUPS_KEY}<string>group.one</string>"));
        assert_eq!(
            parse_application_groups(&single),
            Some(vec!["group.one".to_string()])
        );
    }

    #[test]
    fn parse_application_groups_empty_forms_declare_nothing() {
        for xml in [
            String::new(),
            entitlements(""),
            entitlements(&format!("{GROUPS_KEY}<array/>")),
            entitlements(&format!("{GROUPS_KEY}<array></array>")),
        ] {
            assert_eq!(parse_application_groups(&xml), Some(vec![]), "{xml}");
        }
    }

    #[test]
    fn parse_application_groups_rejects_broken_output() {
        let truncated = format!("<plist version=\"1.0\"><dict>{GROUPS_KEY}<array><string>g");
        for xml in [
            "garbage".to_string(),
            truncated,
            entitlements(&format!("{GROUPS_KEY}<array><string>g</array>")),
            entitlements(&format!("{GROUPS_KEY}<array><integer>1</integer></array>")),
            entitlements(&format!("{GROUPS_KEY}<true/>")),
            entitlements(&format!(
                "{GROUPS_KEY}<array><string>g&amp;h</string></array>"
            )),
        ] {
            assert_eq!(parse_application_groups(&xml), None, "{xml}");
        }
    }

    /// Answers `codesign` by the file name of the inspected bundle.
    struct CodesignStub(Vec<(&'static str, i32, String, &'static str)>);

    impl CommandRunner for CodesignStub {
        fn run(&self, program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
            assert_eq!(program, "codesign");
            assert_eq!(args[..4], ["-d", "--entitlements", "-", "--xml"]);
            let name = Path::new(args[4]).file_name().unwrap().to_str().unwrap();
            let Some((_, code, stdout, stderr)) = self.0.iter().find(|r| r.0 == name) else {
                anyhow::bail!("command did not complete")
            };
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: stdout.as_bytes().to_vec(),
                stderr: stderr.as_bytes().to_vec(),
            })
        }

        fn exists(&self, _: &str) -> bool {
            true
        }
    }

    fn declaring(group: &str) -> String {
        entitlements(&format!(
            "{GROUPS_KEY}<array><string>{group}</string></array>"
        ))
    }

    #[test]
    fn collect_declared_groups_includes_nested_bundles() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        fs::create_dir_all(apps.join("A.app/Contents/PlugIns/E.appex")).unwrap();
        fs::create_dir_all(
            apps.join("A.app/Contents/Frameworks/F.framework/Versions/1/Helpers/H.app"),
        )
        .unwrap();
        let runner = CodesignStub(vec![
            ("A.app", 0, declaring("group.outer"), ""),
            ("E.appex", 0, declaring("group.extension"), ""),
            ("H.app", 0, declaring("group.helper"), ""),
        ]);
        let declared = collect_declared_groups(&list_code_bundles(&[apps]), &runner);
        assert!(declared.unverified.is_empty(), "{:?}", declared.unverified);
        assert_eq!(
            declared.ids,
            set(&["group.outer", "group.extension", "group.helper"])
        );
    }

    #[test]
    fn collect_declared_groups_tells_no_declaration_from_unknown() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        for app in [
            "Unsigned.app",
            "Bare.app/Contents/Resources/Leftover.app",
            "Broken.app",
            "Rejected.app",
            "Garbled.app",
            "Timeout.app",
        ] {
            fs::create_dir_all(apps.join(app)).unwrap();
        }
        let unrecognized = "x: bundle format unrecognized, invalid, or unsuitable";
        let runner = CodesignStub(vec![
            (
                "Unsigned.app",
                1,
                String::new(),
                "x: code object is not signed at all",
            ),
            ("Bare.app", 0, String::new(), "Executable=/entitlements/x"),
            ("Leftover.app", 1, String::new(), unrecognized),
            ("Broken.app", 1, String::new(), unrecognized),
            (
                "Rejected.app",
                0,
                String::new(),
                "warning: invalid entitlements blob",
            ),
            ("Garbled.app", 0, "garbage".to_string(), ""),
        ]);
        let declared =
            collect_declared_groups(&list_code_bundles(std::slice::from_ref(&apps)), &runner);
        assert_eq!(
            declared.unverified,
            ["Broken.app", "Garbled.app", "Rejected.app", "Timeout.app"].map(|n| apps.join(n))
        );
    }

    #[test]
    fn collect_declared_groups_reports_unlistable_folders_as_unknown() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        let locked = apps.join("A.app/Contents");
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let runner = CodesignStub(vec![("A.app", 0, String::new(), "")]);
        let declared = collect_declared_groups(&list_code_bundles(&[apps]), &runner);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(declared.unverified, vec![locked]);
    }

    #[test]
    fn parse_app_identity_from_xml_reads_three_keys() {
        assert_eq!(
            parse_app_identity_from_xml(&plist_xml("com.foo.App")),
            Some(AppIdentity {
                bundle_id: "com.foo.App".to_string(),
                name: Some("X".to_string()),
                display_name: None,
            })
        );
    }

    #[test]
    fn parse_app_identity_from_xml_missing_bundle_id_is_none() {
        let xml = "<dict><key>CFBundleName</key><string>X</string></dict>";
        assert_eq!(parse_app_identity_from_xml(xml), None);
    }

    #[test]
    fn parse_app_identity_from_xml_key_without_string_is_none() {
        let xml =
            "<dict><key>CFBundleIdentifier</key><true/><key>Other</key><string>y</string></dict>";
        assert_eq!(parse_app_identity_from_xml(xml), None);
    }

    #[test]
    fn parse_app_identity_from_xml_empty_bundle_id_is_none() {
        let xml = "<dict><key>CFBundleIdentifier</key><string>  </string></dict>";
        assert_eq!(parse_app_identity_from_xml(xml), None);
    }

    #[test]
    fn parse_app_identity_from_xml_ignores_other_keys() {
        let identity =
            parse_app_identity_from_xml(&plist_xml_with_other_keys("com.foo.Keeper")).unwrap();
        assert_eq!(
            identity,
            AppIdentity {
                bundle_id: "com.foo.Keeper".to_string(),
                name: Some("Keeper".to_string()),
                display_name: Some("Keeper Display".to_string()),
            }
        );
        let shown = format!("{identity:?}");
        assert!(!shown.contains(SECRET_URL_SCHEME), "{shown}");
        assert!(!shown.contains(SECRET_VALUE), "{shown}");
    }

    #[test]
    fn app_identity_has_exactly_three_fields() {
        // No `..` in the pattern: adding a field to AppIdentity breaks this
        // test on purpose, because README promises only these three values.
        let AppIdentity {
            bundle_id,
            name,
            display_name,
        } = AppIdentity {
            bundle_id: "com.foo.App".to_string(),
            name: None,
            display_name: None,
        };
        assert_eq!(bundle_id, "com.foo.App");
        assert!(name.is_none() && display_name.is_none());
    }

    #[test]
    fn read_app_identity_reads_xml_file() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("Info.plist");
        fs::write(&p, plist_xml("com.foo.App")).unwrap();
        let runner = MockRunner::new().with_not_found();
        assert_eq!(
            read_app_identity(&p, &runner).map(|a| a.bundle_id),
            Some("com.foo.App".to_string())
        );
    }

    #[test]
    fn read_app_identity_garbage_is_none() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("Info.plist");
        fs::write(&p, [0xffu8, 0xfe, 0x00, 0x01]).unwrap();
        let runner = MockRunner::new().with_not_found();
        assert_eq!(read_app_identity(&p, &runner), None);
    }

    #[test]
    fn read_app_identity_missing_file_is_none() {
        let tmp = TempDir::new().unwrap();
        let runner = MockRunner::new().with_not_found();
        assert_eq!(
            read_app_identity(&tmp.path().join("nope.plist"), &runner),
            None
        );
    }

    #[test]
    fn read_app_identity_binary_plist_converts_with_plutil() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("Info.plist");
        fs::write(&p, b"bplist00\x00\x01\x02").unwrap();
        let runner = PlutilStub::new(&plist_xml_with_other_keys("com.example.bin"), 0);
        let identity = read_app_identity(&p, &runner).unwrap();
        assert_eq!(identity.bundle_id, "com.example.bin");
        assert_eq!(identity.name.as_deref(), Some("Keeper"));
        let shown = format!("{identity:?}");
        assert!(!shown.contains(SECRET_URL_SCHEME), "{shown}");
        assert!(!shown.contains(SECRET_VALUE), "{shown}");
        let path = p.to_str().unwrap().to_string();
        assert_eq!(
            *runner.calls.lock().unwrap(),
            vec![vec![
                "-convert".to_string(),
                "xml1".to_string(),
                "-o".to_string(),
                "-".to_string(),
                path,
            ]]
        );
    }

    #[test]
    fn read_app_identity_binary_plist_plutil_failure_is_none() {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path().join("Info.plist");
        fs::write(&p, b"bplist00\x00\x01\x02").unwrap();
        let failing = PlutilStub::new("", 1);
        assert_eq!(read_app_identity(&p, &failing), None);
        let not_found = MockRunner::new().with_not_found();
        assert_eq!(read_app_identity(&p, &not_found), None);
    }

    #[test]
    fn collect_installed_ids_scans_top_level_and_one_subfolder() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        write_app(&apps, "Foo.app", "com.foo.App");
        write_app(&apps, "Utilities/Bar.app", "com.bar.Tool");
        write_app(&apps, "Utilities/Deep/Baz.app", "com.baz.TooDeep");
        let runner = MockRunner::new().with_not_found();
        let (ids, unreadable) = collect_installed_ids(&[apps], &runner);
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert_eq!(ids, set(&["com.foo.app", "com.bar.tool"]));
    }

    #[test]
    fn collect_installed_ids_ignores_broken_and_non_app_entries() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        fs::create_dir_all(apps.join("Broken.app/Contents")).unwrap();
        fs::create_dir_all(apps.join("NotAnApp/Contents")).unwrap();
        fs::write(
            apps.join("NotAnApp/Contents/Info.plist"),
            plist_xml("com.no.App"),
        )
        .unwrap();
        fs::write(apps.join("file.app"), b"plain file").unwrap();
        write_app(&apps, "Good.app", "com.good.App");
        let runner = MockRunner::new().with_not_found();
        // A folder with no plist at all is not an app and stays ignored
        // (it contributes neither an ID nor an unverified entry).
        let (ids, unreadable) = collect_installed_ids(&[apps], &runner);
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert_eq!(ids, set(&["com.good.app"]));
    }

    #[test]
    fn collect_installed_ids_reports_present_but_unreadable_plist() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        write_app(&apps, "Good.app", "com.good.App");
        // Garbage bytes: the plist exists but no identity can be read.
        let broken_contents = apps.join("Broken.app/Contents");
        fs::create_dir_all(&broken_contents).unwrap();
        fs::write(broken_contents.join("Info.plist"), b"\xff\xfe\x00broken").unwrap();
        let runner = MockRunner::new().with_not_found();
        let (ids, unreadable) = collect_installed_ids(std::slice::from_ref(&apps), &runner);
        assert_eq!(ids, set(&["com.good.app"]));
        assert_eq!(unreadable, vec![apps.join("Broken.app")]);
    }

    #[test]
    fn collect_nested_ids_reports_present_but_unreadable_plist() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        write_app(&apps, "Top.app", "com.top.App");
        // A helper with a readable identity.
        write_app(
            &apps,
            "Top.app/Contents/Helpers/Helper.appex",
            "com.top.helper",
        );
        // A helper whose plist exists but cannot be read.
        let broken = apps.join("Top.app/Contents/Helpers/Broken.appex/Info.plist");
        fs::create_dir_all(broken.parent().unwrap()).unwrap();
        fs::write(&broken, b"\xff\xfe\x00broken").unwrap();
        // A leftover folder with no plist at all: not code, stays ignored.
        fs::create_dir_all(apps.join("Top.app/Contents/Helpers/Leftover.appex")).unwrap();
        let runner = MockRunner::new().with_not_found();
        let code = list_code_bundles(std::slice::from_ref(&apps));
        let (ids, unreadable) = collect_nested_ids(&code, &runner);
        assert_eq!(ids, set(&["com.top.helper"]));
        assert_eq!(
            unreadable,
            vec![apps.join("Top.app/Contents/Helpers/Broken.appex")]
        );
    }

    #[test]
    fn walk_app_roots_records_symlinked_subfolders_as_unlisted() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        write_app(&apps, "Real.app", "com.real.App");
        let elsewhere = tmp.path().join("elsewhere");
        write_app(&elsewhere, "Linked.app", "com.linked.App");
        std::os::unix::fs::symlink(&elsewhere, apps.join("LinkedDir")).unwrap();
        // A plain file is not an app holder and stays ignored.
        fs::write(apps.join("notes.txt"), b"notes").unwrap();
        let code = list_code_bundles(std::slice::from_ref(&apps));
        assert_eq!(code.unlisted, vec![apps.join("LinkedDir")]);
        let names: Vec<String> = code
            .bundles
            .iter()
            .filter_map(|b| {
                b.path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            })
            .collect();
        assert!(names.contains(&"Real".to_string()), "{names:?}");
        assert!(!names.contains(&"Linked".to_string()), "{names:?}");
    }

    #[test]
    fn collect_installed_ids_handles_missing_dirs_and_multiple_roots() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("A");
        let b = tmp.path().join("B");
        write_app(&a, "One.app", "com.one.App");
        write_app(&b, "Two.app", "com.two.App");
        let missing = tmp.path().join("missing");
        let runner = MockRunner::new().with_not_found();
        let (ids, unreadable) = collect_installed_ids(&[a, missing, b], &runner);
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert_eq!(ids, set(&["com.one.app", "com.two.app"]));
    }

    #[test]
    fn collect_app_identities_returns_only_the_three_values() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        let contents = apps.join("Keeper.app/Contents");
        fs::create_dir_all(&contents).unwrap();
        fs::write(
            contents.join("Info.plist"),
            plist_xml_with_other_keys("com.foo.Keeper"),
        )
        .unwrap();
        let runner = MockRunner::new().with_not_found();
        let found = collect_app_identities(&[apps], &runner);
        assert_eq!(
            found,
            vec![AppIdentity {
                bundle_id: "com.foo.Keeper".to_string(),
                name: Some("Keeper".to_string()),
                display_name: Some("Keeper Display".to_string()),
            }]
        );
        let shown = format!("{found:?}");
        assert!(!shown.contains(SECRET_URL_SCHEME), "{shown}");
        assert!(!shown.contains(SECRET_VALUE), "{shown}");
    }

    #[test]
    fn list_app_bundles_finds_top_level_and_one_level_nested() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        fs::create_dir_all(apps.join("Foo Bar.app/Contents")).unwrap();
        fs::create_dir_all(apps.join("Setapp/Baz.app")).unwrap();
        fs::create_dir_all(apps.join("Setapp/deep/Qux.app")).unwrap();
        fs::create_dir_all(apps.join("NotAnApp")).unwrap();
        let mut found: Vec<String> = list_app_bundles(&[apps.clone(), tmp.path().join("missing")])
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        found.sort();
        assert_eq!(found, vec!["Baz.app", "Foo Bar.app"]);
    }

    #[test]
    fn default_app_roots_lists_the_canonical_five_roots_even_on_ci() {
        // Exhaustive on purpose: README promises this read scope and the orphan
        // cleaner consumes the same list, so a drift must fail here.
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _ci = EnvGuard::set("CI", "true");
        let _root = EnvGuard::unset("SASURAHIME_TEST_SYSTEM_ROOT");
        assert_eq!(
            default_app_roots(Path::new("/Users/x")),
            [
                "/Applications",
                "/Applications/Utilities",
                "/System/Applications",
                "/System/Applications/Utilities",
                "/Users/x/Applications",
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn list_app_bundles_lists_a_shared_bundle_path_once() {
        // The canonical root list makes a Utilities app visible twice: top
        // level under the Utilities root and one sub-folder level under the
        // parent root. The path dedup keeps one entry per bundle path, so
        // nothing downstream reads the same bundle twice.
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        let utilities = apps.join("Utilities");
        write_app(&apps, "Utilities/Foo.app", "com.foo.util");
        write_app(&utilities, "Bar.app", "com.bar.tool");
        let mut found = list_app_bundles(&[apps, utilities]);
        found.sort();
        assert_eq!(
            found,
            vec![
                tmp.path().join("Applications/Utilities/Bar.app"),
                tmp.path().join("Applications/Utilities/Foo.app"),
            ]
        );
    }

    #[test]
    fn collect_app_identities_spawns_plutil_once_per_bundle_path() {
        // BDD: with the same bundle path visible through two roots, plutil
        // runs once per bundle path. Binary plists make every read go
        // through plutil, so the call count is the proof.
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        let utilities = apps.join("Utilities");
        write_binary_app(&apps, "Utilities/Foo.app");
        write_binary_app(&utilities, "Bar.app");
        let runner = PlutilStub::new(&plist_xml("com.count.check"), 0);
        let identities = collect_app_identities(&[apps, utilities], &runner);
        assert_eq!(identities.len(), 2);
        let calls = runner.calls.lock().unwrap().len();
        assert_eq!(calls, 2, "plutil must run once per distinct bundle path");
    }

    #[test]
    fn canonical_roots_enumerate_second_level_apps_but_not_third_level() {
        // Traversal boundary under the canonical list: an app two levels
        // under /Applications (/Applications/Utilities/<Folder>/X.app) is
        // top level under the Utilities root and is collected; an app three
        // levels under /Applications stays invisible, because each root
        // walks one sub-folder level.
        let tmp = TempDir::new().unwrap();
        let utilities = tmp.path().join("Applications/Utilities");
        write_app(&utilities, "Adobe Installers/X.app", "com.adobe.x");
        write_app(&utilities, "Adobe Installers/Deep/Y.app", "com.adobe.y");
        let roots = vec![
            tmp.path().join("Applications"),
            utilities,
            tmp.path().join("System/Applications"),
            tmp.path().join("System/Applications/Utilities"),
            tmp.path().join("home/Applications"),
        ];
        let (ids, unreadable) = collect_installed_ids(&roots, &MockRunner::new().with_not_found());
        assert!(unreadable.is_empty(), "{unreadable:?}");
        assert!(ids.contains("com.adobe.x"), "{ids:?}");
        assert!(!ids.contains("com.adobe.y"), "{ids:?}");
    }
}
