//! Generational retention: keep the newest `graphify-out` date generation
//! plus video-project regenerable caches (PBI 2026-12-06-07).
//!
//! Two families share one cleaner because they share one rule — *delete only
//! what is regenerable, never what is authored*:
//!
//! 1. **Dated generations.** A `graphify-out/` dir holds one `YYYY-MM-DD`
//!    subdir per run plus root artifacts (`graph.json`, `report.html`,
//!    `cache/`, `.graphify_*`). The latest generation is the maximum *name*
//!    (ISO dates sort chronologically as strings); directory mtimes play no
//!    role — a refreshed checkout must not reshuffle which generation is
//!    "latest". Only date dirs older than the latest are candidates.
//! 2. **Video-project regenerable caches.** `.browsers`, `.npm-cache`,
//!    `.work`, `tmp-profile*` (and overlapping `node_modules`) plus report
//!    outputs (`coverage`, `reports/mutation`) are candidates **only when a
//!    `.gitignore` covering them exists** between the scan root and the
//!    entry. No confirmation, no candidacy (fail-closed).
//!
//! Everything else — `output/`, `remotion/`, `src/`, `public/`, manuscripts,
//! stills, the graphify-out root files, `cache/`, `.graphify_*` entries, the
//! latest generation, non-date dirs — is protected by construction: the
//! enumeration only ever emits the shapes above, so there is no denylist to
//! drift out of sync with new project layouts.
//!
//! The `.gitignore` matcher is a deliberately small subset (exact names,
//! trailing-`/` dir markers, `*`/`?`/`[...]` globs, `**` across segments,
//! leading-`/` anchoring, `!` negation with last-match-wins): enough for the
//! cache/report lines this cleaner looks for, without a new dependency.

use crate::cleaner::{CleanResult, Cleaner, Risk, ScanResult, ScanStatus};
use crate::cleaners::generic::{meets_age_filter, meets_size_filter};
use crate::command::{CommandRunner, SystemCommandRunner};
use crate::config::Config;
use crate::format::dir_size;
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The directory whose direct children are dated generations.
const GENERATION_ROOT: &str = "graphify-out";

/// Regenerable video-project cache dirs (exact names), each requiring
/// `.gitignore` confirmation before becoming a candidate.
const REGENERABLE_DIRS: &[&str] = &[".browsers", ".npm-cache", ".work", "node_modules"];

/// Prefix for regenerable browser-profile dirs (`tmp-profile*`), also
/// `.gitignore`-gated.
const TMP_PROFILE_PREFIX: &str = "tmp-profile";

/// Report outputs are candidates only when `.gitignore`-confirmed, and ride
/// `selectable_items` unchecked: on the Web UI they need an explicit tick;
/// an explicit `clean retention` run is the CLI's explicit selection.
const REPORT_COVERAGE: &str = "coverage";
const REPORT_MUTATION: &str = "mutation";
const REPORT_PARENT: &str = "reports";

/// Parse a strict `YYYY-MM-DD` generation name. Zero-padded only, real
/// calendar dates only (`2026-02-30` and `2026-13-01` are not generations).
/// Returns the `(year, month, day)` tuple, which orders chronologically.
pub fn parse_generation_date(name: &str) -> Option<(u32, u32, u32)> {
    let bytes = name.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    for (i, b) in bytes.iter().enumerate() {
        if i == 4 || i == 7 {
            continue;
        }
        if !b.is_ascii_digit() {
            return None;
        }
    }
    let year: u32 = name[0..4].parse().ok()?;
    let month: u32 = name[5..7].parse().ok()?;
    let day: u32 = name[8..10].parse().ok()?;
    if year == 0 || year > 9999 || month == 0 || month > 12 || day == 0 {
        return None;
    }
    if day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap =
                year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// The canonical ID for one retention candidate: an opaque `rg-` prefixed
/// FNV-1a hash of the display path (the `project-artifacts` `pa-` shape).
/// Opaque on purpose — selection input is never trusted as a path, so
/// `clean` re-enumerates and matches IDs instead of resolving input strings.
pub fn retention_id(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    // Hash the raw bytes, not the lossy rendering: two distinct
    // non-UTF-8 paths share a lossy string, and selecting one id must
    // never resolve to the other.
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_0001_00b3);
    }
    format!("rg-{hash:016x}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateKind {
    /// A `graphify-out` date dir older than the latest generation.
    Generation,
    /// A `.gitignore`-confirmed regenerable video-project cache.
    VideoCache,
    /// A `.gitignore`-confirmed report output (unchecked by default).
    Report,
}

impl CandidateKind {
    fn detail(self) -> &'static str {
        match self {
            CandidateKind::Generation => "older generation",
            CandidateKind::VideoCache => "video-project cache (gitignore-confirmed)",
            CandidateKind::Report => "report output (explicit selection required)",
        }
    }
}

