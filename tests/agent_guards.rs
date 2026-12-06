//! Agent-enforced repo conventions (agent-context-audit Phase 2).
//!
//! These tests replace prose rules in `AGENTS.md` / `pbi/AGENTS.md` with
//! executable checks so the invariants survive deletion of the prose.
//! Each test fails with an actionable message an agent can fix without
//! reading the deleted docs.

use std::path::Path;

/// PBI filenames must follow `pbi/YYYY-MM-DD-NN-<type>-<slug>.md` so the
/// backlog stays sortable and greppable. Auxiliary guides (`AGENTS.md`,
/// `PBI-process.md`, `README.md`) are exempt.
#[test]
fn pbi_filenames_follow_convention() {
    let exempt = ["AGENTS.md", "PBI-process.md", "README.md"];
    let entries = std::fs::read_dir("pbi").expect("pbi/ must exist");
    let mut checked = 0;
    for entry in entries {
        let entry = entry.expect("read pbi entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".md") || exempt.contains(&name.as_str()) {
            continue;
        }
        assert!(
            is_valid_pbi_name(&name),
            "pbi/{name}: must match pbi/YYYY-MM-DD-NN-<type>-<slug>.md \
             with type in {{fix, feat, refactor, investigate, backlog}}"
        );
        checked += 1;
    }
    assert!(checked > 0, "expected at least one PBI file under pbi/");
}

fn is_valid_pbi_name(name: &str) -> bool {
    let stem = name.strip_suffix(".md").unwrap_or(name);
    let mut parts = stem.splitn(5, '-');
    let (Some(date0), Some(date1), Some(date2), Some(nn), Some(rest)) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    let is_date = date0.len() == 4
        && date0.bytes().all(|b| b.is_ascii_digit())
        && date1.len() == 2
        && date1.bytes().all(|b| b.is_ascii_digit())
        && date2.len() == 2
        && date2.bytes().all(|b| b.is_ascii_digit());
    let is_nn = nn.len() == 2 && nn.bytes().all(|b| b.is_ascii_digit());
    let valid_types = ["fix", "feat", "refactor", "investigate", "backlog"];
    let mut rest_parts = rest.splitn(2, '-');
    let type_part = rest_parts.next().unwrap_or("");
    let slug = rest_parts.next().unwrap_or("");
    is_date
        && is_nn
        && valid_types.contains(&type_part)
        && !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The Jekyll build output must stay out of version control and out of the
/// agent context window. `docs/_site/` is gitignored; this pin fails loudly
/// if that ever regresses.
#[test]
fn site_build_output_stays_untracked() {
    let gitignore = std::fs::read_to_string(".gitignore").expect(".gitignore must exist");
    assert!(
        gitignore.lines().any(|l| l.trim() == "docs/_site/"),
        ".gitignore must keep `docs/_site/` untracked (generated output, ~900KB of duplicate agent context)"
    );
    assert!(
        !Path::new("docs/_site").join(".gitkeep").exists(),
        "docs/_site/ must not contain tracked placeholder files"
    );
}
