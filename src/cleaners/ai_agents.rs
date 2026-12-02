//! `ai-agents` cleaner: Claude Code leftovers under `~/.claude`.
//!
//! Hybrid deletion policy (PBI 2026-12-02-01):
//! - **Session candidates** (`~/.claude/projects/<encoded>/<uuid>.jsonl` plus
//!   the same-named sibling `<uuid>/` directory when present) are only ever
//!   deleted through explicit per-item selection (Web UI `selected_items` or
//!   the interactive multi-select; never pre-selected).
//! - **Cache candidates** (`shell-snapshots/*` files, `backups/.claude.json.backup.*`
//!   files, and the wholesale `cache/` `paste-cache/` `telemetry/` directories)
//!   are age-based auto-candidates, pre-selected in the choice UI.
//!
//! Everything else under `~/.claude` (settings, credentials, skills, plugins,
//! hooks, file-history, ide, statsig, ...) is outside the allowlist and fail-closed
//! rejected: the allowlist below is the definition of deletable, not a
//! blocklist. Symlinks are refused at every component (the
//! `app_support::resolve_allowed` pattern); deletions ride the shared seam
//! (`crate::trash::delete_entries`), so scope checks, `uchg` handling and the
//! skip/fatal classification stay in `trash.rs`/`safety.rs`.

use crate::cleaner::{
    CleanOptions, CleanResult, Cleaner, PerCleanerFilters, ScanResult, ScanStatus, SelectableItem,
};
use crate::command::CommandRunner;
use crate::format::{dir_size, format_bytes};
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

const NAME: &str = "ai-agents";

/// Default retention for both candidate families: entries strictly older
/// than this many days. Overridable with `[cleaner.ai-agents]
/// older_than_days` (the per-cleaner filter mechanism).
pub const DEFAULT_KEEP_DAYS: u32 = 30;

const SECONDS_PER_DAY: u64 = 86_400;

/// The only directory this cleaner may touch. Candidates are resolved from
/// this root and the fail-closed gate re-walks every component.
const CLAUDE_ROOT: &str = ".claude";

// ── allowlist ──
//
// The allowlist is the definition of what may become a deletion candidate.
// Anything not matching one of the shapes in `classify_rel` below is
// rejected before the filesystem is consulted (fail-closed): `.claude.json`,
// `.credentials.json`, `settings.json`, `history.jsonl`, `CLAUDE.md` and
// every other root file, the user-installed `skills/` `plugins/` `commands/`
// `hooks/` `teams/` trees and the restore/runtime state trees
// (`file-history/`, `ide/`, `jobs/`, `session-env/`, `sessions/`, `state/`,
// `statusline/`, `downloads/`, `debug/`, `statsig/`, `.kilocode/`) match no shape.

/// Cache directories removed wholesale once their newest content is older
/// than keep_days. Claude Code regenerates all of them automatically.
const CACHE_DIRS: &[&str] = &["cache", "paste-cache", "telemetry"];

/// Directories whose *files* are individually aged candidates: `~100KB`
/// shell snapshots and `.claude.json.backup.*` files accumulate per run.
const CACHE_FILE_DIRS: &[&str] = &["shell-snapshots", "backups"];

/// Only files matching this prefix inside `backups/` are candidates; any
/// other entry there is fail-closed rejected.
const BACKUP_FILE_PREFIX: &str = ".claude.json.backup.";

const PROJECTS_DIR: &str = "projects";
const SESSION_SUFFIX: &str = ".jsonl";

// ── the fail-closed gate ──

/// Why a path was refused by the fail-closed gate.
#[derive(Debug, PartialEq, Eq)]
pub enum GuardError {
    NotAllowed,
    NotFound,
    Symlink,
    NotDirectory,
    NotFile,
    Unreadable,
    OutsideBase,
}

impl std::fmt::Display for GuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            GuardError::NotAllowed => "path is not in the ai-agents allowlist",
            GuardError::NotFound => "path does not exist",
            GuardError::Symlink => "path contains a symbolic link",
            GuardError::NotDirectory => "path is not a directory",
            GuardError::NotFile => "path is not a regular file",
            GuardError::Unreadable => "path is not readable",
            GuardError::OutsideBase => "path resolves outside ~/.claude",
        };
        f.write_str(s)
    }
}

/// The allowlist, expressed as the shapes a relative path may take under
/// `~/.claude`. Pure string matching — no filesystem access. A relative
/// path that matches none of the shapes is refused before the filesystem
/// is consulted (fail-closed: the allowlist is the definition of
/// deletable, never a blocklist).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowedKind {
    /// `<cache-dir>` — removed wholesale when old enough.
    CacheDir,
    /// `<aged-file-dir>/<file>` — removed per file when old enough.
    AgedFile,
    /// `backups/.claude.json.backup.*`.
    BackupFile,
    /// `projects/<encoded-path>/<uuid>.jsonl` — selection only.
    SessionJsonl,
}

fn classify_rel(rel: &Path) -> Option<AllowedKind> {
    let comps: Vec<&str> = rel
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?;
    match comps.as_slice() {
        [dir] if CACHE_DIRS.contains(dir) => Some(AllowedKind::CacheDir),
        [dir, file] if CACHE_FILE_DIRS.contains(dir) => {
            if *dir == "backups" {
                // backup snapshots are dotfiles by design: the prefix rule
                // is the only name gate here
                file.starts_with(BACKUP_FILE_PREFIX)
                    .then_some(AllowedKind::BackupFile)
            } else {
                (!file.starts_with('.')).then_some(AllowedKind::AgedFile)
            }
        }
        [proj, _encoded, file]
            if *proj == PROJECTS_DIR
                && file.ends_with(SESSION_SUFFIX)
                && !file.starts_with('.') =>
        {
            Some(AllowedKind::SessionJsonl)
        }
        _ => None,
    }
}

