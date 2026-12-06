//! E7: PBI filename convention enforcement.
//!
//! Every backlog file in `pbi/` must match
//! `YYYY-MM-DD-NN-<type>-<slug>.md` with `<type>` in
//! {fix, feat, refactor, investigate, backlog} (the 5-type convention).
//!
//! Non-PBI docs living in `pbi/` are allowlisted in [`NON_PBI_FILES`].
//! There are currently no grandfathered nonconforming files: everything
//! tracked in `pbi/` matches the 5-type rule. Revisit the
//! [`LEGACY_NONCONFORMING`] escape hatch (or remove it) before the first
//! out-of-type file ever lands.

use std::path::PathBuf;

/// Docs in `pbi/` that are not backlog items.
const NON_PBI_FILES: &[&str] = &["AGENTS.md", "README.md", "PBI-process.md"];

/// Tracked PBI files that do not match the 5-type convention. Currently
/// empty: no grandfathered files remain on main.
const LEGACY_NONCONFORMING: &[&str] = &[];

/// The 5-type convention (resolves contradiction D13: `pbi/PBI-process.md`
/// used to list only 3 types).
const ALLOWED_TYPES: &[&str] = &["fix", "feat", "refactor", "investigate", "backlog"];

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Manual parse of `YYYY-MM-DD-NN-<type>-<slug>.md` (no new dependencies).
fn is_valid_pbi_name(file_name: &str) -> bool {
    let stem = match file_name.strip_suffix(".md") {
        Some(s) => s,
        None => return false,
    };
    let mut parts = stem.splitn(6, '-');
    let (year, month, day, seq, ty, slug) = match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some(y), Some(m), Some(d), Some(n), Some(t), Some(s)) => (y, m, d, n, t, s),
        _ => return false,
    };
    if year.len() != 4 || !all_digits(year) {
        return false;
    }
    if month.len() != 2 || !all_digits(month) {
        return false;
    }
    if day.len() != 2 || !all_digits(day) {
        return false;
    }
    if seq.len() != 2 || !all_digits(seq) {
        return false;
    }
    let month: u32 = month.parse().unwrap_or(0);
    let day: u32 = day.parse().unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return false;
    }
    if !ALLOWED_TYPES.contains(&ty) {
        return false;
    }
    !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[test]
fn pbi_filenames_follow_naming_convention() {
    let pbi_dir: PathBuf = [env!("CARGO_MANIFEST_DIR"), "pbi"].iter().collect();
    let entries = std::fs::read_dir(&pbi_dir).expect("pbi/ directory must be readable");
    let mut checked = 0;
    let mut violations = Vec::new();
    for entry in entries {
        let name = entry
            .expect("pbi/ entry must be readable")
            .file_name()
            .to_string_lossy()
            .into_owned();
        if NON_PBI_FILES.contains(&name.as_str()) || LEGACY_NONCONFORMING.contains(&name.as_str()) {
            continue;
        }
        checked += 1;
        if !is_valid_pbi_name(&name) {
            violations.push(name);
        }
    }
    assert!(checked > 0, "expected PBI files in pbi/, found none");
    assert!(
        violations.is_empty(),
        "PBI filename convention violations (expected YYYY-MM-DD-NN-<type>-<slug>.md, \
         type in fix|feat|refactor|investigate|backlog): {violations:?}"
    );
}
