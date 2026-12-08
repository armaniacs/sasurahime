use std::path::{Path, PathBuf};

use anyhow::Result;
use comfy_table::presets::{ASCII_FULL, UTF8_FULL};
use comfy_table::Table;
use dialoguer::{Confirm, MultiSelect};

use crate::cleaner::CleanByName;
use crate::config::Config;
use crate::format::{dir_size, format_bytes};
use crate::progress::ProgressReporter;

pub struct ManagedPattern {
    pub path_pattern: &'static str,
    pub clean_target: &'static str,
}

pub static MANAGED_PATTERNS: &[ManagedPattern] = &[
    ManagedPattern {
        path_pattern: "~/.cache/uv",
        clean_target: "uv",
    },
    ManagedPattern {
        path_pattern: "~/.cache/puppeteer",
        clean_target: "browsers",
    },
    ManagedPattern {
        path_pattern: "~/Library/Caches/Homebrew",
        clean_target: "brew",
    },
    ManagedPattern {
        path_pattern: "~/Library/Caches/ms-playwright*",
        clean_target: "browsers",
    },
    ManagedPattern {
        path_pattern: "~/.local/share/mise",
        clean_target: "mise",
    },
    ManagedPattern {
        path_pattern: "~/.cargo/registry",
        clean_target: "cargo",
    },
    ManagedPattern {
        path_pattern: "~/.cargo/git",
        clean_target: "cargo",
    },
    ManagedPattern {
        path_pattern: "~/.colima",
        clean_target: "colima",
    },
    ManagedPattern {
        path_pattern: "~/Library/Developer/Xcode/DerivedData",
        clean_target: "xcode",
    },
    ManagedPattern {
        path_pattern: "~/Library/Developer/CoreSimulator",
        clean_target: "simulator",
    },
    ManagedPattern {
        path_pattern: "~/Library/Application Support/MobileSync/Backup",
        clean_target: "ios-backup",
    },
    ManagedPattern {
        path_pattern: "~/.cache/huggingface",
        clean_target: "huggingface",
    },
    ManagedPattern {
        path_pattern: "~/.huggingface",
        clean_target: "huggingface",
    },
    ManagedPattern {
        path_pattern: "~/.local/share/act",
        clean_target: "act",
    },
    ManagedPattern {
        path_pattern: "~/.gradle",
        clean_target: "gradle",
    },
    ManagedPattern {
        path_pattern: "~/.m2",
        clean_target: "maven",
    },
    ManagedPattern {
        path_pattern: "~/.sbt",
        clean_target: "sbt",
    },
    ManagedPattern {
        path_pattern: "~/.cache/pre-commit",
        clean_target: "pre-commit",
    },
];

/// One first-level subdirectory found during exploration.
#[derive(Debug)]
pub struct ExploreEntry {
    /// Absolute path of the entry.
    pub path: PathBuf,
    /// Physical bytes (st_blocks × 512), same metric as `format::dir_size`.
    pub size: u64,
    /// `Some("brew")` when a registered cleaner owns this path; `None` otherwise.
    pub managed: Option<&'static str>,
    /// None = 第1階層、Some(parent_bytes) = 第2階層 (「親の39%」表示用)。
    pub parent_size: Option<u64>,
}

/// 第2層の対象子名 (3系統6名で固定)。
const SECOND_LAYER_NAMES: [&str; 6] = ["logs", "log", "cache", "caches", "tmp", "temp"];
/// 100MiB (specで固定したバイト数)。
const SECOND_LAYER_MIN_BYTES: u64 = 104_857_600;

pub struct ExploreOptions {
    /// Directories to scan (first level only).
    pub roots: Vec<PathBuf>,
    /// Maximum entries to show per section. `None` = show all.
    pub top: Option<usize>,
    pub dry_run: bool,
}

/// XDG-aware roots: Apple 2件は固定、残り3件は env 解決する。
/// 不正値は `safety::resolve_env_dir` が警告の上で既定にフォールバックする。
pub fn default_roots(home: &Path) -> Vec<PathBuf> {
    let cache =
        crate::safety::resolve_env_dir("XDG_CACHE_HOME", "", home.join(".cache"), "explore");
    let data =
        crate::safety::resolve_env_dir("XDG_DATA_HOME", "", home.join(".local/share"), "explore");
    let state =
        crate::safety::resolve_env_dir("XDG_STATE_HOME", "", home.join(".local/state"), "explore");
    vec![
        home.join("Library/Application Support"),
        home.join("Library/Caches"),
        cache,
        data,
        state,
    ]
}

/// Maps a Web explore preset name to its root directories under `home`.
/// Also the GUI's preset gate (`explore_scan`): unknown names stay `None`,
/// so a GUI preset id can never widen the scan scope.
pub fn preset_roots(home: &Path, preset: &str) -> Option<Vec<PathBuf>> {
    match preset {
        "default" => Some(default_roots(home)),
        "home" => Some(vec![home.to_path_buf()]),
        "library" => Some(vec![home.join("Library")]),
        "caches" => Some(vec![home.join("Library/Caches"), home.join(".cache")]),
        _ => None,
    }
}

