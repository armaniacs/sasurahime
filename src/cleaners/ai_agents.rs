//! `ai-agents` cleaner: AI coding agent leftovers, driven by the agent
//! table below. The table carries five rows today — Claude Code under
//! `~/.claude` (PBI 2026-12-02-01), OpenCode, Codex CLI and Gemini CLI
//! (PBI 2026-12-02-02), plus Kilo (PBI 2026-12-06-04).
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
//! Everything else under an agent root (settings, credentials, skills,
//! plugins, hooks, file-history, ide, statsig, ...) is outside the
//! allowlist and fail-closed rejected: the allowlist below is the
//! definition of deletable, not a blocklist. Symlinks are refused at every
//! component (the `app_support::resolve_allowed` pattern); deletions ride
//! the shared seam (`crate::trash::delete_entries`), so scope checks,
//! `uchg` handling and the skip/fatal classification stay in
//! `trash.rs`/`safety.rs`.
//!
//! The agent dimension (PBI 2026-12-03-02): every candidate id is
//! `<agent-id>/<root-relative path>` (`claude/shell-snapshots/old.sh`),
//! so two agents with same-named subdirectories can never collide in the
//! selection seam. Adding an agent is one [`AGENTS`] row — root, display
//! name and allowlist shapes — plus nothing else (the classification,
//! the not-installed gates and the config lookup are shared).

use crate::cleaner::{
    running_state_for, CleanOptions, CleanResult, Cleaner, PerCleanerFilters, ProcessName,
    RunningState, ScanResult, ScanStatus, SelectableItem, SkipCause, SkippedEntry,
};
use crate::cleaners::age::is_older_than;
use crate::command::CommandRunner;
use crate::format::{dir_size, format_bytes};
use crate::progress::ProgressReporter;
use anyhow::Result;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

const NAME: &str = "ai-agents";

/// Default retention for both candidate families: entries strictly older
/// than this many days. Overridable with `[cleaner.ai-agents]
/// older_than_days` (the per-cleaner filter mechanism).
pub const DEFAULT_KEEP_DAYS: u32 = 30;

// ── the agent table ──

/// The per-agent allowlist shapes: the names a relative path under the
/// agent's root may take to become a deletion candidate. Pure string
/// matching — no filesystem access — and the whole definition of
/// deletable: a path matching no shape is refused before the filesystem
/// is consulted (fail-closed, never a blocklist).
#[derive(Debug, Clone, Copy)]
pub struct AgentShapes {
    /// Cache directories removed wholesale once their newest content is
    /// older than keep_days. Claude Code regenerates all of them
    /// automatically.
    pub cache_dirs: &'static [&'static str],
    /// Directories whose *files* are individually aged candidates, each
    /// with the only file prefix that directory admits (`None` = any name
    /// not starting with `.`). `~100KB` shell snapshots and
    /// `.claude.json.backup.*` files accumulate per run.
    pub aged_file_dirs: &'static [(&'static str, Option<&'static str>)],
    /// The session recording tree: `<projects_dir>/<encoded>/<stem>.jsonl`
    /// plus, when present, the same-named `<stem>/` sibling directory.
    pub projects_dir: &'static str,
    /// The session file suffix.
    pub session_suffix: &'static str,
}

/// Claude Code's layout under `~/.claude` (PBI 2026-12-02-01).
pub const CLAUDE_SHAPES: AgentShapes = AgentShapes {
    cache_dirs: &["cache", "paste-cache", "telemetry"],
    aged_file_dirs: &[
        ("shell-snapshots", None),
        ("backups", Some(".claude.json.backup.")),
    ],
    projects_dir: "projects",
    session_suffix: ".jsonl",
};

/// OpenCode's layout under `~/.local/share/opencode` (PBI 2026-12-02-02,
/// field-surveyed 2026-12-04). Only the three deposition directories are
/// allowlisted — hash-named accumulations the tool regenerates on demand:
///
/// - `shell/` and `tool-output/`: one `<hash>/` directory per shell
///   session / tool call.
/// - `snapshot/`: `snapshot/<hash>/<hash>/` two-level restore points
///   (the recursive [`newest_mtime`] judges the whole subtree, so the
///   second hash level needs no special shape).
///
/// Everything else in the surveyed root is protected and matches no shape:
/// `opencode.db` (+`-wal`/`-shm`, the single SQLite store — never partially
/// deleted), `worktree/` (live working trees), `storage/` (migration
/// markers), `project/` (config), `bin/` (the binary) and
/// `auth.json`/`account.json` (credentials). `logs/` is owned by the
/// `logs` cleaner (`log.rs` lists it as a builtin target), so it must
/// never appear here — that would double-count one path in two targets.
/// `~/.cache/opencode/` is out of scope entirely: its `bin/`/`npm/`/
/// `packages/` content is plugin/runtime substance with no safely
/// removable cache candidate (docs carry the manual guidance).
pub const OPENCODE_SHAPES: AgentShapes = AgentShapes {
    cache_dirs: &["shell", "tool-output", "snapshot"],
    aged_file_dirs: &[],
    // No session candidates in this PBI (the conversation-recording shape
    // is ledgered for a later PBI): a name that cannot collide with
    // OpenCode's real layout keeps the session scan fail-closed —
    // `scan_sessions` finds no such directory and yields nothing.
    projects_dir: "__unused__",
    session_suffix: ".jsonl",
};

/// Codex CLI's layout under `~/.codex` (PBI 2026-12-02-02). Only `log/`
/// is allowlisted. The tool was **not installed** on the survey machine
/// (2026-12-04), so this allowlist is a design-time hypothesis, not a
/// surveyed fact — re-verify it against a real installation before
/// widening it. `sessions/` (the conversation recordings) is deliberately
/// out of scope (ledgered for a later PBI), and `auth.json`/`config.toml`
/// are protected: they match no shape.
pub const CODEX_SHAPES: AgentShapes = AgentShapes {
    cache_dirs: &["log"],
    aged_file_dirs: &[],
    // No session candidates in this PBI (see OPENCODE_SHAPES).
    projects_dir: "__unused__",
    session_suffix: ".jsonl",
};

/// Gemini CLI's layout under `~/.gemini` (PBI 2026-12-02-02). `tmp/`
/// holds the per-session `<hash>/` scratch directories the tool
/// regenerates. The tool's state beyond `tmp/` was only thinly populated
/// on the survey machine (2026-12-04), so re-verify the allowlist against
/// a real installation before widening it. `settings.json`,
/// `oauth_creds.json`, `google_accounts.json`, `state.json`, `user_id`,
/// `installation_id`, `GEMINI.md`, `antigravity*/`, `config/` and
/// `sandbox/` are protected: they match no shape.
pub const GEMINI_SHAPES: AgentShapes = AgentShapes {
    cache_dirs: &["tmp"],
    aged_file_dirs: &[],
    // No session candidates in this PBI (see OPENCODE_SHAPES).
    projects_dir: "__unused__",
    session_suffix: ".jsonl",
};

/// Kilo's layout under `~/.local/share/kilo` (PBI 2026-12-06-04,
/// field-surveyed: `indexing` 1.2G + `snapshot` 342M + `log` 35M beside
/// `kilo.db` 1.7G). Only `indexing/` and `snapshot/` are allowlisted —
/// regenerable derived data the tool rebuilds on demand. `log/` is owned
/// by the `logs` cleaner (`log.rs` lists it as a builtin target), so it
/// must never appear here — that would double-count one path in two
/// targets (the OPENCODE_SHAPES precedent). `kilo.db` (the conversation
/// store), `storage/` (workspace state) and `auth.json` (credentials) are
/// protected: they match no shape.
pub const KILO_SHAPES: AgentShapes = AgentShapes {
    cache_dirs: &["indexing", "snapshot"],
    aged_file_dirs: &[],
    // No session candidates (see OPENCODE_SHAPES).
    projects_dir: "__unused__",
    session_suffix: ".jsonl",
};

