#!/usr/bin/env node
// Pin test for the web run-result wording (src/web/assets/runOutcome.js)
// under plain node + node:assert/strict. Exits non-zero on the first failure.
import assert from "node:assert/strict";
import { exploreOutcomeView, jobOutcomeView } from "../src/web/assets/runOutcome.js";
import { T } from "../src/web/assets/i18n.js";

const job = (over) =>
  jobOutcomeView({ usesTrash: false, removal: "nothing", failedCount: 0, ...over }, T);

const failed = job({ failedCount: 2 });
assert.deepEqual(failed, {
  kind: "failed",
  badge: { label: "削除できませんでした", cls: "status status-err" },
  showFreed: false,
  method: null,
  failedText: "失敗 2 件",
  line: "削除できませんでした (失敗 2 件)",
});

const partial = job({ usesTrash: true, removal: "something", failedCount: 1 });
assert.deepEqual(partial, {
  kind: "partial",
  badge: { label: "一部失敗", cls: "status status-warn" },
  showFreed: true,
  method: "ごみ箱へ移動",
  failedText: "失敗 1 件",
  line: "一部失敗 (失敗 1 件)",
});
assert.equal(job({ removal: "something", failedCount: 1 }).method, "完全削除");

// Without knowledge of what was removed, nothing claims that everything failed.
for (const removal of ["unknown", undefined]) {
  assert.deepEqual(job({ removal, failedCount: 1 }), {
    kind: "unknown",
    badge: { label: "削除できなかった項目があります", cls: "status status-warn" },
    showFreed: false,
    method: null,
    failedText: "失敗 1 件",
    line: "削除できなかった項目があります (失敗 1 件)",
  });
}

// A result that could not be fetched claims neither completion nor progress.
assert.deepEqual(job({ removal: "unknown", fetchFailed: true }), {
  kind: "unavailable",
  badge: { label: "結果を取得できませんでした", cls: "status status-warn" },
  showFreed: false,
  method: null,
  failedText: null,
  line: "結果を取得できませんでした",
});

// Everything succeeded: no badge override, method or failure count.
assert.deepEqual(job({ removal: "something" }), {
  kind: "success",
  badge: null,
  showFreed: true,
  method: null,
  failedText: null,
  line: "完了",
});

const explore = (over) =>
  exploreOutcomeView({ usesTrash: false, removal: "nothing", failedCount: 0, ...over }, T);
assert.equal(explore({ failedCount: 1 }).title, "削除できませんでした");
assert.equal(explore({ failedCount: 1 }).method, null);
assert.equal(explore({ failedCount: 1 }).showFreed, false);
assert.equal(explore({ removal: "unknown", failedCount: 1 }).title, "削除できなかった項目があります");
assert.equal(explore({ removal: "something", failedCount: 1 }).failedText, "失敗 1 件");
assert.equal(explore({ removal: "something", failedCount: 1 }).method, "完全削除");
assert.equal(explore({ removal: "something" }).title, T.exploreCleanDoneTitle);
assert.equal(explore({ removal: "something", usesTrash: true }).method, "ごみ箱へ移動");

console.log("check-web-run-outcome: all pins passed");