/// Env-resolved XDG bases for one scan. Resolved once per scan — not per
/// entry — so an invalid var warns once per scan instead of once per entry.
struct ScanBases {
    cache: PathBuf,
    data: PathBuf,
    state: PathBuf,
}

impl ScanBases {
    fn resolve(home: &Path) -> Self {
        Self {
            cache: crate::safety::resolve_env_dir(
                "XDG_CACHE_HOME",
                "",
                home.join(".cache"),
                "explore",
            ),
            data: crate::safety::resolve_env_dir(
                "XDG_DATA_HOME",
                "",
                home.join(".local/share"),
                "explore",
            ),
            state: crate::safety::resolve_env_dir(
                "XDG_STATE_HOME",
                "",
                home.join(".local/state"),
                "explore",
            ),
        }
    }

    fn base_for(&self, var: &str) -> &PathBuf {
        match var {
            "XDG_CACHE_HOME" => &self.cache,
            "XDG_DATA_HOME" => &self.data,
            _ => &self.state,
        }
    }
}

/// One XDG-aware candidate list for a managed pattern: the default path plus
/// the XDG-resolved equivalent when the pattern lives under a resolved prefix.
/// XDG_* が未設定・不正なら長さ1 = 既定のみ (resolve_env_dir が既定に
/// フォールバックし、重複排除で1件になる)。
fn xdg_candidates_for_with_bases(pattern: &str, home: &Path, bases: &ScanBases) -> Vec<PathBuf> {
    let default = Config::expand_tilde(pattern, home);
    // (tilde prefix, env var)
    let table: &[(&str, &str)] = &[
        ("~/.cache", "XDG_CACHE_HOME"),
        ("~/.local/share", "XDG_DATA_HOME"),
        ("~/.local/state", "XDG_STATE_HOME"),
    ];
    for (prefix, var) in table {
        let Some(after) = pattern.strip_prefix(prefix) else {
            continue;
        };
        // prefix 直後は "" (完全一致) か "/..." のみ有効 ("~/.cache2" 等の誤爆防止)。
        let Some(rest) = after
            .strip_prefix('/')
            .or(if after.is_empty() { Some("") } else { None })
        else {
            continue;
        };
        let base = bases.base_for(var).clone();
        let resolved = if rest.is_empty() {
            base
        } else {
            base.join(rest)
        };
        if resolved == default {
            return vec![default];
        }
        return vec![default, resolved];
    }
    vec![default]
}

/// 現行の exact / prefix-glob 判定を候補パス列のいずれかに適用する。
fn matches_managed_pattern(pat: &ManagedPattern, candidates: &[PathBuf], path: &Path) -> bool {
    for expanded in candidates {
        if pat.path_pattern.ends_with('*') {
            let Some(prefix_dir) = expanded.parent() else {
                continue;
            };
            let Some(stem) = expanded.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let stem = stem.trim_end_matches('*');
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if path.parent() == Some(prefix_dir) && name.starts_with(stem) {
                return true;
            }
        } else if path == *expanded {
            return true;
        }
    }
    false
}

/// Returns `Some(clean_target)` if `path` matches a managed pattern, else `None`.
/// 既定パスとXDG解決後パスの両方にマッチさせる (dual-match)。
/// Scan path resolves bases once; this wrapper exists for unit tests.
#[cfg(test)]
fn is_managed(path: &Path, home: &Path) -> Option<&'static str> {
    is_managed_with_bases(path, home, &ScanBases::resolve(home))
}

fn is_managed_with_bases(path: &Path, home: &Path, bases: &ScanBases) -> Option<&'static str> {
    for pat in MANAGED_PATTERNS {
        if matches_managed_pattern(
            pat,
            &xdg_candidates_for_with_bases(pat.path_pattern, home, bases),
            path,
        ) {
            return Some(pat.clean_target);
        }
    }
    None
}

/// `true` when `root` is the resolved DATA or STATE dir (second-layer scope).
/// 判定は「root が data_dir/state_dir と等しいか」で行う (home.join ではなく
/// default_roots と同じ resolve 済みパスと比較すること)。
fn is_data_or_state_root_with_bases(root: &Path, bases: &ScanBases) -> bool {
    root == bases.data || root == bases.state
}