/// Kilo's liveness probe (PBI 2026-12-06-04): the `kilo` server binary,
/// the same name the `zed-agents` kilo row vets. `Running` and `Unknown`
/// (pgrep missing / spawn failure) both hold every kilo candidate — the
/// cleaner never kills a live agent to delete its caches. This is the
/// quit-vs-skip strategy split the PBI pins: app-support quits a running
/// app and relaunches it, ai-agents skips instead (never a kill-to-delete).
pub const KILO_PROCESSES: &[ProcessName<'static>] = &[ProcessName::Exact("kilo")];

/// One row of the agent table: a single AI coding agent whose leftovers
/// this cleaner may remove. Root, display name and allowlist shapes ride
/// the row (the `AppSupportTarget` pattern), so a second agent is one
/// more row and one shapes value — never a copy block.
#[derive(Debug, Clone, Copy)]
pub struct AgentTarget {
    /// Stable agent id and candidate-id prefix: every candidate id this
    /// row emits is `<id>/<root-relative path>`, which is what keeps two
    /// agents with same-named subdirectories from colliding in the
    /// selection seam.
    pub id: &'static str,
    /// Human-facing agent name (documentation today; the Web UI labels
    /// remain cleaner-level until a multi-row release says otherwise).
    pub display: &'static str,
    /// The single directory under HOME the agent owns, e.g. `.claude`.
    /// Candidates are resolved from this root and the fail-closed gate
    /// re-walks every component.
    pub root: &'static str,
    /// The allowlist shapes under `root`.
    pub shapes: &'static AgentShapes,
}

/// The agent table. One row per agent, walked everywhere (scan, detect,
/// clean, selectable items); a row whose root does not exist under HOME
/// is the not-installed case and is skipped silently. Row order is also
/// the primary-target order for detect's verbose path (the first
/// installed row's root is shown).
pub const AGENTS: &[AgentTarget] = &[
    AgentTarget {
        id: "claude",
        display: "Claude Code",
        root: ".claude",
        shapes: &CLAUDE_SHAPES,
    },
    AgentTarget {
        id: "opencode",
        display: "OpenCode",
        root: ".local/share/opencode",
        shapes: &OPENCODE_SHAPES,
    },
    AgentTarget {
        id: "codex",
        display: "Codex CLI",
        root: ".codex",
        shapes: &CODEX_SHAPES,
    },
    AgentTarget {
        id: "gemini",
        display: "Gemini CLI",
        root: ".gemini",
        shapes: &GEMINI_SHAPES,
    },
    AgentTarget {
        id: "kilo",
        display: "Kilo",
        root: ".local/share/kilo",
        shapes: &KILO_SHAPES,
    },
];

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
            GuardError::OutsideBase => "path resolves outside the agent root",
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

fn classify_rel(rel: &Path, shapes: &AgentShapes) -> Option<AllowedKind> {
    let comps: Vec<&str> = rel
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?;
    match comps.as_slice() {
        [dir] if shapes.cache_dirs.contains(dir) => Some(AllowedKind::CacheDir),
        [dir, file] if shapes.aged_file_dirs.iter().any(|(name, _)| name == dir) => {
            let (_, prefix) = shapes
                .aged_file_dirs
                .iter()
                .find(|(name, _)| name == dir)
                .unwrap();
            match prefix {
                // backup snapshots are dotfiles by design: the prefix rule
                // is the only name gate here
                Some(prefix) => file.starts_with(prefix).then_some(AllowedKind::BackupFile),
                None => (!file.starts_with('.')).then_some(AllowedKind::AgedFile),
            }
        }
        [proj, _encoded, file]
            if *proj == shapes.projects_dir
                && file.ends_with(shapes.session_suffix)
                && !file.starts_with('.') =>
        {
            Some(AllowedKind::SessionJsonl)
        }
        _ => None,
    }
}

/// The only way to obtain a deletable path under an agent root. `rel`
/// must match that agent's allowlist shapes (`classify_rel`) and no
/// component below the root may be a symlink.
///
/// Mirrors `app_support::resolve_allowed`: this gate keeps its own
/// per-component walk (the leaf-type allowance differs: this gate must
/// also admit files), and the seam's HOME-anchored checks run behind it
/// for every deletion, so the two inspections are a harmless fail-closed
/// double gate, not drift.
pub fn resolve_allowed(
    agent: &AgentTarget,
    root: &Path,
    rel: &Path,
) -> Result<PathBuf, GuardError> {
    if rel.as_os_str().is_empty() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(GuardError::NotAllowed);
    }
    let Some(kind) = classify_rel(rel, agent.shapes) else {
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

/// Resolves one of the fixed allowlist *directory* names (a wholesale
/// cache dir or an aged-file dir from the agent's shapes). The bare name
/// is not an allowlisted deletion shape on purpose — only aged *entries*
/// inside the file dirs are candidates — so the listing resolver trusts
/// the compile-time name and keeps the filesystem checks: every component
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
//
// The strict `>` judgment is owned by `crate::cleaners::age` (shared with
// the log and generic cleaners, imported above). The app-support cleaner's
// day-granular `>=` gate is an intentionally different contract and stays
// in app_support.rs — never unify them.

/// The newest mtime within `path` (recursive, symlinks never followed:
/// `symlink_metadata` only). Content-decisive: a directory contributes its
/// own mtime only when the subtree below it holds no file at all (the
/// moment it was emptied), so a cache directory whose *files* are stale
/// stays a candidate even when a freshly created subdirectory sits beside
/// them. None when the path vanished mid-walk.
///
/// Not the `app_support::newest_mtime` twin, despite the shared name: the
/// app-support version is deliberately shallow (one `read_dir` level and
/// the directory's own mtime always included) because a leftover app
/// directory is judged by its top-level shape, while a wholesale cache
/// directory must be judged by its whole subtree. The two share a name,
/// not a contract — do not unify them (round-12 audit, C4).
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
    /// Selectable-item id: `<agent-id>/projects/<encoded>/<uuid>`.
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
    /// Selectable-item id: `<agent-id>/<allowlisted relative path>`.
    pub id: String,
    pub path: PathBuf,
    pub size: u64,
}

/// The selectable-item id for a root-relative candidate path: the
/// agent-prefixed form every id-consuming surface (scan, selectable
/// items, clean_selected) agrees on.
fn prefixed_id(agent: &AgentTarget, rel: &Path) -> String {
    format!("{}/{}", agent.id, rel.to_string_lossy())
}

/// Whether a candidate id belongs to the kilo row — the only row with a
/// liveness hold. Opaque ids only (B10): the `kilo/` prefix the scan
/// itself emits, never a filesystem path.
fn is_kilo_id(id: &str) -> bool {
    id.starts_with("kilo/")
}

/// The hold reason for kilo candidates while the probe is not Stopped
/// (Running or Unknown, both fail-closed skips).
fn kilo_hold_reason(state: RunningState) -> String {
    match state {
        RunningState::Running => "kilo は実行中です（スキップされます）".to_string(),
        _ => "kilo の稼働確認ができませんでした（pgrep失敗：安全のためスキップします）".to_string(),
    }
}

/// Scans `<agent root>/projects/<encoded>/` for aged `<uuid>.jsonl`
/// session recordings. Every candidate is re-resolved through the
/// fail-closed gate, so a symlinked `projects/`, a symlinked encoded dir
/// or a symlinked leaf silently drops out instead of becoming a deletion
/// candidate.
pub fn scan_sessions(
    agent: &AgentTarget,
    root: &Path,
    now: SystemTime,
    keep_days: u32,
) -> Vec<SessionCandidate> {
    // Rows without a session shape use "__unused__" as the projects dir
    // (see OPENCODE_SHAPES): without this guard a literal directory of
    // that name holding an aged jsonl would become a deletion candidate.
    if agent.shapes.projects_dir == "__unused__" {
        return vec![];
    };
    let projects = root.join(agent.shapes.projects_dir);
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
            if !name.ends_with(agent.shapes.session_suffix) || name.starts_with('.') {
                continue;
            }
            let rel = Path::new(agent.shapes.projects_dir)
                .join(&encoded_name)
                .join(&name);
            let Ok(jsonl) = resolve_allowed(agent, root, &rel) else {
                continue;
            };
            let Some(mtime) = fs::metadata(&jsonl).ok().and_then(|m| m.modified().ok()) else {
                continue;
            };
            if !is_older_than(mtime, now, keep_days) {
                continue;
            }
            let uuid = name
                .trim_end_matches(agent.shapes.session_suffix)
                .to_string();
            let sibling_rel = Path::new(agent.shapes.projects_dir)
                .join(&encoded_name)
                .join(&uuid);
            // symlink_metadata never follows a link: a symlinked sibling is
            // excluded from the candidate (fail-closed), the jsonl still is one.
            let sibling_dir = fs::symlink_metadata(root.join(&sibling_rel))
                .ok()
                .filter(|m| m.is_dir())
                .map(|_| root.join(&sibling_rel));
            let size = dir_size(&jsonl) + sibling_dir.as_deref().map(dir_size).unwrap_or(0);
            out.push(SessionCandidate {
                id: prefixed_id(agent, &sibling_rel),
                uuid,
                jsonl,
                sibling_dir,
                size,
            });
        }
    }
    out
}

