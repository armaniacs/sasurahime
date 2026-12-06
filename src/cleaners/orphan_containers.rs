use crate::cleaner::{CleanOptions, CleanResult, Cleaner, ScanResult, ScanStatus, SelectableItem};
use crate::command::CommandRunner;
use crate::format::{dir_size, format_bytes};
use crate::installed_apps::{
    collect_declared_groups, collect_installed_ids, collect_nested_ids, default_app_roots,
    list_code_bundles,
};
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::cell::OnceCell;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Vendors whose containers are never reported as orphans. Apple data is
/// managed by the OS, and Docker has its own cleaner. `is.workflow` is the
/// namespace of the built-in Shortcuts app, which does not follow its bundle
/// ID, so it must stay protected even when entitlements cannot be read.
const PROTECTED_VENDORS: &[&str] = &["com.apple", "com.docker", "is.workflow"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    Containers,
    GroupContainers,
}

impl ContainerKind {
    /// Directory name under `~/Library`, also used as the display label.
    pub fn label(self) -> &'static str {
        match self {
            ContainerKind::Containers => "Containers",
            ContainerKind::GroupContainers => "Group Containers",
        }
    }
}

/// Returns the leading team ID when `name` starts with `"<10 chars of A-Z0-9>."`.
pub fn team_id_prefix(name: &str) -> Option<&str> {
    let (head, _rest) = name.split_once('.')?;
    let is_team_id = head.len() == 10
        && head
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if is_team_id {
        Some(head)
    } else {
        None
    }
}

// `get` instead of slicing: folder names may contain multi-byte characters,
// and slicing at a non-boundary would panic.
fn strip_group_prefix(s: &str) -> &str {
    for prefix in ["groups.", "group."] {
        if let Some(head) = s.get(..prefix.len()) {
            if s.len() > prefix.len() && head.eq_ignore_ascii_case(prefix) {
                return &s[prefix.len()..];
            }
        }
    }
    s
}

/// Turns a folder name into a lowercase bundle ID for matching.
/// Group Containers lose a leading team ID and then a leading `group.` /
/// `groups.`. Containers names are only lowercased.
pub fn normalize_container_id(name: &str, kind: ContainerKind) -> String {
    let stripped = match kind {
        ContainerKind::Containers => name,
        ContainerKind::GroupContainers => {
            let without_team = match team_id_prefix(name) {
                Some(team) => &name[team.len() + 1..],
                None => name,
            };
            strip_group_prefix(without_team)
        }
    };
    stripped.to_ascii_lowercase()
}

fn is_same_or_child(id: &str, parent: &str) -> bool {
    id == parent
        || (id.len() > parent.len()
            && id.starts_with(parent)
            && id.as_bytes()[parent.len()] == b'.')
}

/// `id` must already be normalized (lowercase).
pub fn is_protected_id(id: &str) -> bool {
    PROTECTED_VENDORS.iter().any(|v| is_same_or_child(id, v))
}

/// True when `id` equals an installed ID or is a dot-separated descendant of
/// one (`com.foo.app.helper` belongs to `com.foo.app`; `com.foo.appx` does not).
/// Both `id` and the set members must be lowercase.
pub fn is_owned_by_installed(id: &str, installed: &HashSet<String>) -> bool {
    if installed.contains(id) {
        return true;
    }
    id.bytes()
        .enumerate()
        .any(|(i, b)| b == b'.' && installed.contains(&id[..i]))
}

/// Returns the folder names (original spelling, input order) that look orphaned.
/// For Group Containers, a folder named like a declared application group is
/// owned, and a team ID that owns at least one installed app or declared group
/// keeps all of its folders, because the same team often uses unrelated group names
/// (`TEAM.slack` next to `TEAM.com.tinyspeck.slackmacgap`).
pub fn find_orphan_names(
    kind: ContainerKind,
    names: &[String],
    installed: &HashSet<String>,
    declared_groups: &HashSet<String>,
) -> Vec<String> {
    let declared: HashSet<String> = match kind {
        ContainerKind::Containers => HashSet::new(),
        ContainerKind::GroupContainers => declared_groups
            .iter()
            .map(|g| g.to_ascii_lowercase())
            .collect(),
    };
    let is_declared = |name: &str| declared.contains(&name.to_ascii_lowercase());

    let entries: Vec<(&String, String)> = names
        .iter()
        .map(|n| (n, normalize_container_id(n, kind)))
        .collect();

    let alive_teams: HashSet<&str> = if kind == ContainerKind::GroupContainers {
        entries
            .iter()
            .filter(|(_, id)| !id.is_empty() && is_owned_by_installed(id, installed))
            .filter_map(|(n, _)| team_id_prefix(n.as_str()))
            .chain(declared_groups.iter().filter_map(|g| team_id_prefix(g)))
            .collect()
    } else {
        HashSet::new()
    };

    entries
        .into_iter()
        .filter(|(n, id)| {
            if id.is_empty() || n.starts_with('.') {
                return false;
            }
            if is_protected_id(id) || is_owned_by_installed(id, installed) || is_declared(n) {
                return false;
            }
            match team_id_prefix(n.as_str()) {
                Some(team) => !alive_teams.contains(team),
                None => true,
            }
        })
        .map(|(n, _)| n.clone())
        .collect()
}

// The only values taken from an app's `Info.plist` (bundle ID and app name)
// live in `crate::installed_apps`, which also owns the `.app` enumeration
// and the canonical install roots.

#[derive(Debug, Clone)]
pub struct OrphanCandidate {
    pub path: PathBuf,
    pub name: String,
    pub kind: ContainerKind,
    pub size: u64,
}

#[derive(Debug, Default)]
pub struct OrphanScan {
    /// Sorted by size, largest first.
    pub candidates: Vec<OrphanCandidate>,
    /// Folders (or whole roots) that could not be listed. Without Full Disk
    /// Access, macOS denies access to other apps' containers.
    pub unreadable: usize,
    /// Folders left out because `unverified_apps` is non-empty.
    pub withheld: usize,
    /// App folders or bundles that could not be examined.
    pub unverified_apps: Vec<PathBuf>,
}

/// Names of real sub-directories. Symlinks and plain files are skipped:
/// `DirEntry::file_type` does not follow symlinks.
fn child_dir_names(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)?.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str() {
            names.push(name.to_string());
        }
    }
    Ok(names)
}

/// What the bundles inside installed apps claim, beyond the apps' own IDs.
#[derive(Debug, Default)]
pub struct Claims {
    pub installed_ids: HashSet<String>,
    pub groups: HashSet<String>,
    /// While non-empty, the claims are incomplete.
    pub unverified: Vec<PathBuf>,
}