#[derive(Debug, Clone)]
struct Candidate {
    path: PathBuf,
    size: u64,
    kind: CandidateKind,
}

// ── .gitignore subset matcher ──

/// One parsed `.gitignore` line of the supported subset.
#[derive(Debug, Clone)]
struct GitPattern {
    negated: bool,
    anchored: bool,
    glob: String,
}

fn parse_gitignore_line(line: &str) -> Option<GitPattern> {
    // Trailing whitespace is insignificant unless backslash-escaped; the
    // subset does not support escapes, so it is always stripped.
    let line = line.trim_end_matches(['\r', '\n']).trim_end();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (negated, pat) = match line.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    if pat.is_empty() {
        return None;
    }
    let anchored = pat.starts_with('/') || pat.trim_end_matches('/').contains('/');
    let inner = pat.strip_prefix('/').unwrap_or(pat);
    let inner = inner.strip_suffix('/').unwrap_or(inner);
    if inner.is_empty() {
        return None;
    }
    Some(GitPattern {
        negated,
        anchored,
        glob: inner.to_string(),
    })
}

/// Segment-wise glob: `*`/`?`/`[...]` stay inside one `/`-separated segment,
/// `**` spans segments. Both pattern and text are `/`-joined paths (or bare
/// file names, which contain no `/` and reduce to one segment each).
fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').collect();
    let words: Vec<&str> = text.split('/').collect();
    match_segments(&pat, &words)
}

fn match_segments(pat: &[&str], words: &[&str]) -> bool {
    if pat.is_empty() {
        return words.is_empty();
    }
    if pat[0] == "**" {
        // `**` spans zero or more segments (including a trailing `**`
        // matching everything below).
        for i in 0..=words.len() {
            if match_segments(&pat[1..], &words[i..]) {
                return true;
            }
        }
        return false;
    }
    if words.is_empty() {
        return false;
    }
    if !match_segment(pat[0], words[0]) {
        return false;
    }
    match_segments(&pat[1..], &words[1..])
}

/// One-segment wildcard match with `*`, `?` and `[...]` classes (`[!...]`
/// negation, `[a-z]` ranges, `\\` escaping the next char).
fn match_segment(pat: &str, text: &str) -> bool {
    fn go(p: &[u8], t: &[u8]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            b'*' => {
                // Collapse runs of `*`, then try every tail split.
                let mut p = p;
                while p.first() == Some(&b'*') {
                    p = &p[1..];
                }
                for i in 0..=t.len() {
                    if go(p, &t[i..]) {
                        return true;
                    }
                }
                false
            }
            b'?' => !t.is_empty() && go(&p[1..], &t[1..]),
            b'\\' => {
                if p.len() < 2 {
                    return false;
                }
                !t.is_empty() && p[1] == t[0] && go(&p[2..], &t[1..])
            }
            b'[' => {
                let Some(end) = p.iter().position(|&b| b == b']') else {
                    // Unterminated class: literal `[`.
                    return !t.is_empty() && t[0] == b'[' && go(&p[1..], &t[1..]);
                };
                if t.is_empty() {
                    return false;
                }
                let (mut class, rest) = (&p[1..end], &p[end + 1..]);
                let mut negated = false;
                if class.first() == Some(&b'!') || class.first() == Some(&b'^') {
                    negated = true;
                    class = &class[1..];
                }
                let mut hit = false;
                let mut c = class;
                while !c.is_empty() {
                    if c.len() >= 3 && c[1] == b'-' {
                        if c[0] <= t[0] && t[0] <= c[2] {
                            hit = true;
                        }
                        c = &c[3..];
                    } else {
                        if c[0] == t[0] {
                            hit = true;
                        }
                        c = &c[1..];
                    }
                }
                (hit != negated) && go(rest, &t[1..])
            }
            _ => !t.is_empty() && p[0] == t[0] && go(&p[1..], &t[1..]),
        }
    }
    go(pat.as_bytes(), text.as_bytes())
}