/// The only way to obtain a deletable path under `~/.claude`. `rel` must
/// match an allowlist shape (`classify_rel`) and no component below the
/// root may be a symlink.
///
/// Mirrors `app_support::resolve_allowed`: this gate keeps its own
/// per-component walk (the leaf-type allowance differs: this gate must
/// also admit files), and the seam's HOME-anchored checks run behind it
/// for every deletion, so the two inspections are a harmless fail-closed
/// double gate, not drift.
pub fn resolve_allowed(root: &Path, rel: &Path) -> Result<PathBuf, GuardError> {
    if rel.as_os_str().is_empty() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(GuardError::NotAllowed);
    }
    let Some(kind) = classify_rel(rel) else {
        return Err(GuardError::NotAllowed);
    };
    let (cur, leaf_is_dir) = walk_no_symlink(root, rel)?;
    match kind {
        AllowedKind::CacheDir if !leaf_is_dir => return Err(GuardError::NotDirectory),
        AllowedKind::AgedFile | AllowedKind::BackupFile | AllowedKind::SessionJsonl
            if leaf_is_dir =>
        {
            return Err(GuardError::NotFile)
        }
        _ => {}
    }
    within_base(root, &cur)?;
    Ok(cur)
}

/// Walks `rel` below `root` checking that every component is a real
/// (non-symlink) entry; returns the joined path and whether the leaf is a
/// directory. The filesystem half of the gate — the allowlist decision
/// stays with the caller.
fn walk_no_symlink(root: &Path, rel: &Path) -> Result<(PathBuf, bool), GuardError> {
    let mut cur = root.to_path_buf();
    let mut leaf_is_dir = false;
    for comp in rel.components() {
        cur.push(comp);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(GuardError::NotFound),
            Err(_) => return Err(GuardError::Unreadable),
        };
        if meta.file_type().is_symlink() {
            return Err(GuardError::Symlink);
        }
        leaf_is_dir = meta.is_dir();
    }
    Ok((cur, leaf_is_dir))
}

fn within_base(root: &Path, cur: &Path) -> Result<(), GuardError> {
    let canonical_root = root.canonicalize().map_err(|_| GuardError::Unreadable)?;
    let canonical = cur.canonicalize().map_err(|_| GuardError::Unreadable)?;
    if !canonical.starts_with(&canonical_root) {
        return Err(GuardError::OutsideBase);
    }
    Ok(())
}

/// Resolves one of the fixed allowlist *directory* names (a `CACHE_DIRS`
/// wholesale cache or a `CACHE_FILE_DIRS` parent). The bare name is not an
/// allowlisted deletion shape on purpose — only aged *entries* inside the
/// file dirs are candidates — so the listing resolver trusts the
/// compile-time name and keeps the filesystem checks: every component
/// real, the leaf a directory, nothing outside the root.
fn resolve_listed_dir(root: &Path, name: &str) -> Result<PathBuf, GuardError> {
    let rel = Path::new(name);
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(GuardError::NotAllowed);
    }
    let (cur, leaf_is_dir) = walk_no_symlink(root, rel)?;
    if !leaf_is_dir {
        return Err(GuardError::NotDirectory);
    }
    within_base(root, &cur)?;
    Ok(cur)
}

// ── age gate ──

/// Strictly older than `days` days as of `now`: an entry exactly
/// `keep_days` old is NOT a candidate, and neither is a future mtime.
fn is_older_than(mtime: SystemTime, now: SystemTime, days: u32) -> bool {
    match now.duration_since(mtime) {
        Ok(age) => age > Duration::from_secs(u64::from(days) * SECONDS_PER_DAY),
        Err(_) => false,
    }
}

/// The newest mtime within `path` (recursive, symlinks never followed:
/// `symlink_metadata` only). Content-decisive: a directory contributes its
/// own mtime only when the subtree below it holds no file at all (the
/// moment it was emptied), so a cache directory whose *files* are stale
/// stays a candidate even when a freshly created subdirectory sits beside
/// them. None when the path vanished mid-walk.
fn newest_mtime(path: &Path) -> Option<SystemTime> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() {
        return meta.modified().ok();
    }
    let mut newest: Option<SystemTime> = None;
    if let Ok(entries) = fs::read_dir(path) {
        for e in entries.flatten() {
            if let Some(t) = newest_mtime(&e.path()) {
                newest = Some(newest.map_or(t, |n: SystemTime| n.max(t)));
            }
        }
    }
    newest.or_else(|| meta.modified().ok())
}

// ── candidates ──

/// A session recording candidate: the `<uuid>.jsonl` file plus, when
/// present and not itself a symlink, the same-named sibling `<uuid>/`
/// directory (`subagents/`, `tool-results/`).
#[derive(Debug, Clone)]
pub struct SessionCandidate {
    /// Selectable-item id: `projects/<encoded>/<uuid>`.
    pub id: String,
    /// The session stem (display label).
    pub uuid: String,
    pub jsonl: PathBuf,
    /// The `<uuid>/` sibling directory, when it exists.
    pub sibling_dir: Option<PathBuf>,
    /// jsonl bytes + sibling directory bytes.
    pub size: u64,
}

/// A cache candidate: age-gated, auto-selected in the choice UI.
#[derive(Debug, Clone)]
pub struct CacheCandidate {
    /// Selectable-item id: the allowlisted relative path.
    pub id: String,
    pub path: PathBuf,
    pub size: u64,
}