/// `claims` is only called for a root that would otherwise report something,
/// because looking inside every app takes seconds. If the claims are
/// incomplete, nothing under that root is reported: a folder cannot be called a
/// leftover while some installed code may own it.
pub fn scan_roots(
    roots: &[(ContainerKind, PathBuf)],
    installed: &HashSet<String>,
    claims: impl Fn(ContainerKind) -> Claims,
) -> OrphanScan {
    let mut scan = OrphanScan::default();
    for (kind, root) in roots {
        let names = match child_dir_names(root) {
            Ok(names) => names,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                scan.unreadable += 1;
                continue;
            }
        };
        let mut orphans = find_orphan_names(*kind, &names, installed, &HashSet::new());
        if !orphans.is_empty() {
            let claimed = claims(*kind);
            if !claimed.unverified.is_empty() {
                scan.withheld += orphans.len();
                scan.unverified_apps.extend(claimed.unverified);
                scan.unverified_apps.sort();
                scan.unverified_apps.dedup();
                continue;
            }
            let owners: HashSet<String> =
                installed.union(&claimed.installed_ids).cloned().collect();
            orphans = find_orphan_names(*kind, &names, &owners, &claimed.groups);
        }
        for name in orphans {
            let path = root.join(&name);
            if fs::read_dir(&path).is_err() {
                scan.unreadable += 1;
                continue;
            }
            let size = dir_size(&path);
            if size == 0 {
                continue;
            }
            scan.candidates.push(OrphanCandidate {
                path,
                name,
                kind: *kind,
                size,
            });
        }
    }
    scan.candidates
        .sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    scan
}

pub fn status_from_scan(scan: &OrphanScan) -> crate::cleaner::ScanStatus {
    let total: u64 = scan.candidates.iter().map(|c| c.size).sum();
    if total > 0 {
        crate::cleaner::ScanStatus::Pruneable(total)
    } else {
        crate::cleaner::ScanStatus::Clean
    }
}

pub struct OrphanContainersCleaner {
    home: PathBuf,
    app_dirs: Vec<PathBuf>,
    runner: Box<dyn CommandRunner>,
}

impl OrphanContainersCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            app_dirs: default_app_roots(home),
            runner,
        }
    }

    /// Replaces the install locations searched for `.app` bundles, so tests
    /// never read the real `/Applications`.
    #[cfg(test)]
    pub fn with_app_dirs(mut self, app_dirs: Vec<PathBuf>) -> Self {
        self.app_dirs = app_dirs;
        self
    }

    fn roots(&self) -> Vec<(ContainerKind, PathBuf)> {
        vec![
            (
                ContainerKind::Containers,
                self.home.join("Library/Containers"),
            ),
            (
                ContainerKind::GroupContainers,
                self.home.join("Library/Group Containers"),
            ),
        ]
    }

    fn any_root_exists(&self) -> bool {
        self.roots().iter().any(|(_, dir)| dir.exists())
    }

    pub fn scan(&self) -> OrphanScan {
        // Bundles whose identity could not be read are unverified, not
        // absent: a folder cannot be called a leftover while installed code
        // that may own it stays unreadable.
        let (installed, unreadable_top) =
            collect_installed_ids(&self.app_dirs, self.runner.as_ref());
        let inventory = OnceCell::new();
        scan_roots(&self.roots(), &installed, |kind| {
            let code = inventory.get_or_init(|| list_code_bundles(&self.app_dirs));
            match kind {
                ContainerKind::Containers => {
                    let (nested_ids, unreadable_nested) =
                        collect_nested_ids(code, self.runner.as_ref());
                    let mut unverified = code.unlisted.clone();
                    unverified.extend(unreadable_top.iter().cloned());
                    unverified.extend(unreadable_nested);
                    unverified.sort();
                    unverified.dedup();
                    Claims {
                        installed_ids: nested_ids,
                        unverified,
                        ..Default::default()
                    }
                }
                ContainerKind::GroupContainers => {
                    let declared = collect_declared_groups(code, self.runner.as_ref());
                    Claims {
                        groups: declared.ids,
                        unverified: declared.unverified,
                        ..Default::default()
                    }
                }
            }
        })
    }
}

/// Selection-row width for the path column: paths wider than this ellipsize
/// the middle so the size and kind columns stay aligned.
const ITEM_PATH_WIDTH: usize = 56;

/// Shortens a path to at most `width` chars by cutting the middle:
/// `/Users/u/Library/Containers/xxxx...` becomes
/// `/Users/u/Library/Conta...xxxx`.
fn truncate_path_middle(path: &str, width: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= width {
        return path.to_string();
    }
    let keep = width.saturating_sub(3).max(1);
    let head = keep * 2 / 3;
    let tail = keep - head;
    let head_str: String = chars[..head].iter().collect();
    let tail_str: String = chars[chars.len() - tail..].iter().collect();
    format!("{head_str}...{tail_str}")
}

pub fn format_item(c: &OrphanCandidate) -> String {
    format!(
        "{:<56}  {:>10}  [{}]",
        truncate_path_middle(&c.path.display().to_string(), ITEM_PATH_WIDTH),
        format_bytes(c.size),
        c.kind.label()
    )
}

/// Message shown when some folders could not be examined. `None` when all were readable.
pub fn unreadable_hint(count: usize) -> Option<String> {
    if count == 0 {
        return None;
    }
    Some(format!(
        "[orphan-containers] {count} folder(s) could not be read and were not checked. \
         Grant Full Disk Access to your terminal \
         (System Settings > Privacy & Security > Full Disk Access) to check all of them."
    ))
}

/// Message shown when folders were left out of the result.
pub fn unverified_hint(scan: &OrphanScan) -> Option<String> {
    let first = scan.unverified_apps.first()?;
    Some(format!(
        "[orphan-containers] {} folder(s) were not reported: {} item(s) in the app folders \
         could not be examined (first: {}).",
        scan.withheld,
        scan.unverified_apps.len(),
        first.display()
    ))
}

fn print_scan_hints(scan: &OrphanScan) {
    for hint in [unreadable_hint(scan.unreadable), unverified_hint(scan)]
        .into_iter()
        .flatten()
    {
        eprintln!("{hint}");
    }
}

impl OrphanContainersCleaner {
    /// Runs the interactive selection WITHOUT a live spinner: the dialoguer
    /// prompt is handed to [`ProgressReporter::suspend_live_output`], so no
    /// progress line redraws under it and the frozen `Cleaning...` label
    /// never labels the selection phase. The live per-second elapsed tick is
    /// enabled later, in `delete_selected`, where no prompt can occur.
    fn interactive_select(
        reporter: &dyn ProgressReporter,
        candidates: &[OrphanCandidate],
    ) -> Result<Option<Vec<OrphanCandidate>>> {
        let items: Vec<String> = candidates.iter().map(format_item).collect();
        println!("\nContainers of apps that are not installed (nothing is selected by default):\n");
        println!(
            "Moved items may not show \"Put Back\" in Finder's context menu. \
             Restore by dragging out of the Trash.\n"
        );
        // The prompt owns the screen (suspension and the dialoguer call are
        // owned by the port, so the live progress line never redraws under
        // it). No defaults: nothing is selected by default.
        let picks = crate::prompt::CleanPrompt::for_current_run().multi_select(
            "orphan-containers",
            reporter,
            Some("Select folders to move to Trash  [space to toggle, enter to confirm]"),
            &items,
            &[],
        )?;
        Ok(picks.map(|picked| picked.into_iter().map(|i| candidates[i].clone()).collect()))
    }

