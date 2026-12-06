//! Architecture seam pins (agent-context-audit Phase 2).
//!
//! Three source-scanning pins that keep structural invariants visible to
//! `cargo test`. Each pin follows the repo pin style (see `tests/AGENTS.md`
//! and the `production_region` precedent in `src/prompt.rs`): the guarded
//! property is anchored on definition lines, and every banned literal is
//! assembled at runtime with `concat!` / `format!` so this file's own source
//! never contains the shape it greps for and can never satisfy its own
//! assertions.
//!
//! * `macos_only` — the crate ships macOS-only. No `target-OS` cfg naming
//!   the Lin or Win values may appear anywhere in the scanned tree, except
//!   the two allowlisted cfg lines in the Tauri backend
//!   (`gui/src-tauri/src/main.rs`, the prepared Win branch of
//!   `reveal_in_finder` plus the `not(any(...))` fallback arm).
//! * `deletion_seam` — production deletions ride `src/trash.rs` /
//!   `src/safety.rs` (`safe_delete` / `delete_entries` and the scope
//!   predicates). Direct file/tree removal outside those two owners fails,
//!   except the atomic config-write temp files in
//!   `src/web/api/config_store.rs` (allowlisted below). Test helpers live
//!   under the tests module and are excluded by the production-region split
//!   (touch-based mtime backdating, chflags-permitting mock runners,
//!   fixture teardown and the mock canary removal).
//! * `command_runner_seam` — external commands go through
//!   `src/command.rs` (`CommandRunner`). Direct process spawning outside
//!   that owner fails, except the three adjudicated production call sites
//!   (plugin protocol runner, web URL opener, GUI reveal command), each
//!   with a justification comment at the allowlist. Test helpers (touch /
//!   chflags mock runners) live under the tests module and are excluded by
//!   the production-region split.

use std::path::{Path, PathBuf};

// ── helpers ──

/// Absolute workspace root (the `sasurahime` package directory). Tests run
/// with an unpredictable cwd, so every scan is rooted here.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Recursively collects every `.rs` file under `root`, as
/// `(display_path, contents)` pairs sorted by path so failures are
/// deterministic. `root` must exist: silently scanning nothing would make
/// every pin vacuously green.
fn read_rs_tree(root: &Path) -> Vec<(String, String)> {
    assert!(
        root.is_dir(),
        "scan root is missing (the pin would be vacuously green): {}",
        root.display()
    );
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()))
            .collect::<Result<_, _>>()
            .unwrap_or_else(|e| panic!("cannot read an entry of {}: {e}", dir.display()));
        entries.sort_by_key(|e| e.path());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let contents = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
                out.push((path.to_string_lossy().into_owned(), contents));
            }
        }
    }
    out.sort();
    out
}