/// Whether `candidate` is ignored by the `.gitignore` chain from `root`
/// (inclusive) down to the candidate's parent dir. Shallow files are applied
/// first so deeper files (and later lines) override them; a final negated
/// match un-ignores. No `.gitignore` anywhere, or no line matching, means
/// *not* confirmed (fail-closed).
fn is_gitignore_confirmed(candidate: &Path, root: &Path) -> bool {
    let Ok(rel_to_root) = candidate.strip_prefix(root) else {
        return false;
    };
    if rel_to_root.as_os_str().is_empty() {
        return false;
    }
    // Ancestor dirs from the scan root down to the candidate's parent.
    let mut chain: Vec<&Path> = Vec::new();
    let mut dir = candidate.parent();
    while let Some(d) = dir {
        if !d.starts_with(root) {
            break;
        }
        chain.push(d);
        if d == root {
            break;
        }
        dir = d.parent();
    }
    chain.reverse();
    let file_name = candidate
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut ignored = false;
    for git_dir in chain {
        // Read through real files only: a symlinked `.gitignore` with
        // planted content must not confirm a deletion (the same rule the
        // manifest check applies — a symlinked marker proves nothing).
        let gitignore = git_dir.join(".gitignore");
        let is_real_file = std::fs::symlink_metadata(&gitignore)
            .map(|m| m.is_file())
            .unwrap_or(false);
        if !is_real_file {
            continue;
        }
        let content = match std::fs::read_to_string(&gitignore) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let Ok(rel) = candidate.strip_prefix(git_dir) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        for line in content.lines() {
            let Some(pat) = parse_gitignore_line(line) else {
                continue;
            };
            let hit = if pat.anchored {
                glob_match(&pat.glob, &rel)
            } else {
                glob_match(&pat.glob, &file_name)
            };
            if hit {
                ignored = !pat.negated;
            }
        }
    }
    ignored
}

pub struct RetentionGenerationsCleaner {
    roots: Vec<PathBuf>,
    max_depth: usize,
    runner: Box<dyn CommandRunner>,
    older_than_days: Option<u32>,
    larger_than_mb: Option<u64>,
}

impl RetentionGenerationsCleaner {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            max_depth: 5,
            runner: Box::new(SystemCommandRunner),
            older_than_days: None,
            larger_than_mb: None,
        }
    }

    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Keep the entry when it is older than `days` (stale only).
    pub fn with_older_than(mut self, days: u32) -> Self {
        self.older_than_days = Some(days);
        self
    }

    /// Skip the entry when its total size is below `mb` MiB.
    pub fn with_larger_than(mut self, mb: u64) -> Self {
        self.larger_than_mb = Some(mb);
        self
    }

    /// Apply per-cleaner config filters from the parsed config file
    /// (the same `[cleaner.<name>]` contract the generic path cleaners
    /// honour).
    pub fn with_config(self, config: &Config) -> Self {
        if let Some(pcc) = config.per_cleaner.get(self.name()) {
            let mut c = self;
            if let Some(days) = pcc.older_than_days {
                c = c.with_older_than(days);
            }
            if let Some(mb) = pcc.larger_than_mb {
                c = c.with_larger_than(mb);
            }
            c
        } else {
            self
        }
    }

    fn filters(&self) -> (Option<u32>, Option<u64>) {
        (self.older_than_days, self.larger_than_mb)
    }

    /// Injects the runner for the deletion seam (tests pin `git`/trash
    /// behavior through a mock; production keeps the system runner).
    pub fn with_runner(mut self, runner: Box<dyn CommandRunner>) -> Self {
        self.runner = runner;
        self
    }

    /// All deletion candidates under every root.
    fn candidates(&self) -> Vec<Candidate> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for root in &self.roots {
            self.scan_root(root, &mut out, &mut seen);
        }
        out
    }

    fn scan_root(&self, root: &Path, out: &mut Vec<Candidate>, seen: &mut HashSet<PathBuf>) {
        if !root.exists() {
            return;
        }
        // Via the shared walker seam (same yield order and no-follow
        // policy as the old iterator walk); the old `skip_current_dir`
        // prunes are emulated with a prefix list: entries below a handled
        // dir are skipped, exactly as if the walk had never descended.
        let mut pruned: Vec<PathBuf> = Vec::new();
        for entry in crate::walker::walk_entries(root, Some(self.max_depth)) {
            let path = entry.path();
            if pruned.iter().any(|p| path.starts_with(p)) {
                continue;
            }
            if !entry.file_type().is_dir() {
                continue;
            }
            if path == root || !seen.insert(path.to_path_buf()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name == GENERATION_ROOT {
                self.generations_in(path, out);
                // Handled via a direct `read_dir` below: keep the bounded
                // walk out of the generation trees.
                pruned.push(path.to_path_buf());
                continue;
            }
            let kind = self.cache_kind(path, &name);
            match kind {
                Some(kind) if is_gitignore_confirmed(path, root) => {
                    out.push(Candidate {
                        path: path.to_path_buf(),
                        size: dir_size(path),
                        kind,
                    });
                    // A confirmed cache is a leaf: never descend into it.
                    pruned.push(path.to_path_buf());
                }
                // Unconfirmed (or non-cache) dirs: keep descending — a
                // project container may hold candidates deeper down.
                _ => {}
            }
        }
    }

    /// The cache/report kind of a dir by name, or `None` for everything
    /// protected (outputs, sources, manuscripts, stills, root files…).
    fn cache_kind(&self, path: &Path, name: &str) -> Option<CandidateKind> {
        if REGENERABLE_DIRS.contains(&name) || name.starts_with(TMP_PROFILE_PREFIX) {
            return Some(CandidateKind::VideoCache);
        }
        if name == REPORT_COVERAGE {
            return Some(CandidateKind::Report);
        }
        if name == REPORT_MUTATION
            && path
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|p| p == REPORT_PARENT)
        {
            return Some(CandidateKind::Report);
        }
        None
    }

    /// The one generation rule: direct `YYYY-MM-DD` children of a
    /// `graphify-out` dir are dated; every dated dir but the maximum name
    /// is a candidate. Non-date children (root artifacts, `cache/`,
    /// `.graphify_*`, notes) are never candidates. A lone generation is
    /// trivially the latest, so it is kept.
    fn generations_in(&self, generation_root: &Path, out: &mut Vec<Candidate>) {
        let Ok(children) = std::fs::read_dir(generation_root) else {
            return;
        };
        let mut dated: Vec<(PathBuf, (u32, u32, u32))> = Vec::new();
        for child in children.filter_map(|c| c.ok()) {
            let Ok(ft) = child.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let name = child.file_name().to_string_lossy().to_string();
            if let Some(date) = parse_generation_date(&name) {
                dated.push((child.path(), date));
            }
        }
        let Some(latest) = dated.iter().map(|(_, d)| *d).max() else {
            return;
        };
        for (path, date) in dated {
            if date != latest {
                out.push(Candidate {
                    size: dir_size(&path),
                    path,
                    kind: CandidateKind::Generation,
                });
            }
        }
    }
}

