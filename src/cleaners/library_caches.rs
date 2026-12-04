use crate::cleaner::{
    CleanOptions, CleanResult, Cleaner, ScanResult, ScanStatus, SelectableItem, SkipCause,
    SkippedEntry,
};
use crate::command::CommandRunner;
use crate::format::format_bytes;
use crate::hint::{
    apps::{hint_owned_paths, KNOWN_ENTRIES, MANAGED_BY_HINTS_TAG},
    BaseDir, HintEntry,
};
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};

pub const EXCLUDED_NAMES: &[(&str, &str)] = &[
    ("Homebrew", "brew"),
    ("node-gyp", "node-gyp"),
    ("org.swift.swiftpm", "spm"),
    ("JetBrains", "jetbrains"),
    ("CocoaPods", "cocoapods"),
    ("Yarn", "yarn"),
    ("pip", "pip"),
    ("go-build", "go"),
    ("pypoetry", "poetry"),
    ("deno", "deno"),
];

pub const EXCLUDED_PREFIXES: &[(&str, &str)] =
    &[("ms-playwright", "browsers"), ("com.apple.", "os-managed")];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    Deletable,
    BelowThreshold,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct CacheEntry {
    pub path: PathBuf,
    pub name: String,
    pub display_name: String,
    pub size: u64,
    pub disposition: Disposition,
    pub process_name: Option<&'static str>,
    pub running: bool,
}

/// Returns the clean target that owns `name`, or None when it is not excluded.
pub fn excluded_by(name: &str) -> Option<&'static str> {
    if let Some((_, target)) = EXCLUDED_NAMES
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
    {
        return Some(target);
    }
    let lower = name.to_ascii_lowercase();
    EXCLUDED_PREFIXES
        .iter()
        .find(|(p, _)| lower.starts_with(&p.to_ascii_lowercase()))
        .map(|(_, target)| *target)
}

/// Returns the clean target that owns `name`, or None when it is not excluded.
///
/// The `e.path_suffixes == [name]` structural match only narrows to
/// `BaseDir::Caches` under a table invariant: every Caches row in
/// KNOWN_ENTRIES declares exactly one path suffix (the multi-suffix
/// aggregate, VSCode caches, is AppSupport-only), so a future multi-suffix
/// Caches entry would silently never match here. The match stays structural
/// on purpose — a `contains` form would misapply an aggregate row's
/// threshold per directory.
///
/// `skip: true` entries (GeoServices) are OS-managed and must not become deletable.
pub fn known_entry_for(name: &str) -> Option<&'static HintEntry> {
    KNOWN_ENTRIES
        .iter()
        .find(|e| e.base_dir == BaseDir::Caches && !e.skip && e.path_suffixes == [name])
}

pub fn classify(
    known: Option<&HintEntry>,
    size: u64,
    threshold_override: Option<u64>,
) -> Disposition {
    match known {
        None => Disposition::Unknown,
        Some(e) => {
            let threshold = threshold_override.unwrap_or(e.threshold_bytes);
            if size > threshold {
                Disposition::Deletable
            } else {
                Disposition::BelowThreshold
            }
        }
    }
}

/// The counted-side truth (PBI 101): whether the library-caches row counts
/// `(BaseDir, path)` in its total. Static and pure — the counted set is the
/// KNOWN non-skip Caches entries minus the names another clean target owns
/// (`excluded_by`), the same filter [`scan_caches`] applies before an entry
/// can exist. The home for "does the sibling count this dir": the hint side
/// alone ([`crate::hint::apps::hint_owned_paths`]) would mis-share Homebrew,
/// which the hint cleaner owns but this row never counts — ownership is not
/// counting.
pub fn counts_owned(base: BaseDir, path: &str) -> bool {
    base == BaseDir::Caches && known_entry_for(path).is_some() && excluded_by(path).is_none()
}

/// Lists first-level entries of `dir`, largest first.
/// Sizes are computed only for entries that will be shown: excluded, hidden and
/// symlinked entries are never measured, and unknown apps are measured only when
/// `include_unknown` is true (detect() passes false to avoid walking the whole tree).
pub fn scan_caches(
    dir: &Path,
    include_unknown: bool,
    threshold_override: Option<u64>,
) -> Vec<CacheEntry> {
    let Ok(read) = fs::read_dir(dir) else {
        return vec![];
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let path = item.path();
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if name.starts_with('.') || excluded_by(&name).is_some() {
            continue;
        }
        // An unreadable file type is treated as a symlink: never touch what we cannot classify.
        if item.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
            continue;
        }
        let known = known_entry_for(&name);
        if known.is_none() && !include_unknown {
            continue;
        }
        let size = crate::scan_cache::cached_dir_size(&path);
        if size == 0 {
            continue;
        }
        entries.push(CacheEntry {
            display_name: known
                .map(|e| e.display_name.to_string())
                .unwrap_or_else(|| name.clone()),
            process_name: known.and_then(|e| e.process_name),
            disposition: classify(known, size, threshold_override),
            path,
            name,
            size,
            running: false,
        });
    }
    entries.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    entries
}