/// Collects all first-level entries across `roots`, invoking `on_entry` after
/// measuring each candidate entry. Skips missing roots and empty dirs silently.
pub(crate) fn collect_entries_with_progress<F>(
    roots: &[PathBuf],
    home: &Path,
    mut on_entry: F,
) -> Vec<ExploreEntry>
where
    F: FnMut(&Path, u64, usize, usize, u64),
{
    let mut candidates = Vec::new();
    for root in roots {
        let Ok(rd) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in rd.flatten() {
            candidates.push((root.clone(), entry.path()));
        }
    }
    let total = candidates.len();
    let mut total_bytes: u64 = 0;
    let mut entries = Vec::new();
    // XDG bases are resolved once per scan (not per entry): invalid vars
    // warn once per scan instead of once per entry.
    let bases = ScanBases::resolve(home);
    for (idx, (root, path)) in candidates.into_iter().enumerate() {
        let size = dir_size(&path);
        total_bytes = total_bytes.saturating_add(size);
        on_entry(&path, size, idx + 1, total, total_bytes);
        if size == 0 {
            continue;
        }
        let managed = is_managed_with_bases(&path, home, &bases);
        entries.push(ExploreEntry {
            path: path.clone(),
            size,
            managed,
            parent_size: None,
        });
        // roots が解決後のDATA/STATEディレクトリ配下のときだけ第2層を見る。
        if is_data_or_state_root_with_bases(&root, &bases) {
            for name in SECOND_LAYER_NAMES {
                let child = path.join(name);
                if !child.is_dir() {
                    continue;
                }
                let child_size = dir_size(&child);
                if child_size == 0 {
                    continue;
                }
                let big_enough = child_size >= SECOND_LAYER_MIN_BYTES
                    || (size > 0 && child_size.saturating_mul(100) >= size.saturating_mul(30));
                if !big_enough {
                    continue;
                }
                let child_managed = is_managed_with_bases(&child, home, &bases).or(managed);
                // 子は on_entry には報告しない (total は事後的に増えるため。
                // entries への追加のみ行い、SSE の monotonic 性を壊さない)。
                entries.push(ExploreEntry {
                    path: child,
                    size: child_size,
                    managed: child_managed,
                    parent_size: Some(size),
                });
            }
        }
    }
    entries
}

/// Collects all first-level entries across `roots`. Skips missing roots and empty dirs silently.
#[cfg(test)]
fn collect_entries(roots: &[PathBuf], home: &Path) -> Vec<ExploreEntry> {
    collect_entries_with_progress(roots, home, |_, _, _, _, _| {})
}

/// Sorts `entries` by size descending and truncates to `top` if `Some`.
fn apply_top(mut entries: Vec<ExploreEntry>, top: Option<usize>) -> Vec<ExploreEntry> {
    entries.sort_unstable_by_key(|e: &ExploreEntry| std::cmp::Reverse(e.size));
    if let Some(n) = top {
        entries.truncate(n);
    }
    entries
}

/// Core: collect, classify, split with per-entry progress callback.
/// Returns `(managed_entries, unmanaged_entries)`, each sorted by size desc with `top` applied.
/// Also the GUI's scan engine (`explore_scan` runs this inside
/// `spawn_blocking`), so GUI and web scan the exact same engine.
pub fn explore_results_with_progress<F>(
    home: &Path,
    opts: &ExploreOptions,
    on_entry: F,
) -> (Vec<ExploreEntry>, Vec<ExploreEntry>)
where
    F: FnMut(&Path, u64, usize, usize, u64),
{
    let all = collect_entries_with_progress(&opts.roots, home, on_entry);
    let (managed_raw, unmanaged_raw): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|e| e.managed.is_some());
    let managed = apply_top(managed_raw, opts.top);
    let unmanaged = apply_top(unmanaged_raw, opts.top);
    (managed, unmanaged)
}

/// Core: collect, classify, split. Pure except for filesystem reads.
/// Returns `(managed_entries, unmanaged_entries)`, each sorted by size desc with `top` applied.
pub(crate) fn explore_results(
    home: &Path,
    opts: &ExploreOptions,
) -> (Vec<ExploreEntry>, Vec<ExploreEntry>) {
    explore_results_with_progress(home, opts, |_, _, _, _, _| {})
}

fn display_path(path: &Path, home: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(home) {
        format!("~/{}", rel.display())
    } else {
        path.display().to_string()
    }
}

pub(crate) fn display_path_for(path: &Path, home: &Path) -> String {
    display_path(path, home)
}

fn print_managed_table(entries: &[ExploreEntry], home: &Path) {
    println!("※ 親は合計のまま。子の行は内訳の再掲です。");
    let mut table = Table::new();
    if crate::format::use_unicode() {
        table.load_style(UTF8_FULL);
    } else {
        table.load_style(ASCII_FULL);
    }
    table.set_header(vec!["Path", "Size", "Clean with"]);
    for e in entries {
        let cmd = format!("sasurahime clean {}", e.managed.unwrap_or("-"));
        table.add_row(vec![
            display_path_indented(e, home),
            format_bytes(e.size),
            cmd,
        ]);
    }
    println!("{table}");
}

fn print_unmanaged_table(entries: &[ExploreEntry], home: &Path) {
    println!("※ 親は合計のまま。子の行は内訳の再掲です。");
    let mut table = Table::new();
    if crate::format::use_unicode() {
        table.load_style(UTF8_FULL);
    } else {
        table.load_style(ASCII_FULL);
    }
    table.set_header(vec!["Path", "Size"]);
    for e in entries {
        table.add_row(vec![display_path_indented(e, home), format_bytes(e.size)]);
    }
    println!("{table}");
}

