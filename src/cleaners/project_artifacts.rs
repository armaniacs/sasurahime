use crate::cleaner::{CleanResult, Cleaner, Risk, ScanResult, ScanStatus, SkipCause, SkippedEntry};
use crate::command::{CommandRunner, SystemCommandRunner};
use anyhow::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Artifact directory name + manifest evidence pairs. Most rules pair an
/// artifact directory with a manifest file next to it in the project root
/// (`node_modules` + `package.json`); the `.venv` rule is the exception: a
/// venv always carries `pyvenv.cfg` *inside* itself, so the marker is
/// checked there instead (see `artifact_in`). `dist` is intentionally out
/// of scope for the first cut.
pub const ARTIFACT_RULES: &[(&str, &str)] = &[
    ("node_modules", "package.json"),
    ("target", "Cargo.toml"),
    (".build", "Package.swift"),
    (".venv", "pyvenv.cfg"),
];

/// Directories never inspected for project recency: artifact trees are huge
/// (double-walk cost) and VCS internals do not count as user activity. A
/// `.venv` tree is machine-generated the same way (pip installs inside it
/// are not the user touching the project), so it is excluded too.
const RECENCY_SKIP_DIRS: &[&str] = &["node_modules", "target", ".build", ".git", ".venv"];

pub fn manifest_for(artifact_name: &str) -> Option<&'static str> {
    ARTIFACT_RULES
        .iter()
        .find(|(artifact, _)| *artifact == artifact_name)
        .map(|(_, manifest)| *manifest)
}

/// Pure recency decision: a project whose newest source update is no older
/// than `days` counts as recent. Exactly `days` old counts as recent
/// (conservative: kept).
pub fn is_recent(mtime: SystemTime, now: SystemTime, days: u32) -> bool {
    now.duration_since(mtime)
        .map(|age| age <= Duration::from_secs(u64::from(days) * 86_400))
        .unwrap_or(true)
}

fn now() -> SystemTime {
    SystemTime::now()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedArtifact {
    pub path: PathBuf,
    pub size: u64,
    /// True when the artifact lives in a linked git worktree (a checkout
    /// under a `.worktrees/` dir, or a project dir whose `.git` is a file).
    /// Surfaced through `selectable_items` so API consumers can tell
    /// worktree build dirs apart from main-checkout ones.
    pub worktree: bool,
}

/// Where the `$TMPDIR` scan root comes from. `Auto` (the default) reads the
/// process `TMPDIR` at construction; `Off` disables the TMPDIR walk so tests
/// stay hermetic; `Dir` pins an explicit root (tests, E2E fixtures).
#[derive(Debug, Clone)]
enum TmpdirSource {
    Auto,
    Off,
    Dir(PathBuf),
}

pub struct ProjectArtifactsCleaner {
    roots: Vec<PathBuf>,
    max_depth: usize,
    recency_days: u32,
    /// Global size filter: projects smaller than this are skipped.
    larger_than_mb: Option<u64>,
    /// Runs the `git` probes for the clean-time fail-closed gate. Shared
    /// ownership so `clean()` can rebuild the effective cleaner without
    /// cloning a trait object.
    runner: std::sync::Arc<dyn CommandRunner>,
    tmpdir: TmpdirSource,
}

/// The canonical ID for one detected artifact: an opaque `pa-` prefixed
/// FNV-1a hash of the display path. Opaque on purpose — selection input
/// must never be trusted as a path, so `clean` re-enumerates and matches
/// IDs instead of resolving input strings (a forged or stale ID simply
/// matches nothing and deletes nothing). FNV-1a is stable across
/// processes (unlike the default hasher), so a scan-time ID still matches
/// at clean time; same-named artifacts in different parents hash
/// differently, so `node_modules` in two projects never collide.
pub fn artifact_id(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    // Hash the raw bytes, not the lossy rendering: two distinct
    // non-UTF-8 paths share a lossy string, and selecting one id must
    // never resolve to the other.
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_0001_00b3);
    }
    format!("pa-{hash:016x}")
}

