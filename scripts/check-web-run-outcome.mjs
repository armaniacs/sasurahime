#!/usr/bin/env node
// Pin test for the web run-result wording (src/web/assets/runOutcome.js)
// under plain node + node:assert/strict. Exits non-zero on the first failure.
import assert from "node:assert/strict";
import { exploreOutcomeView, jobOutcomeView } from "../src/web/assets/runOutcome.js";
import { T } from "../src/web/assets/i18n.js";

const job = (over) => jobOutcomeView({ freedBytes: 0, usesTrash: false, failedCount: 0, ...over }, T);

const failed = job({ failedCount: 2 });
assert.deepEqual(failed, {
  kind: "failed",
  badge: { label: "削除できませんでした", cls: "status status-err" },
  showFreed: false,
  method: null,
  failedText: "失敗 2 件",
  line: "削除できませんでした (失敗 2 件)",
});

const partial = job({ freedBytes: 5, usesTrash: true, failedCount: 1 });
assert.deepEqual(partial, {
  kind: "partial",
  badge: { label: "一部失敗", cls: "status status-warn" },
  showFreed: true,
  method: "ごみ箱へ移動",
  failedText: "失敗 1 件",
  line: "一部失敗 (失敗 1 件)",
});
assert.equal(job({ freedBytes: 5, failedCount: 1 }).method, "完全削除");

// Everything succeeded: no badge override, method or failure count.
assert.deepEqual(job({ freedBytes: 5 }), {
  kind: "success",
  badge: null,
  showFreed: true,
  method: null,
  failedText: null,
  line: "完了",
});

const explore = (over) =>
  exploreOutcomeView({ usesTrash: false, cleanedCount: 0, failedCount: 0, ...over }, T);
assert.equal(explore({ failedCount: 1 }).title, "削除できませんでした");
assert.equal(explore({ failedCount: 1 }).method, null);
assert.equal(explore({ failedCount: 1 }).showFreed, false);
assert.equal(explore({ cleanedCount: 1, failedCount: 1 }).failedText, "失敗 1 件");
assert.equal(explore({ cleanedCount: 1, failedCount: 1 }).method, "完全削除");
assert.equal(explore({ cleanedCount: 1 }).title, T.exploreCleanDoneTitle);
assert.equal(explore({ cleanedCount: 1, usesTrash: true }).method, "ごみ箱へ移動");

console.log("check-web-run-outcome: all pins passed");