/// 第2層 (`parent_size.is_some()`) の表示: ファイル名部分だけを `↳ {name}` に
/// 置き換え、末尾に `(親の{percent}%)` を付ける。`parent_size == 0` のときは
/// 割合を付けない (ゼロ除算回避)。
fn display_path_indented(entry: &ExploreEntry, home: &Path) -> String {
    let base = display_path(&entry.path, home);
    let Some(parent_size) = entry.parent_size else {
        return base;
    };
    let name = entry
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?");
    let indented = match base.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/↳ {name}"),
        None => format!("↳ {name}"),
    };
    if parent_size == 0 {
        return indented;
    }
    let percent = entry.size.saturating_mul(100) / parent_size;
    format!("{indented} (親の{percent}%)")
}

/// Runs `open "<path>"` via `std::process::Command`. macOS-only; not unit-tested.
fn open_in_finder(path: &Path) -> Result<()> {
    crate::command::open_path(&crate::command::SystemCommandRunner, path)
}

/// Clean one managed entry through the in-process clean seam
/// ([`CleanByName`], PBI-50): prints the same `Running:` label and reports a
/// failure without aborting the loop. Returns true when the clean succeeded.
/// Failures come back as `Err` from the seam instead of exit-code inspection
/// of a re-exec'd self; the old `(exit {:?})` / spawn-failure split collapses
/// into the one error shape `Error: sasurahime clean {target} failed: {e}`.
fn clean_managed_entry(
    target: &str,
    dry_run: bool,
    reporter: &dyn ProgressReporter,
    clean_fn: &CleanByName,
) -> bool {
    println!("\nRunning: sasurahime clean {target}");
    match clean_fn(target, None, dry_run, reporter) {
        Ok(_) => true,
        Err(e) => {
            eprintln!("Error: sasurahime clean {target} failed: {e}");
            false
        }
    }
}