impl ProjectArtifactsCleaner {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            max_depth: 5,
            recency_days: 7,
            larger_than_mb: None,
            runner: std::sync::Arc::new(SystemCommandRunner),
            tmpdir: TmpdirSource::Auto,
        }
    }

    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    pub fn with_recency_days(mut self, recency_days: u32) -> Self {
        self.recency_days = recency_days;
        self
    }

    /// Injects the runner for the `git` gate probes (tests pin `git`
    /// outputs through a mock; production keeps the system runner).
    pub fn with_runner(mut self, runner: Box<dyn CommandRunner>) -> Self {
        self.runner = runner.into();
        self
    }

    /// Overrides the `$TMPDIR` scan root: `Some(dir)` pins it, `None`
    /// disables the TMPDIR walk. Production never calls this (it reads the
    /// real `TMPDIR`); tests use it for hermeticity.
    pub fn with_tmpdir(mut self, dir: Option<PathBuf>) -> Self {
        self.tmpdir = match dir {
            Some(dir) => TmpdirSource::Dir(dir),
            None => TmpdirSource::Off,
        };
        self
    }

    /// The process `TMPDIR`, when set and non-empty.
    fn tmpdir_from_env() -> Option<PathBuf> {
        std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
    }

    /// Whether `dir` contains `home`: `home` living under the TMPDIR root
    /// means this process is a test harness (HOME pointed at a tempdir), so
    /// the shared TMPDIR walk would cross test boundaries — fail closed and
    /// skip it. In normal use HOME never lives under TMPDIR. Canonicalized
    /// on both sides so `/var` vs `/private/var` spellings agree (and a
    /// missing tail is resolved against the longest existing prefix, so
    /// not-yet-created roots still compare correctly).
    fn tmpdir_contains_home(dir: &Path, home: &Path) -> bool {
        fn canon(p: &Path) -> PathBuf {
            let mut missing: Vec<std::ffi::OsString> = Vec::new();
            let mut cur = p.to_path_buf();
            while std::fs::symlink_metadata(&cur).is_err() {
                let Some(name) = cur.file_name().map(|s| s.to_os_string()) else {
                    break;
                };
                missing.push(name);
                if !cur.pop() {
                    break;
                }
            }
            let base = std::fs::canonicalize(&cur).unwrap_or(cur);
            missing.iter().rev().fold(base, |mut acc, c| {
                acc.push(c);
                acc
            })
        }
        canon(home).starts_with(canon(dir))
    }

    /// The extra scan root from the `TMPDIR` source: `Auto` reads the
    /// environment, `Off` yields nothing, `Dir` pins the override. An
    /// `Auto` root that contains HOME is skipped (test-harness
    /// hermeticity, see [`Self::tmpdir_contains_home`]); an explicit `Dir`
    /// is always honoured.
    fn effective_tmpdir(&self) -> Option<PathBuf> {
        match &self.tmpdir {
            TmpdirSource::Off => None,
            TmpdirSource::Dir(dir) => Some(dir.clone()),
            TmpdirSource::Auto => {
                let dir = Self::tmpdir_from_env()?;
                let home = crate::config::resolved_home_dir()?;
                if Self::tmpdir_contains_home(&dir, &home) {
                    return None;
                }
                Some(dir)
            }
        }
    }

    /// Config roots plus the `$TMPDIR` root, if any.
    fn effective_roots(&self) -> Vec<PathBuf> {
        let mut roots = self.roots.clone();
        if let Some(tmp) = self.effective_tmpdir() {
            roots.push(tmp);
        }
        roots
    }

    fn detect_artifacts(&self) -> Vec<DetectedArtifact> {
        self.detect_artifacts_inner(true)
    }

    /// Whether `artifact_path` (inside `project_dir`) belongs to a linked
    /// git worktree: either the walk passed through a `.worktrees/`
    /// component, or the project dir carries a `.git` FILE (a linked
    /// worktree's gitdir pointer — a main checkout has a `.git` directory).
    fn is_worktree_artifact(artifact_path: &Path, project_dir: &Path) -> bool {
        if artifact_path
            .components()
            .any(|c| c.as_os_str() == ".worktrees")
        {
            return true;
        }
        std::fs::symlink_metadata(project_dir.join(".git"))
            .map(|m| m.is_file())
            .unwrap_or(false)
    }

    /// The one per-artifact-dir check both scan passes share: the directory
    /// name must be a known artifact, the adjacent manifest must be a real
    /// file, the project must be stale, and the size must clear the
    /// filters. Returns `None` for anything that must be kept.
    fn artifact_in(&self, artifact_dir: &Path, use_cache: bool) -> Option<DetectedArtifact> {
        let name = artifact_dir.file_name()?.to_string_lossy().to_string();
        let manifest = manifest_for(&name)?;
        let project_dir = artifact_dir.parent()?;
        // The manifest must be a real file: a symlinked manifest is
        // not evidence the directory belongs to a project here. Most
        // rules pair with a manifest next to the artifact dir; the
        // `.venv` rule pairs with `pyvenv.cfg` inside the venv itself
        // (every real venv carries one at its root).
        let manifest_path = if name == ".venv" {
            artifact_dir.join(manifest)
        } else {
            project_dir.join(manifest)
        };
        let is_real_manifest = std::fs::symlink_metadata(&manifest_path)
            .map(|m| m.is_file())
            .unwrap_or(false);
        if !is_real_manifest {
            return None;
        }
        if self.project_is_recent(project_dir) {
            return None;
        }
        let size = if use_cache {
            crate::scan_cache::cached_dir_size(artifact_dir)
        } else {
            crate::format::dir_size(artifact_dir)
        };
        if size == 0 {
            return None;
        }
        if let Some(mb) = self.larger_than_mb {
            if size < mb.saturating_mul(1_048_576) {
                return None;
            }
        }
        Some(DetectedArtifact {
            path: artifact_dir.to_path_buf(),
            size,
            worktree: Self::is_worktree_artifact(artifact_dir, project_dir),
        })
    }

    /// One bounded walk over `root` for artifact dirs anywhere inside it.
    fn scan_root(
        &self,
        root: &Path,
        use_cache: bool,
        out: &mut Vec<DetectedArtifact>,
        seen: &mut HashSet<PathBuf>,
    ) {
        if !root.exists() {
            return;
        }
        // Via the shared walker seam (same yield order and no-follow
        // policy as the old iterator walk); the old `skip_current_dir`
        // after a detected artifact is emulated with a prefix list.
        let mut pruned: Vec<PathBuf> = Vec::new();
        for entry in crate::walker::walk_entries(root, Some(self.max_depth)) {
            if pruned.iter().any(|p| entry.path().starts_with(p)) {
                continue;
            }
            if !entry.file_type().is_dir() {
                continue;
            }
            if manifest_for(&entry.file_name().to_string_lossy()).is_none() {
                continue;
            }
            // Do not descend into a detected artifact tree.
            pruned.push(entry.path().to_path_buf());
            if !seen.insert(entry.path().to_path_buf()) {
                continue;
            }
            if let Some(detected) = self.artifact_in(entry.path(), use_cache) {
                out.push(detected);
            }
        }
    }

    /// The checkouts directly under every `.worktrees/` dir found in the
    /// bounded walk over `root`. Linked worktrees nest deeper than the
    /// configured `max_depth` allows (repo at depth 3 already pushes the
    /// worktree's `target/` past depth 5), so they are enumerated
    /// explicitly and checked with the same [`Self::artifact_in`] gate.
    fn linked_worktree_projects(&self, root: &Path) -> Vec<PathBuf> {
        if !root.exists() {
            return Vec::new();
        }
        // Via the shared walker seam; the old `skip_current_dir` on
        // `.worktrees` dirs is emulated with a prefix list.
        let mut pruned: Vec<PathBuf> = Vec::new();
        let mut projects = Vec::new();
        for entry in crate::walker::walk_entries(root, Some(self.max_depth)) {
            if pruned.iter().any(|p| entry.path().starts_with(p)) {
                continue;
            }
            if !entry.file_type().is_dir() {
                continue;
            }
            if entry.file_name().to_string_lossy() != ".worktrees" {
                continue;
            }
            // The worktree checkouts are handled directly: keep the bounded
            // walk out of them (depth budget and double-counting).
            pruned.push(entry.path().to_path_buf());
            let Ok(children) = std::fs::read_dir(entry.path()) else {
                continue;
            };
            for child in children.filter_map(|c| c.ok()) {
                let path = child.path();
                // Never follow symlinks: a symlinked child would redirect
                // detection (and deletion) outside the scanned tree.
                let is_real_dir = std::fs::symlink_metadata(&path)
                    .map(|m| m.file_type().is_dir())
                    .unwrap_or(false);
                if is_real_dir {
                    projects.push(path);
                }
            }
        }
        projects
    }

    /// `use_cache` is false for the deletion path: removed sizes and the
    /// size==0 skip must never ride on scan-cache freshness.
    fn detect_artifacts_inner(&self, use_cache: bool) -> Vec<DetectedArtifact> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for root in self.effective_roots() {
            self.scan_root(&root, use_cache, &mut out, &mut seen);
            // Linked worktrees nest past the depth budget: enumerate their
            // checkouts explicitly and run the same per-artifact gate.
            for project_dir in self.linked_worktree_projects(&root) {
                for (artifact_name, _) in ARTIFACT_RULES {
                    let artifact_dir = project_dir.join(artifact_name);
                    // No-follow, like the main walk: a symlinked artifact
                    // dir is never a candidate.
                    let is_real_dir = std::fs::symlink_metadata(&artifact_dir)
                        .map(|m| m.file_type().is_dir())
                        .unwrap_or(false);
                    if !is_real_dir {
                        continue;
                    }
                    if !seen.insert(artifact_dir.clone()) {
                        continue;
                    }
                    if let Some(detected) = self.artifact_in(&artifact_dir, use_cache) {
                        out.push(detected);
                    }
                }
            }
        }
        out
    }

    /// Post-filter emulating the old recency `filter_entry` prune: false
    /// when `entry` is a `.git` entry (any file type) or sits at/below a
    /// `.git` or `RECENCY_SKIP_DIRS` dir. The project dir itself (empty
    /// relative path) is always visible.
    fn recency_visible(project_dir: &Path, entry: &walkdir::DirEntry) -> bool {
        let Ok(rel) = entry.path().strip_prefix(project_dir) else {
            return false;
        };
        let mut comps = rel.components().peekable();
        while let Some(comp) = comps.next() {
            let name = comp.as_os_str().to_string_lossy();
            let is_last = comps.peek().is_none();
            if name == ".git" {
                return false;
            }
            // Ancestor components are always dirs (only dirs have
            // children); the entry itself prunes only when it is a dir —
            // a *file* named e.g. `target` was still yielded by the old
            // filter.
            if RECENCY_SKIP_DIRS.contains(&name.as_ref())
                && (!is_last || entry.file_type().is_dir())
            {
                return false;
            }
        }
        true
    }

    /// Newest source mtime in the project, from FILE mtimes only: directory
    /// mtimes are contaminated by artifact creation (creating node_modules
    /// updates the parent dir's mtime). Artifact trees and VCS internals are
    /// never descended into. Unknown mtimes count as recent (conservative).
    /// A `.git` FILE (a linked worktree's gitdir pointer) is not user
    /// activity either, so it is excluded like the `.git` directory.
    fn project_is_recent(&self, project_dir: &Path) -> bool {
        let now = now();
        // The old `filter_entry` also pruned the project dir itself when
        // its own name matched (a `.git`/skip-list dir as the walk root
        // yielded nothing): replicate the empty walk as conservative.
        if project_dir
            .file_name()
            .is_some_and(|n| n == ".git" || RECENCY_SKIP_DIRS.contains(&n.to_string_lossy().as_ref()))
        {
            return true;
        }
        // Via the shared walker seam; the old `filter_entry` prune (drop
        // `.git` entries of any type and never descend into
        // `RECENCY_SKIP_DIRS`) is emulated as a post-filter over the entry
        // Vec — an entry at or below a pruned dir is never consumed.
        let newest = crate::walker::walk_entries(project_dir, Some(self.max_depth))
            .into_iter()
            .filter(|e| Self::recency_visible(project_dir, e))
            .filter(|e| e.file_type().is_file())
            .filter_map(|e| e.metadata().ok())
            .filter_map(|m| m.modified().ok())
            .max();
        match newest {
            Some(mtime) => is_recent(mtime, now, self.recency_days),
            // Nothing measurable: treat as recent so nothing is deleted.
            None => true,
        }
    }

    /// The nearest `.git` entry at or above `dir` (a dir for checkouts, a
    /// file for linked-worktree gitdirs, any symlink — an unreadable or
    /// dangling entry counts as present: the gate then probes and fails
    /// closed on the error instead of passing blind).
    fn enclosing_git_dir(dir: &Path) -> Option<PathBuf> {
        let mut current = Some(dir);
        while let Some(d) = current {
            if std::fs::symlink_metadata(d.join(".git")).is_ok() {
                return Some(d.join(".git"));
            }
            current = d.parent();
        }
        None
    }

    /// The fail-closed git gate for one project dir. Returns `None` when the
    /// artifact may be deleted, `Some(reason)` when it must be skipped.
    ///
    /// Pass: no `.git` entry in the project dir or any ancestor (not a git
    /// checkout — the legacy mtime-only path decides, without touching the
    /// runner), or both `git status --porcelain` (empty) and `git worktree
    /// list --porcelain` succeeding. Skip: non-empty status (dirty worktree,
    /// with a `git status` pointer), or any `git` failure / non-zero exit /
    /// non-UTF-8 path (state UNKNOWN — never delete). The worktree-list
    /// probe must succeed too: it proves the worktree metadata the clean
    /// must leave intact is coherent.
    ///
    /// The ancestor walk matters for monorepo subpackages (e.g.
    /// `repo/packages/foo/`): the `.git` dir lives at the repo root, but
    /// a dirty checkout must still gate every artifact below it. Walking
    /// past the filesystem root is impossible, so the walk always ends.
    fn git_gate(&self, project_dir: &Path) -> Option<String> {
        Self::enclosing_git_dir(project_dir)?;
        let Some(dir) = project_dir.to_str() else {
            return Some(format!(
                "fail-closed: cannot verify git state of non-UTF-8 path {} — \
                 review `git status` there before cleaning",
                project_dir.display()
            ));
        };
        let gate_failed = |what: &str| {
            format!(
                "fail-closed: `git {what}` did not succeed for {} (unknown git state) — \
                 review `git status` there before cleaning",
                project_dir.display()
            )
        };
        match self
            .runner
            .run("git", &["-C", dir, "status", "--porcelain"])
        {
            Ok(output) if output.status.success() => {
                if !output.stdout.iter().all(|b| b.is_ascii_whitespace()) {
                    return Some(format!(
                        "dirty worktree: uncommitted changes in {} — \
                         review `git status` there before cleaning",
                        project_dir.display()
                    ));
                }
            }
            _ => return Some(gate_failed("status --porcelain")),
        }
        match self
            .runner
            .run("git", &["-C", dir, "worktree", "list", "--porcelain"])
        {
            Ok(output) if output.status.success() => None,
            _ => Some(gate_failed("worktree list --porcelain")),
        }
    }

    /// The shared clean body. `mode` is the deletion mode for the seam:
    /// `Global` reads the process-global mode; `Trash` / `Permanent` pin it
    /// so the seam outcome and the deletion agree. The reporter is threaded
    /// through to the delete ledger, which owns the per-entry contracts
    /// (progress, skip records, freed sums, CleanResult assembly).
    /// `selected` carries the Web UI item IDs: re-resolved against a fresh
    /// enumeration (never trusted as paths), so forged or stale IDs match
    /// nothing and delete nothing.
    fn clean_with_mode(
        &self,
        dry_run: bool,
        reporter: &dyn crate::progress::ProgressReporter,
        mode: crate::trash::TrashMode,
        selected: Option<&[String]>,
    ) -> Result<CleanResult> {
        // Caller-specific decisions stay here: the artifact walk and the
        // dry-run printing. There is no caller-side unsafe-path guard here:
        // the seam's scope tripwire refuses the same paths at deletion time,
        // and the ledger records the refusal as a skipped entry (prose
        // reason) and continues — the skip channel and the deleted-path
        // audit trail stay consistent with every other ledger user.
        let mut artifacts = self.detect_artifacts_inner(false);
        if let Some(ids) = selected {
            let keep: HashSet<&str> = ids.iter().map(String::as_str).collect();
            artifacts.retain(|a| keep.contains(artifact_id(&a.path).as_str()));
        }
        // The git gate partitions before the ledger: gated entries ride as
        // prose SkippedEntries, deletable ones ride the seam ledger.
        let mut gated: Vec<SkippedEntry> = Vec::new();
        let mut deletable: Vec<(PathBuf, u64)> = Vec::new();
        for artifact in artifacts {
            let project = artifact.path.parent().map(Path::to_path_buf);
            match project.as_deref().map(|p| self.git_gate(p)) {
                Some(Some(reason)) => gated.push(SkippedEntry {
                    path: artifact.path,
                    reason: SkipCause::Reason(reason),
                }),
                _ => deletable.push((artifact.path, artifact.size)),
            }
        }
        if dry_run {
            for (path, _) in &deletable {
                println!("[dry-run] would remove: {}", path.display());
            }
            for skip in &gated {
                println!(
                    "[dry-run] would skip: {} ({})",
                    skip.path.display(),
                    skip.reason
                );
            }
            let mut plan = crate::trash::planned_result(
                self.name(),
                &deletable,
                mode == crate::trash::TrashMode::Trash,
            );
            plan.skipped = gated.into_iter().map(SkippedEntry::into_planned).collect();
            return Ok(plan);
        }
        let mut result = crate::trash::delete_entries(
            self.name(),
            self.runner.as_ref(),
            reporter,
            mode,
            &deletable,
        );
        result.skipped.extend(gated);
        if result.skipped.iter().any(|s| !s.reason.is_planned())
            && !matches!(result.removal, crate::cleaner::Removal::Something)
        {
            // Nothing about a gated entry was verified removed: keep the
            // removal claim at Unknown instead of Nothing.
            result.removal = crate::cleaner::Removal::Unknown;
        }
        Ok(result)
    }
}

