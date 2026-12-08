//! Shared directory-traversal seam (PBI 2026-12-09-02).
//!
//! Pins the traversal policy every cleaner must eventually share:
//!
//! * symlinks are **never followed** (fixed spec; cf. the 0.4.4 bug);
//! * unreadable entries are **skipped, never fatal** (skip contract —
//!   the walk yields what it can read and finishes normally);
//! * an optional `max_depth` bounds how deep the walk descends.
//!
//! Migration completed in round 13: all five `WalkDir` sites (mise,
//! project_artifacts, retention_generations, sccache, varfolders_clone)
//! route via [`walk_entries`](crate::walker::walk_entries); see their parity goldens.

use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Builds the shared traversal with the pinned policy: symlinks are
/// never followed and each depth level applies `max_depth` (`None` =
/// unbounded, matching `format::dir_size`).
fn base(root: &Path, max_depth: Option<usize>) -> walkdir::WalkDir {
    let mut wd = walkdir::WalkDir::new(root).follow_links(false);
    if let Some(d) = max_depth {
        wd = wd.max_depth(d);
    }
    wd
}

/// All entries (files, dirs, and the symlinks themselves) reachable
/// from `root` under the shared policy. Unreadable entries are skipped.
/// `max_depth` counts from the root at depth 0: `Some(1)` yields the
/// root and its direct children only. `None` means unbounded.
pub fn walk_entries(root: &Path, max_depth: Option<usize>) -> Vec<walkdir::DirEntry> {
    // Skip contract: permission-denied (and other per-entry) errors are
    // dropped via `ok()` so the walk finishes over the readable remainder.
    base(root, max_depth)
        .into_iter()
        .filter_map(|e| e.ok())
        .collect()
}

/// Regular files only under the shared policy (symlink entries are
/// excluded: with symlink-following off, a symlink is not a file).
/// Same `max_depth` contract as [`walk_entries`].
pub fn walk_files(root: &Path, max_depth: Option<usize>) -> Vec<walkdir::DirEntry> {
    walk_entries(root, max_depth)
        .into_iter()
        .filter(|e| e.file_type().is_file())
        .collect()
}

/// Total physical disk usage in bytes via the shared seam
/// (`st_blocks × 512`, like `du`). Byte-identical to
/// [`crate::format::dir_size`] on the same tree; returns 0 when the
/// path does not exist or cannot be read.
pub fn dir_size(root: &Path) -> u64 {
    walk_files(root, None)
        .iter()
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.blocks() * 512)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn fixture_tree() -> TempDir {
        let tmp = TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("sub/deep")).unwrap();
        fs::write(tmp.path().join("top.bin"), [0u8; 64]).unwrap();
        fs::write(tmp.path().join("sub/mid.bin"), [0u8; 64]).unwrap();
        fs::write(tmp.path().join("sub/deep/bottom.bin"), [0u8; 64]).unwrap();
        tmp
    }

    #[test]
    fn does_not_descend_into_symlinked_dirs() {
        let tmp = fixture_tree();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("sub"), tmp.path().join("link_to_sub"))
                .unwrap();
            let paths: Vec<_> = walk_files(tmp.path(), None)
                .iter()
                .map(|e| e.path().to_path_buf())
                .collect();
            // Nothing under the symlink target's mirror may be listed twice …
            assert!(
                !paths
                    .iter()
                    .any(|p| p.starts_with(tmp.path().join("link_to_sub"))),
                "symlink target must not be traversed: {paths:?}"
            );
            // … and the linked content is counted exactly once (via `sub/`).
            let mid_count = paths.iter().filter(|p| p.ends_with("sub/mid.bin")).count();
            assert_eq!(mid_count, 1, "linked content counted once: {paths:?}");
        }
    }

    #[test]
    fn symlink_entry_itself_is_not_a_file() {
        let tmp = fixture_tree();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("sub"), tmp.path().join("link_to_sub"))
                .unwrap();
            let entries = walk_entries(tmp.path(), None);
            assert!(
                entries.iter().any(|e| e.path().ends_with("link_to_sub")),
                "the symlink itself is still yielded as an entry"
            );
            let files = walk_files(tmp.path(), None);
            assert!(
                !files.iter().any(|e| e.path().ends_with("link_to_sub")),
                "the symlink itself must not be aggregated as a file"
            );
        }
    }

    #[test]
    fn permission_errors_are_skipped_not_fatal() {
        // Missing roots surface as an empty walk, never a panic/error:
        // WalkDir reports the root failure as one skipped entry.
        assert!(walk_entries(Path::new("/nonexistent/path/12345"), None).is_empty());
        assert!(walk_files(Path::new("/nonexistent/path/12345"), None).is_empty());
        assert_eq!(dir_size(Path::new("/nonexistent/path/12345")), 0);

        // An unreadable subtree must not abort the rest of the walk.
        let tmp = fixture_tree();
        let locked = tmp.path().join("sub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            let files = walk_files(tmp.path(), None);
            // Must finish normally; the always-readable top file survives.
            assert!(
                files.iter().any(|e| e.path().ends_with("top.bin")),
                "readable entries survive an unreadable subtree: {files:?}"
            );
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn max_depth_bounds_descent() {
        let tmp = fixture_tree();
        let shallow: Vec<_> = walk_files(tmp.path(), Some(1))
            .iter()
            .map(|e| e.path().to_path_buf())
            .collect();
        assert!(
            shallow.iter().any(|p| p.ends_with("top.bin")),
            "depth 1 keeps direct children: {shallow:?}"
        );
        assert!(
            !shallow.iter().any(|p| p.ends_with("sub/mid.bin")),
            "depth 1 excludes grandchildren: {shallow:?}"
        );
        assert!(
            !shallow.iter().any(|p| p.ends_with("sub/deep/bottom.bin")),
            "depth 1 excludes deeper levels: {shallow:?}"
        );

        let full: Vec<_> = walk_files(tmp.path(), None)
            .iter()
            .map(|e| e.path().to_path_buf())
            .collect();
        assert!(
            full.iter().any(|p| p.ends_with("sub/deep/bottom.bin")),
            "unbounded walk reaches the bottom: {full:?}"
        );
    }

    #[test]
    fn dir_size_matches_format_dir_size_on_fixture() {
        let tmp = fixture_tree();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path().join("sub"), tmp.path().join("link_to_sub"))
                .unwrap();
        }
        assert_eq!(
            dir_size(tmp.path()),
            crate::format::dir_size(tmp.path()),
            "walker size must be byte-identical to format::dir_size"
        );
    }
}