/// Scans `~/.claude/projects/<encoded>/` for aged `<uuid>.jsonl` session
/// recordings. Every candidate is re-resolved through the fail-closed gate,
/// so a symlinked `projects/`, a symlinked encoded dir or a symlinked leaf
/// silently drops out instead of becoming a deletion candidate.
pub fn scan_sessions(root: &Path, now: SystemTime, keep_days: u32) -> Vec<SessionCandidate> {
    let projects = root.join(PROJECTS_DIR);
    let Ok(encoded_dirs) = fs::read_dir(&projects) else {
        return vec![];
    };
    let mut out = Vec::new();
    for encoded in encoded_dirs.flatten() {
        let encoded_name = encoded.file_name().to_string_lossy().to_string();
        let Ok(entries) = fs::read_dir(encoded.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(SESSION_SUFFIX) || name.starts_with('.') {
                continue;
            }
            let rel = Path::new(PROJECTS_DIR).join(&encoded_name).join(&name);
            let Ok(jsonl) = resolve_allowed(root, &rel) else {
                continue;
            };
            let Some(mtime) = fs::metadata(&jsonl).ok().and_then(|m| m.modified().ok()) else {
                continue;
            };
            if !is_older_than(mtime, now, keep_days) {
                continue;
            }
            let uuid = name.trim_end_matches(SESSION_SUFFIX).to_string();
            let sibling_rel = Path::new(PROJECTS_DIR).join(&encoded_name).join(&uuid);
            // symlink_metadata never follows a link: a symlinked sibling is
            // excluded from the candidate (fail-closed), the jsonl still is one.
            let sibling_dir = fs::symlink_metadata(root.join(&sibling_rel))
                .ok()
                .filter(|m| m.is_dir())
                .map(|_| root.join(&sibling_rel));
            let size = dir_size(&jsonl) + sibling_dir.as_deref().map(dir_size).unwrap_or(0);
            out.push(SessionCandidate {
                id: sibling_rel.to_string_lossy().to_string(),
                uuid,
                jsonl,
                sibling_dir,
                size,
            });
        }
    }
    out
}

/// Scans the cache candidates: the wholesale `CACHE_DIRS` directories and
/// the individually aged files inside `CACHE_FILE_DIRS`. Every candidate is
/// re-resolved through the fail-closed gate.
pub fn scan_caches(root: &Path, now: SystemTime, keep_days: u32) -> Vec<CacheCandidate> {
    let mut out = Vec::new();
    for name in CACHE_DIRS {
        let Ok(path) = resolve_listed_dir(root, name) else {
            continue;
        };
        let Some(newest) = newest_mtime(&path) else {
            continue;
        };
        if !is_older_than(newest, now, keep_days) {
            continue;
        }
        out.push(CacheCandidate {
            id: (*name).to_string(),
            size: dir_size(&path),
            path,
        });
    }
    for dir_name in CACHE_FILE_DIRS {
        let dir_rel = Path::new(dir_name);
        let Ok(dir_path) = resolve_listed_dir(root, dir_name) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&dir_path) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let rel = dir_rel.join(&name);
            if classify_rel(&rel).is_none() {
                continue;
            }
            let Ok(path) = resolve_allowed(root, &rel) else {
                continue;
            };
            let Some(mtime) = fs::metadata(&path).ok().and_then(|m| m.modified().ok()) else {
                continue;
            };
            if !is_older_than(mtime, now, keep_days) {
                continue;
            }
            out.push(CacheCandidate {
                id: rel.to_string_lossy().to_string(),
                size: dir_size(&path),
                path,
            });
        }
    }
    out
}

// ── the cleaner ──

/// One selectable deletion unit: a session (its jsonl plus its sibling dir,
/// up to two seam items) or a cache entry (one seam item).
#[derive(Clone)]
struct DeleteUnit {
    items: Vec<(PathBuf, u64)>,
}

impl DeleteUnit {
    fn size(&self) -> u64 {
        self.items.iter().map(|(_, s)| s).sum()
    }
}

/// Delete-time sizes (the PBI 93 shape: freed is re-measured at the seam,
/// never the scan-time value).
fn session_unit(s: &SessionCandidate) -> DeleteUnit {
    let mut items = vec![(s.jsonl.clone(), dir_size(&s.jsonl))];
    if let Some(d) = &s.sibling_dir {
        items.push((d.clone(), dir_size(d)));
    }
    DeleteUnit { items }
}

fn cache_unit(c: &CacheCandidate) -> DeleteUnit {
    DeleteUnit {
        items: vec![(c.path.clone(), dir_size(&c.path))],
    }
}

pub struct AiAgentsCleaner {
    home: PathBuf,
    runner: Box<dyn CommandRunner>,
    /// The cleaner's own age filter in days. Default
    /// [`DEFAULT_KEEP_DAYS`]; overridden by `[cleaner.ai-agents]
    /// older_than_days` via [`Self::with_config`] (the repository's
    /// per-cleaner filter mechanism, the same lookup as
    /// `PathCleaner::with_config`).
    keep_days: u32,
}

