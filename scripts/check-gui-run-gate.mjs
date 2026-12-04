#!/usr/bin/env node
// Pin test for the GUI run-gate predicates (gui/dist/run-gate.js) — plain
// node + node:assert/strict, no test framework (PBI 2026-12-04-08: the
// automated half of the BDD scenarios the Tauri GUI implements in the UI).
// Exits non-zero on the first failing assertion.
import assert from "node:assert/strict";
import {
  MULTI_SELECT_REQUIRED_TARGETS,
  emptySelectionRefused,
  missingConfirmationTitles,
  runGateDecision,
} from "../gui/dist/run-gate.js";

// --- Pin: freeze the GUI mirror — this does NOT watch web's flow.js ----------
// (The assert compares gui/dist/run-gate.js's MULTI_SELECT_REQUIRED_TARGETS
// to this frozen literal list, a mirror of src/web/assets/flow.js's set. A
// web-side flow.js change alone is NOT detected here; only an edit to the
// mirror trips the pin, forcing a conscious test update. xcode/hints are
// deliberately absent — whole-target semantics.)
assert.deepEqual(
  [...MULTI_SELECT_REQUIRED_TARGETS].sort(),
  [
    "apfs-snapshot",
    "app-support",
    "ios-backup",
    "library-caches",
    "library-logs",
    "ollama",
    "orphan-containers",
  ],
  "MULTI_SELECT_REQUIRED_TARGETS drifted from web's flow.js — update the GUI mirror",
);

// --- BDD scenario 1 (UI half): confirmation gate ------------------------------
// Given 確認ゲート付き target をプレビューした / 未承認のまま実行ボタンは押せない.
{
  const confirmations = [
    { id: "colima-running", title: "colima が起動しています" },
    { id: "vm-shutdown", title: "仮想マシンを停止します" },
  ];
  const refused = runGateDecision({
    previewed: true,
    targetName: "colima",
    items: [],
    selected: new Set(),
    confirmations,
    approved: new Set(),
  });
  assert.equal(refused.allowed, false, "unapproved confirmations must refuse the run");
  assert.equal(refused.reason, "confirm-required");
  assert.deepEqual(
    missingConfirmationTitles(confirmations, new Set()),
    ["colima が起動しています", "仮想マシンを停止します"],
  );
  // A partial approval leaves exactly the unapproved titles.
  assert.deepEqual(
    missingConfirmationTitles(confirmations, new Set(["colima-running"])),
    ["仮想マシンを停止します"],
  );
  // When 確認要求にチェックを入れ実行する → allowed (backend gate passes).
  const approved = runGateDecision({
    previewed: true,
    targetName: "colima",
    items: [],
    selected: new Set(),
    confirmations,
    approved: new Set(confirmations.map((req) => req.id)),
  });
  assert.equal(approved.allowed, true);
  assert.equal(approved.reason, null);
  // No confirmations at all: nothing to approve, the gate passes.
  assert.deepEqual(missingConfirmationTitles([], new Set()), []);
  assert.equal(
    runGateDecision({
      previewed: true,
      targetName: "xcode",
      items: [],
      selected: new Set(),
      confirmations: [],
      approved: new Set(),
    }).allowed,
    true,
  );
}

// --- BDD scenario 3: empty-selection refusal (web-identical semantics) -------
// Given 選択可能項目のチェックを 1 つも入れていない / When 実行を試みる
// → web と同じ拒否挙動 (app.js renders i18n itemsRequiredHint for the code).
{
  const items = [{ id: "i1" }, { id: "i2" }];
  const refused = runGateDecision({
    previewed: true,
    targetName: "library-caches",
    items,
    selected: new Set(),
    confirmations: [],
    approved: new Set(),
  });
  assert.equal(refused.allowed, false, "zero selection on a multi-select target must refuse");
  assert.equal(refused.reason, "items-required");
  assert.equal(emptySelectionRefused("library-caches", items, new Set()), true);
  // 一部でも選択していれば実行できる (scenario 2's selection seam).
  assert.equal(
    runGateDecision({
      previewed: true,
      targetName: "library-caches",
      items,
      selected: new Set(["i1"]),
      confirmations: [],
      approved: new Set(),
    }).allowed,
    true,
  );
  // Whole-target semantics: xcode / hints are NOT multi-select-required —
  // a zero-selection run of the whole target is allowed.
  for (const name of ["xcode", "hints"]) {
    assert.equal(emptySelectionRefused(name, items, new Set()), false);
    assert.equal(
      runGateDecision({
        previewed: true,
        targetName: name,
        items,
        selected: new Set(),
        confirmations: [],
        approved: new Set(),
      }).allowed,
      true,
    );
  }
  // A preview with zero enumerable items never deadlocks the gate (nothing
  // to check; the backend's own gate stays the safety net).
  assert.equal(emptySelectionRefused("library-caches", [], new Set()), false);
}

// --- Gate precedence: not-previewed beats every other refusal ----------------
{
  const decision = runGateDecision({
    previewed: false,
    targetName: "library-caches",
    items: [{ id: "i1" }],
    selected: new Set(),
    confirmations: [{ id: "c1", title: "確認が必要です" }],
    approved: new Set(),
  });
  assert.equal(decision.allowed, false);
  assert.equal(decision.reason, null, "not-previewed must not leak a refusal code");
}

console.log("check-gui-run-gate: all pins passed");