/// Full interactive flow: calls `explore_results`, prints tables, runs dialoguer.
/// `reporter` is the binary's CLI reporter (the seam's cleans print the same
/// "Cleaning ... [OK] / Freed:" lines the old re-exec'd child printed) and
/// `clean_fn` is the in-process clean seam ([`CleanByName`], PBI-50): managed
/// entries clean in-process (whole targets, `sub = None`) instead of
/// re-exec'ing this binary through current_exe / PATH.
pub fn run_explore(
    home: &Path,
    opts: ExploreOptions,
    reporter: &dyn ProgressReporter,
    clean_fn: &CleanByName,
) -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        eprintln!("Error: sasurahime explore requires an interactive terminal");
        anyhow::bail!("not a TTY");
    }

    let dry_run = opts.dry_run;

    // ── Managed section ────────────────────────────────────────────────────
    println!("\n━━━ Managed by sasurahime ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━\n");

    let (managed, unmanaged) = explore_results(home, &opts);

    let selected_any_managed = if managed.is_empty() {
        println!("(none found)");
        false
    } else {
        print_managed_table(&managed, home);

        let labels: Vec<String> = managed
            .iter()
            .map(|e| {
                format!(
                    "{:<45} {}",
                    display_path(&e.path, home),
                    format_bytes(e.size)
                )
            })
            .collect();

        let selections = MultiSelect::new()
            .with_prompt("Select managed entries to clean (space to toggle, enter to confirm)")
            .items(&labels)
            .interact()?;

        // PBI-50: the managed-entry cleans run in-process through the seam
        // instead of re-exec'ing this binary (`sasurahime clean <target>`
        // resolved through current_exe / PATH). The old child re-entered
        // main's top and flushed the scan cache on its way out; that
        // per-clean flush is deliberately NOT replicated — deletion paths
        // never consult the scan cache, and this explore process still
        // flushes once at the end of main, so nothing observable is lost.
        // A failed entry is reported and the loop keeps going, as before.
        for &idx in &selections {
            let target = managed[idx].managed.unwrap_or("");
            clean_managed_entry(target, dry_run, reporter, clean_fn);
        }

        !selections.is_empty()
    };

    // Re-scan after clean if anything was cleaned
    let unmanaged = if selected_any_managed {
        println!("\n━━━ Managed by sasurahime (updated) ━━━━━━━━━━━━━━━━━━━\n");
        let (managed2, unmanaged2) = explore_results(home, &opts);
        print_managed_table(&managed2, home);
        unmanaged2
    } else {
        unmanaged
    };

    // ── Unmanaged section ──────────────────────────────────────────────────
    println!("\n━━━ Not managed by sasurahime ━━━━━━━━━━━━━━━━━━━━━━━━━━\n");

    if unmanaged.is_empty() {
        println!("(none found)");
        return Ok(());
    }

    print_unmanaged_table(&unmanaged, home);

    let labels: Vec<String> = unmanaged
        .iter()
        .map(|e| {
            format!(
                "{:<45} {}",
                display_path(&e.path, home),
                format_bytes(e.size)
            )
        })
        .collect();

    let selections = MultiSelect::new()
        .with_prompt("Select unmanaged entries to inspect")
        .items(&labels)
        .interact()?;

    for &idx in &selections {
        let entry = &unmanaged[idx];
        println!("\nPath: {}", entry.path.display());
        println!("Size: {}", format_bytes(entry.size));
        let open = Confirm::new()
            .with_prompt("Open in Finder?")
            .default(false)
            .interact()?;
        if open {
            if let Err(e) = open_in_finder(&entry.path) {
                eprintln!("Error opening Finder: {e}");
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    // ── helpers ────────────────────────────────────────────────────────────

    fn make_entry(size: u64) -> ExploreEntry {
        ExploreEntry {
            path: PathBuf::from("/fake"),
            size,
            managed: None,
            parent_size: None,
        }
    }

    // ── Cycle 1: is_managed ────────────────────────────────────────────────

    #[test]
    fn is_managed_uv_cache_returns_target() {
        let home = PathBuf::from("/Users/test");
        let path = home.join(".cache/uv");
        assert_eq!(is_managed(&path, &home), Some("uv"));
    }

    #[test]
    fn is_managed_unknown_dir_returns_none() {
        let home = PathBuf::from("/Users/test");
        let path = home.join(".cache/some-random-tool");
        assert_eq!(is_managed(&path, &home), None);
    }

    #[test]
    fn is_managed_playwright_prefix_glob() {
        let home = PathBuf::from("/Users/test");
        let path = home.join("Library/Caches/ms-playwright-chromium-1234");
        assert_eq!(is_managed(&path, &home), Some("browsers"));
    }

    #[test]
    fn is_managed_brew_exact() {
        let home = PathBuf::from("/Users/test");
        let path = home.join("Library/Caches/Homebrew");
        assert_eq!(is_managed(&path, &home), Some("brew"));
    }

    // ── Task 1: pre-commit fix + XDG dual-match ─────────────────────────────

    #[test]
    fn is_managed_pre_commit_matches_cache_not_share() {
        // pre-commit 掃除側は ~/.cache/pre-commit (XDG_CACHE準拠): 探索側も
        // そちらに一致し、旧 ~/.local/share/pre-commit には誤マッチしない。
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = PathBuf::from("/Users/test");
        assert_eq!(
            is_managed(&home.join(".cache/pre-commit"), &home),
            Some("pre-commit")
        );
        assert_eq!(
            is_managed(&home.join(".local/share/pre-commit"), &home),
            None
        );
    }

    #[test]
    fn is_managed_follows_xdg_cache_home_override() {
        // XDG_CACHE_HOME 上書き時に uv 判定が追従し、既定パスにも一致し続ける。
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = PathBuf::from("/Users/test");
        let custom = PathBuf::from("/Users/test/custom-cache");
        let _g = crate::test_helpers::EnvGuard::set("XDG_CACHE_HOME", custom.to_str().unwrap());
        assert_eq!(
            is_managed(&custom.join("uv"), &home),
            Some("uv"),
            "XDG解決後の uv に一致すること"
        );
        assert_eq!(
            is_managed(&home.join(".cache/uv"), &home),
            Some("uv"),
            "既定パスにも一致し続けること (dual-match)"
        );
        // XDG配下の未知ツールは unmanaged のまま。
        assert_eq!(is_managed(&custom.join("some-random-tool"), &home), None);
    }

    #[test]
    fn is_managed_ignores_unsafe_xdg_value_without_widening_scope() {
        // XDG_DATA_HOME=/ 等の不正値は警告の上で既定にフォールバックし、
        // スキャン範囲を拡大しない: "/" 直下は managed にならない。
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = PathBuf::from("/Users/test");
        let _g = crate::test_helpers::EnvGuard::set("XDG_DATA_HOME", "/");
        assert_eq!(
            is_managed(&home.join(".local/share/mise"), &home),
            Some("mise"),
            "不正値は既定にフォールバックすること"
        );
        assert_eq!(
            is_managed(&PathBuf::from("/mise"), &home),
            None,
            "不正値がスコープを拡大してはならない"
        );
    }

    #[test]
    fn default_roots_follows_xdg_cache_home_override() {
        // XDG_CACHE_HOME 上書き時に roots が追従する (spec §3 テスト7)。
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let custom = tmp.path().join("custom-cache");
        let _g1 = crate::test_helpers::EnvGuard::set("XDG_CACHE_HOME", custom.to_str().unwrap());
        let _g2 = crate::test_helpers::EnvGuard::set("XDG_DATA_HOME", "");
        let _g3 = crate::test_helpers::EnvGuard::set("XDG_STATE_HOME", "");
        let roots = super::default_roots(home);
        assert_eq!(roots.len(), 5);
        assert!(
            roots.contains(&custom),
            "解決後のCACHEがrootsに含まれること"
        );
        assert!(!roots.contains(&home.join(".cache")));
    }

    #[test]
    fn is_managed_playwright_exact_prefix_not_matched() {
        // "ms-playwright" itself (without suffix) should NOT match "ms-playwright*"
        // since the pattern requires a non-empty suffix after the stem
        let home = PathBuf::from("/Users/test");
        let path = home.join("Library/Caches/ms-playwright");
        // "ms-playwright".starts_with("ms-playwright") is true, so this DOES match.
        // This is intentional: the glob means "any name starting with ms-playwright".
        assert_eq!(is_managed(&path, &home), Some("browsers"));
    }

    // ── Cycle 2: default_roots ─────────────────────────────────────────────

    #[test]
    fn default_roots_contains_library_caches() {
        let home = PathBuf::from("/Users/test");
        let roots = default_roots(&home);
        assert!(roots.contains(&home.join("Library/Caches")));
    }

    #[test]
    fn default_roots_has_five_with_state_and_respects_xdg() {
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let _g1 = crate::test_helpers::EnvGuard::set("XDG_CACHE_HOME", "");
        let _g2 = crate::test_helpers::EnvGuard::set("XDG_DATA_HOME", "");
        let _g3 = crate::test_helpers::EnvGuard::set("XDG_STATE_HOME", "");
        // NOTE: EnvGuard はこのリポジトリの既存テストヘルパー。
        let roots = super::default_roots(home);
        assert_eq!(roots.len(), 5);
        assert!(roots.contains(&home.join("Library/Application Support")));
        assert!(roots.contains(&home.join("Library/Caches")));
        assert!(roots.contains(&home.join(".cache")));
        assert!(roots.contains(&home.join(".local/share")));
        assert!(roots.contains(&home.join(".local/state")));
    }

    #[test]
    fn default_roots_contains_all_five() {
        let home = PathBuf::from("/Users/test");
        let roots = default_roots(&home);
        assert_eq!(roots.len(), 5);
    }

    #[test]
    fn preset_roots_maps_known_presets_and_rejects_unknown() {
        // default_roots は env 解決する (Task 1): 比較の両辺が同一 env を
        // 見るよう TEST_LOCK で直列化する。
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = PathBuf::from("/Users/test");
        assert_eq!(preset_roots(&home, "default"), Some(default_roots(&home)));
        assert_eq!(preset_roots(&home, "home"), Some(vec![home.clone()]));
        assert_eq!(
            preset_roots(&home, "library"),
            Some(vec![home.join("Library")])
        );
        assert_eq!(
            preset_roots(&home, "caches"),
            Some(vec![home.join("Library/Caches"), home.join(".cache")])
        );
        assert_eq!(preset_roots(&home, "../etc"), None);
        assert_eq!(preset_roots(&home, "unknown"), None);
    }

    #[test]
    fn display_path_for_replaces_home_prefix_with_tilde() {
        let home = PathBuf::from("/Users/alice");
        assert_eq!(
            display_path_for(&home.join(".cache/uv"), &home),
            "~/.cache/uv"
        );
    }

    // ── Cycle 3: collect_entries ───────────────────────────────────────────

    #[test]
    fn collect_entries_missing_root_returns_empty() {
        let home = TempDir::new().unwrap();
        let missing = home.path().join("nonexistent");
        let entries = collect_entries(&[missing], home.path());
        assert!(entries.is_empty());
    }

    #[test]
    fn collect_entries_sums_first_level_dirs() {
        let tmp = TempDir::new().unwrap();
        let app_dir = tmp.path().join("SomeApp");
        fs::create_dir(&app_dir).unwrap();
        fs::write(app_dir.join("data.bin"), [0u8; 4096]).unwrap();
        let entries = collect_entries(&[tmp.path().to_path_buf()], tmp.path());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, app_dir);
        assert!(entries[0].size > 0);
    }

    #[test]
    fn collect_entries_with_progress_reports_monotonic_counts_and_matches_collect_entries() {
        let home = TempDir::new().unwrap();
        let cache = home.path().join(".cache");
        let a = cache.join("alpha");
        let b = cache.join("beta");
        let empty = cache.join("empty");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::create_dir_all(&empty).unwrap();
        fs::write(a.join("a.bin"), vec![1u8; 4096]).unwrap();
        fs::write(b.join("b.bin"), vec![2u8; 8192]).unwrap();

        let mut ticks = Vec::new();
        let with_prog = collect_entries_with_progress(
            std::slice::from_ref(&cache),
            home.path(),
            |path, size, completed, total, total_bytes| {
                ticks.push((path.to_path_buf(), size, completed, total, total_bytes));
            },
        );
        let plain = collect_entries(&[cache], home.path());

        assert_eq!(ticks.len(), 3);
        for (idx, tick) in ticks.iter().enumerate() {
            assert_eq!(tick.2, idx + 1);
            assert_eq!(tick.3, 3);
        }
        assert!(ticks[2].4 >= ticks[1].4 && ticks[1].4 >= ticks[0].4);
        assert_eq!(with_prog.len(), plain.len());
        let expected_sum: u64 = plain.iter().map(|e| e.size).sum();
        assert_eq!(ticks.last().unwrap().4, expected_sum);
    }

    #[test]
    fn collect_entries_classifies_managed_correctly() {
        let home = TempDir::new().unwrap();
        let cache = home.path().join(".cache");
        let uv_dir = cache.join("uv");
        fs::create_dir_all(&uv_dir).unwrap();
        fs::write(uv_dir.join("file"), b"x").unwrap();
        let entries = collect_entries(&[cache], home.path());
        let uv_entry = entries.iter().find(|e| e.path == uv_dir).unwrap();
        assert_eq!(uv_entry.managed, Some("uv"));
    }

    #[test]
    fn collect_entries_unmanaged_has_none() {
        let tmp = TempDir::new().unwrap();
        let unknown = tmp.path().join("UnknownApp");
        fs::create_dir(&unknown).unwrap();
        fs::write(unknown.join("f"), b"x").unwrap();
        let entries = collect_entries(&[tmp.path().to_path_buf()], tmp.path());
        assert_eq!(entries[0].managed, None);
    }

    #[test]
    fn collect_entries_excludes_empty_dirs() {
        let tmp = TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("EmptyApp")).unwrap();
        let entries = collect_entries(&[tmp.path().to_path_buf()], tmp.path());
        assert!(entries.is_empty(), "empty dirs must not appear");
    }

    // ── Cycle 4: apply_top ────────────────────────────────────────────────

    #[test]
    fn apply_top_limits_to_n_largest() {
        let entries = vec![make_entry(100), make_entry(300), make_entry(200)];
        let result = apply_top(entries, Some(2));
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].size, 300);
        assert_eq!(result[1].size, 200);
    }

    #[test]
    fn apply_top_none_returns_all_sorted() {
        let entries = vec![make_entry(50), make_entry(200), make_entry(100)];
        let result = apply_top(entries, None);
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].size, 200);
    }

    #[test]
    fn apply_top_larger_than_len_returns_all() {
        let entries = vec![make_entry(10), make_entry(20)];
        let result = apply_top(entries, Some(100));
        assert_eq!(result.len(), 2);
    }

    // ── Cycle 5: explore_results ──────────────────────────────────────────

    #[test]
    fn explore_results_splits_managed_and_unmanaged() {
        let home = TempDir::new().unwrap();
        let cache = home.path().join(".cache");
        fs::create_dir_all(cache.join("uv")).unwrap();
        fs::write(cache.join("uv/x"), b"x").unwrap();
        fs::create_dir(cache.join("unknown-tool")).unwrap();
        fs::write(cache.join("unknown-tool/f"), b"x").unwrap();

        let opts = ExploreOptions {
            roots: vec![cache],
            top: None,
            dry_run: false,
        };
        let (managed, unmanaged) = explore_results(home.path(), &opts);
        assert_eq!(managed.len(), 1);
        assert_eq!(managed[0].managed, Some("uv"));
        assert_eq!(unmanaged.len(), 1);
        assert_eq!(unmanaged[0].managed, None);
    }

    #[test]
    fn explore_results_top_applied_per_section() {
        let home = TempDir::new().unwrap();
        let cache = home.path().join(".cache");
        for name in ["app1", "app2", "app3"] {
            let d = cache.join(name);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("f"), b"x").unwrap();
        }
        let opts = ExploreOptions {
            roots: vec![cache],
            top: Some(2),
            dry_run: false,
        };
        let (_managed, unmanaged) = explore_results(home.path(), &opts);
        assert_eq!(unmanaged.len(), 2);
    }

    #[test]
    fn explore_results_excludes_zero_size() {
        let home = TempDir::new().unwrap();
        let cache = home.path().join(".cache");
        fs::create_dir_all(cache.join("empty-app")).unwrap();
        let opts = ExploreOptions {
            roots: vec![cache],
            top: None,
            dry_run: false,
        };
        let (managed, unmanaged) = explore_results(home.path(), &opts);
        assert!(managed.is_empty());
        assert!(unmanaged.is_empty());
    }

    // ── Task 2: conditional second layer (DATA/STATE children) ───────────

    #[test]
    fn second_layer_expands_large_logs_and_skips_tiny_tmp() {
        // is_data_or_state_root reads XDG_* env: pin env so the test is
        // deterministic regardless of the ambient environment.
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _g1 = crate::test_helpers::EnvGuard::set("XDG_DATA_HOME", "");
        let _g2 = crate::test_helpers::EnvGuard::set("XDG_STATE_HOME", "");
        let home = tempfile::TempDir::new().unwrap();
        let tool = home.path().join(".local/share/bigtool");
        std::fs::create_dir_all(tool.join("logs")).unwrap();
        std::fs::create_dir_all(tool.join("tmp")).unwrap();
        // logs は 100MiB 以上にするためスパースではなく実データを書くのは重いので、
        // このテストではしきい値の「親の30%」側で引っかかるよう小さめ構成にする:
        // 親全体に対する子の割合ロジックは同じ関数を通る。
        //
        // NOTE: dir_size は st_blocks×512 (物理ブロック) で測るため、端数サイズは
        // ブロック単位に切り上がる。親に対する logs の比率を確実に30%以上、
        // tmp の比率を確実に30%未満にするよう、親本体 (main.bin) を logs と同規模
        // (100KiB) にして tmp (1B) との差をつける。
        std::fs::write(tool.join("logs/big.bin"), vec![7u8; 102_400]).unwrap();
        std::fs::write(tool.join("tmp/tiny"), b"x").unwrap();
        std::fs::write(tool.join("main.bin"), vec![8u8; 102_400]).unwrap();
        let opts = super::ExploreOptions {
            roots: vec![home.path().join(".local/share")],
            top: None,
            dry_run: false,
        };
        let (managed, unmanaged) = super::explore_results(home.path(), &opts);
        let all: Vec<_> = managed.iter().chain(unmanaged.iter()).collect();
        let child = all.iter().find(|e| e.path.ends_with("bigtool/logs"));
        assert!(child.is_some(), "大きい logs は別行になること");
        assert_eq!(
            child.unwrap().parent_size,
            Some(
                all.iter()
                    .find(|e| e.path.ends_with("bigtool"))
                    .map(|e| e.size)
                    .unwrap_or(0)
            )
        );
        assert!(
            all.iter().all(|e| !e.path.ends_with("bigtool/tmp")),
            "小さい tmp は省略されること"
        );
    }

    #[test]
    fn second_layer_ignored_outside_data_state_roots() {
        // `.cache/*` と `Library/*` は対象外: 子が親の30%以上でも別行にしない。
        let _lock = crate::context::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _g1 = crate::test_helpers::EnvGuard::set("XDG_CACHE_HOME", "");
        let _g2 = crate::test_helpers::EnvGuard::set("XDG_DATA_HOME", "");
        let _g3 = crate::test_helpers::EnvGuard::set("XDG_STATE_HOME", "");
        let home = tempfile::TempDir::new().unwrap();
        let tool = home.path().join(".cache/bigtool");
        std::fs::create_dir_all(tool.join("logs")).unwrap();
        std::fs::write(tool.join("logs/big.bin"), vec![7u8; 102_400]).unwrap();
        std::fs::write(tool.join("main.bin"), vec![8u8; 1024]).unwrap();
        let opts = super::ExploreOptions {
            roots: vec![home.path().join(".cache")],
            top: None,
            dry_run: false,
        };
        let (managed, unmanaged) = super::explore_results(home.path(), &opts);
        let all: Vec<_> = managed.iter().chain(unmanaged.iter()).collect();
        assert!(
            all.iter().all(|e| !e.path.ends_with("bigtool/logs")),
            "CACHE配下では第2層を展開しないこと"
        );
        assert!(
            all.iter().any(|e| e.path.ends_with("bigtool")),
            "親行自体は残ること"
        );
    }

    // ── PBI-50: the in-process seam for managed entries ────────────────────

    #[test]
    fn clean_managed_entry_calls_the_seam_with_a_whole_target() {
        // The explorer cleans whole targets: sub=None, and the caller's
        // dry-run flag passes through to the seam.
        let calls: std::sync::Mutex<Vec<(String, Option<String>, bool)>> =
            std::sync::Mutex::new(Vec::new());
        let clean_fn = |name: &str, sub: Option<&str>, dry: bool, _rep: &dyn ProgressReporter| {
            calls
                .lock()
                .unwrap()
                .push((name.to_string(), sub.map(str::to_string), dry));
            Ok(crate::cleaner::CleanResult::freed("brew", 2048, false))
        };
        let cleaned = clean_managed_entry(
            "brew",
            true,
            &crate::progress::DeepSuppressReporter,
            &clean_fn,
        );
        assert!(cleaned, "a successful seam call must report success");
        assert_eq!(
            *calls.lock().unwrap(),
            vec![("brew".to_string(), None, true)],
            "the seam must be called with (target, None, dry_run)"
        );
    }

    #[test]
    fn clean_managed_entry_reports_a_seam_failure_without_aborting() {
        // Old flow: exit-code inspection of the re-exec'd self. New flow: the
        // failure comes back as Err from the seam, is reported, and the
        // per-entry loop keeps going.
        let clean_fn =
            |_name: &str, _sub: Option<&str>, _dry: bool, _rep: &dyn ProgressReporter| {
                Err(anyhow::anyhow!("unknown clean target: nope"))
            };
        assert!(
            !clean_managed_entry(
                "nope",
                false,
                &crate::progress::DeepSuppressReporter,
                &clean_fn
            ),
            "a seam failure must report false, not panic or abort the loop"
        );
    }
}