impl AiAgentsCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            keep_days: DEFAULT_KEEP_DAYS,
        }
    }

    /// Applies the per-cleaner config filter `[cleaner.ai-agents]
    /// older_than_days`. The chosen configuration mechanism (reported for
    /// the docs task): the existing `PerCleanerFilters` machinery, not a
    /// new `[ai_agents]` section.
    pub fn with_config(mut self, config: &crate::config::Config) -> Self {
        if let Some(days) = config.per_cleaner.get(NAME).and_then(|p| p.older_than_days) {
            self.keep_days = days;
        }
        self
    }

    fn root(&self) -> PathBuf {
        self.home.join(CLAUDE_ROOT)
    }

    /// The stricter of the cleaner's own keep_days and the run's global
    /// `older_than_days` (the `CleanOptions` combination contract).
    fn effective_keep_days(&self, opts: &CleanOptions) -> u32 {
        self.keep_days.max(opts.older_than_days.unwrap_or(0))
    }

    fn scan_all(
        &self,
        now: SystemTime,
        keep_days: u32,
    ) -> (Vec<SessionCandidate>, Vec<CacheCandidate>) {
        let root = self.root();
        (
            scan_sessions(&root, now, keep_days),
            scan_caches(&root, now, keep_days),
        )
    }

    /// The one delete loop: every deletion rides the shared seam, so the
    /// scope tripwire, the uchg handling and the skip/fatal classification
    /// stay in `trash.rs`/`safety.rs`.
    fn delete_units(
        &self,
        units: &[DeleteUnit],
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
    ) -> CleanResult {
        let items: Vec<(PathBuf, u64)> =
            units.iter().flat_map(|u| u.items.iter().cloned()).collect();
        crate::trash::delete_entries(NAME, self.runner.as_ref(), reporter, mode, &items)
    }

    /// The Web UI / selection-seam path: only ids the scan itself produced
    /// can match (fail-closed against forged ids), `dry_run` sums without
    /// touching anything.
    fn clean_selected(
        &self,
        ids: &[String],
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
        keep_days: u32,
    ) -> Result<CleanResult> {
        if ids.is_empty() || !self.root().exists() {
            return Ok(CleanResult::empty(NAME));
        }
        let (sessions, caches) = self.scan_all(SystemTime::now(), keep_days);
        let mut selected: Vec<DeleteUnit> = Vec::new();
        for c in &caches {
            if ids.contains(&c.id) {
                selected.push(cache_unit(c));
            }
        }
        for s in &sessions {
            if ids.contains(&s.id) {
                selected.push(session_unit(s));
            }
        }
        if selected.is_empty() {
            return Ok(CleanResult::empty(NAME));
        }
        if dry_run {
            let bytes_freed = selected.iter().map(|u| u.size()).sum();
            return Ok(CleanResult::freed(NAME, bytes_freed, false));
        }
        Ok(self.delete_units(&selected, reporter, mode))
    }

    /// The interactive path: one multi-select over both candidate
    /// families, cache items pre-selected, session items not. The shared
    /// `multi_select_or_skip` ritual owns the non-TTY remedy and the
    /// empty-selection skip, so the clean never hangs on a hidden prompt.
    fn clean_with_mode(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
        keep_days: u32,
    ) -> Result<CleanResult> {
        if !self.root().exists() {
            return Ok(CleanResult::empty(NAME));
        }
        let (sessions, caches) = self.scan_all(SystemTime::now(), keep_days);
        if sessions.is_empty() && caches.is_empty() {
            println!("[{NAME}] nothing to clean");
            return Ok(CleanResult::empty(NAME));
        }
        if dry_run {
            println!(
                "[{NAME}] dry-run: {} sessions, {} cache entries",
                sessions.len(),
                caches.len()
            );
            for s in &sessions {
                println!("  would remove: {} (session)", s.jsonl.display());
                if let Some(d) = &s.sibling_dir {
                    println!("  would remove: {} (session)", d.display());
                }
            }
            for c in &caches {
                println!("  would remove: {} (cache)", c.path.display());
            }
            return Ok(CleanResult::empty(NAME));
        }
        let mut labels = Vec::new();
        let mut defaults = Vec::new();
        let mut units = Vec::new();
        for c in &caches {
            labels.push(format!(
                "{:<52} {:>10}  キャッシュ(既定で選択)",
                c.id,
                format_bytes(c.size)
            ));
            defaults.push(true);
            units.push(cache_unit(c));
        }
        for s in &sessions {
            labels.push(format!(
                "{:<52} {:>10}  セッション記録",
                s.id,
                format_bytes(s.size)
            ));
            defaults.push(false);
            units.push(session_unit(s));
        }
        let Some(picked) =
            crate::prompt::multi_select_or_skip(NAME, reporter, None, &labels, &defaults)?
        else {
            return Ok(CleanResult::empty(NAME));
        };
        if picked.is_empty() {
            return Ok(CleanResult::empty(NAME));
        }
        let selected: Vec<DeleteUnit> = picked.into_iter().map(|i| units[i].clone()).collect();
        let result = self.delete_units(&selected, reporter, mode);
        println!("[{NAME}] total freed: {}", format_bytes(result.bytes_freed));
        Ok(result)
    }
}