/// Reads one file, panicking with its path on failure.
fn read_file(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// The production region of a scanned source file: everything before its
/// tests module (the `production_region` precedent in `src/prompt.rs`).
/// Test-only items that legitimately name the guarded shapes (mtime
/// backdating, mock runners, fixture teardown) live under the tests module
/// and are never scanned. Small test-only items in the production area
/// (factories, imports) contain no banned shape, so keeping them is sound;
/// the search skips a marker that is not followed by `mod` (string
/// literals and comments that merely mention the marker, e.g. the pin
/// sources quoted in `src/batch.rs`, never match).
fn production_region(src: &str) -> &str {
    let marker = ["#[cfg", "(test)]"].concat();
    let mut rest = src;
    let mut base = 0usize;
    while let Some(pos) = rest.find(&marker) {
        let mut after = &rest[pos + marker.len()..];
        let skipped = after.len();
        while after.chars().next().is_some_and(|c| c.is_whitespace()) {
            after = &after[after.chars().next().unwrap().len_utf8()..];
        }
        if after.starts_with("mod ") || after.starts_with("mod\n") || after.starts_with("mod\t") {
            return &src[..base + pos];
        }
        rest = &rest[pos + marker.len() + (skipped - after.len())..];
        base += pos + marker.len() + (skipped - after.len());
    }
    src
}

/// Short display path relative to the workspace root for failure messages.
fn display_rel(root: &Path, path: &str) -> String {
    Path::new(path)
        .strip_prefix(root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

// ── pin 1: macOS-only ──

#[test]
fn macos_only() {
    // Banned shapes, assembled so this pin's own source never carries them.
    let os_mark = ["target", "_os"].concat();
    let lin_lit = format!("\"{}\"", ["lin", "ux"].concat());
    let win_lit = format!("\"{}\"", ["win", "dows"].concat());

    let root = workspace_root();
    let mut files: Vec<(String, String)> = Vec::new();
    for dir in ["src", "tests", "gui/src-tauri"] {
        files.extend(read_rs_tree(&root.join(dir)));
    }
    for extra in [
        "Cargo.toml",
        "gui/src-tauri/Cargo.toml",
        "gui/src-tauri/build.rs",
    ] {
        let path = root.join(extra);
        assert!(
            path.is_file(),
            "scan target is missing (the pin would be vacuously green): {}",
            path.display()
        );
        files.push((path.to_string_lossy().into_owned(), read_file(&path)));
    }

    // Allowlist (exactly this file, exactly these lines): the Tauri
    // backend's `reveal_in_finder` keeps a prepared Win branch
    // (`explorer /select,`) beside the macOS `open -R` branch, plus the
    // `not(any(...))` fallback arm that errors on other systems. The GUI
    // legitimately needs the Win cfg; the CLI/web core must never grow
    // one. The count pin below keeps the allowlist exact: a third cfg
    // line, or the removal of one, fails with a re-adjudication message.
    let allow_file = ["gui", "src-tauri", "src", "main.rs"].join("/");
    let cfg_mark = ["#[cfg", "("].concat();
    let mut allowlisted = 0usize;
    let mut violations = Vec::new();
    for (path, contents) in &files {
        let rel = display_rel(&root, path);
        for (n, line) in contents.lines().enumerate() {
            if line.contains(&os_mark) && (line.contains(&lin_lit) || line.contains(&win_lit)) {
                if rel.ends_with(&allow_file) && line.trim_start().starts_with(&cfg_mark) {
                    allowlisted += 1;
                } else {
                    violations.push(format!("{rel}:{}: {line}", n + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "non-mac target-OS cfg is forbidden (macOS-only workspace); \
         move the branch behind the GUI allowlist or remove it:\n{}",
        violations.join("\n")
    );
    assert_eq!(
        allowlisted, 2,
        "the GUI Win-cfg allowlist changed (expected exactly the two \
         reveal_in_finder cfg lines in {allow_file}); re-adjudicate the \
         allowlist before updating this count"
    );
    let gui = files
        .iter()
        .find(|(p, _)| display_rel(&root, p).ends_with(&allow_file))
        .expect("the GUI backend must stay in the scanned tree");
    assert!(
        gui.1.contains("fn reveal_in_finder"),
        "the allowlist anchor moved: reveal_in_finder must stay defined in {allow_file}"
    );
}

// ── pin 2: deletion seam ──

#[test]
fn deletion_seam() {
    // Banned shapes, assembled so this pin's own source never carries them.
    let file_wipe = ["remove", "_file"].concat();
    let tree_wipe = ["remove", "_dir_all"].concat();

    let root = workspace_root();
    let mut files = read_rs_tree(&root.join("src"));
    files.extend(read_rs_tree(&root.join("gui/src-tauri/src")));

    // Seam owners: the deletion seam itself (`safe_delete` /
    // `DeleteCtx::delete_path` and the scope predicates). They own every
    // direct removal in the workspace, so they are not scanned.
    let owners = ["src/trash.rs", "src/safety.rs"];
    // Production allowlist: the atomic config-write path
    // (`apply_config_patch` in `src/web/api/config_store.rs`) cleans up
    // its own temp files — the validate copy and the rename staging file
    // in the config dir — after the write/rename settles. These are
    // same-function temp files, never user caches, and the staging rename
    // keeps the config file itself crash-safe. The count pin below keeps
    // the allowlist exact.
    let store_rel = ["src", "web", "api", "config_store.rs"].join("/");
    let validate_tmp = ["validate", "_path"].concat();
    let staging_tmp = ["tmp", "_path"].concat();
    let apply_fn = ["fn apply", "_config_patch("].concat();

    let mut store_allowlisted = 0usize;
    let mut violations = Vec::new();
    for (path, contents) in &files {
        let rel = display_rel(&root, path);
        if owners.iter().any(|o| rel.ends_with(o)) {
            continue;
        }
        let prod = production_region(contents);
        // Line numbers are recovered against the full source so the report
        // points at the real file lines; a line belongs to the production
        // region when its byte offset lies before the region end.
        let prod_end = prod.as_ptr() as usize - contents.as_ptr() as usize + prod.len();
        for (n, line) in contents.lines().enumerate() {
            let byte = line.as_ptr() as usize - contents.as_ptr() as usize;
            if byte >= prod_end {
                continue;
            }
            if line.contains(&file_wipe) || line.contains(&tree_wipe) {
                if rel.ends_with(&store_rel)
                    && (line.contains(&validate_tmp) || line.contains(&staging_tmp))
                {
                    store_allowlisted += 1;
                } else {
                    violations.push(format!("{rel}:{}: {line}", n + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "direct removal outside the deletion seam is forbidden; ride \
         trash::safe_delete / delete_entries instead (test helpers belong \
         under the tests module):\n{}",
        violations.join("\n")
    );
    assert_eq!(
        store_allowlisted, 2,
        "the config-store temp-file allowlist changed (expected exactly \
         the two cleanup lines in {store_rel}); re-adjudicate the allowlist \
         before updating this count"
    );
    let store = files
        .iter()
        .find(|(p, _)| display_rel(&root, p).ends_with(&store_rel))
        .expect("the config store must stay in the scanned tree");
    assert!(
        production_region(&store.1).contains(&apply_fn),
        "the allowlist anchor moved: the atomic write path must stay defined in {store_rel}"
    );
}

// ── pin 3: CommandRunner seam ──

#[test]
fn command_runner_seam() {
    // Banned shape, assembled so this pin's own source never carries it.
    let spawn = ["Command", "::new"].concat();

    let root = workspace_root();
    let mut files = read_rs_tree(&root.join("src"));
    files.extend(read_rs_tree(&root.join("gui/src-tauri/src")));

    // Seam owner: `SystemCommandRunner` is the one place that may spawn.
    let owner = "src/command.rs";
    // Production allowlist (adjudicated 2026-12-05; counts are pinned
    // exact below, so a new direct spawn fails with a re-adjudication
    // message instead of slipping in):
    // * `src/cleaners/plugin.rs` `run_protocol` (1): third-party plugin
    //   execution needs process-group isolation, concurrent capped pipe
    //   readers and a deadline with a group kill — the runner's
    //   wait-with-timeout shape cannot express it.
    // * `src/web/server.rs` `serve_inner` (1): the fire-and-forget URL
    //   opener (`open` + spawn, result ignored). A missing browser must
    //   not fail the server; routing through the runner would block and
    //   turn a missing browser into a boot error.
    // * `gui/src-tauri/src/main.rs` `reveal_in_finder` (2): the Tauri
    //   backend's per-OS reveal (`open -R` / `explorer /select,`),
    //   spawn-and-forget with the spawn error mapped into the command
    //   response. The GUI backend has no runner wiring for these shapes.
    // Test helpers (touch-based mtime backdating, chflags-permitting mock
    // runners) live under the tests module and are excluded by the
    // production-region split.
    let allow = [
        (
            ["src", "cleaners", "plugin.rs"].join("/"),
            ["fn run", "_protocol("].concat(),
            1usize,
        ),
        (
            ["src", "web", "server.rs"].join("/"),
            ["fn serve", "_inner("].concat(),
            1usize,
        ),
        (
            ["gui", "src-tauri", "src", "main.rs"].join("/"),
            ["fn reveal", "_in_finder"].concat(),
            2usize,
        ),
    ];

    let mut counts = vec![0usize; allow.len()];
    let mut violations = Vec::new();
    for (path, contents) in &files {
        let rel = display_rel(&root, path);
        if rel.ends_with(owner) {
            continue;
        }
        let prod = production_region(contents);
        let prod_end = prod.as_ptr() as usize - contents.as_ptr() as usize + prod.len();
        for (n, line) in contents.lines().enumerate() {
            let byte = line.as_ptr() as usize - contents.as_ptr() as usize;
            if byte >= prod_end {
                continue;
            }
            if line.contains(&spawn) {
                match allow.iter().position(|(f, _, _)| rel.ends_with(f)) {
                    Some(i) => counts[i] += 1,
                    None => violations.push(format!("{rel}:{}: {line}", n + 1)),
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "direct process spawning outside the CommandRunner seam is \
         forbidden; inject a CommandRunner instead (test helpers belong \
         under the tests module):\n{}",
        violations.join("\n")
    );
    for (i, (file, anchor, expected)) in allow.iter().enumerate() {
        assert_eq!(
            counts[i], *expected,
            "the spawn allowlist for {file} changed (expected exactly \
             {expected} production call site(s)); re-adjudicate the \
             allowlist before updating this count"
        );
        let src = files
            .iter()
            .find(|(p, _)| display_rel(&root, p).ends_with(file))
            .unwrap_or_else(|| panic!("allowlisted file left the tree: {file}"));
        assert!(
            production_region(&src.1).contains(anchor),
            "the allowlist anchor moved: the allowed call site must stay \
             under {anchor} in {file}"
        );
    }
}