pub fn mark_running(entries: &mut [CacheEntry], runner: &dyn CommandRunner) {
    for e in entries.iter_mut() {
        if e.disposition != Disposition::Deletable {
            continue;
        }
        if let Some(p) = e.process_name {
            e.running = crate::hint::is_running(p, runner);
        }
    }
}

pub fn render_listing(entries: &[CacheEntry]) -> Vec<String> {
    // Tag source is hint_owned_paths (the known_entry_for lookup demands the
    // single-suffix shape and would drop a future multi-suffix Caches entry):
    // exact-match membership only -- prefixes must never match. (iii) renders
    // the overlap, it never filters.
    let hint_owned: Vec<&'static str> = hint_owned_paths()
        .into_iter()
        .filter(|(base, _)| *base == BaseDir::Caches)
        .map(|(_, s)| s)
        .collect();
    entries
        .iter()
        .map(|e| {
            let tag = match (e.disposition, e.running) {
                (Disposition::Deletable, true) => "  [running]",
                (Disposition::Deletable, false) => "",
                (Disposition::BelowThreshold, _) => "  [below threshold]",
                (Disposition::Unknown, _) => "  [display only]",
            };
            let managed = if hint_owned.contains(&e.name.as_str()) {
                MANAGED_BY_HINTS_TAG
            } else {
                ""
            };
            format!(
                "  {:<32} {:>10}{}{}",
                e.name,
                format_bytes(e.size),
                tag,
                managed
            )
        })
        .collect()
}

pub fn render_item(entry: &CacheEntry) -> String {
    let running = if entry.running {
        "  [running: will be skipped]"
    } else {
        ""
    };
    let managed = if hint_owned_paths().contains(&(BaseDir::Caches, entry.name.as_str())) {
        MANAGED_BY_HINTS_TAG
    } else {
        ""
    };
    format!(
        "{:<32} {:>10}  {}{}{}",
        entry.name,
        format_bytes(entry.size),
        entry.display_name,
        running,
        managed
    )
}

pub fn split_running(selected: Vec<CacheEntry>) -> (Vec<CacheEntry>, Vec<SkippedEntry>) {
    let mut to_delete = Vec::new();
    let mut skipped = Vec::new();
    for e in selected {
        if e.running {
            skipped.push(SkippedEntry {
                reason: SkipCause::Reason(format!("{} is running: quit it first", e.display_name)),
                path: e.path,
            });
        } else {
            to_delete.push(e);
        }
    }
    (to_delete, skipped)
}

pub struct LibraryCachesCleaner {
    pub home: PathBuf,
    pub runner: Box<dyn CommandRunner>,
    pub threshold_override: Option<u64>,
}