impl Cleaner for AiAgentsCleaner {
    fn name(&self) -> &'static str {
        NAME
    }

    /// Read-only sum of both candidate families under the cleaner's own
    /// keep_days: 1 byte of candidates is Pruneable, `~/.claude` missing is
    /// NotFound, candidates zero is Clean.
    fn detect(&self) -> ScanResult {
        let root = self.root();
        if !root.exists() {
            return ScanResult::new(NAME, ScanStatus::NotFound);
        }
        let (sessions, caches) = self.scan_all(SystemTime::now(), self.keep_days);
        let total: u64 = sessions.iter().map(|s| s.size).sum::<u64>()
            + caches.iter().map(|c| c.size).sum::<u64>();
        let mut r = ScanResult::new(
            NAME,
            if total > 0 {
                ScanStatus::Pruneable(total)
            } else {
                ScanStatus::Clean
            },
        );
        if crate::context::is_verbose() {
            r = r.with_target(root.to_string_lossy().to_string());
        }
        r
    }

    /// Cleans with the run's options: `opts.older_than_days` combines with
    /// the cleaner's own keep_days (the stricter wins) and `opts.trash_mode`
    /// is the resolved deletion mode threaded into the seam, so `uses_trash`
    /// and the actual deletion can never disagree (the `CleanOptions`
    /// contract).
    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        let keep_days = self.effective_keep_days(opts);
        if let Some(ids) = &opts.selected_items {
            return self.clean_selected(ids, dry_run, reporter, opts.trash_mode, keep_days);
        }
        self.clean_with_mode(dry_run, reporter, opts.trash_mode, keep_days)
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    /// Both candidate families, cache items pre-selected (age-based
    /// auto-candidates) and session items not (selection only).
    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        if !self.root().exists() {
            return Ok(vec![]);
        }
        let (sessions, caches) = self.scan_all(SystemTime::now(), self.keep_days);
        let mut items = Vec::new();
        for c in caches {
            let label = c
                .path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| c.id.clone());
            items.push(SelectableItem {
                id: c.id.clone(),
                label,
                detail: Some(c.id),
                size_bytes: Some(c.size),
                default_selected: true,
                running: false,
                warning: None,
            });
        }
        for s in sessions {
            items.push(SelectableItem {
                detail: Some(s.id.clone()),
                id: s.id.clone(),
                label: s.uuid,
                size_bytes: Some(s.size),
                default_selected: false,
                running: false,
                warning: None,
            });
        }
        Ok(items)
    }

    /// keep_days rides `older_than_days`; `larger_than_mb` is not honoured
    /// (a `[cleaner.ai-agents] larger_than_mb` setting warns as
    /// ineffective, per the filter_support wording).
    fn per_cleaner_filters(&self) -> PerCleanerFilters {
        PerCleanerFilters::OlderThanDays
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::DeepSuppressReporter;
    use crate::test_helpers::{set_mtime, write_aged_file};
    use std::io::IsTerminal;
    use tempfile::TempDir;

    const ENC: &str = "-Users-yaar-Documents-proj";
    const UUID: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";

    fn claude(tmp: &TempDir) -> PathBuf {
        let d = tmp.path().join(".claude");
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Writes `rel` under `root` with the given content size; returns the path.
    fn put(root: &Path, rel: &str, bytes: usize) -> PathBuf {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, vec![1u8; bytes]).unwrap();
        p
    }

    fn put_aged(root: &Path, rel: &str, days_old: u64, bytes: usize) -> PathBuf {
        let p = put(root, rel, bytes);
        write_aged_file(&p, days_old, &fs::read(&p).unwrap());
        p
    }

    fn session_fixture_named(root: &Path, uuid: &str, days_old: u64) -> PathBuf {
        put_aged(
            root,
            &format!("{PROJECTS_DIR}/{ENC}/{uuid}{SESSION_SUFFIX}"),
            days_old,
            4096,
        )
    }

    fn session_fixture(root: &Path, days_old: u64) -> PathBuf {
        session_fixture_named(root, UUID, days_old)
    }

    fn cleaner(tmp: &TempDir) -> AiAgentsCleaner {
        AiAgentsCleaner::new(tmp.path(), Box::new(crate::test_helpers::MockRunner::new()))
    }

    // ── allowlist: refuse non-members ──

    #[test]
    fn resolve_rejects_non_allowlisted_paths() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let enc = |i: usize| format!("{ENC}-{i}");
        let mut rels: Vec<String> = vec![
            "settings.json".into(),
            ".claude.json".into(),
            ".credentials.json".into(),
            "history.jsonl".into(),
            "stats-cache.json".into(),
            "todos/x.json".into(),
            "skills/my-skill/SKILL.md".into(),
            "plugins/p/marketplace.json".into(),
            "commands/c.md".into(),
            "hooks/h.json".into(),
            "teams/t.json".into(),
            "file-history/f".into(),
            "ide/i".into(),
            "jobs/j".into(),
            "session-env/e".into(),
            "sessions/s".into(),
            "state/s".into(),
            "statusline/sl".into(),
            "downloads/d".into(),
            "debug/d".into(),
            "statsig/s".into(),
            ".kilocode/k".into(),
        ];
        // Session-shaped non-candidates, each in its own encoded dir so the
        // fixtures never collide: an orphan uuid entry without the .jsonl
        // file is a non-goal (PBI-01), and anything deeper than the session
        // file never matches.
        rels.push(format!("{PROJECTS_DIR}/{0}/{UUID}", enc(0)));
        rels.push(format!("{PROJECTS_DIR}/{0}/{UUID}/subagents/x", enc(1)));
        rels.push(format!("{PROJECTS_DIR}/{0}/memory/x", enc(2)));
        for rel in &rels {
            put(&root, rel, 8);
            assert_eq!(
                resolve_allowed(&root, Path::new(rel)),
                Err(GuardError::NotAllowed),
                "rel = {rel}"
            );
        }
    }

    #[test]
    fn resolve_rejects_traversal_and_absolute() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "settings.json", 8);
        put(&root, "shell-snapshots/snap.sh", 8);
        for rel in [
            "../settings.json",
            "projects/../settings.json",
            "shell-snapshots/../settings.json",
            "../../..",
            "/etc/passwd",
            "",
            ".",
            "./shell-snapshots/snap.sh",
        ] {
            assert_eq!(
                resolve_allowed(&root, Path::new(rel)),
                Err(GuardError::NotAllowed),
                "rel = {rel:?}"
            );
        }
    }

    #[test]
    fn resolve_allows_allowlisted_paths() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "cache/changelog.md", 8);
        let snap = put(&root, "shell-snapshots/snap-1.sh", 8);
        let bak = put(&root, "backups/.claude.json.backup.20261201", 8);
        let jsonl = session_fixture(&root, 40);
        let rel_jsonl = format!("{PROJECTS_DIR}/{ENC}/{UUID}{SESSION_SUFFIX}");
        assert_eq!(
            resolve_allowed(&root, Path::new("cache")),
            Ok(root.join("cache"))
        );
        assert_eq!(
            resolve_allowed(&root, Path::new("shell-snapshots/snap-1.sh")),
            Ok(snap)
        );
        assert_eq!(
            resolve_allowed(&root, Path::new("backups/.claude.json.backup.20261201")),
            Ok(bak)
        );
        assert_eq!(resolve_allowed(&root, Path::new(&rel_jsonl)), Ok(jsonl));
    }

    #[test]
    fn backups_non_backup_files_are_rejected() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "backups/other.json", 8);
        assert_eq!(
            resolve_allowed(&root, Path::new("backups/other.json")),
            Err(GuardError::NotAllowed)
        );
    }

    #[test]
    fn resolve_rejects_symlinked_projects_dir() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let outside = tmp.path().join("outside");
        fs::create_dir_all(outside.join(ENC)).unwrap();
        std::os::unix::fs::symlink(&outside, root.join(PROJECTS_DIR)).unwrap();
        assert_eq!(
            resolve_allowed(
                &root,
                Path::new(&format!("{PROJECTS_DIR}/{ENC}/{UUID}.jsonl"))
            ),
            Err(GuardError::Symlink)
        );
    }

    #[test]
    fn resolve_rejects_symlinked_session_leaf() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let outside = tmp.path().join("elsewhere.jsonl");
        fs::write(&outside, b"x").unwrap();
        let enc = put(&root, &format!("{PROJECTS_DIR}/{ENC}/keep"), 0);
        fs::remove_file(&enc).unwrap();
        std::os::unix::fs::symlink(
            &outside,
            root.join(format!("{PROJECTS_DIR}/{ENC}/{UUID}.jsonl")),
        )
        .unwrap();
        assert_eq!(
            resolve_allowed(
                &root,
                Path::new(&format!("{PROJECTS_DIR}/{ENC}/{UUID}.jsonl"))
            ),
            Err(GuardError::Symlink)
        );
    }

    #[test]
    fn resolve_rejects_symlinked_cache_dir() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let outside = tmp.path().join("regenerated");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("cache")).unwrap();
        assert_eq!(
            resolve_allowed(&root, Path::new("cache")),
            Err(GuardError::Symlink)
        );
    }

    #[test]
    fn resolve_rejects_symlinked_cache_file() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let outside = tmp.path().join("snap.sh");
        fs::write(&outside, b"x").unwrap();
        fs::create_dir_all(root.join("shell-snapshots")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("shell-snapshots/snap.sh")).unwrap();
        assert_eq!(
            resolve_allowed(&root, Path::new("shell-snapshots/snap.sh")),
            Err(GuardError::Symlink)
        );
    }

    #[test]
    fn resolve_rejects_file_where_cache_dir_expected() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "cache", 8);
        assert_eq!(
            resolve_allowed(&root, Path::new("cache")),
            Err(GuardError::NotDirectory)
        );
    }

    #[test]
    fn resolve_rejects_dir_where_file_expected() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "shell-snapshots/snap.sh/data", 8);
        assert_eq!(
            resolve_allowed(&root, Path::new("shell-snapshots/snap.sh")),
            Err(GuardError::NotFile)
        );
    }

    // ── age boundary: strictly older than keep_days ──

    #[test]
    fn session_boundary_is_strictly_older() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let now = SystemTime::now();
        let enc = root.join(PROJECTS_DIR).join(ENC);
        fs::create_dir_all(&enc).unwrap();
        let exact = enc.join("exact.jsonl");
        fs::write(&exact, b"x").unwrap();
        set_mtime(&exact, now - Duration::from_secs(30 * SECONDS_PER_DAY));
        let older = enc.join("older.jsonl");
        fs::write(&older, b"x").unwrap();
        set_mtime(&older, now - Duration::from_secs(30 * SECONDS_PER_DAY + 1));
        let future = enc.join("future.jsonl");
        fs::write(&future, b"x").unwrap();
        set_mtime(&future, now + Duration::from_secs(3600));

        let ids: Vec<String> = scan_sessions(&root, now, 30)
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert!(
            ids.contains(&format!("{PROJECTS_DIR}/{ENC}/older")),
            "one second past the boundary is a candidate: {ids:?}"
        );
        assert!(
            !ids.iter().any(|i| i.contains("exact")),
            "exactly keep_days old is NOT a candidate (strict >): {ids:?}"
        );
        assert!(
            !ids.iter().any(|i| i.contains("future")),
            "a future mtime is never a candidate: {ids:?}"
        );
    }

    #[test]
    fn cache_file_boundary_is_strictly_older() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let now = SystemTime::now();
        let dir = root.join("shell-snapshots");
        fs::create_dir_all(&dir).unwrap();
        let exact = dir.join("exact.sh");
        fs::write(&exact, b"x").unwrap();
        set_mtime(&exact, now - Duration::from_secs(30 * SECONDS_PER_DAY));
        let older = dir.join("older.sh");
        fs::write(&older, b"x").unwrap();
        set_mtime(&older, now - Duration::from_secs(30 * SECONDS_PER_DAY + 1));

        let ids: Vec<String> = scan_caches(&root, now, 30)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert!(
            ids.contains(&"shell-snapshots/older.sh".to_string()),
            "{ids:?}"
        );
        assert!(
            !ids.iter().any(|i| i.contains("exact.sh")),
            "exactly keep_days old is NOT a candidate (strict >): {ids:?}"
        );
    }

    // ── scan ──

    #[test]
    fn scan_sessions_picks_old_jsonl_and_its_sibling_dir() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let sibling = root.join(PROJECTS_DIR).join(ENC).join(UUID);
        fs::create_dir_all(sibling.join("subagents")).unwrap();
        fs::write(sibling.join("subagents/a.json"), b"x").unwrap();
        fs::create_dir_all(sibling.join("tool-results")).unwrap();
        fs::write(sibling.join("tool-results/b.json"), b"x").unwrap();

        let sessions = scan_sessions(&root, SystemTime::now(), 30);
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        let s = &sessions[0];
        assert_eq!(s.id, format!("{PROJECTS_DIR}/{ENC}/{UUID}"));
        assert_eq!(s.uuid, UUID);
        assert_eq!(s.jsonl, jsonl);
        assert_eq!(s.sibling_dir, Some(sibling.clone()));
        assert_eq!(
            s.size,
            dir_size(&jsonl) + dir_size(&sibling),
            "the candidate size includes the sibling directory"
        );
    }

    #[test]
    fn scan_sessions_skips_fresh_jsonl_orphans_memory_and_non_jsonl() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        session_fixture(&root, 3); // fresh: not a candidate
                                   // orphan uuid dir without a jsonl: non-goal (PBI-01)
        let orphan = root.join(PROJECTS_DIR).join(ENC).join(UUID);
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("x"), b"x").unwrap();
        // memory/ tree inside the encoded dir: never a candidate
        let memory = root.join(PROJECTS_DIR).join(ENC).join("memory");
        fs::create_dir_all(&memory).unwrap();
        put_aged(&memory, "old.jsonl", 40, 64);
        // a non-jsonl file in the encoded dir
        put_aged(&root, &format!("{PROJECTS_DIR}/{ENC}/notes.txt"), 40, 64);

        let sessions = scan_sessions(&root, SystemTime::now(), 30);
        assert!(sessions.is_empty(), "{sessions:?}");
    }

    #[test]
    fn scan_sessions_excludes_a_symlinked_sibling_dir() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        session_fixture(&root, 40);
        let sibling = root.join(PROJECTS_DIR).join(ENC).join(UUID);
        let outside = tmp.path().join("outside-sibling");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &sibling).unwrap();

        let sessions = scan_sessions(&root, SystemTime::now(), 30);
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].sibling_dir, None,
            "a symlinked sibling is never a deletion candidate"
        );
    }

    #[test]
    fn scan_caches_picks_only_old_allowlisted_entries() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put_aged(&root, "shell-snapshots/old.sh", 40, 1024);
        put_aged(&root, "shell-snapshots/new.sh", 3, 1024);
        put_aged(&root, "backups/.claude.json.backup.20261101", 40, 512);
        put(&root, "backups/keep-me.txt", 512); // non-backup name: never
        put_aged(&root, "cache/model-catalog/x.json", 40, 2048);
        put_aged(&root, "paste-cache/p/1", 40, 256);
        put_aged(&root, "telemetry/t/1", 3, 256); // fresh dir: not a candidate
        put_aged(&root, "skills/old-thing", 40, 4096); // outside allowlist

        let caches = scan_caches(&root, SystemTime::now(), 30);
        let mut ids: Vec<&str> = caches.iter().map(|c| c.id.as_str()).collect();
        ids.sort();
        assert_eq!(
            ids,
            vec![
                "backups/.claude.json.backup.20261101",
                "cache",
                "paste-cache",
                "shell-snapshots/old.sh",
            ],
            "{ids:?}"
        );
        for c in &caches {
            assert!(c.size > 0, "{:?}", c.id);
        }
    }

    #[test]
    fn scan_caches_cache_dir_candidate_covers_the_whole_dir() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put_aged(&root, "cache/model-catalog/x.json", 40, 2048);
        let caches = scan_caches(&root, SystemTime::now(), 30);
        assert_eq!(caches.len(), 1, "{caches:?}");
        assert_eq!(caches[0].id, "cache");
        assert_eq!(caches[0].path, root.join("cache"));
        assert_eq!(caches[0].size, dir_size(&root.join("cache")));
    }

    // ── detect state transitions ──

    #[test]
    fn detect_is_not_found_without_claude_dir() {
        let tmp = TempDir::new().unwrap();
        let cl = cleaner(&tmp);
        assert!(matches!(cl.detect().status, ScanStatus::NotFound));
        assert_eq!(cl.name(), "ai-agents");
    }

    #[test]
    fn detect_is_clean_when_only_non_candidates_exist() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "settings.json", 64);
        put(&root, ".credentials.json", 64);
        put(&root, "skills/my-skill/SKILL.md", 64);
        session_fixture(&root, 3); // fresh session: not a candidate
        let cl = cleaner(&tmp);
        assert!(matches!(cl.detect().status, ScanStatus::Clean));
    }

    #[test]
    fn detect_sums_session_and_cache_candidates() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);
        // a fresh session under a different uuid: not a candidate
        session_fixture_named(&root, "b2c3d4e5-f6a7-8901-bcde-f12345678901", 2);
        put(&root, "settings.json", 64); // outside allowlist
        let cl = cleaner(&tmp);
        let r = cl.detect();
        assert!(matches!(r.status, ScanStatus::Pruneable(_)));
        assert_eq!(r.bytes_for_test(), dir_size(&jsonl) + dir_size(&snap));
    }

    // ── clean: dry run ──

    #[test]
    fn dry_run_deletes_nothing() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);
        let cl = cleaner(&tmp);
        let r = cl
            .clean(true, &DeepSuppressReporter, &CleanOptions::default())
            .unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert!(jsonl.exists());
        assert!(snap.exists());
    }

    #[test]
    fn clean_without_selection_skips_on_non_tty() {
        // The interactive select is gated on a real terminal: on a non-TTY
        // stdin the shared ritual skips, nothing is deleted (PBI 99 shape).
        if std::io::stdin().is_terminal() {
            return;
        }
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);
        let cl = cleaner(&tmp);
        let r = cl
            .clean(false, &DeepSuppressReporter, &CleanOptions::default())
            .unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert!(jsonl.exists());
        assert!(snap.exists());
    }

    #[test]
    fn clean_without_claude_dir_is_ok_and_empty() {
        let tmp = TempDir::new().unwrap();
        let cl = cleaner(&tmp);
        let r = cl
            .clean(false, &DeepSuppressReporter, &CleanOptions::default())
            .unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert_eq!(r.exit_code(), 0);
    }

    // ── clean: selected items (the Web UI / selection seam) ──

    #[test]
    fn selected_dry_run_sums_but_deletes_nothing() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let sibling = root.join(PROJECTS_DIR).join(ENC).join(UUID);
        fs::create_dir_all(&sibling).unwrap();
        fs::write(sibling.join("a"), b"x").unwrap();
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);
        let cl = cleaner(&tmp);
        let id = format!("{PROJECTS_DIR}/{ENC}/{UUID}");
        let opts = CleanOptions {
            selected_items: Some(vec![id, "shell-snapshots/snap.sh".into()]),
            ..Default::default()
        };
        let r = cl.clean(true, &DeepSuppressReporter, &opts).unwrap();
        assert_eq!(
            r.bytes_freed,
            dir_size(&jsonl) + dir_size(&sibling) + dir_size(&snap)
        );
        assert!(jsonl.exists());
        assert!(sibling.exists());
        assert!(snap.exists());
    }

    #[test]
    fn selected_clean_permanent_deletes_only_the_selected_unit() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let sibling = root.join(PROJECTS_DIR).join(ENC).join(UUID);
        fs::create_dir_all(sibling.join("subagents")).unwrap();
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);
        let cache = put_aged(&root, "cache/changelog.md", 40, 512);
        let mut cl = AiAgentsCleaner::new(
            tmp.path(),
            Box::new(crate::test_helpers::MockRunner::new().with_success("chflags")),
        );
        cl.keep_days = DEFAULT_KEEP_DAYS;
        let session_id = format!("{PROJECTS_DIR}/{ENC}/{UUID}");

        // Selecting ONLY the session deletes the jsonl AND its sibling dir,
        // keeps every cache entry.
        let opts = CleanOptions {
            selected_items: Some(vec![session_id.clone()]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
        assert!(!jsonl.exists(), "the session jsonl is deleted");
        assert!(!sibling.exists(), "the sibling dir is deleted with it");
        assert!(snap.exists(), "unselected cache entries survive");
        assert!(cache.exists(), "unselected cache entries survive");
        assert!(r.bytes_freed > 0);
        assert!(!r.uses_trash, "permanent mode must claim no trash");
        assert!(r.skipped.is_empty());

        // Selecting ONLY the cache dir deletes it and nothing else.
        let opts = CleanOptions {
            selected_items: Some(vec!["cache".into()]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
        assert!(!cache.exists());
        assert!(snap.exists());
        assert!(r.bytes_freed > 0);
    }

    #[test]
    fn selected_clean_refuses_forged_ids() {
        // Fail-closed: only ids the scan itself produced can match. A forged
        // id (a non-candidate path, a traversal) deletes nothing.
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        put(&root, "settings.json", 64);
        let cl = cleaner(&tmp);
        for forged in ["settings.json", "../settings.json", "projects", ""] {
            let opts = CleanOptions {
                selected_items: Some(vec![forged.to_string()]),
                trash_mode: crate::trash::TrashMode::Permanent,
                ..Default::default()
            };
            let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
            assert_eq!(r.bytes_freed, 0, "forged id {forged:?} must match nothing");
            assert!(jsonl.exists());
            assert!(root.join("settings.json").exists());
        }
    }

    #[test]
    fn empty_selected_items_delete_nothing() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let cl = cleaner(&tmp);
        let opts = CleanOptions {
            selected_items: Some(vec![]),
            ..Default::default()
        };
        let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert!(jsonl.exists());
    }

    #[test]
    fn selected_clean_refused_trash_move_is_a_seam_skip() {
        // Trash-mode transmission proof: with the test-only refusing trash
        // backend installed, a direct removal would still delete the file.
        // Only a deletion riding the trash seam produces the typed skip.
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let cl = cleaner(&tmp);
        let id = format!("{PROJECTS_DIR}/{ENC}/{UUID}");
        let opts = CleanOptions {
            selected_items: Some(vec![id]),
            ..Default::default() // trash_mode: Trash (the default)
        };
        let guard = crate::trash::TrashBackendOverrideGuard::set();
        let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
        drop(guard);
        assert_eq!(r.bytes_freed, 0);
        assert_eq!(r.skipped.len(), 1, "{:?}", r.skipped);
        assert!(jsonl.exists(), "the refused entry stays");
    }

    #[test]
    fn selected_clean_trash_mode_reports_the_seam_truth() {
        // With the real backend, uses_trash must equal "a deletion landed"
        // (the skip branch never claims Trash, PBI 43).
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);
        let cl = cleaner(&tmp);
        let opts = CleanOptions {
            selected_items: Some(vec!["shell-snapshots/snap.sh".into()]),
            ..Default::default()
        };
        let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
        assert_eq!(r.uses_trash, r.skipped.is_empty());
        assert_eq!(!snap.exists(), r.skipped.is_empty());
    }

    // ── filters ──

    #[test]
    fn with_config_applies_per_cleaner_older_than_days() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 10, 1024);
        // Default keep_days = 30: a 10-day-old snapshot is not a candidate.
        let cl = cleaner(&tmp);
        assert!(matches!(cl.detect().status, ScanStatus::Clean));
        // `[cleaner.ai-agents] older_than_days = 7` makes it one.
        let mut cfg = crate::config::Config::default();
        cfg.per_cleaner.insert(
            NAME.to_string(),
            crate::config::PerCleanerConfig {
                older_than_days: Some(7),
                larger_than_mb: None,
            },
        );
        let cl = AiAgentsCleaner::new(tmp.path(), Box::new(crate::test_helpers::MockRunner::new()))
            .with_config(&cfg);
        assert!(matches!(cl.detect().status, ScanStatus::Pruneable(_)));
        assert!(fs::metadata(&snap).is_ok());
    }

    #[test]
    fn global_older_than_days_strictens_the_age_gate() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let cl = cleaner(&tmp);
        // detect uses the cleaner's own keep_days: still a candidate.
        assert!(matches!(cl.detect().status, ScanStatus::Pruneable(_)));
        // The run's global filter (999 days) is stricter: the candidate
        // disappears from the selection, so a selected clean of its id
        // matches nothing and deletes nothing.
        let id = format!("{PROJECTS_DIR}/{ENC}/{UUID}");
        let opts = CleanOptions {
            selected_items: Some(vec![id]),
            older_than_days: Some(999),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert!(jsonl.exists());
    }

    // ── selectable items ──

    #[test]
    fn selectable_items_preselect_caches_not_sessions() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);
        put_aged(&root, "shell-snapshots/fresh.sh", 1, 1024);
        let cl = cleaner(&tmp);
        assert!(cl.supports_item_selection());

        let items = cl.selectable_items().unwrap();
        let snap = items
            .iter()
            .find(|i| i.id == "shell-snapshots/snap.sh")
            .expect("the aged snapshot is an item");
        assert!(snap.default_selected, "cache candidates are pre-selected");
        assert_eq!(
            snap.size_bytes,
            Some(dir_size(&root.join("shell-snapshots/snap.sh")))
        );
        assert!(!snap.running);

        let session = items
            .iter()
            .find(|i| i.id == format!("{PROJECTS_DIR}/{ENC}/{UUID}"))
            .expect("the old session is an item");
        assert!(!session.default_selected, "sessions are never pre-selected");
        assert_eq!(session.size_bytes, Some(dir_size(&jsonl)));

        assert!(
            !items.iter().any(|i| i.id.contains("fresh.sh")),
            "fresh entries are not items at all"
        );
    }

    #[test]
    fn selectable_items_empty_without_claude_dir() {
        let tmp = TempDir::new().unwrap();
        let cl = cleaner(&tmp);
        assert!(cl.selectable_items().unwrap().is_empty());
    }

    #[test]
    fn per_cleaner_filters_advertise_older_than_days_only() {
        let tmp = TempDir::new().unwrap();
        let cl = cleaner(&tmp);
        assert_eq!(
            cl.per_cleaner_filters(),
            PerCleanerFilters::OlderThanDays,
            "keep_days comes from older_than_days; larger_than_mb is not honoured"
        );
    }
}
