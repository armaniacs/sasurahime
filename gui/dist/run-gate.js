// sasurahime GUI — run-gate predicates (pure logic).
//
// Zero-build constraint: no imports, no DOM access, no window. app.js imports
// this module in the WebView, and scripts/check-gui-run-gate.mjs imports it
// under plain node to pin the BDD scenarios (PBI 2026-12-04-08). Every
// function is stateless: callers pass the state in, nothing is stored here.

// Web vocabulary (src/web/assets/flow.js): targets whose whole-clean run the
// web UI refuses while no individual item is picked. The SSOT for this set is
// web's flow.js (MULTI_SELECT_REQUIRED_TARGETS); the GUI mirrors it because
// its item checklist lives in the preview detail panel instead of a
// scan-table drawer. Adding a target to web's set requires the same addition
// here — scripts/check-gui-run-gate.mjs pins the list against drift.
export const MULTI_SELECT_REQUIRED_TARGETS = new Set([
  "library-caches",
  "library-logs",
  "app-support",
  "orphan-containers",
  "ios-backup",
  "ollama",
  "apfs-snapshot",
]);

// Refusal reason codes returned by runGateDecision. The renderer (app.js)
// owns the user-facing text — web-identical wording from
// src/web/assets/i18n.js — so the Japanese strings stay out of this module:
//   "confirm-required" -> i18n confirmRequiredHint (app.js CONFIRM_REQUIRED_HINT)
//   "items-required"   -> i18n itemsRequiredHint   (app.js ITEMS_REQUIRED_HINT)

// Titles of the required confirmations the given approved-id set does not
// cover. Empty when the confirmation gate passes — including when there are
// no confirmations at all (there is nothing to approve).
export function missingConfirmationTitles(confirmations, approved) {
  const missing = [];
  for (const req of confirmations) {
    if (!approved.has(req.id)) {
      missing.push(req.title);
    }
  }
  return missing;
}

// Web flow.js's MULTI_SELECT_REQUIRED_TARGETS rule: a selection target with
// a standing checklist refuses a run with nothing checked. Web refuses the
// PREVIEW in that state; the GUI needs the preview to render the checklist
// at all, so the refusal lands on the run — same UX outcome, web's wording.
// A preview with zero enumerable items passes (there is nothing to check;
// the backend's own confirmation gate stays the safety net), which is why
// items.length is part of the predicate. A non-listed target (xcode, hints,
// …) keeps whole-target semantics: nothing checked means the whole target.
export function emptySelectionRefused(targetName, items, selected) {
  return (
    MULTI_SELECT_REQUIRED_TARGETS.has(targetName) &&
    items.length > 0 &&
    selected.size === 0
  );
}

// The run button's two-stage gate (web step-2 parity). Precedence order:
//   1. not previewed — the run is refused regardless of anything else;
//   2. unapproved required confirmations;
//   3. empty selection on a multi-select-required target.
// Returns { allowed, reason }: reason is a refusal code (see above) or null.
export function runGateDecision(state) {
  const {
    previewed,
    targetName,
    items,
    selected,
    confirmations,
    approved,
  } = state || {};
  if (!previewed) {
    return { allowed: false, reason: null };
  }
  if (missingConfirmationTitles(confirmations, approved).length > 0) {
    return { allowed: false, reason: "confirm-required" };
  }
  if (emptySelectionRefused(targetName, items, selected)) {
    return { allowed: false, reason: "items-required" };
  }
  return { allowed: true, reason: null };
}