impl LibraryCachesCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            threshold_override: None,
        }
    }

    fn caches_dir(&self) -> PathBuf {
        self.home.join("Library/Caches")
    }

    pub(crate) fn scan(&self, include_unknown: bool) -> Vec<CacheEntry> {
        scan_caches(&self.caches_dir(), include_unknown, self.threshold_override)
    }

    fn deletable_entries(&self) -> Vec<CacheEntry> {
        if !self.caches_dir().exists() {
            return vec![];
        }
        let mut entries = self.scan(true);
        mark_running(&mut entries, self.runner.as_ref());
        entries
            .into_iter()
            .filter(|e| e.disposition == Disposition::Deletable)
            .collect()
    }

    /// The one delete loop shared by `clean_with_mode` and the pin seam. ORs
    /// the seam-resolved trash truth across every deletion and records every
    /// failure (skippable or fatal) into the skipped channel instead of
    /// aborting the run.
    fn delete_entries(
        &self,
        entries: &[CacheEntry],
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
    ) -> Result<CleanResult> {
        // The shared delete loop owns the per-entry contracts (progress,
        // skip classification, freed sums, uses_trash truth). PBI 93: freed
        // is the delete-time dir_size — scan sizes ride the persistent
        // cache (mtime key on the top-level dir), so re-measure right
        // before the deletion. The ledger keeps its caller-owned size
        // contract (it never re-walks a path).
        let items: Vec<(std::path::PathBuf, u64)> = entries
            .iter()
            .map(|e| {
                let size = crate::format::dir_size(&e.path);
                (e.path.clone(), size)
            })
            .collect();
        Ok(crate::trash::delete_entries(
            self.name(),
            self.runner.as_ref(),
            reporter,
            mode,
            &items,
        ))
    }

    fn interactive_select(
        &self,
        reporter: &dyn ProgressReporter,
        entries: &[CacheEntry],
    ) -> Result<Option<Vec<CacheEntry>>> {
        let items: Vec<String> = entries.iter().map(render_item).collect();
        let defaults = vec![false; entries.len()];
        println!("\nSelect known app caches to move to Trash:\n");
        let picks = crate::prompt::multi_select_or_skip(
            "library-caches",
            reporter,
            None,
            &items,
            &defaults,
        )?;
        Ok(picks.map(|picked| picked.into_iter().map(|i| entries[i].clone()).collect()))
    }

    /// The shared clean body. `mode` is the resolved deletion mode threaded
    /// into `delete_entries`: the seam outcome and the deletion agree by
    /// construction.
    fn clean_with_mode(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
    ) -> Result<CleanResult> {
        if !self.caches_dir().exists() {
            return Ok(CleanResult::empty(self.name()));
        }
        let mut entries = self.scan(true);
        if entries.is_empty() {
            println!("[library-caches] nothing to clean");
            return Ok(CleanResult::empty(self.name()));
        }
        mark_running(&mut entries, self.runner.as_ref());

        println!("\n~/Library/Caches/ by size:\n");
        for line in render_listing(&entries) {
            println!("{line}");
        }

        let deletable: Vec<CacheEntry> = entries
            .into_iter()
            .filter(|e| e.disposition == Disposition::Deletable)
            .collect();

        if dry_run {
            println!(
                "\n[library-caches] dry-run: {} deletable known cache(s)",
                deletable.len()
            );
            for e in &deletable {
                println!("  would remove: {}", e.path.display());
            }
            // The plan's bytes ride the result for the
            // web/GUI previews. Running apps are split out exactly like the
            // delete path below — a skipped entry is never planned as freed
            // — and the trash claim matches the ledger run.
            let (to_delete, skipped) = split_running(deletable);
            let items: Vec<(std::path::PathBuf, u64)> =
                to_delete.iter().map(|e| (e.path.clone(), e.size)).collect();
            let mut planned = crate::trash::planned_result(
                self.name(),
                &items,
                mode == crate::trash::TrashMode::Trash,
            );
            planned.skipped = skipped;
            return Ok(planned);
        }
        if deletable.is_empty() {
            println!("\n[library-caches] no deletable known caches");
            return Ok(CleanResult::empty(self.name()));
        }
        // multi_select_or_skip owns both skips - the port's non-TTY remedy
        // and the empty-selection skip - so the clean skips instead of
        // hanging on a hidden prompt.
        let Some(selected) = self.interactive_select(reporter, &deletable)? else {
            return Ok(CleanResult::empty(self.name()));
        };
        let (to_delete, mut skipped) = split_running(selected);
        let mut result = self.delete_entries(&to_delete, reporter, mode)?;
        result.skipped.append(&mut skipped);
        println!(
            "[library-caches] total freed: {}",
            format_bytes(result.bytes_freed)
        );
        Ok(result)
    }
}

impl Cleaner for LibraryCachesCleaner {
    // Removing an app cache is an explicit per-app choice.
    fn risk(&self) -> crate::cleaner::Risk {
        crate::cleaner::Risk::Manual
    }