/// Scans the cache candidates: the wholesale cache directories and the
/// individually aged files inside the aged-file dirs, all from the
/// agent's shapes. Every candidate is re-resolved through the fail-closed
/// gate.
pub fn scan_caches(
    agent: &AgentTarget,
    root: &Path,
    now: SystemTime,
    keep_days: u32,
) -> Vec<CacheCandidate> {
    let mut out = Vec::new();
    for name in agent.shapes.cache_dirs {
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
            id: prefixed_id(agent, Path::new(name)),
            size: dir_size(&path),
            path,
        });
    }
    for (dir_name, _) in agent.shapes.aged_file_dirs {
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
            if classify_rel(&rel, agent.shapes).is_none() {
                continue;
            }
            let Ok(path) = resolve_allowed(agent, root, &rel) else {
                continue;
            };
            let Some(mtime) = fs::metadata(&path).ok().and_then(|m| m.modified().ok()) else {
                continue;
            };
            if !is_older_than(mtime, now, keep_days) {
                continue;
            }
            out.push(CacheCandidate {
                id: prefixed_id(agent, &rel),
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
    /// The agent table this cleaner walks: [`AGENTS`] in production. The
    /// field exists so tests can register a second, never-installed row
    /// and pin the not-installed skip path (PBI 2026-12-03-02).
    agents: &'static [AgentTarget],
}

impl AiAgentsCleaner {
    pub fn new(home: &Path, runner: Box<dyn CommandRunner>) -> Self {
        Self {
            home: home.to_path_buf(),
            runner,
            keep_days: DEFAULT_KEEP_DAYS,
            agents: AGENTS,
        }
    }

    /// Swaps the agent table (test-only): the two-row pin rides this.
    #[cfg(test)]
    fn with_agents(mut self, agents: &'static [AgentTarget]) -> Self {
        self.agents = agents;
        self
    }

    /// Applies the per-cleaner config filter `[cleaner.ai-agents]
    /// older_than_days`. The chosen configuration mechanism (reported for
    /// the docs task): the existing `PerCleanerFilters` machinery, not a
    /// new `[ai_agents]` section. The key is cleaner-level and covers
    /// every row of the agent table — one keep_days for all installed
    /// agents; per-agent keys are the follow-up PBI's call
    /// (2026-12-02-02), not this seam's.
    pub fn with_config(mut self, config: &crate::config::Config) -> Self {
        if let Some(days) = config.per_cleaner.get(NAME).and_then(|p| p.older_than_days) {
            self.keep_days = days;
        }
        self
    }

    /// The per-agent not-installed gate: a row whose root does not exist
    /// under HOME contributes nothing anywhere (detect reports the cleaner
    /// NotFound only when no row is installed; clean and item listing skip
    /// the row silently — never an error).
    fn available(&self) -> impl Iterator<Item = &AgentTarget> + '_ {
        self.agents
            .iter()
            .filter(move |agent| self.home.join(agent.root).exists())
    }

    fn agent_root(&self, agent: &AgentTarget) -> PathBuf {
        self.home.join(agent.root)
    }

    /// The stricter of the cleaner's own keep_days and the run's global
    /// `older_than_days` (the `CleanOptions` combination contract).
    fn effective_keep_days(&self, opts: &CleanOptions) -> u32 {
        self.keep_days.max(opts.older_than_days.unwrap_or(0))
    }

    /// The kilo liveness probe, fresh on every call
    /// (measure-at-delete-time). Only `Stopped` releases kilo candidates;
    /// `Running` and `Unknown` both hold them (fail-closed). Gated on the
    /// kilo root existing, so a non-installed kilo costs no probe — callers
    /// without a kilo tree never see a pgrep call.
    fn kilo_state(&self) -> RunningState {
        let installed = self
            .agents
            .iter()
            .any(|a| a.id == "kilo" && self.home.join(a.root).exists());
        if !installed {
            return RunningState::Stopped;
        }
        running_state_for(KILO_PROCESSES, self.runner.as_ref())
    }

    /// Scans every installed agent row; a not-installed row contributes
    /// nothing (its scan finds no allowlisted candidates).
    fn scan_all(
        &self,
        now: SystemTime,
        keep_days: u32,
    ) -> (Vec<SessionCandidate>, Vec<CacheCandidate>) {
        let mut sessions = Vec::new();
        let mut caches = Vec::new();
        for agent in self.available() {
            let root = self.agent_root(agent);
            sessions.extend(scan_sessions(agent, &root, now, keep_days));
            caches.extend(scan_caches(agent, &root, now, keep_days));
        }
        (sessions, caches)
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
    /// can match (fail-closed against forged ids, including forged
    /// agent-prefixed ids), `dry_run` sums without touching anything.
    /// Kilo candidates selected while the kilo probe is held (Running or
    /// Unknown) become skips with the hold reason — never deletions.
    fn clean_selected(
        &self,
        ids: &[String],
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        mode: crate::trash::TrashMode,
        keep_days: u32,
    ) -> Result<CleanResult> {
        if ids.is_empty() || self.available().next().is_none() {
            return Ok(CleanResult::empty(NAME));
        }
        let (sessions, caches) = self.scan_all(SystemTime::now(), keep_days);
        let kilo_state = self.kilo_state();
        let kilo_held = !kilo_state.is_proven_stopped();
        let mut selected: Vec<DeleteUnit> = Vec::new();
        let mut held: Vec<PathBuf> = Vec::new();
        for c in &caches {
            if ids.contains(&c.id) {
                if kilo_held && is_kilo_id(&c.id) {
                    held.push(c.path.clone());
                } else {
                    selected.push(cache_unit(c));
                }
            }
        }
        for s in &sessions {
            if ids.contains(&s.id) {
                if kilo_held && is_kilo_id(&s.id) {
                    held.push(s.jsonl.clone());
                } else {
                    selected.push(session_unit(s));
                }
            }
        }
        if selected.is_empty() && held.is_empty() {
            return Ok(CleanResult::empty(NAME));
        }
        if dry_run {
            let bytes_freed = selected.iter().map(|u| u.size()).sum();
            let mut result =
                CleanResult::freed(NAME, bytes_freed, mode == crate::trash::TrashMode::Trash);
            result.skipped = held
                .into_iter()
                .map(|path| SkippedEntry {
                    path,
                    reason: SkipCause::Planned(kilo_hold_reason(kilo_state)),
                })
                .collect();
            return Ok(result);
        }
        if selected.is_empty() {
            let mut result = CleanResult::empty(NAME);
            result.skipped = held
                .into_iter()
                .map(|path| SkippedEntry {
                    path,
                    reason: SkipCause::Reason(kilo_hold_reason(kilo_state)),
                })
                .collect();
            return Ok(result);
        }
        let mut result = self.delete_units(&selected, reporter, mode);
        result
            .skipped
            .extend(held.into_iter().map(|path| SkippedEntry {
                path,
                reason: SkipCause::Reason(kilo_hold_reason(kilo_state)),
            }));
        Ok(result)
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
        if self.available().next().is_none() {
            return Ok(CleanResult::empty(NAME));
        }
        let (sessions, caches) = self.scan_all(SystemTime::now(), keep_days);
        if sessions.is_empty() && caches.is_empty() {
            println!("[{NAME}] nothing to clean");
            return Ok(CleanResult::empty(NAME));
        }
        let kilo_state = self.kilo_state();
        let kilo_held = !kilo_state.is_proven_stopped();
        // The hold is reported before the TTY gate: a non-interactive run
        // still names the held row and its reason (the running-skip
        // display the PBI demands), then takes the standard remedy skip.
        if kilo_held && caches.iter().any(|c| is_kilo_id(&c.id)) {
            println!(
                "[{NAME}] {} (partial candidates held)",
                kilo_hold_reason(kilo_state)
            );
        }
        if dry_run {
            println!(
                "[{NAME}] dry-run: {} sessions, {} cache entries",
                sessions.len(),
                caches.len()
            );
            let mut planned_items: Vec<(std::path::PathBuf, u64)> = Vec::new();
            let mut planned_skips: Vec<SkippedEntry> = Vec::new();
            for s in &sessions {
                if kilo_held && is_kilo_id(&s.id) {
                    println!("  would skip (kilo hold): {}", s.jsonl.display());
                    planned_skips.push(SkippedEntry {
                        path: s.jsonl.clone(),
                        reason: SkipCause::Planned(kilo_hold_reason(kilo_state)),
                    });
                    continue;
                }
                println!("  would remove: {} (session)", s.jsonl.display());
                planned_items.push((s.jsonl.clone(), dir_size(&s.jsonl)));
                if let Some(d) = &s.sibling_dir {
                    println!("  would remove: {} (session)", d.display());
                    planned_items.push((d.clone(), dir_size(d)));
                }
            }
            for c in &caches {
                if kilo_held && is_kilo_id(&c.id) {
                    println!("  would skip (kilo hold): {}", c.path.display());
                    planned_skips.push(SkippedEntry {
                        path: c.path.clone(),
                        reason: SkipCause::Planned(kilo_hold_reason(kilo_state)),
                    });
                    continue;
                }
                println!("  would remove: {} (cache)", c.path.display());
                planned_items.push((c.path.clone(), dir_size(&c.path)));
            }
            let mut result = crate::trash::planned_result(
                NAME,
                &planned_items,
                mode == crate::trash::TrashMode::Trash,
            );
            result.skipped = planned_skips;
            return Ok(result);
        }
        let mut labels = Vec::new();
        let mut defaults = Vec::new();
        let mut units = Vec::new();
        let mut unit_is_held = Vec::new();
        for c in &caches {
            let held = kilo_held && is_kilo_id(&c.id);
            labels.push(if held {
                format!(
                    "{:<52} {:>10}  キャッシュ(実行中のためスキップされます)",
                    c.id,
                    format_bytes(c.size)
                )
            } else {
                format!(
                    "{:<52} {:>10}  キャッシュ(既定で選択)",
                    c.id,
                    format_bytes(c.size)
                )
            });
            defaults.push(!held);
            units.push(cache_unit(c));
            unit_is_held.push(held);
        }
        for s in &sessions {
            let held = kilo_held && is_kilo_id(&s.id);
            labels.push(if held {
                format!(
                    "{:<52} {:>10}  セッション記録(実行中のためスキップされます)",
                    s.id,
                    format_bytes(s.size)
                )
            } else {
                format!("{:<52} {:>10}  セッション記録", s.id, format_bytes(s.size))
            });
            defaults.push(false);
            units.push(session_unit(s));
            unit_is_held.push(held);
        }
        let Some(picked) =
            crate::prompt::multi_select_or_skip(NAME, reporter, None, &labels, &defaults)?
        else {
            return Ok(CleanResult::empty(NAME));
        };
        if picked.is_empty() {
            return Ok(CleanResult::empty(NAME));
        }
        let mut result = CleanResult::empty(NAME);
        let deletable: Vec<DeleteUnit> = picked
            .iter()
            .filter(|i| !unit_is_held[**i])
            .map(|i| units[*i].clone())
            .collect();
        let held_paths: Vec<PathBuf> = picked
            .iter()
            .filter(|i| unit_is_held[**i])
            .map(|i| {
                units[*i]
                    .items
                    .first()
                    .map(|(p, _)| p.clone())
                    .unwrap_or_default()
            })
            .collect();
        if !deletable.is_empty() {
            result = self.delete_units(&deletable, reporter, mode);
        }
        result
            .skipped
            .extend(held_paths.into_iter().map(|path| SkippedEntry {
                path,
                reason: SkipCause::Reason(kilo_hold_reason(kilo_state)),
            }));
        println!("[{NAME}] total freed: {}", format_bytes(result.bytes_freed));
        Ok(result)
    }
}

impl Cleaner for AiAgentsCleaner {
    fn name(&self) -> &'static str {
        NAME
    }

    /// Read-only sum of both candidate families under the cleaner's own
    /// keep_days: 1 byte of candidates is Pruneable, no agent row's root
    /// existing is NotFound, candidates zero is Clean.
    fn detect(&self) -> ScanResult {
        // The not-installed gate is per agent row; NotFound only when no
        // row's root exists under HOME.
        let Some(primary) = self.available().next() else {
            return ScanResult::new(NAME, ScanStatus::NotFound);
        };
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
            // The first installed row's root: the table order makes Claude
            // the primary target whenever it is installed. Several roots
            // cannot be one path (the LogCleaner multi-target precedent),
            // so the first row stays the primary target.
            r = r.with_target(self.agent_root(primary).to_string_lossy().to_string());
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
    /// auto-candidates) and session items not (selection only). Kilo
    /// candidates selected while the kilo probe is held carry
    /// `running: true` with the hold warning (fail-closed, the zed-agents
    /// shape) — the clean path turns them into skips, never deletions.
    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        if self.available().next().is_none() {
            return Ok(vec![]);
        }
        let kilo_state = self.kilo_state();
        let kilo_held = !kilo_state.is_proven_stopped();
        let (sessions, caches) = self.scan_all(SystemTime::now(), self.keep_days);
        let mut items = Vec::new();
        for c in caches {
            let held = kilo_held && is_kilo_id(&c.id);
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
                default_selected: !held,
                running: held,
                warning: held.then(|| kilo_hold_reason(kilo_state)),
            });
        }
        for s in sessions {
            // Sessions are never preselected, but the hold still reports:
            // the first future row that pairs sessions with liveness must
            // not silently misreport them as safe (kilo's row emits none
            // today, so this only fires when that changes).
            let held = kilo_held && is_kilo_id(&s.id);
            items.push(SelectableItem {
                detail: Some(s.id.clone()),
                id: s.id.clone(),
                label: s.uuid,
                size_bytes: Some(s.size),
                default_selected: false,
                running: held,
                warning: held.then(|| kilo_hold_reason(kilo_state)),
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
    use crate::cleaners::age::SECONDS_PER_DAY;
    use crate::progress::DeepSuppressReporter;
    use crate::test_helpers::{set_mtime, write_aged_file};
    use std::io::IsTerminal;
    use std::time::Duration;
    use tempfile::TempDir;

    const ENC: &str = "-Users-yaar-Documents-proj";
    const UUID: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";

    // The allowlist names live in the table row's shapes now; these
    // aliases keep every fixture string below pointing at the table —
    // the single owner of the names — instead of a module constant.
    const PROJECTS_DIR: &str = CLAUDE_SHAPES.projects_dir;
    const SESSION_SUFFIX: &str = CLAUDE_SHAPES.session_suffix;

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
                resolve_allowed(&AGENTS[0], &root, Path::new(rel)),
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
                resolve_allowed(&AGENTS[0], &root, Path::new(rel)),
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
            resolve_allowed(&AGENTS[0], &root, Path::new("cache")),
            Ok(root.join("cache"))
        );
        assert_eq!(
            resolve_allowed(&AGENTS[0], &root, Path::new("shell-snapshots/snap-1.sh")),
            Ok(snap)
        );
        assert_eq!(
            resolve_allowed(
                &AGENTS[0],
                &root,
                Path::new("backups/.claude.json.backup.20261201")
            ),
            Ok(bak)
        );
        assert_eq!(
            resolve_allowed(&AGENTS[0], &root, Path::new(&rel_jsonl)),
            Ok(jsonl)
        );
    }

    #[test]
    fn backups_non_backup_files_are_rejected() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "backups/other.json", 8);
        assert_eq!(
            resolve_allowed(&AGENTS[0], &root, Path::new("backups/other.json")),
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
                &AGENTS[0],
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
                &AGENTS[0],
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
            resolve_allowed(&AGENTS[0], &root, Path::new("cache")),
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
            resolve_allowed(&AGENTS[0], &root, Path::new("shell-snapshots/snap.sh")),
            Err(GuardError::Symlink)
        );
    }

    #[test]
    fn resolve_rejects_file_where_cache_dir_expected() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "cache", 8);
        assert_eq!(
            resolve_allowed(&AGENTS[0], &root, Path::new("cache")),
            Err(GuardError::NotDirectory)
        );
    }

    #[test]
    fn resolve_rejects_dir_where_file_expected() {
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        put(&root, "shell-snapshots/snap.sh/data", 8);
        assert_eq!(
            resolve_allowed(&AGENTS[0], &root, Path::new("shell-snapshots/snap.sh")),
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

        let ids: Vec<String> = scan_sessions(&AGENTS[0], &root, now, 30)
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert!(
            ids.contains(&format!("claude/{PROJECTS_DIR}/{ENC}/older")),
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

        let ids: Vec<String> = scan_caches(&AGENTS[0], &root, now, 30)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert!(
            ids.contains(&"claude/shell-snapshots/older.sh".to_string()),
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

        let sessions = scan_sessions(&AGENTS[0], &root, SystemTime::now(), 30);
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        let s = &sessions[0];
        assert_eq!(s.id, format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}"));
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

        let sessions = scan_sessions(&AGENTS[0], &root, SystemTime::now(), 30);
        assert!(sessions.is_empty(), "{sessions:?}");
    }

    #[test]
    fn scan_sessions_ignores_the_no_session_placeholder_dir() {
        // Rows without a session shape point `projects_dir` at
        // "__unused__" (deliberate dead name): even a literal directory of
        // that name holding an aged jsonl must never become a candidate.
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".local/share/kilo");
        assert_eq!(AGENTS[4].id, "kilo", "the kilo row under test");
        let encoded = root.join("__unused__").join("ab12cd34");
        std::fs::create_dir_all(&encoded).unwrap();
        std::fs::write(
            encoded.join("9f8e7d6c-5b4a-3c2d-1e0f-fedcba987654.jsonl"),
            b"{}",
        )
        .unwrap();
        let sessions = scan_sessions(&AGENTS[4], &root, SystemTime::now(), 30);
        assert!(sessions.is_empty(), "{sessions:?}");
    }

    #[test]
    fn is_kilo_id_matches_only_the_kilo_prefix() {
        // The discriminator the sessions-held computation rides on: opaque
        // ids only, never filesystem paths.
        assert!(is_kilo_id("kilo/indexing"));
        assert!(is_kilo_id("kilo/snapshot"));
        assert!(!is_kilo_id("claude/projects/x/y.jsonl"));
        assert!(!is_kilo_id("kilo"));
        assert!(!is_kilo_id("/home/u/.local/share/kilo/indexing"));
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

        let sessions = scan_sessions(&AGENTS[0], &root, SystemTime::now(), 30);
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

        let caches = scan_caches(&AGENTS[0], &root, SystemTime::now(), 30);
        let mut ids: Vec<&str> = caches.iter().map(|c| c.id.as_str()).collect();
        ids.sort();
        assert_eq!(
            ids,
            vec![
                "claude/backups/.claude.json.backup.20261101",
                "claude/cache",
                "claude/paste-cache",
                "claude/shell-snapshots/old.sh",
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
        let caches = scan_caches(&AGENTS[0], &root, SystemTime::now(), 30);
        assert_eq!(caches.len(), 1, "{caches:?}");
        assert_eq!(caches[0].id, "claude/cache");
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
        assert_eq!(
            r.bytes_freed,
            crate::format::dir_size(&jsonl) + crate::format::dir_size(&snap)
        );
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
        let id = format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}");
        let opts = CleanOptions {
            selected_items: Some(vec![id, "claude/shell-snapshots/snap.sh".into()]),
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
        let session_id = format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}");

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
            selected_items: Some(vec!["claude/cache".into()]),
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
        // id (a non-candidate path, a traversal, an agent-prefixed
        // non-candidate, the jsonl-with-suffix spelling the scan never
        // emits) deletes nothing.
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        put(&root, "settings.json", 64);
        let cl = cleaner(&tmp);
        for forged in [
            "settings.json",
            "../settings.json",
            "projects",
            "",
            "claude/settings.json",
            "claude/../settings.json",
            &format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}{SESSION_SUFFIX}"),
        ] {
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
        let id = format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}");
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
            selected_items: Some(vec!["claude/shell-snapshots/snap.sh".into()]),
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
        let id = format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}");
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
            .find(|i| i.id == "claude/shell-snapshots/snap.sh")
            .expect("the aged snapshot is an item");
        assert!(snap.default_selected, "cache candidates are pre-selected");
        assert_eq!(
            snap.size_bytes,
            Some(dir_size(&root.join("shell-snapshots/snap.sh")))
        );
        assert!(!snap.running);

        let session = items
            .iter()
            .find(|i| i.id == format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}"))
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

    // ── the agent table seam (PBI 2026-12-03-02) ──

    /// A two-row table: the production Claude row plus a dummy row whose
    /// root must never exist under a test HOME (nor on a real machine).
    /// Registering it is the "テーブルの 2 行目" BDD scenario of the seam
    /// PBI.
    const TWO_ROWS: &[AgentTarget] = &[
        AgentTarget {
            id: "claude",
            display: "Claude Code",
            root: ".claude",
            shapes: &CLAUDE_SHAPES,
        },
        AgentTarget {
            id: "dummy",
            display: "Not installed dummy",
            root: ".sasurahime-dummy-agent",
            shapes: &CLAUDE_SHAPES,
        },
    ];

    #[test]
    fn candidate_ids_carry_the_agent_prefix() {
        // The id contract of the seam: every candidate id is
        // `<agent-id>/<root-relative path>`. This is the externally
        // visible change the refactor allows, pinned here so the scan,
        // selectable_items and clean_selected surfaces cannot disagree.
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        session_fixture(&root, 40);
        put_aged(&root, "shell-snapshots/old.sh", 40, 1024);
        put_aged(&root, "cache/x.json", 40, 64);

        let sessions = scan_sessions(&AGENTS[0], &root, SystemTime::now(), 30);
        assert_eq!(
            sessions[0].id,
            format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}"),
            "session ids are agent-prefixed"
        );
        let mut caches: Vec<String> = scan_caches(&AGENTS[0], &root, SystemTime::now(), 30)
            .into_iter()
            .map(|c| c.id)
            .collect();
        caches.sort();
        assert_eq!(
            caches,
            vec!["claude/cache", "claude/shell-snapshots/old.sh"],
            "cache ids are agent-prefixed"
        );
    }

    #[test]
    fn selectable_item_ids_round_trip_through_clean_selected() {
        // scan 出力・selectable_items・clean_selected の整合 pin: every id
        // selectable_items emits is accepted by clean_selected (dry run
        // sums it), every id carries the agent prefix, and deleting for
        // real through the same ids removes exactly those units.
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);
        let cl = cleaner(&tmp);
        let items = cl.selectable_items().unwrap();
        assert!(
            items.iter().all(|i| i.id.starts_with("claude/")),
            "every selectable id is agent-prefixed: {:?}",
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>()
        );
        let opts = CleanOptions {
            selected_items: Some(items.iter().map(|i| i.id.clone()).collect()),
            ..Default::default()
        };
        let r = cl.clean(true, &DeepSuppressReporter, &opts).unwrap();
        assert_eq!(
            r.bytes_freed,
            dir_size(&jsonl) + dir_size(&snap),
            "the ids emitted by selectable_items are the ids clean_selected accepts"
        );
        assert!(jsonl.exists() && snap.exists(), "dry run deletes nothing");
    }

    #[test]
    fn second_table_row_missing_root_is_skipped_silently() {
        // BDD scenario 2: a second table row whose root does not exist
        // (the not-installed case) is skipped without an error and without
        // changing the Claude row's detect/items/clean behavior.
        let tmp = TempDir::new().unwrap();
        let root = claude(&tmp);
        let jsonl = session_fixture(&root, 40);
        let snap = put_aged(&root, "shell-snapshots/snap.sh", 40, 1024);

        let one = cleaner(&tmp);
        let two = cleaner(&tmp).with_agents(TWO_ROWS);

        // detect: the dummy row changes neither status nor bytes.
        let a = one.detect();
        let b = two.detect();
        assert!(matches!(b.status, ScanStatus::Pruneable(_)), "{b:?}");
        assert_eq!(a.bytes_for_test(), b.bytes_for_test());

        // selectable items: identical id sets with the dummy row present.
        let mut ia: Vec<String> = one
            .selectable_items()
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        let mut ib: Vec<String> = two
            .selectable_items()
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        ia.sort();
        ib.sort();
        assert_eq!(ia, ib, "the not-installed row emits no items");
        assert!(!ib.iter().any(|id| id.contains("dummy")));

        // clean: the Claude row's ids still select and delete exactly
        // their units with the dummy row registered.
        let opts = CleanOptions {
            selected_items: Some(vec![
                format!("claude/{PROJECTS_DIR}/{ENC}/{UUID}"),
                "claude/shell-snapshots/snap.sh".into(),
            ]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = two.clean(false, &DeepSuppressReporter, &opts).unwrap();
        assert!(r.skipped.is_empty(), "{:?}", r.skipped);
        assert!(r.bytes_freed > 0);
        assert!(!jsonl.exists() && !snap.exists());
    }

    // ── the 2026-12-02-02 rows: OpenCode / Codex CLI / Gemini CLI ──────

    /// A three-row table with only the new agents: the `with_agents` seam
    /// keeps these unit tests independent of the production table's row
    /// set and order (the TWO_ROWS pattern above).
    const NEW_ROWS: &[AgentTarget] = &[
        AgentTarget {
            id: "opencode",
            display: "OpenCode",
            root: ".local/share/opencode",
            shapes: &OPENCODE_SHAPES,
        },
        AgentTarget {
            id: "codex",
            display: "Codex CLI",
            root: ".codex",
            shapes: &CODEX_SHAPES,
        },
        AgentTarget {
            id: "gemini",
            display: "Gemini CLI",
            root: ".gemini",
            shapes: &GEMINI_SHAPES,
        },
    ];

    fn agent_row(id: &str) -> &'static AgentTarget {
        AGENTS
            .iter()
            .find(|a| a.id == id)
            .expect("the agent row must exist in the table")
    }

    #[test]
    fn agents_table_carries_the_five_rows() {
        // The table is the SSOT for ids/roots/display names; pin its
        // content so an accidental row edit surfaces here first.
        let ids: Vec<&str> = AGENTS.iter().map(|a| a.id).collect();
        assert_eq!(ids, vec!["claude", "opencode", "codex", "gemini", "kilo"]);
        let opencode = agent_row("opencode");
        assert_eq!(opencode.display, "OpenCode");
        assert_eq!(opencode.root, ".local/share/opencode");
        let codex = agent_row("codex");
        assert_eq!(codex.display, "Codex CLI");
        assert_eq!(codex.root, ".codex");
        let gemini = agent_row("gemini");
        assert_eq!(gemini.display, "Gemini CLI");
        assert_eq!(gemini.root, ".gemini");
        let kilo = agent_row("kilo");
        assert_eq!(kilo.display, "Kilo");
        assert_eq!(kilo.root, ".local/share/kilo");
    }

    #[test]
    fn new_rows_reject_protected_paths_fail_closed() {
        // The surveyed protected content of each root, written as real
        // files: the gate must refuse every one of them *by shape* (the
        // allowlist is the definition of deletable — never a blocklist).
        // This doubles as proof the AgentShapes structure is untouched:
        // the refusals ride the unchanged classify_rel.
        let tmp = TempDir::new().unwrap();
        let cases: &[(&str, &Path, &[&str])] = &[
            (
                "opencode",
                &tmp.path().join(".local/share/opencode"),
                &[
                    "opencode.db",
                    "opencode.db-wal",
                    "opencode.db-shm",
                    "auth.json",
                    "account.json",
                    "log/run.log",
                    "logs/run.log",
                    "worktree/d563dc/tree.file",
                    "storage/migration",
                    "project/config.json",
                    "bin/opencode",
                    // cache dirs are wholesale-only shapes: a file or a
                    // deeper level inside one is never a candidate
                    "shell/snap.json",
                    "snapshot/a/b/payload",
                ],
            ),
            (
                "codex",
                &tmp.path().join(".codex"),
                &[
                    "auth.json",
                    "config.toml",
                    "sessions/conv.jsonl",
                    "log/2026/run.log",
                ],
            ),
            (
                "gemini",
                &tmp.path().join(".gemini"),
                &[
                    "settings.json",
                    "oauth_creds.json",
                    "google_accounts.json",
                    "state.json",
                    "user_id",
                    "installation_id",
                    "GEMINI.md",
                    "antigravity/a",
                    "config/settings",
                    "sandbox/s",
                    "tmp/a/b",
                ],
            ),
        ];
        for (id, root, rels) in cases {
            fs::create_dir_all(root).unwrap();
            for rel in *rels {
                put(root, rel, 8);
                assert_eq!(
                    resolve_allowed(agent_row(id), root, Path::new(rel)),
                    Err(GuardError::NotAllowed),
                    "agent {id}: protected {rel} must never be a candidate"
                );
            }
        }
    }

    #[test]
    fn new_rows_allow_only_their_own_cache_dir_names() {
        // Each agent's cache dirs resolve as wholesale-dir shapes, and the
        // same bare name is NOT a shape for a different agent (per-row
        // allowlists, never a shared one).
        let tmp = TempDir::new().unwrap();
        let oc = tmp.path().join(".local/share/opencode");
        let cx = tmp.path().join(".codex");
        let gm = tmp.path().join(".gemini");
        fs::create_dir_all(oc.join("shell")).unwrap();
        fs::create_dir_all(cx.join("log")).unwrap();
        fs::create_dir_all(gm.join("tmp")).unwrap();
        assert_eq!(
            resolve_allowed(agent_row("opencode"), &oc, Path::new("shell")),
            Ok(oc.join("shell"))
        );
        assert_eq!(
            resolve_allowed(agent_row("codex"), &cx, Path::new("log")),
            Ok(cx.join("log"))
        );
        assert_eq!(
            resolve_allowed(agent_row("gemini"), &gm, Path::new("tmp")),
            Ok(gm.join("tmp"))
        );
        // cross-agent names are refused by shape before the filesystem
        assert_eq!(
            resolve_allowed(agent_row("opencode"), &oc, Path::new("tmp")),
            Err(GuardError::NotAllowed)
        );
        assert_eq!(
            resolve_allowed(agent_row("codex"), &cx, Path::new("shell")),
            Err(GuardError::NotAllowed)
        );
        assert_eq!(
            resolve_allowed(agent_row("gemini"), &gm, Path::new("log")),
            Err(GuardError::NotAllowed)
        );
    }

    #[test]
    fn opencode_snapshot_two_level_dir_is_judged_recursively_and_strictly() {
        // The age gate reuses newest_mtime (recursive) + age::is_older_than
        // (strict >): no per-agent age logic exists or may appear. The
        // snapshot's two hash levels are judged from the inner file's
        // mtime alone — the freshly created dir mtimes are ignored because
        // the subtree below each holds files.
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        let now = SystemTime::now();
        let inner = root.join("snapshot/abc123/abc123def/payload.bin");
        fs::create_dir_all(inner.parent().unwrap()).unwrap();
        fs::write(&inner, b"x").unwrap();

        set_mtime(&inner, now - Duration::from_secs(30 * SECONDS_PER_DAY));
        assert!(
            scan_caches(agent_row("opencode"), &root, now, 30).is_empty(),
            "exactly keep_days old is NOT a candidate (strict >)"
        );

        set_mtime(&inner, now - Duration::from_secs(30 * SECONDS_PER_DAY + 1));
        let caches = scan_caches(agent_row("opencode"), &root, now, 30);
        assert_eq!(caches.len(), 1, "{caches:?}");
        assert_eq!(caches[0].id, "opencode/snapshot");
        assert_eq!(caches[0].path, root.join("snapshot"));
    }

    #[test]
    fn gemini_tmp_boundary_is_strictly_older() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".gemini");
        let now = SystemTime::now();
        let inner = root.join("tmp/abc123/session.json");
        fs::create_dir_all(inner.parent().unwrap()).unwrap();
        fs::write(&inner, b"x").unwrap();

        set_mtime(&inner, now - Duration::from_secs(30 * SECONDS_PER_DAY));
        assert!(
            scan_caches(agent_row("gemini"), &root, now, 30).is_empty(),
            "exactly keep_days old is NOT a candidate (strict >)"
        );

        set_mtime(&inner, now - Duration::from_secs(30 * SECONDS_PER_DAY + 1));
        let caches = scan_caches(agent_row("gemini"), &root, now, 30);
        assert_eq!(caches.len(), 1, "{caches:?}");
        assert_eq!(caches[0].id, "gemini/tmp");
    }

    #[test]
    fn opencode_log_dir_is_never_a_cache_candidate() {
        // Structural double-count guard: the logs cleaner owns
        // `~/.local/share/opencode/logs` (log.rs builtin target); the
        // opencode row's cache_dirs must not cover it — aged log content
        // yields no ai-agents candidate at all.
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join(".local/share/opencode");
        let log = put_aged(&root, "logs/run-2026.log", 40, 1024);
        put_aged(&root, "log/run.log", 40, 1024);

        let caches = scan_caches(agent_row("opencode"), &root, SystemTime::now(), 30);
        assert!(caches.is_empty(), "{caches:?}");
        assert!(log.exists(), "the unit scan never deletes anything");
    }

    #[test]
    fn with_agents_three_new_rows_yield_exactly_their_five_ids() {
        // The seam test: a table of exactly the new rows (no Claude row)
        // scans all three roots and emits precisely the five cache ids —
        // prefixed, sorted, and accepted by clean_selected.
        let tmp = TempDir::new().unwrap();
        let home = tmp.path();
        let oc_root = home.join(".local/share/opencode");
        put_aged(&oc_root, "shell/def456/snap.json", 40, 1024);
        put_aged(&oc_root, "tool-output/tool_1/out.txt", 40, 1024);
        put_aged(&oc_root, "snapshot/abc123/abc123def/payload.bin", 40, 1024);
        put_aged(&home.join(".codex"), "log/agent.log", 40, 1024);
        put_aged(&home.join(".gemini"), "tmp/abc123/session.json", 40, 1024);

        let cl = cleaner(&tmp).with_agents(NEW_ROWS);
        assert!(matches!(cl.detect().status, ScanStatus::Pruneable(_)));
        let mut ids: Vec<String> = cl
            .selectable_items()
            .unwrap()
            .into_iter()
            .map(|i| i.id)
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            vec![
                "codex/log",
                "gemini/tmp",
                "opencode/shell",
                "opencode/snapshot",
                "opencode/tool-output",
            ],
            "the five cache ids are agent-prefixed and nothing else"
        );

        // A selected deletion may cross agents: picking codex/log and
        // gemini/tmp deletes exactly those units and nothing else.
        let cl = cleaner(&tmp).with_agents(NEW_ROWS);
        let opts = CleanOptions {
            selected_items: Some(vec!["codex/log".into(), "gemini/tmp".into()]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
        assert!(r.skipped.is_empty(), "{:?}", r.skipped);
        assert!(r.bytes_freed > 0);
        assert!(!home.join(".codex/log").exists());
        assert!(!home.join(".gemini/tmp").exists());
        assert!(oc_root.join("shell").exists(), "unselected units survive");
    }

    #[test]
    fn with_agents_codex_only_row_without_root_is_not_found() {
        // The not-installed gate is per row: a table carrying only the
        // codex row over a HOME without ~/.codex is NotFound, never an
        // error — the E2E not-found pin, redone at the seam level.
        let tmp = TempDir::new().unwrap();
        let cl = cleaner(&tmp).with_agents(&NEW_ROWS[1..2]);
        assert!(matches!(cl.detect().status, ScanStatus::NotFound));
        assert!(cl.selectable_items().unwrap().is_empty());
        let r = cl
            .clean(false, &DeepSuppressReporter, &CleanOptions::default())
            .unwrap();
        assert_eq!(r.bytes_freed, 0);
        assert_eq!(r.exit_code(), 0);
    }

    // ── the 2026-12-06-04 row: Kilo partial delete ──────────────────────

    fn kilo_fixture_root(tmp: &TempDir) -> PathBuf {
        let d = tmp.path().join(".local/share/kilo");
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn kilo_row_allowlists_only_indexing_and_snapshot() {
        // The surveyed protected content: kilo.db, storage/, auth.json and
        // the logs-owned log/ match no shape (fail-closed by shape before
        // the filesystem is consulted — never a blocklist). Traversal and
        // dot components are refused at every level, like every other row.
        let tmp = TempDir::new().unwrap();
        let root = kilo_fixture_root(&tmp);
        let kilo = agent_row("kilo");
        put(&root, "indexing/part-0001.idx", 8);
        put(&root, "snapshot/snap-2026.bin", 8);
        assert_eq!(
            resolve_allowed(kilo, &root, Path::new("indexing")),
            Ok(root.join("indexing"))
        );
        assert_eq!(
            resolve_allowed(kilo, &root, Path::new("snapshot")),
            Ok(root.join("snapshot"))
        );
        for rel in [
            "kilo.db",
            "kilo.db-wal",
            "storage/workspace.json",
            "auth.json",
            "settings.json",
            "log/kilo.log",
            "logs/kilo.log",
            "indexing/part-0001.idx/extra",
            "../settings.json",
            "indexing/../kilo.db",
            "",
            ".",
            "./indexing",
        ] {
            assert_eq!(
                resolve_allowed(kilo, &root, Path::new(rel)),
                Err(GuardError::NotAllowed),
                "rel = {rel:?}"
            );
        }
    }

    #[test]
    fn kilo_row_rejects_symlinked_indexing_dir() {
        let tmp = TempDir::new().unwrap();
        let root = kilo_fixture_root(&tmp);
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("indexing")).unwrap();
        assert_eq!(
            resolve_allowed(agent_row("kilo"), &root, Path::new("indexing")),
            Err(GuardError::Symlink)
        );
    }

    #[test]
    fn kilo_scan_emits_prefixed_cache_ids_and_never_protected_ones() {
        let tmp = TempDir::new().unwrap();
        let root = kilo_fixture_root(&tmp);
        put_aged(&root, "indexing/part-0001.idx", 40, 1024);
        put_aged(&root, "snapshot/snap-2026.bin", 40, 1024);
        put_aged(&root, "log/kilo.log", 40, 1024);
        put(&root, "kilo.db", 64);
        put(&root, "storage/workspace.json", 64);
        put(&root, "auth.json", 64);

        let caches = scan_caches(agent_row("kilo"), &root, SystemTime::now(), 30);
        let mut ids: Vec<&str> = caches.iter().map(|c| c.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, vec!["kilo/indexing", "kilo/snapshot"], "{ids:?}");
    }

    #[test]
    fn kilo_state_is_stopped_without_the_root_and_never_probes() {
        // No kilo tree: Stopped without touching the runner — a runner
        // that bails on every program (MockRunner::new) would surface an
        // Unexpected probe as Unknown, so Stopped proves no probe ran.
        let tmp = TempDir::new().unwrap();
        let cl = cleaner(&tmp);
        assert_eq!(cl.kilo_state(), RunningState::Stopped);
    }

    #[test]
    fn kilo_state_follows_the_probe_when_installed() {
        use crate::test_helpers::MockRunner;
        let tmp = TempDir::new().unwrap();
        kilo_fixture_root(&tmp);
        let stopped = AiAgentsCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_exit_code("pgrep", 1 << 8)),
        );
        assert_eq!(stopped.kilo_state(), RunningState::Stopped);
        let running = AiAgentsCleaner::new(
            tmp.path(),
            Box::new(MockRunner::new().with_success("pgrep")),
        );
        assert_eq!(running.kilo_state(), RunningState::Running);
        // A pgrep outage is Unknown (fail-closed), never Stopped.
        let unknown = AiAgentsCleaner::new(tmp.path(), Box::new(MockRunner::new()));
        assert_eq!(unknown.kilo_state(), RunningState::Unknown);
    }

    #[test]
    fn kilo_selected_clean_skips_while_held_and_deletes_others() {
        use crate::test_helpers::MockRunner;
        let tmp = TempDir::new().unwrap();
        let root = kilo_fixture_root(&tmp);
        put_aged(&root, "indexing/part-0001.idx", 40, 1024);
        let claude_root = claude(&tmp);
        let snap = put_aged(&claude_root, "shell-snapshots/snap.sh", 40, 1024);
        // pgrep live, chflags fine: the claude unit is deleted, the kilo
        // unit is held.
        let cl = AiAgentsCleaner::new(
            tmp.path(),
            Box::new(
                MockRunner::new()
                    .with_success("pgrep")
                    .with_success("chflags"),
            ),
        );
        let opts = CleanOptions {
            selected_items: Some(vec![
                "kilo/indexing".into(),
                "claude/shell-snapshots/snap.sh".into(),
            ]),
            trash_mode: crate::trash::TrashMode::Permanent,
            ..Default::default()
        };
        let r = cl.clean(false, &DeepSuppressReporter, &opts).unwrap();
        assert!(!snap.exists(), "the unheld unit is deleted");
        assert!(root.join("indexing").exists(), "the held unit survives");
        assert_eq!(r.skipped.len(), 1, "{:?}", r.skipped);
        assert!(
            r.skipped[0].reason.to_string().contains("実行中"),
            "the skip names the hold, got: {}",
            r.skipped[0].reason
        );
        assert!(!r.skipped[0].reason.is_planned());
    }

    #[test]
    fn kilo_unknown_probe_holds_with_its_own_warning() {
        use crate::test_helpers::MockRunner;
        let tmp = TempDir::new().unwrap();
        let root = kilo_fixture_root(&tmp);
        put_aged(&root, "indexing/part-0001.idx", 40, 1024);
        let cl = AiAgentsCleaner::new(tmp.path(), Box::new(MockRunner::new()));
        let items = cl.selectable_items().unwrap();
        let item = items.iter().find(|i| i.id == "kilo/indexing").unwrap();
        assert!(item.running, "Unknown fails closed on the running flag");
        assert!(!item.default_selected);
        assert!(
            item.warning.as_deref().unwrap().contains("確認"),
            "the warning names the probe failure, got: {:?}",
            item.warning
        );
    }
}