    /// The shared clean body. `mode` is the resolved deletion mode threaded
    /// into `delete_selected`: the seam outcome and the deletion agree by
    /// construction.
    fn clean_with_mode(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
    ) -> Result<CleanResult> {
        if !self.any_root_exists() {
            println!("[orphan-containers] nothing to clean");
            return Ok(CleanResult::empty(self.name()));
        }

        let scan = self.scan();
        if scan.candidates.is_empty() {
            println!("[orphan-containers] nothing to clean");
            print_scan_hints(&scan);
            return Ok(CleanResult::empty(self.name()));
        }

        if dry_run {
            println!(
                "[orphan-containers] dry-run: {} orphan candidate(s)",
                scan.candidates.len()
            );
            for c in &scan.candidates {
                println!(
                    "  would remove: {}  ({}, {})",
                    c.path.display(),
                    format_bytes(c.size),
                    c.kind.label()
                );
            }
            print_scan_hints(&scan);
            let items: Vec<(std::path::PathBuf, u64)> = scan
                .candidates
                .iter()
                .map(|c| (c.path.clone(), c.size))
                .collect();
            return Ok(crate::trash::planned_result(
                self.name(),
                &items,
                mode == crate::trash::TrashMode::Trash,
            ));
        }

        // Which folders are safe to remove is a judgement call that only the
        // user can make, so there is no non-interactive path (no `--all`).
        // The port owns the non-TTY resolution (PBI 75): on a non-TTY stdin
        // it prints the standard remedy once and returns None, and the
        // clean skips instead of hanging on a hidden prompt.
        let Some(selected) = Self::interactive_select(reporter, &scan.candidates)? else {
            return Ok(CleanResult::empty(self.name()));
        };
        if selected.is_empty() {
            println!("[orphan-containers] nothing selected");
            print_scan_hints(&scan);
            return Ok(CleanResult::empty(self.name()));
        }

        // The selection prompt can wait on a human indefinitely: an app
        // installed (or a root newly unverified) while choosing must not be
        // deleted. Re-scan and keep only the candidates that are still
        // reported; a root that turned unverified drops out on its own.
        let fresh = self.scan();
        let still: HashSet<&PathBuf> = fresh.candidates.iter().map(|c| &c.path).collect();
        let selected: Vec<OrphanCandidate> = selected
            .into_iter()
            .filter(|c| still.contains(&c.path))
            .collect();
        if selected.is_empty() {
            println!("[orphan-containers] nothing selected (re-scan dropped every choice)");
            print_scan_hints(&fresh);
            return Ok(CleanResult::empty(self.name()));
        }

        let result = self.delete_selected(&selected, reporter, mode)?;
        print_scan_hints(&scan);
        Ok(result)
    }

    /// The one delete loop shared by `clean_with_mode` and the pin seam. ORs
    /// the seam-resolved trash truth across every deletion and records every
    /// failure (skippable or fatal) into the skipped channel instead of
    /// aborting the run.
    fn delete_selected(
        &self,
        selected: &[OrphanCandidate],
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
    ) -> Result<CleanResult> {
        // No prompt can occur while this delete loop runs, so the live line
        // may tick on a steady 1s cadence: that is what makes `{elapsed}`
        // update every second during the deletion. The loop itself (and its
        // per-entry contracts) lives in the shared
        // `crate::trash::delete_entries`.
        reporter.enable_live_elapsed();
        // PBI 97: freed is the delete-time dir_size (the interactive select can wait unbounded), so re-measure right before the deletion; the ledger keeps its caller-owned size contract (it never re-walks a path).
        let items: Vec<(std::path::PathBuf, u64)> = selected
            .iter()
            .map(|c| {
                let size = crate::format::dir_size(&c.path);
                (c.path.clone(), size)
            })
            .collect();
        let result =
            crate::trash::delete_entries(self.name(), self.runner.as_ref(), reporter, mode, &items);
        println!(
            "[orphan-containers] total freed: {}",
            crate::format::format_bytes(result.bytes_freed)
        );
        Ok(result)
    }
}