impl Cleaner for ProjectArtifactsCleaner {
    fn name(&self) -> &'static str {
        "project-artifacts"
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn crate::progress::ProgressReporter,
        opts: &crate::cleaner::CleanOptions,
    ) -> Result<CleanResult> {
        // Stricter wins: the global age filter tightens the recency window,
        // and the global size filter applies to each artifact dir
        // (node_modules/target/.build/.venv), not the whole project.
        let effective = ProjectArtifactsCleaner {
            roots: self.roots.clone(),
            max_depth: self.max_depth,
            recency_days: self
                .recency_days
                .max(opts.older_than_days.unwrap_or(self.recency_days)),
            larger_than_mb: opts.larger_than_mb,
            runner: self.runner.clone(),
            tmpdir: self.tmpdir.clone(),
        };
        // The pinned `opts.trash_mode` must reach the deletion seam so
        // `uses_trash` and the actual deletion can never disagree; `None`
        // keeps the resolved mode.
        let mode = opts.trash_mode;
        effective.clean_with_mode(dry_run, reporter, mode, opts.selected_items.as_deref())
    }

    fn detect(&self) -> ScanResult {
        let artifacts = self.detect_artifacts();
        if artifacts.is_empty() {
            return ScanResult::new(self.name(), ScanStatus::NotFound);
        }
        let total: u64 = artifacts.iter().map(|a| a.size).sum();
        ScanResult::new(self.name(), ScanStatus::Pruneable(total))
    }

    fn is_available(&self) -> bool {
        true
    }

    fn advisory(&self) -> Option<String> {
        // NOTE: the wording avoids naming the cache tool literally: the
        // config `exclude` tests assert an excluded tool's name appears
        // nowhere in scan output, and this note prints for every scan.
        // The ordered pair (`clean python-toolchain`) is the guidance.
        Some(
            "Covers linked worktrees (.worktrees) and stale $TMPDIR build dirs. \
             Dirty or unverifiable git checkouts are skipped — review `git status` before cleaning. \
             Scan figures are pre-gate estimates: clean re-checks every candidate and skips what it cannot verify. \
             Stale `.venv` dirs delete first; run `clean python-toolchain` for the ordered pair \
             afterwards — the cache prune only reclaims blobs once the referencing venvs are \
             gone, so prune-first leaves gigabytes behind."
                .to_string(),
        )
    }

    fn risk(&self) -> Risk {
        Risk::Manual
    }

    fn supports_item_selection(&self) -> bool {
        true
    }

    /// One item per detected artifact, keyed by the canonical opaque
    /// [`artifact_id`]. The `detail` carries the worktree membership note
    /// (linked-worktree build dirs read differently from main-checkout
    /// ones); the display path is a label only and is never trusted back
    /// as input — `clean` re-resolves IDs against a fresh enumeration.
    fn selectable_items(&self) -> Result<Vec<crate::cleaner::SelectableItem>> {
        let mut artifacts = self.detect_artifacts_inner(true);
        artifacts.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(artifacts
            .into_iter()
            .map(|a| crate::cleaner::SelectableItem {
                id: artifact_id(&a.path),
                label: a.path.display().to_string(),
                detail: a.worktree.then_some("linked worktree".to_string()),
                size_bytes: Some(a.size),
                default_selected: true,
                running: false,
                warning: None,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::SkipCause;

    fn write_file(dir: &Path, name: &str, bytes: usize) {
        std::fs::write(dir.join(name), vec![0u8; bytes]).unwrap();
    }

    fn make_old(path: &Path) {
        let status = std::process::Command::new("touch")
            .args(["-t", "202001010000"])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn manifest_lookup() {
        assert_eq!(manifest_for("node_modules"), Some("package.json"));
        assert_eq!(manifest_for("target"), Some("Cargo.toml"));
        assert_eq!(manifest_for(".build"), Some("Package.swift"));
        assert_eq!(
            manifest_for(".venv"),
            Some("pyvenv.cfg"),
            "a .venv is only a venv with its pyvenv.cfg marker"
        );
        assert_eq!(manifest_for("dist"), None, "dist is out of scope");
        assert_eq!(manifest_for("build"), None);
    }

    /// A stale project fixture with a `.venv`: old sources, a real
    /// `pyvenv.cfg` marker and sized venv contents.
    fn stale_venv_project(parent: &Path, name: &str) -> PathBuf {
        let project = parent.join(name);
        let venv = project.join(".venv");
        std::fs::create_dir_all(venv.join("lib/python3.12/site-packages")).unwrap();
        std::fs::write(
            venv.join("pyvenv.cfg"),
            "home = /usr/bin\nversion = \"3.12\"\n",
        )
        .unwrap();
        std::fs::write(
            venv.join("lib/python3.12/site-packages/mod.py"),
            vec![0u8; 4096],
        )
        .unwrap();
        std::fs::write(project.join("main.py"), b"print(1)").unwrap();
        make_old(&project.join("main.py"));
        project
    }

    #[test]
    fn detects_stale_venv_with_pyvenv_cfg() {
        let tmp = tempfile::TempDir::new().unwrap();
        stale_venv_project(tmp.path(), "old-py");

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let found = cleaner.detect_artifacts();
        assert_eq!(found.len(), 1, "the stale .venv must be detected");
        assert_eq!(found[0].path, tmp.path().join("old-py/.venv"));
        assert!(matches!(cleaner.detect().status, ScanStatus::Pruneable(_)));
    }

    #[test]
    fn venv_without_pyvenv_cfg_is_not_a_venv() {
        // Boundary pin: a `.venv` dir without the marker (a hand-made dir,
        // a partial download) is not evidence of a venv — never delete it.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("bare-py");
        std::fs::create_dir_all(project.join(".venv")).unwrap();
        std::fs::write(project.join(".venv/stray.bin"), vec![0u8; 4096]).unwrap();
        std::fs::write(project.join("main.py"), b"print(1)").unwrap();
        make_old(&project.join("main.py"));

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(
            cleaner.detect_artifacts().is_empty(),
            "a marker-less .venv must not be detected"
        );
    }

    #[test]
    fn symlinked_pyvenv_cfg_is_not_a_venv() {
        // The inside marker follows the same real-file rule as the
        // adjacent manifests: a symlinked pyvenv.cfg proves nothing.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = stale_venv_project(tmp.path(), "link-py");
        let outside = tmp.path().join("outside.cfg");
        std::fs::write(&outside, "home = /usr/bin\n").unwrap();
        std::fs::remove_file(project.join(".venv/pyvenv.cfg")).unwrap();
        std::os::unix::fs::symlink(&outside, project.join(".venv/pyvenv.cfg")).unwrap();

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(
            cleaner.detect_artifacts().is_empty(),
            "a symlinked pyvenv.cfg must not count"
        );
    }

    #[test]
    fn recent_project_keeps_its_venv() {
        // Fail-closed on the activity side: a project touched today keeps
        // its venv even with a valid marker (recreating it costs a full
        // `pip install`).
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("active-py");
        let venv = project.join(".venv");
        std::fs::create_dir_all(&venv).unwrap();
        std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        std::fs::write(venv.join("big.bin"), vec![0u8; 4096]).unwrap();
        std::fs::write(project.join("main.py"), b"print(1)").unwrap();

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(
            cleaner.detect_artifacts().is_empty(),
            "a recent project must keep its .venv"
        );
    }

    #[test]
    fn fresh_files_inside_venv_do_not_mark_the_project_recent() {
        // The recency walk never descends into `.venv` (pip installs are
        // machine activity, not the user touching the project): a project
        // whose only fresh files live inside the venv still counts as stale.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("old-py");
        let venv = project.join(".venv");
        std::fs::create_dir_all(&venv).unwrap();
        std::fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        std::fs::write(project.join("main.py"), b"print(1)").unwrap();
        make_old(&project.join("main.py"));
        // Fresh installs inside the venv, after the sources went stale.
        std::fs::write(venv.join("fresh-install.bin"), vec![0u8; 4096]).unwrap();

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert_eq!(
            cleaner.detect_artifacts().len(),
            1,
            "venv-internal freshness must not rescue the project"
        );
    }

    #[test]
    fn clean_removes_venv_but_keeps_sources() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = stale_venv_project(tmp.path(), "old-py");

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            !project.join(".venv").exists(),
            "the stale .venv must be removed"
        );
        assert!(
            project.join("main.py").exists(),
            "project sources must survive"
        );
        assert_eq!(cleaner.risk(), Risk::Manual);
    }

    #[test]
    fn is_recent_boundary_exactly_seven_days() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let exactly = now - Duration::from_secs(7 * 86_400);
        let older = now - Duration::from_secs(7 * 86_400 + 1);
        let fresher = now - Duration::from_secs(7 * 86_400 - 1);
        assert!(is_recent(exactly, now, 7), "exactly 7 days is recent");
        assert!(!is_recent(older, now, 7), "older than 7 days is stale");
        assert!(is_recent(fresher, now, 7));
    }

    #[test]
    fn detects_old_project_artifacts_with_manifest() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("old-app");
        std::fs::create_dir_all(project.join("node_modules/pkg")).unwrap();
        write_file(&project, "package.json", 100);
        write_file(&project.join("node_modules/pkg"), "lib.js", 4096);
        write_file(&project, "src.rs", 10);
        make_old(&project.join("src.rs"));
        make_old(&project.join("package.json"));

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let result = cleaner.detect();
        assert!(matches!(result.status, ScanStatus::Pruneable(_)));
        assert!(result.bytes_for_test() > 0);
        assert_eq!(cleaner.name(), "project-artifacts");
    }

    #[test]
    fn skips_projects_without_manifest() {
        let tmp = tempfile::TempDir::new().unwrap();
        let orphan = tmp.path().join("not-a-project");
        std::fs::create_dir_all(orphan.join("node_modules")).unwrap();
        write_file(&orphan.join("node_modules"), "x.js", 4096);
        // No package.json next to node_modules.

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(matches!(cleaner.detect().status, ScanStatus::NotFound));
    }

    #[test]
    fn skips_recent_projects() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("active-app");
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        write_file(&project, "package.json", 100);
        write_file(&project.join("node_modules"), "lib.js", 4096);
        // Fresh mtimes: updated 2 "days" ago is not testable without a clock,
        // but files created now are within any threshold.

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(matches!(cleaner.detect().status, ScanStatus::NotFound));
    }

    #[test]
    fn depth_limit_excludes_deeper_artifacts() {
        let tmp = tempfile::TempDir::new().unwrap();
        // node_modules 7 levels below the root: beyond the default depth 5.
        let deep = tmp.path().join("a/b/c/d/e/deep-app");
        std::fs::create_dir_all(deep.join("node_modules")).unwrap();
        write_file(&deep, "package.json", 100);
        write_file(&deep.join("node_modules"), "x.js", 4096);
        write_file(&deep, "src.rs", 10);
        make_old(&deep.join("package.json"));
        make_old(&deep.join("src.rs"));

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(matches!(cleaner.detect().status, ScanStatus::NotFound));

        let wider = ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_max_depth(10);
        assert!(matches!(wider.detect().status, ScanStatus::Pruneable(_)));
    }

    #[test]
    fn clean_dry_run_deletes_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("old-app");
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        write_file(&project, "package.json", 100);
        write_file(&project.join("node_modules"), "x.js", 4096);
        make_old(&project.join("package.json"));

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner
            .clean(true, &reporter, &crate::cleaner::CleanOptions::default())
            .unwrap();
        assert_eq!(
            result.bytes_freed,
            crate::format::dir_size(&project.join("node_modules"))
        );
        assert!(project.join("node_modules").exists());
    }

    #[test]
    fn risk_is_manual_and_not_auto_clean_allowed() {
        let cleaner =
            ProjectArtifactsCleaner::new(vec![PathBuf::from("/nonexistent")]).with_tmpdir(None);
        assert_eq!(cleaner.risk(), Risk::Manual);
        assert!(!cleaner.auto_clean_allowed());
        assert!(cleaner.is_available());
    }

    #[test]
    fn symlinked_manifest_is_not_a_manifest() {
        // A symlinked package.json is not a real manifest: the artifact dir
        // next to it must not be detected.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        std::fs::write(project.join("node_modules/stale.js"), b"code").unwrap();
        std::fs::write(project.join("package.json"), b"{}").unwrap();
        make_old(&project.join("package.json"));
        make_old(&project.join("node_modules"));
        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert_eq!(
            cleaner.detect_artifacts().len(),
            1,
            "a real manifest detects the artifact"
        );
        // Replace the manifest with a symlink to an outside file.
        let outside = tmp.path().join("outside.json");
        std::fs::write(&outside, b"{}").unwrap();
        std::fs::remove_file(project.join("package.json")).unwrap();
        std::os::unix::fs::symlink(&outside, project.join("package.json")).unwrap();
        assert_eq!(
            cleaner.detect_artifacts().len(),
            0,
            "a symlinked manifest must not count"
        );
    }

    #[test]
    fn clean_uses_fresh_sizes_not_the_cache() {
        // The deletion path must not ride on scan-cache freshness: a poisoned
        // cache entry claiming size 0 must not suppress the removal.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        std::fs::write(project.join("node_modules/stale.js"), b"code").unwrap();
        std::fs::write(project.join("package.json"), b"{}").unwrap();
        make_old(&project.join("package.json"));
        make_old(&project.join("node_modules"));
        // Poison the cache: the artifact dir claims size 0.
        let cache_path = tmp.path().join("cache.json");
        let mut cache = crate::scan_cache::ScanCache::default();
        cache.record(&project.join("node_modules"), 0);
        cache.save(&cache_path);
        crate::scan_cache::init(&cache_path);
        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            !project.join("node_modules").exists(),
            "the stale artifact must be removed even with a poisoned cache"
        );
        assert!(
            result.bytes_freed > 0,
            "freed must use the fresh size, not the cached 0"
        );
    }

    #[test]
    fn project_is_recent_walk_respects_max_depth() {
        // A source file deeper than max_depth is invisible to the recency
        // walk, which must conservatively count the project as recent.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("proj");
        let deep = project.join("a/b/c/d/e/f");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("old.rs"), b"code").unwrap();
        make_old(&deep.join("old.rs"));
        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(
            cleaner.project_is_recent(&project),
            "a source beyond max_depth counts as recent (conservative)"
        );
        // Within max_depth the file is seen and the project counts as old.
        let cleaner3 = ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_max_depth(4);
        std::fs::create_dir_all(project.join("a/b/c")).unwrap();
        std::fs::write(project.join("a/b/c/old.rs"), b"code").unwrap();
        make_old(&project.join("a/b/c/old.rs"));
        assert!(
            !cleaner3.project_is_recent(&project),
            "a source within max_depth makes the project old"
        );
    }

    #[test]
    fn clean_with_opts_applies_global_filters() {
        // The global age filter must tighten the recency window: a project
        // 10 days old is deletable under recency_days=7 but kept when the
        // policy demands older_than_days=30.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        std::fs::write(project.join("node_modules/stale.js"), b"code").unwrap();
        std::fs::write(project.join("package.json"), b"{}").unwrap();
        make_old(&project.join("package.json"));
        make_old(&project.join("node_modules"));
        // Newest source: 10 days old.
        let ten_days_ago = {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                - 10 * 86_400;
            let (y, mo, d, h, mi) = epoch_to_touch(secs);
            format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}")
        };
        std::fs::write(project.join("src.rs"), b"code").unwrap();
        let status = std::process::Command::new("touch")
            .args(["-t", &ten_days_ago])
            .arg(project.join("src.rs"))
            .status()
            .unwrap();
        assert!(status.success());

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let reporter = crate::progress::DeepSuppressReporter;
        let permanent = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        // Plain clean (recency_days=7): the project is deletable. The opts
        // pin Permanent: the deletion must land regardless of the sandbox's
        // TCC stance on the trash backend.
        cleaner.clean(false, &reporter, &permanent).unwrap();
        assert!(
            !project.join("node_modules").exists(),
            "recency_days=7 deletes a 10-day-old project"
        );
        // Rebuild and apply the stricter global filter.
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        std::fs::write(project.join("node_modules/stale.js"), b"code").unwrap();
        make_old(&project.join("node_modules"));
        std::fs::write(project.join("src.rs"), b"code").unwrap();
        let status = std::process::Command::new("touch")
            .args(["-t", &ten_days_ago])
            .arg(project.join("src.rs"))
            .status()
            .unwrap();
        assert!(status.success());
        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: Some(30),
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            project.join("node_modules").exists(),
            "the global older_than_days=30 must keep a 10-day-old project"
        );
    }

    #[test]
    fn sweep_30_keeps_10day_project_but_removes_40day_project() {
        // Pin: under a global older_than_days=30 sweep, a project whose
        // newest source is 10 days old is kept while a 40-day-old project
        // in the same root is removed.
        fn touch_days_ago(path: &Path, days: u64) {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                - days * 86_400;
            let (y, mo, d, h, mi) = epoch_to_touch(secs);
            let stamp = format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}");
            let status = std::process::Command::new("touch")
                .args(["-t", &stamp])
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success());
        }

        let tmp = tempfile::TempDir::new().unwrap();
        for (name, age_days) in [("fresh-proj", 10u64), ("stale-proj", 40u64)] {
            let proj = tmp.path().join(name);
            std::fs::create_dir_all(proj.join("node_modules")).unwrap();
            std::fs::write(proj.join("node_modules/stale.js"), b"code").unwrap();
            std::fs::write(proj.join("package.json"), b"{}").unwrap();
            std::fs::write(proj.join("src.rs"), b"code").unwrap();
            make_old(&proj.join("package.json"));
            make_old(&proj.join("node_modules"));
            touch_days_ago(&proj.join("src.rs"), age_days);
        }

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            older_than_days: Some(30),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            tmp.path().join("fresh-proj/node_modules").exists(),
            "a 10-day-old project must survive a sweep-30"
        );
        assert!(
            !tmp.path().join("stale-proj/node_modules").exists(),
            "a 40-day-old project must be removed by a sweep-30"
        );
    }

    // ── trash_mode pin contract ──

    /// An old one-artifact project under `tmp` plus its cleaner: the newest
    /// source file is the aged `package.json`, so the artifact is deletable.
    fn old_artifact_cleaner(tmp: &tempfile::TempDir) -> ProjectArtifactsCleaner {
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        std::fs::write(project.join("node_modules/stale.js"), b"code").unwrap();
        std::fs::write(project.join("package.json"), b"{}").unwrap();
        make_old(&project.join("package.json"));
        make_old(&project.join("node_modules"));
        ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None)
    }

    #[test]
    fn clean_with_opts_pinned_permanent_deletes_for_real() {
        // The CleanOptions.trash_mode pin contract: a pinned Permanent must
        // delete for real and claim no Trash.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = old_artifact_cleaner(&tmp);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            !tmp.path().join("proj/node_modules").exists(),
            "the pinned permanent mode must delete for real"
        );
        assert!(
            !result.uses_trash,
            "uses_trash must come from the pinned mode, not the global"
        );
    }

    #[test]
    fn clean_with_opts_pinned_trash_claims_trash() {
        // A pinned Trash must resolve the deletion seam to trash. The
        // global is pinned to permanent so only the pin can claim Trash.
        // The seam outcome is the one owner of the claim: a deleted outcome
        // claims Trash, a skipped one (the TCC-denied move in this sandbox)
        // does not — either way the assertion follows the seam truth.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = old_artifact_cleaner(&tmp);
        let opts = crate::cleaner::CleanOptions {
            all: true,
            include_manual: true,
            older_than_days: None,
            larger_than_mb: None,
            trash_mode: crate::trash::TrashMode::Trash,
            ..Default::default()
        };
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        let deletions_happened = result.skipped.is_empty();
        assert_eq!(
            result.uses_trash, deletions_happened,
            "uses_trash must come from the deletion outcomes' seam truth"
        );
    }

    #[test]
    fn clean_options_default_carries_trash() {
        // The CleanOptions default carries the concrete Trash mode (the
        // historical default). The seam outcome is the one owner of the
        // claim: a deleted outcome claims Trash, a skipped one (the
        // TCC-denied move in this sandbox) does not — either way the
        // assertion follows the seam truth.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = old_artifact_cleaner(&tmp);
        let opts = crate::cleaner::CleanOptions::default();
        let reporter = crate::progress::DeepSuppressReporter;
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        let deletions_happened = result.skipped.is_empty();
        assert_eq!(
            result.uses_trash, deletions_happened,
            "uses_trash must come from the deletion outcomes' seam truth"
        );
    }

    // ── C6 walker-migration parity golden ──

    #[test]
    fn walker_parity_nested_artifact_pruned_and_excluded_recency() {
        // Pins pre-migration output: a nested artifact inside a detected
        // tree is never separately listed (`skip_current_dir`), and a
        // fresh file inside `target/` never rescues the project
        // (`RECENCY_SKIP_DIRS` pruning). A naive seam swap without prune
        // emulation would report 2 artifacts here.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(project.join("node_modules/pkg/node_modules")).unwrap();
        std::fs::create_dir_all(project.join("target")).unwrap();
        std::fs::write(project.join("package.json"), b"{}").unwrap();
        std::fs::write(project.join("src.rs"), b"code").unwrap();
        std::fs::write(project.join("node_modules/lib.js"), vec![0u8; 4096]).unwrap();
        std::fs::write(project.join("node_modules/pkg/package.json"), b"{}").unwrap();
        std::fs::write(
            project.join("node_modules/pkg/node_modules/nested.js"),
            vec![0u8; 4096],
        )
        .unwrap();
        make_old(&project.join("package.json"));
        make_old(&project.join("src.rs"));
        make_old(&project.join("node_modules/pkg/package.json"));
        // Fresh build output: excluded from the recency walk.
        std::fs::write(project.join("target/fresh.bin"), vec![0u8; 4096]).unwrap();

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let found = cleaner.detect_artifacts();
        assert_eq!(
            found.len(),
            1,
            "only the outer artifact, never the nested one: {found:?}"
        );
        assert_eq!(found[0].path, project.join("node_modules"));
    }

    /// A reporter that records the progress calls, so the threading of the
    /// reporter from `clean` into the delete ledger is observable.
    struct RecordingReporter {
        inits: std::sync::Mutex<Vec<(String, usize)>>,
        ticks: std::sync::Mutex<Vec<(PathBuf, usize, u64)>>,
        finishes: std::sync::atomic::AtomicUsize,
    }

    impl Default for RecordingReporter {
        fn default() -> Self {
            Self {
                inits: std::sync::Mutex::new(Vec::new()),
                ticks: std::sync::Mutex::new(Vec::new()),
                finishes: std::sync::atomic::AtomicUsize::new(0),
            }
        }
    }

    impl crate::progress::ProgressReporter for RecordingReporter {
        fn show_spinner(&self) -> bool {
            false
        }
        fn progress_init(&self, label: &str, total: usize) {
            self.inits.lock().unwrap().push((label.to_string(), total));
        }
        fn progress_tick(&self, path: &Path, current: usize, size_bytes: u64) {
            self.ticks
                .lock()
                .unwrap()
                .push((path.to_path_buf(), current, size_bytes));
        }
        fn progress_finish(&self) {
            self.finishes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn clean_threads_the_reporter_into_the_ledger() {
        // progress_init carries the label and items.len() (PBI 68) and every
        // deletion ticks: the reporter is threaded from clean into
        // clean_with_mode through to delete_entries. Before the ledger
        // migration the reporter had no path into clean_with_mode, so the
        // progress tick was structurally absent for project-artifacts.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("old-app");
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        write_file(&project, "package.json", 100);
        write_file(&project.join("node_modules"), "x.js", 4096);
        make_old(&project.join("package.json"));
        make_old(&project.join("node_modules"));

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let reporter = RecordingReporter::default();
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        cleaner.clean(false, &reporter, &opts).unwrap();
        let inits = reporter.inits.lock().unwrap();
        assert_eq!(
            *inits,
            vec![("project-artifacts".to_string(), 1)],
            "progress_init runs once with the label and items.len()"
        );
        let ticks = reporter.ticks.lock().unwrap();
        assert_eq!(ticks.len(), 1, "one tick per deleted artifact: {ticks:?}");
        assert_eq!(ticks[0].0, project.join("node_modules"));
    }

    #[test]
    fn clean_records_an_unsafe_artifact_path_as_a_skipped_entry() {
        // The caller-side unsafe-path pre-check printed a bare warning and
        // recorded nothing, so the skip channel and the exit code could not
        // see the refusal. The seam's scope tripwire refuses the same path at
        // deletion time and the ledger records it as a skipped entry (prose
        // reason) — same as every other ledger user (generic.rs precedent).
        // A tempdir under /tmp never passes is_safe_delete_target (the
        // canonicalized path starts with /private/tmp), so the detected
        // artifact is refused by the seam, not deleted.
        let tmp = tempfile::TempDir::new_in("/tmp").unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        write_file(&project, "package.json", 100);
        write_file(&project.join("node_modules"), "x.js", 4096);
        make_old(&project.join("package.json"));
        make_old(&project.join("node_modules"));

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let reporter = crate::progress::DeepSuppressReporter;
        let opts = crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let result = cleaner.clean(false, &reporter, &opts).unwrap();
        assert!(
            project.join("node_modules").exists(),
            "an unsafe path must survive"
        );
        assert_eq!(result.bytes_freed, 0, "a refused path frees nothing");
        assert_eq!(
            result.skipped.len(),
            1,
            "the refusal must be recorded as a SkippedEntry: {:?}",
            result.skipped
        );
        assert_eq!(result.skipped[0].path, project.join("node_modules"));
        assert!(
            matches!(&result.skipped[0].reason, SkipCause::Reason(reason) if reason.contains("refusing to delete unsafe path")),
            "the seam refusal rides as prose: {:?}",
            result.skipped[0].reason
        );
        assert_eq!(
            result.exit_code(),
            1,
            "the refusal must surface through the exit code"
        );
    }

    // ── PBI 2026-12-06-01: worktree / TMPDIR detection + git gate ──

    /// A stale rust project (old sources, real manifest, sized target).
    fn stale_rust_project(parent: &Path, name: &str) -> PathBuf {
        let project = parent.join(name);
        std::fs::create_dir_all(project.join("target/debug")).unwrap();
        std::fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(project.join("src.rs"), b"fn main() {}").unwrap();
        std::fs::write(project.join("target/debug/app.bin"), vec![0u8; 4096]).unwrap();
        make_old(&project.join("Cargo.toml"));
        make_old(&project.join("src.rs"));
        make_old(&project.join("target"));
        project
    }

    #[test]
    fn artifact_id_is_stable_opaque_and_collision_free() {
        let a = PathBuf::from("/r/a/node_modules");
        let b = PathBuf::from("/r/b/node_modules");
        assert_eq!(artifact_id(&a), artifact_id(&a), "stable across calls");
        assert_ne!(
            artifact_id(&a),
            artifact_id(&b),
            "same-named artifacts in different parents must not collide"
        );
        for id in [artifact_id(&a), artifact_id(&b)] {
            assert!(id.starts_with("pa-"), "opaque prefix: {id}");
            assert!(
                !id.contains("..") && !id.contains('\0') && !id.contains('/'),
                "id must survive the web item validation: {id}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn artifact_id_distinguishes_non_utf8_paths() {
        // Lossy rendering collapses distinct non-UTF-8 bytes to U+FFFD:
        // hashing the raw bytes keeps the ids distinct.
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let a = PathBuf::from(OsString::from_vec(b"/r/a/\xff".to_vec()));
        let b = PathBuf::from(OsString::from_vec(b"/r/a/\xfe".to_vec()));
        assert_ne!(
            artifact_id(&a),
            artifact_id(&b),
            "non-UTF-8 paths must not share an id"
        );
    }

    #[test]
    fn tmpdir_root_containing_home_is_skipped() {
        // Pure hermeticity rule (no env involved): a TMPDIR root that
        // contains HOME means the harness pointed HOME at a tempdir, so the
        // shared TMPDIR walk would cross test boundaries.
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let fake = tmp.path().join("fake-tmp");
        assert!(
            ProjectArtifactsCleaner::tmpdir_contains_home(tmp.path(), &home),
            "the shared TMPDIR contains the harness HOME"
        );
        assert!(
            !ProjectArtifactsCleaner::tmpdir_contains_home(&fake, &home),
            "siblings do not contain each other"
        );
        assert!(
            !ProjectArtifactsCleaner::tmpdir_contains_home(
                Path::new("/var/folders/xx/T"),
                Path::new("/Users/someone")
            ),
            "a real HOME never lives under TMPDIR"
        );
    }

    #[test]
    fn detects_tmpdir_targets_only_when_configured() {
        let tmp = tempfile::TempDir::new().unwrap();
        let fake_tmp = tmp.path().join("fake-tmp");
        std::fs::create_dir_all(&fake_tmp).unwrap();
        let run = fake_tmp.join("opencode/aca2-runs/a");
        stale_rust_project(&fake_tmp.join("opencode/aca2-runs"), "a");
        assert!(run.join("target").is_dir());

        let pinned = ProjectArtifactsCleaner::new(vec![tmp.path().join("nothing-here")])
            .with_tmpdir(Some(fake_tmp.clone()));
        assert!(
            pinned
                .detect_artifacts()
                .iter()
                .any(|a| a.path == run.join("target")),
            "a pinned TMPDIR root must surface manifest-paired targets"
        );

        let off =
            ProjectArtifactsCleaner::new(vec![tmp.path().join("nothing-here")]).with_tmpdir(None);
        assert!(
            off.detect_artifacts().is_empty(),
            "a disabled TMPDIR must stay invisible"
        );
    }

    #[test]
    fn worktree_targets_require_manifest_pairs_like_all_others() {
        let tmp = tempfile::TempDir::new().unwrap();
        let wt = tmp.path().join("repo/.worktrees/w1");
        std::fs::create_dir_all(wt.join("target")).unwrap();
        std::fs::write(wt.join("target/blob.o"), b"code").unwrap();
        // No Cargo.toml next to the worktree target.
        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(
            cleaner.detect_artifacts().is_empty(),
            "a worktree target without a manifest must stay invisible"
        );
    }

    #[test]
    fn enumerates_worktree_targets_beyond_max_depth() {
        // repo at depth 3 pushes the worktree target to depth 6, past the
        // depth-4 budget of the flat walk: only the explicit worktree
        // enumeration finds it (`.worktrees` itself sits at depth 4).
        let tmp = tempfile::TempDir::new().unwrap();
        let wt = tmp.path().join("a/b/foo/.worktrees/w1");
        std::fs::create_dir_all(wt.join("target/debug")).unwrap();
        std::fs::write(wt.join("Cargo.toml"), "[package]\nname = \"w1\"\n").unwrap();
        std::fs::write(wt.join("src.rs"), b"fn main() {}").unwrap();
        std::fs::write(wt.join("target/debug/app.bin"), vec![0u8; 4096]).unwrap();
        make_old(&wt.join("Cargo.toml"));
        make_old(&wt.join("src.rs"));
        assert!(wt.join("target").is_dir());

        let cleaner = ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_max_depth(4);
        let found: Vec<_> = cleaner
            .detect_artifacts()
            .into_iter()
            .filter(|a| a.path == wt.join("target"))
            .collect();
        assert_eq!(
            found.len(),
            1,
            "the linked-worktree target must be enumerated past max_depth"
        );
        assert!(found[0].worktree, "the worktree flag must be set");
    }

    #[test]
    fn symlinked_worktree_children_are_never_enumerated() {
        // A symlinked `.worktrees/<name>` child would redirect detection
        // (and deletion) outside the scanned tree: the enumeration only
        // admits real directories, matching the main walk's no-follow
        // contract.
        let tmp = tempfile::TempDir::new().unwrap();
        let wt_parent = tmp.path().join("repo/.worktrees");
        std::fs::create_dir_all(&wt_parent).unwrap();
        // The link target lives outside every scan root: only the
        // `.worktrees` symlink points at it.
        let outside_root = tempfile::TempDir::new().unwrap();
        let outside = outside_root.path().join("w1");
        std::fs::create_dir_all(outside.join("target/debug")).unwrap();
        std::fs::write(outside.join("Cargo.toml"), "[package]\nname = \"w1\"\n").unwrap();
        std::fs::write(outside.join("src.rs"), b"fn main() {}").unwrap();
        std::fs::write(outside.join("target/debug/app.bin"), vec![0u8; 4096]).unwrap();
        make_old(&outside.join("Cargo.toml"));
        make_old(&outside.join("src.rs"));
        std::os::unix::fs::symlink(&outside, wt_parent.join("w1")).unwrap();

        let cleaner = ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_max_depth(4);
        let found: Vec<_> = cleaner
            .detect_artifacts()
            .into_iter()
            .filter(|a| a.path == outside.join("target"))
            .collect();
        assert!(
            found.is_empty(),
            "a symlinked worktree child must not be enumerated: {found:?}"
        );
    }

    #[test]
    fn flags_git_file_projects_as_worktree_artifacts() {
        // A linked worktree stored outside `.worktrees/` still carries a
        // `.git` FILE (vs a main checkout's `.git` directory).
        let tmp = tempfile::TempDir::new().unwrap();
        let project = stale_rust_project(tmp.path(), "w1-external");
        std::fs::write(project.join(".git"), "gitdir: /main/.git/worktrees/w1\n").unwrap();
        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let found: Vec<_> = cleaner
            .detect_artifacts()
            .into_iter()
            .filter(|a| a.path == project.join("target"))
            .collect();
        assert_eq!(found.len(), 1);
        assert!(
            found[0].worktree,
            "a `.git`-file project counts as a linked worktree"
        );
    }

    #[test]
    fn project_is_recent_ignores_a_fresh_git_file() {
        // A linked worktree's `.git` FILE is refreshed by git bookkeeping,
        // not by user activity: it must not keep the project recent.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = stale_rust_project(tmp.path(), "w1");
        std::fs::write(project.join(".git"), "gitdir: /main/.git/worktrees/w1\n").unwrap();
        // Fresh mtime on the pointer file (created just now).
        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(
            !cleaner.project_is_recent(&project),
            "a fresh `.git` file must not count as project activity"
        );
        assert!(
            cleaner
                .detect_artifacts()
                .iter()
                .any(|a| a.path == project.join("target")),
            "the stale worktree target must be detected"
        );
    }

    #[test]
    fn same_name_artifacts_do_not_collide() {
        let tmp = tempfile::TempDir::new().unwrap();
        stale_rust_project(tmp.path(), "one");
        std::fs::create_dir_all(tmp.path().join("two/target")).unwrap();
        let two = tmp.path().join("two");
        std::fs::write(two.join("Cargo.toml"), "[package]\nname=\"two\"\n").unwrap();
        std::fs::write(two.join("x.rs"), b"x").unwrap();
        std::fs::write(two.join("target/blob.o"), b"code").unwrap();
        make_old(&two.join("Cargo.toml"));
        make_old(&two.join("x.rs"));

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        let items = cleaner.selectable_items().unwrap();
        assert_eq!(items.len(), 2, "both same-named artifacts: {items:?}");
        assert_ne!(items[0].id, items[1].id, "IDs must not collide");
        assert!(
            items.iter().all(|i| i.detail.is_none()),
            "non-worktree items carry no worktree note: {items:?}"
        );
    }

    #[test]
    fn selectable_items_note_linked_worktrees() {
        let tmp = tempfile::TempDir::new().unwrap();
        stale_rust_project(tmp.path(), "main-app");
        let wt = tmp.path().join("main-app/.worktrees/w1");
        stale_rust_project(&tmp.path().join("main-app/.worktrees"), "w1");
        assert!(wt.join("target").is_dir());

        let cleaner =
            ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()]).with_tmpdir(None);
        assert!(cleaner.supports_item_selection());
        let items = cleaner.selectable_items().unwrap();
        let wt_item = items
            .iter()
            .find(|i| i.label.contains(".worktrees"))
            .expect("the worktree item must be listed");
        assert_eq!(
            wt_item.detail.as_deref(),
            Some("linked worktree"),
            "the machine-readable worktree note: {wt_item:?}"
        );
        assert_eq!(wt_item.id, artifact_id(&wt.join("target")));
        assert!(wt_item.default_selected);
    }

    // ── git-gate integration (MockRunner pins `git` outputs) ──

    fn gate_cleaner(
        tmp: &tempfile::TempDir,
        runner: crate::test_helpers::MockRunner,
    ) -> ProjectArtifactsCleaner {
        stale_rust_project(tmp.path(), "proj");
        ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_runner(Box::new(runner))
    }

    fn permanent_opts() -> crate::cleaner::CleanOptions {
        crate::cleaner::CleanOptions {
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        }
    }

    #[test]
    fn git_gate_passes_projects_without_a_git_checkout() {
        // No `.git` entry: the runner must never be consulted (a bare
        // MockRunner bails on any call), the mtime path decides alone.
        let tmp = tempfile::TempDir::new().unwrap();
        let cleaner = gate_cleaner(&tmp, crate::test_helpers::MockRunner::new());
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .unwrap();
        assert!(
            !tmp.path().join("proj/target").exists(),
            "a non-git project cleans without any git probe"
        );
        assert!(result.skipped.is_empty());
    }

    #[test]
    fn git_gate_skips_dirty_worktrees_fail_closed() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("proj/.git")).unwrap();
        let runner = crate::test_helpers::MockRunner::new().with_stdout("git", " M src.rs\n");
        let cleaner = gate_cleaner(&tmp, runner);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .unwrap();
        assert!(
            tmp.path().join("proj/target").exists(),
            "the dirty worktree target must survive"
        );
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.skipped[0].path, tmp.path().join("proj/target"));
        let reason = result.skipped[0].reason.to_string();
        assert!(
            reason.contains("dirty worktree") && reason.contains("git status"),
            "the skip names the reason and the `git status` pointer: {reason}"
        );
        assert_eq!(result.exit_code(), 1);
    }

    #[test]
    fn git_gate_covers_monorepo_subpackages_via_the_repo_root() {
        // The `.git` dir lives at the repo root, not beside the subpackage
        // manifest: a dirty monorepo must gate every artifact below it.
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("proj/.git")).unwrap();
        let foo = tmp.path().join("proj/packages/foo");
        std::fs::create_dir_all(foo.join("node_modules/pkg")).unwrap();
        std::fs::write(foo.join("package.json"), b"{}").unwrap();
        std::fs::write(foo.join("node_modules/pkg/lib.js"), vec![0u8; 4096]).unwrap();
        make_old(&foo.join("package.json"));
        make_old(&foo.join("node_modules"));
        let runner =
            crate::test_helpers::MockRunner::new().with_stdout("git", " M packages/foo/src.ts\n");
        let cleaner = ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_runner(Box::new(runner));
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .unwrap();
        assert!(
            foo.join("node_modules").exists(),
            "the dirty monorepo subpackage must survive"
        );
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.skipped[0].path, foo.join("node_modules"));
    }

    #[test]
    fn git_gate_skips_when_git_is_unknown() {
        // A failing `git` (missing binary, timeout) means unknown state:
        // never delete.
        for runner in [
            crate::test_helpers::MockRunner::new().with_failure("git"),
            crate::test_helpers::MockRunner::new().with_exit_code("git", 1 << 8),
        ] {
            let tmp = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(tmp.path().join("proj/.git")).unwrap();
            let cleaner = gate_cleaner(&tmp, runner);
            let result = cleaner
                .clean(
                    false,
                    &crate::progress::DeepSuppressReporter,
                    &permanent_opts(),
                )
                .unwrap();
            assert!(
                tmp.path().join("proj/target").exists(),
                "unknown git state must survive"
            );
            assert_eq!(result.skipped.len(), 1, "one fail-closed skip");
            assert!(
                result.skipped[0].reason.to_string().contains("fail-closed"),
                "the skip says fail-closed: {:?}",
                result.skipped[0].reason
            );
        }
    }

    #[test]
    fn git_gate_cleans_pristine_checkouts() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("proj/.git")).unwrap();
        let runner = crate::test_helpers::MockRunner::new()
            .with_stdout("git", "")
            .with_success("chflags");
        let cleaner = gate_cleaner(&tmp, runner);
        let result = cleaner
            .clean(
                false,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .unwrap();
        assert!(
            !tmp.path().join("proj/target").exists(),
            "a pristine checkout cleans"
        );
        assert!(result.skipped.is_empty());
        assert!(result.bytes_freed > 0);
    }

    #[test]
    fn git_gate_dry_run_marks_gate_skips_as_planned() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("proj/.git")).unwrap();
        let runner = crate::test_helpers::MockRunner::new().with_stdout("git", " M src.rs\n");
        let cleaner = gate_cleaner(&tmp, runner);
        let result = cleaner
            .clean(
                true,
                &crate::progress::DeepSuppressReporter,
                &permanent_opts(),
            )
            .unwrap();
        assert!(
            tmp.path().join("proj/target").exists(),
            "dry-run deletes nothing"
        );
        assert_eq!(result.skipped.len(), 1);
        assert!(
            result.skipped[0].reason.is_planned(),
            "a dry-run gate skip is a prediction, not a failure: {:?}",
            result.skipped[0].reason
        );
        assert_eq!(result.exit_code(), 0, "predictions never fail the run");
    }

    #[test]
    fn clean_selected_items_reresolve_ids_and_ignore_forgeries() {
        let tmp = tempfile::TempDir::new().unwrap();
        stale_rust_project(tmp.path(), "one");
        stale_rust_project(tmp.path(), "two");
        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_runner(Box::new(runner));

        let items = cleaner.selectable_items().unwrap();
        assert_eq!(items.len(), 2);
        let one_id = items
            .iter()
            .find(|i| i.label.ends_with("one/target"))
            .unwrap()
            .id
            .clone();

        // Selecting one ID deletes exactly that artifact (re-resolved, never
        // trusted as a path).
        let mut opts = permanent_opts();
        opts.selected_items = Some(vec![one_id.clone()]);
        let result = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert!(result.bytes_freed > 0, "the selection frees the entry");
        assert!(
            !tmp.path().join("one/target").exists(),
            "the selected artifact is deleted"
        );
        assert!(
            tmp.path().join("two/target").exists(),
            "the unselected artifact survives"
        );

        // A forged ID matches nothing and deletes nothing.
        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_runner(Box::new(runner));
        let mut opts = permanent_opts();
        opts.selected_items = Some(vec!["pa-0000000000000000".to_string()]);
        let result = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert!(tmp.path().join("two/target").exists());

        // An empty selection deletes nothing.
        let runner = crate::test_helpers::MockRunner::new().with_success("chflags");
        let cleaner = ProjectArtifactsCleaner::new(vec![tmp.path().to_path_buf()])
            .with_tmpdir(None)
            .with_runner(Box::new(runner));
        let mut opts = permanent_opts();
        opts.selected_items = Some(vec![]);
        let result = cleaner
            .clean(false, &crate::progress::DeepSuppressReporter, &opts)
            .unwrap();
        assert_eq!(result.bytes_freed, 0);
        assert!(tmp.path().join("two/target").exists());
    }

    /// Formats seconds since epoch as a `touch -t` stamp (YYYYMMDDHHMM).
    fn epoch_to_touch(secs: u64) -> (u64, u64, u64, u64, u64) {
        let days = secs / 86_400;
        let rem = secs % 86_400;
        let (h, mi) = (rem / 3600, (rem % 3600) / 60);
        // Civil-from-days (Howard Hinnant's algorithm).
        let z = days as i64 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        (y as u64, m as u64, d as u64, h, mi)
    }
}