impl Cleaner for RetentionGenerationsCleaner {
    fn name(&self) -> &'static str {
        "retention"
    }

    fn detect(&self) -> ScanResult {
        let (older_than_days, larger_than_mb) = self.filters();
        let candidates = self.candidates();
        if candidates.is_empty() {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        // The configured filters gate the scan the same way they gate
        // the clean (the sccache contract). The mtime read runs only
        // when an age filter is set, so default runs keep their exact
        // previous totals; an unreadable mtime then fails the gate
        // (excluded, never presented as reclaimable).
        let total: u64 = candidates
            .iter()
            .filter(|c| {
                meets_size_filter(c.size, larger_than_mb)
                    && match older_than_days {
                        None => true,
                        Some(_) => std::fs::metadata(&c.path)
                            .map(|m| meets_age_filter(&m, older_than_days))
                            .unwrap_or(false),
                    }
            })
            .map(|c| c.size)
            .sum();
        if total == 0 {
            return ScanResult::new(self.name(), ScanStatus::Clean);
        }
        ScanResult::new(self.name(), ScanStatus::Pruneable(total))
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        // The global filters are the user's explicit intent and combine
        // with the cleaner's own config (the stricter value wins), the
        // same contract the generic path cleaners honour.
        let older = match (self.older_than_days, opts.older_than_days) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let larger = match (self.larger_than_mb, opts.larger_than_mb) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let mut candidates = self.candidates();
        if let Some(ids) = &opts.selected_items {
            let keep: HashSet<&str> = ids.iter().map(String::as_str).collect();
            candidates.retain(|c| keep.contains(retention_id(&c.path).as_str()));
        }
        // Gate the plan the same way the scan is gated; the mtime read
        // runs only when an age filter is set.
        candidates.retain(|c| {
            meets_size_filter(c.size, larger)
                && match older {
                    None => true,
                    Some(_) => std::fs::metadata(&c.path)
                        .map(|m| meets_age_filter(&m, older))
                        .unwrap_or(false),
                }
        });
        let items: Vec<(PathBuf, u64)> = candidates
            .iter()
            .map(|c| (c.path.clone(), c.size))
            .collect();
        if dry_run {
            for (path, _) in &items {
                println!("[dry-run] would remove: {}", path.display());
            }
            return Ok(crate::trash::planned_result(
                self.name(),
                &items,
                opts.trash_mode == crate::trash::TrashMode::Trash,
            ));
        }
        if items.is_empty() {
            println!("[retention] nothing to clean");
            return Ok(CleanResult::empty(self.name()));
        }
        Ok(crate::trash::delete_entries(
            self.name(),
            self.runner.as_ref(),
            reporter,
            opts.trash_mode,
            &items,
        ))
    }

    fn risk(&self) -> Risk {
        Risk::Manual
    }

    fn per_cleaner_filters(&self) -> crate::cleaner::PerCleanerFilters {
        crate::cleaner::PerCleanerFilters::Both
    }

    fn advisory(&self) -> Option<String> {
        Some(
            "Keeps the latest graphify-out generation plus root artifacts; \
             video-project caches and reports need .gitignore confirmation. \
             Report outputs ride unchecked — select them explicitly."
                .to_string(),
        )
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    /// One item per candidate. Report outputs ride unchecked with a warning:
    /// they need an explicit tick on the Web UI (an explicit
    /// `clean retention` run is the CLI's explicit selection).
    fn selectable_items(&self) -> Result<Vec<crate::cleaner::SelectableItem>> {
        let mut candidates = self.candidates();
        candidates.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(candidates
            .into_iter()
            .map(|c| {
                let is_report = c.kind == CandidateKind::Report;
                crate::cleaner::SelectableItem {
                    id: retention_id(&c.path),
                    label: c.path.display().to_string(),
                    detail: Some(c.kind.detail().to_string()),
                    size_bytes: Some(c.size),
                    default_selected: !is_report,
                    running: false,
                    warning: is_report.then(|| {
                        "report output: deleted only when explicitly selected".to_string()
                    }),
                }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sized(path: &Path) {
        std::fs::write(path, vec![0u8; 4096]).unwrap();
    }

    // ── date-parse boundaries ──

    #[test]
    fn date_parse_accepts_strict_iso_dates() {
        assert_eq!(
            parse_generation_date("2026-12-06"),
            Some((2026, 12, 6)),
            "a real calendar date parses"
        );
        assert_eq!(parse_generation_date("2024-02-29"), Some((2024, 2, 29)));
        assert_eq!(parse_generation_date("1999-01-01"), Some((1999, 1, 1)));
    }

    #[test]
    fn date_parse_rejects_non_dates() {
        for name in [
            "",
            "latest",
            "graph.json",
            "cache",
            "2026-12-06b",
            "2026-12-6",
            "2026-1-06",
            "26-12-06",
            "2026/12/06",
            "2026-12-06-extra",
            "2026-12-06 ",
            " 2026-12-06",
        ] {
            assert_eq!(
                parse_generation_date(name),
                None,
                "{name:?} is not a generation"
            );
        }
    }

    #[test]
    fn date_parse_rejects_impossible_calendar_dates() {
        for name in [
            "2026-00-10",
            "2026-13-01",
            "2026-01-00",
            "2026-01-32",
            "2026-02-30",
            "2026-02-29",
            "2026-04-31",
            "0000-01-01",
        ] {
            assert_eq!(
                parse_generation_date(name),
                None,
                "{name:?} is not a real date"
            );
        }
    }

    // ── glob matcher ──

    #[test]
    fn glob_matches_bare_names() {
        assert!(glob_match(".browsers", ".browsers"));
        assert!(!glob_match(".browsers", ".browsers2"));
        assert!(glob_match("tmp-profile*", "tmp-profile-abc123"));
        assert!(!glob_match("tmp-profile*", "xtmp-profile-abc"));
        assert!(glob_match("*.log", "a.log"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "ac"));
        assert!(glob_match("[a-z]*", "abc"));
        assert!(!glob_match("[a-z]*", "Abc"));
        assert!(glob_match("[!a]*", "bc"));
        assert!(!glob_match("[!a]*", "ac"));
    }

    #[test]
    fn glob_double_star_spans_segments() {
        assert!(glob_match("**/.browsers", "a/b/.browsers"));
        assert!(glob_match("**/.browsers", ".browsers"));
        assert!(glob_match("reports/**", "reports/mutation/deep"));
        assert!(!glob_match("reports/*", "reports/mutation/deep"));
        assert!(glob_match("reports/*", "reports/mutation"));
    }

    // ── .gitignore chain ──

    fn git_repo_root(tmp: &tempfile::TempDir) -> PathBuf {
        let root = tmp.path().join("proj");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        root
    }

    #[test]
    fn gitignore_confirms_exact_and_slashed_names() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = git_repo_root(&tmp);
        std::fs::write(root.join(".gitignore"), ".browsers\n.npm-cache/\n").unwrap();
        assert!(is_gitignore_confirmed(&root.join(".browsers"), &root));
        assert!(is_gitignore_confirmed(&root.join(".npm-cache"), &root));
        assert!(is_gitignore_confirmed(&root.join("sub/.browsers"), &root));
        assert!(!is_gitignore_confirmed(&root.join("sub/.work"), &root));
    }

    #[test]
    fn gitignore_anchored_patterns_match_rel_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = git_repo_root(&tmp);
        std::fs::write(root.join(".gitignore"), "reports/mutation\n/coverage\n").unwrap();
        assert!(is_gitignore_confirmed(
            &root.join("reports/mutation"),
            &root
        ));
        assert!(
            !is_gitignore_confirmed(&root.join("sub/reports/mutation"), &root),
            "anchored patterns must not match deeper"
        );
        assert!(is_gitignore_confirmed(&root.join("coverage"), &root));
    }

    #[test]
    fn gitignore_negation_unconfirms() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = git_repo_root(&tmp);
        std::fs::write(root.join(".gitignore"), ".work\n!.work/keep\n").unwrap();
        // `!.work/keep` negates the *contents*, not `.work` itself.
        assert!(is_gitignore_confirmed(&root.join(".work"), &root));
        assert!(!is_gitignore_confirmed(&root.join(".work/other"), &root));
        let tmp2 = tempfile::TempDir::new().unwrap();
        let root2 = git_repo_root(&tmp2);
        std::fs::write(
            root2.join(".gitignore"),
            "tmp-profile*\n!tmp-profile-keep\n",
        )
        .unwrap();
        assert!(is_gitignore_confirmed(
            &root2.join("tmp-profile-abc"),
            &root2
        ));
        assert!(
            !is_gitignore_confirmed(&root2.join("tmp-profile-keep"), &root2),
            "a later negation wins (last-match-wins)"
        );
    }

    #[test]
    fn gitignore_deeper_files_override_shallower_ones() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = git_repo_root(&tmp);
        std::fs::write(root.join(".gitignore"), ".work\n").unwrap();
        std::fs::write(root.join("sub/.gitignore"), "!.work\n").unwrap();
        assert!(is_gitignore_confirmed(&root.join(".work"), &root));
        assert!(
            !is_gitignore_confirmed(&root.join("sub/.work"), &root),
            "the deeper .gitignore re-includes the entry"
        );
    }

    #[test]
    fn gitignore_missing_everywhere_is_not_confirmed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = git_repo_root(&tmp);
        assert!(!is_gitignore_confirmed(&root.join(".browsers"), &root));
        // A .gitignore that ignores something else confirms nothing.
        std::fs::write(root.join(".gitignore"), "*.log\n# comment\n\n").unwrap();
        assert!(!is_gitignore_confirmed(&root.join(".browsers"), &root));
    }

    // ── enumeration: generations ──

    fn graphify_fixture(parent: &Path, dates: &[&str]) -> PathBuf {
        let root = parent.join("graphify-out");
        std::fs::create_dir_all(&root).unwrap();
        for date in dates {
            let dir = root.join(date);
            std::fs::create_dir_all(&dir).unwrap();
            write_sized(&dir.join("gen.bin"));
        }
        root
    }

    #[test]
    fn keeps_latest_generation_by_name_not_mtime() {
        // The newest NAME carries the oldest mtime: name order decides.
        let tmp = tempfile::TempDir::new().unwrap();
        let root = graphify_fixture(tmp.path(), &["2026-01-01", "2026-03-15"]);
        let status = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(root.join("2026-03-15"))
            .status()
            .unwrap();
        assert!(status.success());
        let status = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(root.join("2026-03-15/gen.bin"))
            .status()
            .unwrap();
        assert!(status.success());

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let mut paths: Vec<PathBuf> = cleaner
            .candidates()
            .iter()
            .map(|c| c.path.clone())
            .collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![root.join("2026-01-01")],
            "only the older generation is a candidate"
        );
    }

    #[test]
    fn lone_generation_and_root_artifacts_are_kept() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = graphify_fixture(tmp.path(), &["2026-05-01"]);
        std::fs::write(root.join("graph.json"), b"{}").unwrap();
        std::fs::create_dir_all(root.join("cache")).unwrap();
        write_sized(&root.join("cache/blob.bin"));
        std::fs::write(root.join(".graphify_state"), b"s").unwrap();
        std::fs::create_dir_all(root.join("notes")).unwrap();

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        assert!(
            cleaner.candidates().is_empty(),
            "a lone generation is the latest: nothing to delete"
        );
    }

    #[test]
    fn non_date_children_are_never_generation_candidates() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = graphify_fixture(tmp.path(), &["2026-01-01", "2026-02-01"]);
        std::fs::create_dir_all(root.join("2026-13-99")).unwrap();
        write_sized(&root.join("2026-13-99/gen.bin"));

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let paths: Vec<PathBuf> = cleaner
            .candidates()
            .iter()
            .map(|c| c.path.clone())
            .collect();
        assert_eq!(paths, vec![root.join("2026-01-01")]);
    }

    // ── enumeration: video caches + allowlist ──

    fn video_fixture(parent: &Path, gitignore: Option<&str>) -> PathBuf {
        let video = parent.join("video");
        for dir in [
            ".browsers/chrome",
            ".npm-cache",
            ".work/tmp",
            "tmp-profile-abc123",
            "node_modules/pkg",
            "output",
            "remotion/src",
            "public",
            "src",
            "reports/mutation",
            "coverage",
        ] {
            std::fs::create_dir_all(video.join(dir)).unwrap();
        }
        for f in [
            ".browsers/chrome/lib.bin",
            ".npm-cache/blob.bin",
            ".work/tmp/blob.bin",
            "tmp-profile-abc123/prefs.bin",
            "node_modules/pkg/lib.js",
            "output/final.mp4",
            "remotion/src/index.ts",
            "public/logo.png",
            "src/main.ts",
            "script.md",
            "still-01.png",
            "reports/mutation/report.txt",
            "reports/summary.md",
            "coverage/lcov.info",
            "package.json",
        ] {
            write_sized(&video.join(f));
        }
        if let Some(body) = gitignore {
            std::fs::write(video.join(".gitignore"), body).unwrap();
        }
        video
    }

    const FULL_GITIGNORE: &str =
        ".browsers\n.npm-cache/\n.work/\ntmp-profile*\nnode_modules\nreports/mutation\ncoverage\n";

    #[test]
    fn confirmed_caches_are_candidates_and_protected_files_survive() {
        let tmp = tempfile::TempDir::new().unwrap();
        let video = video_fixture(tmp.path(), Some(FULL_GITIGNORE));

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let mut paths: Vec<PathBuf> = cleaner
            .candidates()
            .iter()
            .map(|c| c.path.clone())
            .collect();
        paths.sort();
        let mut expected: Vec<PathBuf> = [
            ".browsers",
            ".npm-cache",
            ".work",
            "tmp-profile-abc123",
            "node_modules",
            "reports/mutation",
            "coverage",
        ]
        .iter()
        .map(|n| video.join(n))
        .collect();
        expected.sort();
        assert_eq!(paths, expected);
        for kept in [
            "output",
            "remotion",
            "public",
            "src",
            "script.md",
            "still-01.png",
            "reports/summary.md",
            "package.json",
        ] {
            assert!(
                !paths.contains(&video.join(kept)),
                "protected {kept} must never be a candidate"
            );
        }
    }

    #[test]
    fn unconfirmed_caches_are_never_candidates() {
        let tmp = tempfile::TempDir::new().unwrap();
        video_fixture(tmp.path(), None);

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        assert!(
            cleaner.candidates().is_empty(),
            "without .gitignore confirmation nothing is a candidate"
        );
    }

    #[test]
    fn symlinked_cache_names_are_never_candidates() {
        let tmp = tempfile::TempDir::new().unwrap();
        let video = video_fixture(tmp.path(), Some(FULL_GITIGNORE));
        let target = video.join(".work");
        let link = video.join("link-work");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // A symlinked regenerable name itself: replace .npm-cache with a link.
        let stash = tmp.path().join("stash");
        std::fs::create_dir_all(&stash).unwrap();
        write_sized(&stash.join("blob.bin"));
        std::fs::remove_dir_all(video.join(".npm-cache")).unwrap();
        std::os::unix::fs::symlink(&stash, video.join(".npm-cache")).unwrap();

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let paths: Vec<PathBuf> = cleaner
            .candidates()
            .iter()
            .map(|c| c.path.clone())
            .collect();
        assert!(
            !paths.contains(&video.join(".npm-cache")),
            "a symlinked cache name must never be a candidate"
        );
    }

    // ── C6 walker-migration parity golden ──

    #[test]
    fn walker_parity_nested_cache_is_single_candidate() {
        // Pins pre-migration output: a confirmed cache is a leaf
        // (`skip_current_dir`), so a regenerable name nested inside it is
        // never a second candidate. A naive seam swap without prune
        // emulation would report both `.work` and `.work/.npm-cache`.
        let tmp = tempfile::TempDir::new().unwrap();
        let video = tmp.path().join("video");
        std::fs::create_dir_all(video.join(".work/.npm-cache")).unwrap();
        write_sized(&video.join(".work/blob.bin"));
        write_sized(&video.join(".work/.npm-cache/deep.bin"));
        std::fs::write(video.join(".gitignore"), ".work\n.npm-cache\n").unwrap();

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let paths: Vec<PathBuf> = cleaner
            .candidates()
            .iter()
            .map(|c| c.path.clone())
            .collect();
        assert!(
            paths.contains(&video.join(".work")),
            "the outer cache is a candidate: {paths:?}"
        );
        assert!(
            !paths.contains(&video.join(".work/.npm-cache")),
            "the nested cache must never be a second candidate: {paths:?}"
        );
    }

    #[test]
    fn gitignore_confirmation_ignores_symlinked_gitignore() {
        // A symlinked `.gitignore` with planted content must not confirm
        // a deletion: only a real file counts (the manifest rule).
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let cand = root.join(".browsers");
        std::fs::create_dir_all(&cand).unwrap();
        std::fs::write(root.join(".gitignore"), ".browsers\n").unwrap();
        assert!(
            is_gitignore_confirmed(&cand, root),
            "a real .gitignore confirms"
        );
        let real = root.join("elsewhere");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join(".gitignore"), ".browsers\n").unwrap();
        std::fs::remove_file(root.join(".gitignore")).unwrap();
        std::os::unix::fs::symlink(real.join(".gitignore"), root.join(".gitignore")).unwrap();
        assert!(
            !is_gitignore_confirmed(&cand, root),
            "a symlinked .gitignore must not confirm"
        );
    }

    #[test]
    fn filters_gate_scan_and_clean() {
        // The global filters combine with the cleaner config
        // (stricter wins): a fresh fixture is hidden by --older-than
        // and a small one by --larger-than, in both scan and clean.
        let tmp = tempfile::TempDir::new().unwrap();
        let video = video_fixture(tmp.path(), Some(FULL_GITIGNORE));
        assert!(video.join("node_modules/pkg/lib.js").exists());
        let plain = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        assert!(
            matches!(plain.detect().status, ScanStatus::Pruneable(_)),
            "the fixture is pruneable unfiltered"
        );

        let aged =
            RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]).with_older_than(30);
        assert!(
            matches!(aged.detect().status, ScanStatus::Clean),
            "fresh caches fail the 30-day gate: {:?}",
            aged.detect().status
        );

        let big = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_larger_than(1024 * 1024);
        assert!(
            matches!(big.detect().status, ScanStatus::Clean),
            "small caches fail the size gate: {:?}",
            big.detect().status
        );

        let r = aged
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &crate::cleaner::CleanOptions {
                    trash_mode: crate::trash::TrashMode::Permanent,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(r.bytes_freed, 0, "gated-out candidates delete nothing");
        assert!(video.join(".browsers/chrome/lib.bin").exists());
    }

    #[test]
    fn name_is_retention_and_risk_is_manual() {
        let cleaner = RetentionGenerationsCleaner::new(vec![PathBuf::from("/nonexistent")]);
        assert_eq!(cleaner.name(), "retention");
        assert_eq!(cleaner.risk(), Risk::Manual);
        assert!(!cleaner.auto_clean_allowed());
        assert!(cleaner.is_available());
        assert!(cleaner.supports_item_selection());
    }

    #[test]
    fn retention_id_is_stable_and_distinct() {
        let a = retention_id(Path::new("/x/graphify-out/2026-01-01"));
        let b = retention_id(Path::new("/x/graphify-out/2026-01-01"));
        let c = retention_id(Path::new("/x/graphify-out/2026-02-01"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("rg-"));
    }

    #[cfg(unix)]
    #[test]
    fn retention_id_distinguishes_non_utf8_paths() {
        // Lossy rendering collapses distinct non-UTF-8 bytes to U+FFFD:
        // hashing the raw bytes keeps the ids distinct.
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let a = PathBuf::from(OsString::from_vec(b"/x/\xff".to_vec()));
        let b = PathBuf::from(OsString::from_vec(b"/x/\xfe".to_vec()));
        assert_ne!(
            retention_id(&a),
            retention_id(&b),
            "non-UTF-8 paths must not share an id"
        );
    }

    #[test]
    fn reports_ride_unchecked_with_a_warning() {
        let tmp = tempfile::TempDir::new().unwrap();
        let video = video_fixture(tmp.path(), Some(FULL_GITIGNORE));

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let items = cleaner.selectable_items().unwrap();
        let report = items
            .iter()
            .find(|i| i.label == video.join("coverage").display().to_string())
            .expect("coverage must be listed");
        assert!(!report.default_selected);
        assert!(report.warning.is_some());
        let gen = items
            .iter()
            .find(|i| i.label.contains(".browsers"))
            .expect("video cache must be listed");
        assert!(gen.default_selected);
        assert_eq!(items.len(), 7);
    }

    #[test]
    fn clean_removes_candidates_and_keeps_the_rest() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = graphify_fixture(tmp.path(), &["2026-01-01", "2026-02-01"]);
        std::fs::write(root.join("graph.json"), b"{}").unwrap();
        let video = video_fixture(tmp.path(), Some(FULL_GITIGNORE));

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(!root.join("2026-01-01").exists());
        assert!(root.join("2026-02-01/gen.bin").exists());
        assert!(root.join("graph.json").exists());
        assert!(!video.join(".browsers").exists());
        assert!(!video.join("coverage").exists());
        assert!(video.join("output/final.mp4").exists());
        assert!(video.join("reports/summary.md").exists());
        assert!(result.bytes_freed > 0);
        assert!(result.skipped.is_empty());
    }

    #[test]
    fn clean_honours_selected_items() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = graphify_fixture(tmp.path(), &["2026-01-01", "2026-02-01", "2026-03-01"]);

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            selected_items: Some(vec![retention_id(&root.join("2026-01-01"))]),
            ..Default::default()
        };
        cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(!root.join("2026-01-01").exists());
        assert!(
            root.join("2026-02-01").exists(),
            "unselected generations must survive"
        );
    }

    #[test]
    fn clean_dry_run_deletes_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = graphify_fixture(tmp.path(), &["2026-01-01", "2026-02-01"]);

        let cleaner = RetentionGenerationsCleaner::new(vec![tmp.path().to_path_buf()]);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert!(root.join("2026-01-01").exists());
        assert!(result.bytes_freed > 0, "the plan still estimates bytes");
    }
}