impl Cleaner for OrphanContainersCleaner {
    // Which folders are leftovers is a human judgement.
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Manual
    }

    fn name(&self) -> &'static str {
        "orphan-containers"
    }

    fn detect(&self) -> ScanResult {
        if !self.any_root_exists() {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        let mut r = ScanResult::new(self.name(), status_from_scan(&self.scan()));
        if crate::context::is_verbose() {
            r = r.with_target(self.home.join("Library/Containers").to_string_lossy());
        }
        r
    }

    /// Cleans with the run's options: `opts.trash_mode` is the resolved
    /// deletion mode, so `uses_trash` and the actual deletion can never
    /// disagree (the `CleanOptions` contract).
    fn supports_item_selection(&self) -> bool {
        true
    }

    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        if !self.any_root_exists() {
            return Ok(vec![]);
        }
        Ok(self
            .scan()
            .candidates
            .into_iter()
            .map(|c| SelectableItem {
                id: format!("{}/{}", c.kind.label(), c.name),
                label: c.name,
                detail: Some(c.kind.label().to_string()),
                size_bytes: Some(c.size),
                default_selected: false,
                running: false,
                warning: None,
            })
            .collect())
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        if let Some(ref ids) = opts.selected_items {
            if ids.is_empty() || !self.any_root_exists() {
                return Ok(CleanResult::empty(self.name()));
            }
            let scan = self.scan();
            print_scan_hints(&scan);
            let selected: Vec<OrphanCandidate> = scan
                .candidates
                .into_iter()
                .filter(|c| {
                    ids.iter()
                        .any(|id| *id == format!("{}/{}", c.kind.label(), c.name))
                })
                .collect();
            if selected.is_empty() {
                return Ok(CleanResult::empty(self.name()));
            }
            if dry_run {
                let bytes_freed = selected.iter().map(|c| c.size).sum();
                return Ok(CleanResult::freed(
                    self.name(),
                    bytes_freed,
                    opts.trash_mode == crate::trash::TrashMode::Trash,
                ));
            }
            return self.delete_selected(&selected, reporter, opts.trash_mode);
        }
        self.clean_with_mode(dry_run, reporter, opts.trash_mode)
    }

    // `--yes` must skip this cleaner even on a terminal.
    fn auto_clean_allowed(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn strings(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn team_id_prefix_accepts_only_ten_upper_alnum() {
        assert_eq!(team_id_prefix("S8EX82NJP6.com.foo"), Some("S8EX82NJP6"));
        assert_eq!(team_id_prefix("S8EX82NJP.com.foo"), None);
        assert_eq!(team_id_prefix("S8EX82NJP66.com.foo"), None);
        assert_eq!(team_id_prefix("s8ex82njp6.com.foo"), None);
        assert_eq!(team_id_prefix("com.foo.App"), None);
        assert_eq!(team_id_prefix("S8EX82NJP6"), None);
    }

    #[test]
    fn normalize_container_id_table() {
        use ContainerKind::{Containers as C, GroupContainers as G};
        let cases: &[(&str, ContainerKind, &str)] = &[
            ("com.foo.App", C, "com.foo.app"),
            ("S8EX82NJP6.com.foo", C, "s8ex82njp6.com.foo"),
            (
                "S8EX82NJP6.com.macpaw.CleanMyMac-mas.HealthMonitor",
                G,
                "com.macpaw.cleanmymac-mas.healthmonitor",
            ),
            (
                "243LU875E5.groups.com.apple.podcasts",
                G,
                "com.apple.podcasts",
            ),
            ("BQR82RBBHL.slack", G, "slack"),
            ("group.com.foo.App", G, "com.foo.app"),
            ("S8EX82NJP6.group.com.foo", G, "com.foo"),
            ("com.apple.Home.group", G, "com.apple.home.group"),
            ("ABCDE1234.foo", G, "abcde1234.foo"),
            ("abcde12345.foo", G, "abcde12345.foo"),
            ("S8EX82NJP6.", G, ""),
            ("group.", G, "group."),
            ("\u{3042}.com", G, "\u{3042}.com"),
        ];
        for (name, kind, expected) in cases {
            assert_eq!(
                normalize_container_id(name, *kind),
                *expected,
                "name={name} kind={kind:?}"
            );
        }
    }

    #[test]
    fn is_protected_id_table() {
        let cases: &[(&str, bool)] = &[
            ("com.apple.safari", true),
            ("com.apple", true),
            ("com.applesauce.x", false),
            ("com.docker.docker", true),
            ("com.docker", true),
            ("com.dockerx", false),
            ("com.foo.apple", false),
        ];
        for (id, expected) in cases {
            assert_eq!(is_protected_id(id), *expected, "id={id}");
        }
    }

    #[test]
    fn is_owned_by_installed_uses_dot_boundary() {
        let installed = set(&["com.foo.app"]);
        assert!(is_owned_by_installed("com.foo.app", &installed));
        assert!(is_owned_by_installed("com.foo.app.helper", &installed));
        assert!(is_owned_by_installed("com.foo.app.a.b", &installed));
        assert!(!is_owned_by_installed("com.foo.appx", &installed));
        assert!(!is_owned_by_installed("com.foo", &installed));
        assert!(!is_owned_by_installed("com.bar.app", &installed));
    }

    #[test]
    fn find_orphan_names_containers() {
        let names = strings(&[
            "com.foo.App",
            "com.foo.App.Helper",
            "com.foo.AppX",
            "com.apple.Safari",
            "com.docker.docker",
            "com.bar.Gone",
            ".hidden",
        ]);
        let got = find_orphan_names(
            ContainerKind::Containers,
            &names,
            &set(&["com.foo.app"]),
            &set(&[]),
        );
        assert_eq!(got, strings(&["com.foo.AppX", "com.bar.Gone"]));
    }

    #[test]
    fn find_orphan_names_group_containers() {
        let names = strings(&[
            "BQR82RBBHL.com.tinyspeck.slackmacgap",
            "BQR82RBBHL.slack",
            "243LU875E5.groups.com.apple.podcasts",
            "ZZZZZ99999.group.com.example.gone",
            "group.com.foo.App",
            "com.apple.Home.group",
            "S8EX82NJP6.",
            "UBF8T346G9.com.microsoft.oneauth",
        ]);
        let installed = set(&["com.tinyspeck.slackmacgap", "com.foo.app"]);
        let got = find_orphan_names(
            ContainerKind::GroupContainers,
            &names,
            &installed,
            &set(&[]),
        );
        assert_eq!(
            got,
            strings(&[
                "ZZZZZ99999.group.com.example.gone",
                "UBF8T346G9.com.microsoft.oneauth"
            ])
        );
    }

    #[test]
    fn find_orphan_names_group_exact_id_with_team_prefix_is_kept() {
        let names = strings(&["BQR82RBBHL.com.tinyspeck.slackmacgap"]);
        let installed = set(&["com.tinyspeck.slackmacgap"]);
        assert!(find_orphan_names(
            ContainerKind::GroupContainers,
            &names,
            &installed,
            &set(&[])
        )
        .is_empty());
    }

    #[test]
    fn find_orphan_names_empty_input() {
        assert!(find_orphan_names(ContainerKind::Containers, &[], &set(&[]), &set(&[])).is_empty());
    }

    use crate::test_helpers::MockRunner;
    use tempfile::TempDir;

    fn plist_xml(bundle_id: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>CFBundleName</key>\n\t<string>X</string>\n\t<key>CFBundleIdentifier</key>\n\t<string>{bundle_id}</string>\n</dict>\n</plist>\n"
        )
    }

    fn write_app(apps_dir: &Path, rel: &str, bundle_id: &str) {
        let contents = apps_dir.join(rel).join("Contents");
        fs::create_dir_all(&contents).unwrap();
        fs::write(contents.join("Info.plist"), plist_xml(bundle_id)).unwrap();
    }

    // The identity parse/read tests and the `default_app_roots` pin moved to
    // `crate::installed_apps`, which now owns that code.

    fn write_container(home: &Path, sub: &str, name: &str) -> PathBuf {
        let dir = home.join("Library").join(sub).join(name);
        fs::create_dir_all(dir.join("Data")).unwrap();
        fs::write(dir.join("Data/blob.bin"), vec![1u8; 8192]).unwrap();
        dir
    }

    fn cleaner_for(tmp: &TempDir) -> OrphanContainersCleaner {
        OrphanContainersCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_success("codesign")),
        )
        .with_app_dirs(vec![tmp.path().join("Applications")])
    }

    #[test]
    fn scan_withholds_container_when_top_level_identity_is_unreadable() {
        // Fail-closed: an app whose Info.plist exists but cannot be read
        // may still own its container, so nothing under that root is
        // reported — the same guarantee the walk-failure path gives.
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        let broken_contents = apps.join("Broken.app/Contents");
        fs::create_dir_all(&broken_contents).unwrap();
        fs::write(broken_contents.join("Info.plist"), b"\xff\xfe\x00broken").unwrap();
        write_container(tmp.path(), "Containers", "com.example.broken");

        let scan = cleaner_for(&tmp).scan();

        assert!(scan.candidates.is_empty(), "{:?}", scan.candidates);
        assert_eq!(scan.withheld, 1);
        assert_eq!(scan.unverified_apps, vec![apps.join("Broken.app")]);
    }

    #[test]
    fn scan_reports_only_orphans_in_containers() {
        let tmp = TempDir::new().unwrap();
        write_app(
            &tmp.path().join("Applications"),
            "Keep.app",
            "com.example.keep",
        );
        write_container(tmp.path(), "Containers", "com.example.keep");
        write_container(tmp.path(), "Containers", "com.example.keep.Helper");
        write_container(tmp.path(), "Containers", "com.apple.Safari");
        let gone = write_container(tmp.path(), "Containers", "com.example.gone");

        let scan = cleaner_for(&tmp).scan();

        assert_eq!(scan.unreadable, 0);
        assert_eq!(scan.candidates.len(), 1);
        assert_eq!(scan.candidates[0].path, gone);
        assert_eq!(scan.candidates[0].name, "com.example.gone");
        assert_eq!(scan.candidates[0].kind, ContainerKind::Containers);
        assert!(scan.candidates[0].size > 0);
    }

    #[test]
    fn scan_keeps_group_containers_of_a_team_with_an_installed_app() {
        let tmp = TempDir::new().unwrap();
        write_app(
            &tmp.path().join("Applications"),
            "Slack.app",
            "com.tinyspeck.slackmacgap",
        );
        write_container(
            tmp.path(),
            "Group Containers",
            "BQR82RBBHL.com.tinyspeck.slackmacgap",
        );
        write_container(tmp.path(), "Group Containers", "BQR82RBBHL.slack");
        write_container(
            tmp.path(),
            "Group Containers",
            "243LU875E5.groups.com.apple.podcasts",
        );
        write_container(tmp.path(), "Group Containers", "com.apple.Home.group");
        let gone = write_container(
            tmp.path(),
            "Group Containers",
            "ZZZZZ99999.group.com.example.gone",
        );

        let scan = cleaner_for(&tmp).scan();

        assert_eq!(scan.candidates.len(), 1);
        assert_eq!(scan.candidates[0].path, gone);
        assert_eq!(scan.candidates[0].kind, ContainerKind::GroupContainers);
    }

    #[test]
    fn scan_spares_containers_of_apps_two_levels_under_applications() {
        // The BDD scenario: an app two levels under /Applications
        // (/Applications/Utilities/<Folder>/X.app) is top level under the
        // canonical /Applications/Utilities root, so its container is not an
        // orphan. The injected roots mirror the canonical list on tmp paths;
        // the canonical list itself is pinned in installed_apps.
        let tmp = TempDir::new().unwrap();
        let utilities = tmp.path().join("Applications/Utilities");
        write_app(&utilities, "Adobe Installers/X.app", "com.adobe.x");
        write_container(tmp.path(), "Containers", "com.adobe.x");
        let cl =
            OrphanContainersCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()))
                .with_app_dirs(vec![tmp.path().join("Applications"), utilities]);
        let scan = cl.scan();
        let names: Vec<&str> = scan.candidates.iter().map(|c| c.name.as_str()).collect();
        assert!(
            !names.contains(&"com.adobe.x"),
            "the container of an installed app must not be an orphan: {names:?}"
        );
    }

    #[test]
    fn scan_reports_containers_of_apps_three_levels_under_applications() {
        // The traversal boundary the refactor keeps: each root walks one
        // sub-folder level, so an app three levels under /Applications is
        // invisible to the collector and its container is still reported.
        let tmp = TempDir::new().unwrap();
        let utilities = tmp.path().join("Applications/Utilities");
        write_app(&utilities, "Adobe Installers/Deep/Y.app", "com.adobe.y");
        write_container(tmp.path(), "Containers", "com.adobe.y");
        let cl =
            OrphanContainersCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()))
                .with_app_dirs(vec![tmp.path().join("Applications"), utilities]);
        let scan = cl.scan();
        let names: Vec<&str> = scan.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["com.adobe.y"]);
    }

    #[test]
    fn scan_of_missing_or_empty_roots_is_empty() {
        let tmp = TempDir::new().unwrap();
        let scan = cleaner_for(&tmp).scan();
        assert!(scan.candidates.is_empty());
        assert_eq!(scan.unreadable, 0);

        fs::create_dir_all(tmp.path().join("Library/Containers")).unwrap();
        fs::create_dir_all(tmp.path().join("Library/Group Containers")).unwrap();
        let scan = cleaner_for(&tmp).scan();
        assert!(scan.candidates.is_empty());
        assert_eq!(scan.unreadable, 0);
    }

    #[test]
    fn scan_skips_symlinks_files_and_zero_size_folders() {
        let tmp = TempDir::new().unwrap();
        let real = write_container(tmp.path(), "Containers", "com.example.real");
        let containers = tmp.path().join("Library/Containers");
        std::os::unix::fs::symlink(&real, containers.join("com.example.link")).unwrap();
        fs::write(containers.join("com.example.file"), vec![1u8; 8192]).unwrap();
        fs::create_dir_all(containers.join("com.example.empty")).unwrap();

        let scan = cleaner_for(&tmp).scan();

        let names: Vec<&str> = scan.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["com.example.real"]);
    }

    #[test]
    fn scan_counts_unreadable_folders_without_listing_them() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let locked = write_container(tmp.path(), "Containers", "com.example.locked");
        write_container(tmp.path(), "Containers", "com.example.open");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let scan = cleaner_for(&tmp).scan();

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(scan.unreadable, 1);
        let names: Vec<&str> = scan.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["com.example.open"]);
    }

    #[test]
    fn scan_sorts_candidates_by_size_descending() {
        let tmp = TempDir::new().unwrap();
        let small = write_container(tmp.path(), "Containers", "com.example.small");
        let big = write_container(tmp.path(), "Containers", "com.example.big");
        fs::write(big.join("Data/more.bin"), vec![1u8; 65536]).unwrap();
        assert!(small.exists());

        let scan = cleaner_for(&tmp).scan();

        let names: Vec<&str> = scan.candidates.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["com.example.big", "com.example.small"]);
    }

    #[test]
    fn status_from_scan_maps_total_size() {
        use crate::cleaner::ScanStatus;
        let empty = OrphanScan::default();
        assert!(matches!(status_from_scan(&empty), ScanStatus::Clean));
        let one = OrphanScan {
            candidates: vec![OrphanCandidate {
                path: PathBuf::from("/x"),
                name: "x".into(),
                kind: ContainerKind::Containers,
                size: 4096,
            }],
            unreadable: 3,
            ..Default::default()
        };
        assert!(matches!(
            status_from_scan(&one),
            ScanStatus::Pruneable(4096)
        ));
    }

    #[test]
    fn scan_counts_an_unreadable_root_once() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        write_container(tmp.path(), "Containers", "com.example.gone");
        let root = tmp.path().join("Library/Containers");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o000)).unwrap();

        let scan = cleaner_for(&tmp).scan();

        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(scan.unreadable, 1);
        assert!(scan.candidates.is_empty());
    }

    use crate::progress::SuppressReporter;

    #[test]
    fn format_item_contains_path_size_and_kind() {
        let c = OrphanCandidate {
            path: PathBuf::from("/x/com.example.gone"),
            name: "com.example.gone".into(),
            kind: ContainerKind::GroupContainers,
            size: 2048,
        };
        let s = format_item(&c);
        assert!(s.contains("/x/com.example.gone"), "{s}");
        assert!(s.contains("2.0 KB"), "{s}");
        assert!(s.contains("[Group Containers]"), "{s}");
    }

    #[test]
    fn format_item_truncates_a_long_path_in_the_middle() {
        let long = format!("/Users/u/Library/Containers/{}", "x".repeat(80));
        let c = OrphanCandidate {
            path: PathBuf::from(&long),
            name: "long".into(),
            kind: ContainerKind::Containers,
            size: 8,
        };
        let s = format_item(&c);
        assert!(s.contains("..."), "middle ellipsis missing: {s}");
        assert!(!s.contains(&long), "full path must be truncated: {s}");
        assert!(s.contains("[Containers]"), "{s}");
        // The path column must stay within its 56-char width so the size and
        // kind columns stay aligned.
        let (path_col, _rest) = s.split_once("  ").expect("path and size columns separated");
        assert!(
            path_col.chars().count() <= 56,
            "the path column must stay within its width, got {} chars: {s}",
            path_col.chars().count()
        );
    }

    #[test]
    fn unreadable_hint_is_none_for_zero_and_mentions_full_disk_access() {
        assert_eq!(unreadable_hint(0), None);
        let hint = unreadable_hint(3).unwrap();
        assert!(hint.contains("3 folder(s)"), "{hint}");
        assert!(hint.contains("Full Disk Access"), "{hint}");
    }

    #[test]
    fn name_is_orphan_containers() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(cleaner_for(&tmp).name(), "orphan-containers");
    }

    #[test]
    fn detect_without_roots_is_not_found() {
        let tmp = TempDir::new().unwrap();
        let r = cleaner_for(&tmp).detect();
        assert!(matches!(r.status, ScanStatus::NotFound));
    }

    #[test]
    fn detect_with_only_installed_containers_is_clean() {
        let tmp = TempDir::new().unwrap();
        write_app(
            &tmp.path().join("Applications"),
            "Keep.app",
            "com.example.keep",
        );
        write_container(tmp.path(), "Containers", "com.example.keep");
        let r = cleaner_for(&tmp).detect();
        assert!(matches!(r.status, ScanStatus::Clean));
    }

    #[test]
    fn detect_with_orphans_is_pruneable_with_total_size() {
        let tmp = TempDir::new().unwrap();
        write_container(tmp.path(), "Containers", "com.example.gone");
        write_container(
            tmp.path(),
            "Group Containers",
            "ZZZZZ99999.group.com.example.gone",
        );
        let c = cleaner_for(&tmp);
        let expected: u64 = c.scan().candidates.iter().map(|x| x.size).sum();
        let r = c.detect();
        assert!(expected > 0);
        assert_eq!(r.bytes_for_test(), expected);
    }

    #[test]
    fn dry_run_lists_without_deleting() {
        let tmp = TempDir::new().unwrap();
        let gone = write_container(tmp.path(), "Containers", "com.example.gone");
        let result = cleaner_for(&tmp)
            .clean(
                true,
                &SuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(result.bytes_freed, crate::format::dir_size(&gone));
        assert!(result.skipped.is_empty());
        assert!(gone.join("Data/blob.bin").exists());
    }

    #[test]
    fn clean_without_roots_is_empty_success() {
        let tmp = TempDir::new().unwrap();
        let result = cleaner_for(&tmp)
            .clean(
                false,
                &SuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.exit_code(), 0);
    }

    #[test]
    fn delete_selected_records_failures_as_skipped() {
        // The seam classifies a Trash-mode delete failure as skippable; pin
        // the global mode to Trash so the classification is deterministic
        // against parallel tests that flip the global pin (the guard holds
        // TEST_LOCK until Drop). Panic-safe pin: the guard restores the
        // previous mode on drop, even when an assert fails mid-test.
        let tmp = TempDir::new().unwrap();
        let missing = OrphanCandidate {
            path: tmp.path().join("does-not-exist"),
            name: "does-not-exist".into(),
            kind: ContainerKind::Containers,
            size: 4096,
        };
        let result = cleaner_for(&tmp)
            .delete_selected(
                &[missing],
                &SuppressReporter,
                crate::trash::TrashMode::Trash,
            )
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.exit_code(), 1);
    }

    #[test]
    fn delete_selected_freed_is_remeasured_after_the_scan_drifts() {
        // PBI 97 drift pin: freed must be the delete-time dir_size. The
        // interactive select can wait on a human for unbounded time, so
        // writes that land between the scan and the deletion must be
        // reflected; OrphanCandidate.size is the scan-time value.
        let tmp = TempDir::new().unwrap();
        let gone = write_container(tmp.path(), "Containers", "com.example.gone");
        let scan_time_size = dir_size(&gone);
        assert!(scan_time_size > 0, "fixture: the container must have bytes");

        // The container grows inside a subdirectory: the top-level mtime is
        // untouched, the same fixture shape the PBI 93 drift pins use.
        fs::write(gone.join("Data/extra.bin"), vec![1u8; 4096]).unwrap();
        let drifted = dir_size(&gone);
        assert!(
            drifted > scan_time_size,
            "fixture: the container must have grown after the scan ({drifted} <= {scan_time_size})"
        );

        let cand = OrphanCandidate {
            path: gone.clone(),
            name: "com.example.gone".into(),
            kind: ContainerKind::Containers,
            size: scan_time_size,
        };
        let r = cleaner_for(&tmp)
            .delete_selected(
                &[cand],
                &SuppressReporter,
                crate::trash::TrashMode::Permanent,
            )
            .unwrap();
        assert!(!gone.exists());
        assert_eq!(
            r.bytes_freed, drifted,
            "freed must be the delete-time measurement, not the scan-time size"
        );
        assert!(r.skipped.is_empty());
    }

    #[test]
    fn orphan_containers_is_never_auto_cleaned() {
        let tmp = TempDir::new().unwrap();
        assert!(!cleaner_for(&tmp).auto_clean_allowed());
    }

    #[test]
    fn selection_runs_without_a_live_spinner_and_deletion_ticks_per_second() {
        // The selection prompt's contracts (suspension, the dialoguer call)
        // are owned by the prompt port (PBI 55): interactive_select passes
        // the live reporter to the port, so the suspension follows the
        // caller's reporter (the TUI's animated wrapper, the CLI's frozen
        // spinner) and the frozen `Cleaning...` label never labels the
        // selection phase. The suspension contract is behaviorally tested
        // in prompt::tests; this pins the seam shape and the delete-phase
        // tick.
        let src = include_str!("orphan_containers.rs");
        let select_start = src
            .find("fn interactive_select(")
            .expect("interactive_select source present");
        let select_end = src[select_start..]
            .find("/// The shared clean body.")
            .map(|i| select_start + i)
            .unwrap_or(src.len());
        let select_body = &src[select_start..select_end];
        assert!(
            select_body.contains("multi_select("),
            "the selection prompt must run through the port with the caller's reporter (the suspension follows it)"
        );
        assert!(
            !select_body.contains("dialoguer::"),
            "the cleaner must not call dialoguer directly (the port owns the prompt)"
        );
        assert!(
            !select_body.contains("enable_live_elapsed"),
            "the prompting path must stay non-animated (the tick belongs to the delete phase)"
        );
        let delete_start = src
            .find("fn delete_selected(")
            .expect("delete_selected source present");
        let delete_end = src[delete_start..]
            .find("impl Cleaner for OrphanContainersCleaner")
            .map(|i| delete_start + i)
            .unwrap_or(src.len());
        let delete_body = &src[delete_start..delete_end];
        assert!(
            delete_body.contains("enable_live_elapsed"),
            "the delete phase must enable the live per-second elapsed tick"
        );
        // The shared select ritual (PBI 99) lives in multi_select_or_skip
        // (prompt.rs): the six migrated cleaners hand it their live reporter
        // and it hands the port the same one, while this cleaner keeps the
        // explicit form above. The seam-shape claims are the same for the
        // helper as for this cleaner's explicit form - the prompt goes
        // through the port and dialoguer is never called directly - so the
        // pin's search starts at the helper's source too.
        let helper_src = include_str!("../prompt.rs");
        let helper_start = helper_src
            .find("pub fn multi_select_or_skip(")
            .expect("multi_select_or_skip source present");
        let helper_end = helper_src[helper_start..]
            .find("#[cfg(test)]")
            .map(|i| helper_start + i)
            .unwrap_or(helper_src.len());
        let helper_body = &helper_src[helper_start..helper_end];
        assert!(
            helper_body.contains("multi_select("),
            "the shared select ritual must run through the port with the caller's reporter"
        );
        assert!(
            !helper_body.contains("dialoguer::"),
            "the helper must not call dialoguer directly (the port owns the prompt)"
        );
    }

    // ── trash_mode pin contract ──

    /// One orphan candidate folder plus its cleaner. The interactive select
    /// is gated on a real terminal, so the pin tests drive the deletion body
    /// `clean` threads its resolved mode into (`opts.trash_mode` is the
    /// resolved deletion mode — the merged clean contract,
    /// src/cleaner.rs:300-304 — passed to `delete_selected` via
    /// `clean_with_mode`).
    fn orphan_candidate_cleaner(
        tmp: &TempDir,
    ) -> (OrphanContainersCleaner, Vec<OrphanCandidate>, PathBuf) {
        let gone = write_container(tmp.path(), "Containers", "com.example.gone");
        let cand = OrphanCandidate {
            path: gone.clone(),
            name: "com.example.gone".into(),
            kind: ContainerKind::Containers,
            size: 8192,
        };
        (cleaner_for(tmp), vec![cand], gone)
    }

    #[test]
    fn clean_with_opts_pinned_permanent_deletes_for_real() {
        // The CleanOptions.trash_mode pin contract: a pinned Permanent must
        // delete for real and claim no Trash.
        let tmp = TempDir::new().unwrap();
        let (cl, selected, dir) = orphan_candidate_cleaner(&tmp);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        // The mode clean_with_opts resolves for this pin.
        let mode = opts.trash_mode;
        let r = cl
            .delete_selected(&selected, &SuppressReporter, mode)
            .unwrap();
        assert!(
            !dir.exists(),
            "the pinned permanent mode must delete for real"
        );
        assert!(
            !r.uses_trash,
            "uses_trash must come from the pinned mode, not the global"
        );
    }

    #[test]
    fn clean_with_opts_pinned_trash_claims_trash() {
        // A pinned Trash must resolve the deletion seam to trash. The
        // global is pinned to permanent so only the pin can claim Trash.
        // The skip branch drops the seam outcome's claim (uses_trash only
        // accumulates for successful deletions), so the assertion follows
        // the seam truth: a landed Trash move claims Trash, a TCC-skipped
        // one (this sandbox) does not.
        let tmp = TempDir::new().unwrap();
        let (cl, selected, _dir) = orphan_candidate_cleaner(&tmp);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Trash,
            ..Default::default()
        };
        // The mode clean_with_opts resolves for this pin.
        let mode = opts.trash_mode;
        let r = cl
            .delete_selected(&selected, &SuppressReporter, mode)
            .unwrap();
        let deletions_happened = r.skipped.is_empty();
        assert_eq!(
            r.uses_trash, deletions_happened,
            "uses_trash must come from the deletion outcomes' seam truth"
        );
    }

    #[test]
    fn clean_options_default_carries_trash() {
        // The CleanOptions default carries the concrete Trash mode (the
        // historical default). The skip branch drops the seam outcome's
        // claim, so the assertion follows the seam truth: a landed Trash
        // move claims Trash, a TCC-skipped one (this sandbox) does not.
        let tmp = TempDir::new().unwrap();
        let (cl, selected, _dir) = orphan_candidate_cleaner(&tmp);
        let opts = crate::cleaner::CleanOptions::default();
        let r = cl
            .delete_selected(&selected, &SuppressReporter, opts.trash_mode)
            .unwrap();
        let deletions_happened = r.skipped.is_empty();
        assert_eq!(
            r.uses_trash, deletions_happened,
            "uses_trash must come from the deletion outcomes' seam truth"
        );
    }

    #[test]
    fn selectable_items_and_selected_clean_respect_subset() {
        let tmp = TempDir::new().unwrap();
        let c1 = tmp.path().join("Library/Containers/com.orphan.one");
        let c2 = tmp.path().join("Library/Group Containers/com.orphan.one");
        fs::create_dir_all(&c1).unwrap();
        fs::create_dir_all(&c2).unwrap();
        fs::write(c1.join("a.bin"), vec![1u8; 1024]).unwrap();
        fs::write(c2.join("b.bin"), vec![2u8; 2048]).unwrap();

        let expected_c1 = crate::format::dir_size(&c1);
        let cl = OrphanContainersCleaner::new(
            tmp.path(),
            Box::new(crate::test_helpers::MockRunner::new().with_success("chflags")),
        )
        .with_app_dirs(vec![]);
        assert!(cl.supports_item_selection());

        let items = cl.selectable_items().unwrap();
        assert_eq!(items.len(), 2);
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert!(ids.contains(&"Containers/com.orphan.one"));
        assert!(ids.contains(&"Group Containers/com.orphan.one"));

        let opts = CleanOptions {
            selected_items: Some(vec!["Containers/com.orphan.one".into()]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let dry = cl
            .clean(true, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(dry.bytes_freed, expected_c1);
        assert!(c1.exists() && c2.exists());

        let res = cl
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(res.bytes_freed, expected_c1);
        assert!(!c1.exists());
        assert!(c2.exists());

        let empty_opts = CleanOptions {
            selected_items: Some(vec![]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let empty = cl
            .clean(false, &crate::progress::DeepSuppressReporter, &empty_opts)
            .unwrap();
        assert_eq!(empty.bytes_freed, 0);
        assert!(c2.exists());
    }

    fn declaring_cleaner(tmp: &TempDir, groups: &[&str]) -> OrphanContainersCleaner {
        write_app(
            &tmp.path().join("Applications"),
            "Declarer.app",
            "com.example.declarer",
        );
        let strings: String = groups
            .iter()
            .map(|g| format!("<string>{g}</string>"))
            .collect();
        let xml = format!(
            "<plist version=\"1.0\"><dict><key>com.apple.security.application-groups</key><array>{strings}</array></dict></plist>"
        );
        OrphanContainersCleaner::new(
            tmp.path(),
            Box::new(
                MockRunner::new()
                    .with_stdout("codesign", &xml)
                    .with_success("chflags"),
            ),
        )
        .with_app_dirs(vec![tmp.path().join("Applications")])
    }

    fn names(scan: &OrphanScan) -> Vec<&str> {
        let mut names: Vec<&str> = scan.candidates.iter().map(|c| c.name.as_str()).collect();
        names.sort();
        names
    }

    #[test]
    fn scan_spares_declared_groups_and_still_reports_true_orphans() {
        let tmp = TempDir::new().unwrap();
        let cl = declaring_cleaner(&tmp, &["group.example.shared", "ABCDE12345.declared"]);
        for name in [
            "group.Example.Shared",
            "ABCDE12345.declared",
            "ABCDE12345.sibling",
            "group.example.gone",
        ] {
            write_container(tmp.path(), "Group Containers", name);
        }
        // Group declarations say nothing about app sandbox containers.
        write_container(tmp.path(), "Containers", "group.example.shared");
        let scan = cl.scan();
        assert_eq!(names(&scan), ["group.example.gone", "group.example.shared"]);
        assert_eq!(scan.candidates.len(), 2);
        assert!(scan
            .candidates
            .iter()
            .any(|c| c.name == "group.example.shared" && c.kind == ContainerKind::Containers));
    }

    #[test]
    fn selected_clean_revalidates_against_declared_groups() {
        let tmp = TempDir::new().unwrap();
        let cl = declaring_cleaner(&tmp, &["group.example.shared"]);
        let kept = write_container(tmp.path(), "Group Containers", "group.example.shared");
        let opts = CleanOptions {
            selected_items: Some(vec!["Group Containers/group.example.shared".into()]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        for dry_run in [true, false] {
            let r = cl.clean(dry_run, &SuppressReporter, &opts).unwrap();
            assert_eq!(r.bytes_freed, 0);
        }
        assert!(kept.join("Data/blob.bin").exists());
        assert!(cl.selectable_items().unwrap().is_empty());
        assert!(matches!(cl.detect().status, ScanStatus::Clean));
    }

    #[test]
    fn unreadable_entitlements_withhold_group_containers_only() {
        let tmp = TempDir::new().unwrap();
        write_app(
            &tmp.path().join("Applications"),
            "Opaque.app",
            "com.example.opaque",
        );
        for name in [
            "group.is.workflow.my.app",
            "group.is.workflow.shortcuts",
            "group.example.gone",
        ] {
            write_container(tmp.path(), "Group Containers", name);
        }
        write_container(tmp.path(), "Containers", "com.example.gone");
        let cl = OrphanContainersCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_failure("codesign")),
        )
        .with_app_dirs(vec![tmp.path().join("Applications")]);
        let scan = cl.scan();
        assert_eq!(names(&scan), ["com.example.gone"]);
        assert_eq!(scan.withheld, 1, "is.workflow is protected, not withheld");
        let hint = unverified_hint(&scan).unwrap();
        assert!(hint.contains("Opaque.app"), "{hint}");
    }

    #[test]
    fn shortcuts_groups_are_protected_without_any_declaration() {
        let found = find_orphan_names(
            ContainerKind::GroupContainers,
            &strings(&[
                "group.is.workflow.my.app",
                "group.is.workflow.shortcuts",
                "group.is.workflowx.app",
            ]),
            &set(&[]),
            &set(&[]),
        );
        assert_eq!(found, strings(&["group.is.workflowx.app"]));
    }

    fn with_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn unlistable_app_folder_withholds_both_kinds() {
        let tmp = TempDir::new().unwrap();
        let hidden = tmp.path().join("Applications/Suite");
        write_app(&hidden, "Inside.app", "com.example.inside");
        write_container(tmp.path(), "Containers", "com.example.inside");
        write_container(tmp.path(), "Group Containers", "group.example.inside");
        with_mode(&hidden, 0o000);
        let scan = cleaner_for(&tmp).scan();
        with_mode(&hidden, 0o755);
        assert!(scan.candidates.is_empty(), "{:?}", names(&scan));
        assert_eq!(scan.withheld, 2);
        assert_eq!(scan.unverified_apps, vec![hidden]);
    }

    #[test]
    fn unlistable_app_root_withholds_but_a_missing_one_does_not() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        fs::create_dir_all(&apps).unwrap();
        write_container(tmp.path(), "Containers", "com.example.gone");
        let cl = cleaner_for(&tmp).with_app_dirs(vec![tmp.path().join("missing"), apps.clone()]);
        assert_eq!(names(&cl.scan()), ["com.example.gone"]);
        with_mode(&apps, 0o000);
        let scan = cl.scan();
        with_mode(&apps, 0o755);
        assert!(scan.candidates.is_empty());
        assert_eq!(scan.unverified_apps, vec![apps]);
    }

    #[test]
    fn containers_of_bundles_nested_in_apps_are_owned() {
        let tmp = TempDir::new().unwrap();
        let apps = tmp.path().join("Applications");
        write_app(&apps, "Host.app", "com.example.host");
        for (rel, id) in [
            (
                "Host.app/Contents/Library/LoginItems/L.app",
                "org.example.LoginItem",
            ),
            ("Host.app/Contents/XPCServices/X.xpc", "org.example.xpc"),
            ("Host.app/Contents/PlugIns/E.appex", "org.example.appex"),
        ] {
            write_app(&apps, rel, id);
            write_container(tmp.path(), "Containers", id);
        }
        // iOS-style wrapped bundles keep Info.plist at the bundle root.
        let flat = apps.join("Host.app/Wrapper/Flat.app");
        fs::create_dir_all(&flat).unwrap();
        fs::write(flat.join("Info.plist"), plist_xml("org.example.flat")).unwrap();
        write_container(tmp.path(), "Containers", "org.example.flat");
        write_container(tmp.path(), "Containers", "org.example.gone");
        let cl =
            OrphanContainersCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()))
                .with_app_dirs(vec![apps]);
        assert_eq!(names(&cl.scan()), ["org.example.gone"]);
    }
}