    fn name(&self) -> &'static str {
        "library-caches"
    }

    fn detect(&self) -> ScanResult {
        let dir = self.caches_dir();
        if !dir.exists() {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        let total: u64 = self
            .scan(false)
            .iter()
            .filter(|e| e.disposition == Disposition::Deletable)
            .map(|e| e.size)
            .sum();
        let mut r = ScanResult::new(
            self.name(),
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(dir.to_string_lossy().to_string());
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
        Ok(self
            .deletable_entries()
            .into_iter()
            .map(|e| {
                let warning = if e.running {
                    Some(format!(
                        "{} は実行中のため削除時はスキップされます",
                        e.display_name
                    ))
                } else {
                    None
                };
                SelectableItem {
                    id: e.name.clone(),
                    label: e.display_name,
                    detail: Some(e.name),
                    size_bytes: Some(e.size),
                    default_selected: false,
                    running: e.running,
                    warning,
                }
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
            if ids.is_empty() || !self.caches_dir().exists() {
                return Ok(CleanResult::empty(self.name()));
            }
            let selected: Vec<CacheEntry> = self
                .deletable_entries()
                .into_iter()
                .filter(|e| ids.iter().any(|id| id == &e.name))
                .collect();
            if selected.is_empty() {
                return Ok(CleanResult::empty(self.name()));
            }
            let (to_delete, mut skipped) = split_running(selected);
            if dry_run {
                // The trash claim matches what the
                // ledger run below would resolve from opts.trash_mode.
                let bytes_freed = to_delete.iter().map(|e| e.size).sum();
                return Ok(CleanResult {
                    name: self.name(),
                    bytes_freed,
                    uses_trash: opts.trash_mode == crate::trash::TrashMode::Trash,
                    skipped,
                });
            }
            let mut result = self.delete_entries(&to_delete, reporter, opts.trash_mode)?;
            result.skipped.append(&mut skipped);
            return Ok(result);
        }
        self.clean_with_mode(dry_run, reporter, opts.trash_mode)
    }

    // `--yes` must never pick this target.
    fn auto_clean_allowed(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::IsTerminal;
    use tempfile::TempDir;

    #[test]
    fn excluded_by_exact_name() {
        assert_eq!(excluded_by("Homebrew"), Some("brew"));
        assert_eq!(excluded_by("homebrew"), Some("brew"));
        assert_eq!(excluded_by("go-build"), Some("go"));
        assert_eq!(excluded_by("node-gyp"), Some("node-gyp"));
    }

    #[test]
    fn excluded_by_prefix() {
        assert_eq!(excluded_by("ms-playwright"), Some("browsers"));
        assert_eq!(excluded_by("ms-playwright-go"), Some("browsers"));
        assert_eq!(excluded_by("com.apple.Safari"), Some("os-managed"));
    }

    #[test]
    fn excluded_by_returns_none_for_ordinary_apps() {
        assert_eq!(excluded_by("typescript"), None);
        assert_eq!(excluded_by("SomeUnknownApp"), None);
        assert_eq!(excluded_by("com.applesauce.Foo"), None);
    }

    #[test]
    fn known_entry_for_finds_caches_entries() {
        let e = known_entry_for("typescript").unwrap();
        assert_eq!(e.display_name, "TypeScript server cache");
        assert!(known_entry_for("Microsoft Edge").is_some());
    }

    #[test]
    fn known_entry_for_ignores_skip_and_other_base_dirs() {
        assert!(known_entry_for("GeoServices").is_none());
        assert!(known_entry_for("Slack/Cache").is_none());
        assert!(known_entry_for("Claude").is_none());
    }

    #[test]
    fn managed_hint_entries_are_all_excluded() {
        for name in ["Homebrew", "ms-playwright", "ms-playwright-go"] {
            assert!(excluded_by(name).is_some(), "{name} must be excluded");
        }
    }

    #[test]
    fn classify_respects_threshold() {
        let e = known_entry_for("typescript");
        let t = e.unwrap().threshold_bytes;
        assert_eq!(classify(e, t + 1, None), Disposition::Deletable);
        assert_eq!(classify(e, t, None), Disposition::BelowThreshold);
        assert_eq!(classify(None, t * 10, None), Disposition::Unknown);
    }

    #[test]
    fn classify_threshold_override() {
        let e = known_entry_for("typescript");
        assert_eq!(classify(e, 2, Some(1)), Disposition::Deletable);
        assert_eq!(classify(e, 1, Some(1)), Disposition::BelowThreshold);
    }

    fn caches(tmp: &TempDir) -> PathBuf {
        let d = tmp.path().join("Library/Caches");
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn put(dir: &Path, name: &str, bytes: usize) {
        let d = dir.join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("data.bin"), vec![1u8; bytes]).unwrap();
    }

    #[test]
    fn scan_sorts_by_size_desc_and_classifies() {
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "typescript", 20_000);
        put(&c, "SomeUnknownApp", 40_000);
        put(&c, "gopls", 1_000);
        let r = scan_caches(&c, true, Some(10_000));
        let names: Vec<&str> = r.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["SomeUnknownApp", "typescript", "gopls"]);
        assert_eq!(r[0].disposition, Disposition::Unknown);
        assert_eq!(r[1].disposition, Disposition::Deletable);
        assert_eq!(r[2].disposition, Disposition::BelowThreshold);
        assert_eq!(r[1].display_name, "TypeScript server cache");
    }

    #[test]
    fn scan_skips_excluded_hidden_empty_and_symlinks() {
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "Homebrew", 5_000);
        put(&c, "ms-playwright-go", 5_000);
        put(&c, "com.apple.Safari", 5_000);
        put(&c, ".hidden", 5_000);
        fs::create_dir_all(c.join("emptyapp")).unwrap();
        put(&c, "real", 5_000);
        std::os::unix::fs::symlink(c.join("real"), c.join("linked")).unwrap();
        let r = scan_caches(&c, true, None);
        let names: Vec<&str> = r.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["real"]);
    }

    #[test]
    fn scan_without_unknown_returns_only_known() {
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "typescript", 5_000);
        put(&c, "SomeUnknownApp", 5_000);
        let r = scan_caches(&c, false, Some(1));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].name, "typescript");
    }

    #[test]
    fn scan_missing_dir_returns_empty() {
        let tmp = TempDir::new().unwrap();
        assert!(scan_caches(&tmp.path().join("nope"), true, None).is_empty());
    }

    #[test]
    fn scan_keeps_process_name_of_known_entry() {
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "Microsoft Edge", 5_000);
        let r = scan_caches(&c, false, Some(1));
        assert_eq!(r[0].process_name, Some("Microsoft Edge Helper"));
        assert!(!r[0].running);
    }

    use crate::cleaner::{Cleaner, ScanStatus};
    use crate::test_helpers::MockRunner;

    fn entry(name: &str, size: u64, d: Disposition, proc_name: Option<&'static str>) -> CacheEntry {
        CacheEntry {
            path: PathBuf::from("/x").join(name),
            name: name.to_string(),
            display_name: name.to_string(),
            size,
            disposition: d,
            process_name: proc_name,
            running: false,
        }
    }

    #[test]
    fn render_listing_tags_each_disposition() {
        let mut running = entry("A", 3 << 20, Disposition::Deletable, Some("A"));
        running.running = true;
        let v = vec![
            running,
            entry("B", 2 << 20, Disposition::Deletable, None),
            entry("C", 1 << 20, Disposition::BelowThreshold, None),
            entry("D", 512, Disposition::Unknown, None),
            // PBI-94: typescript is hint-owned (KNOWN_ENTRIES Caches), so its
            // row carries the managed tag next to the disposition tag.
            entry("typescript", 4 << 20, Disposition::Deletable, None),
        ];
        let lines = render_listing(&v);
        assert_eq!(lines.len(), 5);
        assert!(lines[0].contains("[running]"), "{}", lines[0]);
        assert!(lines[0].contains("3.0 MB"));
        assert!(!lines[1].contains('['), "{}", lines[1]);
        assert!(lines[2].contains("[below threshold]"));
        assert!(lines[3].contains("[display only]"));
        assert!(lines[4].contains("[managed by hints]"), "{}", lines[4]);
    }

    #[test]
    fn render_item_mentions_running() {
        let mut e = entry("A", 1 << 20, Disposition::Deletable, Some("A"));
        assert!(!render_item(&e).contains("running"));
        // PBI-94: a non-managed name carries no managed tag.
        assert!(!render_item(&e).contains("[managed by hints]"));
        e.running = true;
        assert!(render_item(&e).contains("running"));
        // PBI-94: a hint-owned name carries the managed tag after the
        // running tag.
        let mut m = entry("typescript", 2 << 20, Disposition::Deletable, None);
        let idle = render_item(&m);
        assert!(idle.contains("[managed by hints]"), "{idle}");
        m.running = true;
        let busy = render_item(&m);
        assert!(busy.contains("running"));
        assert!(
            busy.find("[managed by hints]").unwrap() > busy.find("running").unwrap(),
            "the managed tag must follow the running tag: {busy}"
        );
    }

    #[test]
    fn mark_running_uses_pgrep_for_entries_with_process_name() {
        let mut v = vec![
            entry("A", 10, Disposition::Deletable, Some("A")),
            entry("B", 10, Disposition::Deletable, None),
            entry("C", 10, Disposition::Unknown, Some("C")),
        ];
        // MockRunner: a program registered with with_success exits 0 (= running).
        mark_running(&mut v, &MockRunner::new().with_success("pgrep"));
        assert!(v[0].running);
        assert!(!v[1].running, "no process_name => cannot be judged");
        assert!(!v[2].running, "only deletable entries are checked");
    }

    #[test]
    fn mark_running_false_when_pgrep_unavailable() {
        let mut v = vec![entry("A", 10, Disposition::Deletable, Some("A"))];
        mark_running(&mut v, &MockRunner::new().with_not_found());
        assert!(!v[0].running);
    }

    #[test]
    fn split_running_moves_running_entries_to_skipped() {
        let mut r = entry("A", 10, Disposition::Deletable, Some("A"));
        r.running = true;
        let ok = entry("B", 10, Disposition::Deletable, None);
        let (to_delete, skipped) = split_running(vec![r, ok]);
        assert_eq!(to_delete.len(), 1);
        assert_eq!(to_delete[0].name, "B");
        assert_eq!(skipped.len(), 1);
        assert!(format!("{}", skipped[0].reason).contains("running"));
    }

    fn cleaner(tmp: &TempDir) -> LibraryCachesCleaner {
        LibraryCachesCleaner::new(tmp.path(), Box::new(MockRunner::new().with_not_found()))
    }

    #[test]
    fn name_is_library_caches() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(cleaner(&tmp).name(), "library-caches");
    }

    #[test]
    fn detect_not_found_when_dir_missing() {
        let tmp = TempDir::new().unwrap();
        assert!(matches!(
            cleaner(&tmp).detect().status,
            ScanStatus::NotFound
        ));
    }

    #[test]
    fn detect_clean_when_only_unknown_apps() {
        let tmp = TempDir::new().unwrap();
        put(&caches(&tmp), "SomeUnknownApp", 50_000);
        assert!(matches!(cleaner(&tmp).detect().status, ScanStatus::Clean));
    }

    #[test]
    fn detect_sums_only_deletable_entries() {
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "typescript", 20_000);
        put(&c, "gopls", 1_000);
        put(&c, "SomeUnknownApp", 90_000);
        put(&c, "Homebrew", 90_000);
        let mut cl = cleaner(&tmp);
        cl.threshold_override = Some(10_000);
        let expected = scan_caches(&c, false, Some(10_000))
            .iter()
            .filter(|e| e.disposition == Disposition::Deletable)
            .map(|e| e.size)
            .sum::<u64>();
        assert!(expected > 0);
        assert_eq!(cl.detect().bytes_for_test(), expected);
        assert_eq!(
            cl.detect().bytes_for_test(),
            scan_caches(&c, false, Some(10_000))[0].size
        );
    }

    #[test]
    fn detect_bytes_match_explore_metric() {
        // 数値突合: scan と explore は同じ format::dir_size metric で測る。
        // 20_480 bytes = 5 APFS pages, measured exactly.
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "typescript", 20_480);
        let mut cl = cleaner(&tmp);
        cl.threshold_override = Some(10_000);
        assert_eq!(
            cl.detect().bytes_for_test(),
            crate::format::dir_size(&c.join("typescript")),
            "scan bytes must equal the explore metric on the same path"
        );
    }

    #[test]
    fn sub_targets_is_empty() {
        let tmp = TempDir::new().unwrap();
        put(&caches(&tmp), "typescript", 20_000);
        assert!(cleaner(&tmp).sub_targets().is_empty());
    }

    #[test]
    fn library_caches_is_never_auto_cleaned() {
        let tmp = TempDir::new().unwrap();
        assert!(!cleaner(&tmp).auto_clean_allowed());
    }

    #[test]
    fn delete_entries_removes_and_sums_bytes() {
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "typescript", 20_000);
        let mut cl = LibraryCachesCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_success("chflags")),
        );
        cl.threshold_override = Some(1);
        let entries = cl.scan(false);
        let size = entries[0].size;
        let r = cl
            .delete_entries(
                &entries,
                &crate::progress::DeepSuppressReporter,
                crate::trash::TrashMode::Permanent,
            )
            .unwrap();
        assert!(!c.join("typescript").exists());
        assert_eq!(r.bytes_freed, size);
        assert!(r.skipped.is_empty());
        // The global pin is permanent here: the seam-resolved truth must not
        // claim Trash for a permanent removal.
        assert!(!r.uses_trash);
    }

    #[test]
    fn delete_entries_records_failures_as_skipped() {
        // A Trash-mode delete failure is skippable and must be recorded as a
        // skipped entry; pin the global mode to Trash for determinism.
        let tmp = TempDir::new().unwrap();
        let ghost = entry("ghost", 100, Disposition::Deletable, None);
        let mut ghost = ghost;
        ghost.path = tmp.path().join("does-not-exist");
        let cl = cleaner(&tmp);
        let r = cl
            .delete_entries(
                &[ghost],
                &crate::progress::DeepSuppressReporter,
                crate::trash::TrashMode::Trash,
            )
            .unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(r.exit_code(), 1);
    }

    #[test]
    fn delete_entries_continues_past_fatal_permanent_delete() {
        // PBI 31: under a pinned --permanent mode, a path that vanishes
        // between scan and delete fails at the seam with a fatal NotFound
        // (by design). The per-entry loop must catch it, report it and still
        // process the remaining entries instead of aborting the whole run.
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "gopls", 20_000);
        put(&c, "typescript", 20_000);
        let mut cl = LibraryCachesCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_success("chflags")),
        );
        cl.threshold_override = Some(1);
        let entries = cl.scan(false);
        assert_eq!(entries.len(), 2, "both entries must scan as deletable");
        // Simulate the TOCTOU: the first entry vanishes after the scan.
        let vanished = entries[0].path.clone();
        fs::remove_dir_all(&vanished).unwrap();
        let surviving = entries[1].path.clone();
        let r = cl
            .delete_entries(
                &entries,
                &crate::progress::DeepSuppressReporter,
                crate::trash::TrashMode::Permanent,
            )
            .unwrap();
        // The surviving entry was still processed...
        assert!(
            !surviving.exists(),
            "the surviving entry must still be deleted after a fatal per-entry error"
        );
        assert_eq!(
            r.bytes_freed, entries[1].size,
            "only the surviving entry's bytes are counted"
        );
        // ...and the vanished one was reported with its cause.
        assert_eq!(r.skipped.len(), 1, "the vanished entry must be reported");
        assert_eq!(r.skipped[0].path, vanished);
        assert!(
            format!("{}", r.skipped[0].reason).contains("No such file"),
            "the report must carry the failure cause: {}",
            r.skipped[0].reason
        );
    }

    #[test]
    fn delete_entries_freed_is_remeasured_after_the_scan_drifts() {
        // PBI 93 drift pin: freed must be the delete-time dir_size. Scan
        // sizes ride the persistent scan cache (mtime key on the top-level
        // dir), so a cache that grew INSIDE a subdirectory after the scan
        // keeps serving the scan-time size for up to an hour. The delete
        // loop must re-measure instead of trusting the stale e.size.
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        let app = c.join("typescript");
        fs::create_dir_all(app.join("tsbuildinfo")).unwrap();
        fs::write(app.join("tsbuildinfo/data.bin"), vec![1u8; 20_000]).unwrap();
        // The persistent cache is enabled for every command (main.rs), so
        // the scan below runs exactly like production.
        crate::scan_cache::init(&tmp.path().join("scan-cache.json"));
        let mut cl = LibraryCachesCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_success("chflags")),
        );
        cl.threshold_override = Some(1);
        let entries = cl.scan(false);
        assert_eq!(entries.len(), 1, "fixture: one known cache entry");
        let scan_time_size = entries[0].size;

        // The cache grows inside a subdirectory: the top-level mtime is
        // untouched (the changed-target pin re-measures only on direct
        // children), so the persistent cache stays valid and keeps serving
        // the scan-time value.
        fs::write(app.join("tsbuildinfo/extra.bin"), vec![1u8; 4096]).unwrap();
        let drifted = crate::format::dir_size(&app);
        assert!(
            drifted > scan_time_size,
            "fixture: the cache must have grown after the scan ({drifted} <= {scan_time_size})"
        );

        let r = cl
            .delete_entries(
                &entries,
                &crate::progress::DeepSuppressReporter,
                crate::trash::TrashMode::Permanent,
            )
            .unwrap();
        assert!(!app.exists());
        assert_eq!(
            r.bytes_freed, drifted,
            "freed must be the delete-time measurement, not the scan-time size"
        );
        assert!(r.skipped.is_empty());
    }

    #[test]
    fn clean_dry_run_deletes_nothing() {
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "typescript", 20_000);
        put(&c, "SomeUnknownApp", 20_000);
        let mut cl = cleaner(&tmp);
        cl.threshold_override = Some(1);
        let r = cl
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(
            r.bytes_freed,
            crate::format::dir_size(&c.join("typescript"))
        );
        assert!(r.uses_trash, "default opts resolve to Trash mode");
        assert!(c.join("typescript/data.bin").exists());
        assert!(c.join("SomeUnknownApp/data.bin").exists());
    }

    #[test]
    fn clean_without_dir_is_ok_and_empty() {
        let tmp = TempDir::new().unwrap();
        let r = cleaner(&tmp)
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert_eq!(r.exit_code(), 0);
    }

    // ── trash_mode pin contract ──

    /// One deletable known cache plus its cleaner. The interactive select is
    /// gated on a real terminal, so the pin tests drive the deletion body
    /// `clean` threads its resolved mode into (`clean` passes
    /// `opts.trash_mode` to `delete_entries` via `clean_with_mode`).
    fn deletable_entry_cleaner(tmp: &TempDir) -> (LibraryCachesCleaner, PathBuf) {
        let c = caches(tmp);
        put(&c, "typescript", 20_000);
        let mut cl = LibraryCachesCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_success("chflags")),
        );
        cl.threshold_override = Some(1);
        (cl, c.join("typescript"))
    }

    #[test]
    fn clean_with_opts_pinned_permanent_deletes_for_real() {
        // The CleanOptions.trash_mode pin contract: a pinned Permanent must
        // delete for real and claim no Trash.
        let tmp = TempDir::new().unwrap();
        let (cl, dir) = deletable_entry_cleaner(&tmp);
        let entries = cl.scan(false);
        assert_eq!(entries.len(), 1, "the entry must scan as deletable");
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = cl
            .delete_entries(
                &entries,
                &crate::progress::DeepSuppressReporter,
                opts.trash_mode,
            )
            .unwrap();
        assert!(
            !dir.exists(),
            "the pinned permanent mode must delete for real"
        );
        assert!(!r.uses_trash, "uses_trash must come from the pinned mode");
    }

    #[test]
    fn clean_with_opts_pinned_trash_claims_trash() {
        // A pinned Trash must resolve the deletion seam to trash. The skip
        // branch drops the seam outcome's claim (uses_trash only accumulates
        // for successful deletions), so the assertion follows the seam
        // truth: a landed Trash move claims Trash, a TCC-skipped one (this
        // sandbox) does not.
        let tmp = TempDir::new().unwrap();
        let (cl, _dir) = deletable_entry_cleaner(&tmp);
        let entries = cl.scan(false);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Trash,
            ..Default::default()
        };
        let r = cl
            .delete_entries(
                &entries,
                &crate::progress::DeepSuppressReporter,
                opts.trash_mode,
            )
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
        let (cl, _dir) = deletable_entry_cleaner(&tmp);
        let entries = cl.scan(false);
        let opts = crate::cleaner::CleanOptions::default();
        let r = cl
            .delete_entries(
                &entries,
                &crate::progress::DeepSuppressReporter,
                opts.trash_mode,
            )
            .unwrap();
        let deletions_happened = r.skipped.is_empty();
        assert_eq!(
            r.uses_trash, deletions_happened,
            "uses_trash must come from the deletion outcomes' seam truth"
        );
    }

    #[test]
    fn clean_skips_interactive_select_without_a_terminal() {
        // The per-cleaner non-TTY pin (PBI 99): on a non-TTY stdin the
        // shared select ritual skips the interactive path, so nothing is
        // deleted and the clean never hangs on a hidden prompt.
        if std::io::stdin().is_terminal() {
            // An interactive `cargo test` would otherwise hang on the prompt.
            return;
        }
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "typescript", 20_000);
        let cl = LibraryCachesCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_success("chflags")),
        );
        let r = cl
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions::default(),
            )
            .unwrap();
        assert_eq!(
            r.bytes_freed, 0,
            "non-terminal stdin must skip the interactive select"
        );
        assert!(
            c.join("typescript").exists(),
            "nothing is deleted without a terminal"
        );
    }

    #[test]
    fn counts_owned_is_the_counted_side_of_the_library_caches_row() {
        // PBI 101: the counted-side truth of the library-caches row is the
        // KNOWN non-skip Caches entries minus the names another clean target
        // owns (`excluded_by`) — the same filter scan_caches applies before
        // an entry can exist. The hint side alone (hint_owned_paths) would
        // mis-share Homebrew, which the hint cleaner owns but this row
        // never counts: ownership is not counting.
        assert!(counts_owned(BaseDir::Caches, "typescript"));
        assert!(
            !counts_owned(BaseDir::Caches, "Homebrew"),
            "excluded_by(brew) removes it: ownership is not counting"
        );
        assert!(
            !counts_owned(BaseDir::Caches, "ms-playwright"),
            "prefix-excluded (browsers) names are never counted"
        );
        assert!(
            !counts_owned(BaseDir::Caches, "GeoServices"),
            "a skip entry is OS-managed and never counted"
        );
        assert!(
            !counts_owned(BaseDir::AppSupport, "Slack/Cache"),
            "this row counts only ~/Library/Caches"
        );
    }

    #[test]
    fn selectable_items_and_selected_clean_respect_subset_and_running() {
        let tmp = TempDir::new().unwrap();
        let c = caches(&tmp);
        put(&c, "typescript", 20_000);
        put(&c, "gopls", 20_000);
        put(&c, "BraveSoftware", 20_000);
        put(&c, "SomeUnknownApp", 50_000);

        let mut cl = LibraryCachesCleaner::new(
            tmp.path(),
            Box::new(
                MockRunner::new()
                    .with_success("pgrep")
                    .with_success("chflags"),
            ),
        );
        cl.threshold_override = Some(1);
        assert!(cl.supports_item_selection());

        let items = cl.selectable_items().unwrap();
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert!(ids.contains(&"typescript"));
        assert!(ids.contains(&"gopls"));
        assert!(ids.contains(&"BraveSoftware"));
        assert!(!ids.contains(&"SomeUnknownApp"));

        let brave_item = items.iter().find(|i| i.id == "BraveSoftware").unwrap();
        assert!(brave_item.running);
        assert!(brave_item.warning.is_some());

        // Dry run with selected_items sums only non-running selected items and records running in skipped.
        let dry_opts = CleanOptions {
            selected_items: Some(vec!["typescript".into(), "BraveSoftware".into()]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let dry_res = cl
            .clean(true, &crate::progress::DeepSuppressReporter, &dry_opts)
            .unwrap();
        assert_eq!(
            dry_res.bytes_freed,
            crate::format::dir_size(&c.join("typescript"))
        );
        assert_eq!(dry_res.skipped.len(), 1);
        assert!(c.join("typescript").exists());

        // Clean subset deletes only typescript, keeps gopls and running BraveSoftware.
        let real_res = cl
            .clean(false, &crate::progress::DeepSuppressReporter, &dry_opts)
            .unwrap();
        assert!(real_res.bytes_freed > 0);
        assert!(!c.join("typescript").exists());
        assert!(c.join("gopls").exists());
        assert!(c.join("BraveSoftware").exists());
        assert_eq!(real_res.skipped.len(), 1);

        // Empty selected_items deletes nothing.
        let empty_opts = CleanOptions {
            selected_items: Some(vec![]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let empty_res = cl
            .clean(false, &crate::progress::DeepSuppressReporter, &empty_opts)
            .unwrap();
        assert_eq!(empty_res.bytes_freed, 0);
        assert!(c.join("gopls").exists());

        // Unknown / traversal ID deletes nothing.
        let bad_opts = CleanOptions {
            selected_items: Some(vec!["../etc".into()]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let bad_res = cl
            .clean(false, &crate::progress::DeepSuppressReporter, &bad_opts)
            .unwrap();
        assert_eq!(bad_res.bytes_freed, 0);
        assert!(c.join("gopls").exists());
    }
}
