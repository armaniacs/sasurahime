#!/usr/bin/env node
// Pin test for the GUI run-result wording (gui/dist/run-outcome.js) under
// plain node + node:assert/strict. Exits non-zero on the first failure.
import assert from "node:assert/strict";
import {
  exploreResultText,
  failedSkips,
  runResultText,
  skipLine,
} from "../gui/dist/run-outcome.js";

const skip = (planned) => ({ path: "/p/a", reason: "理由", planned });
const run = (over) =>
  runResultText({
    name: "orphan-containers",
    freedText: "0 B",
    usesTrash: false,
    removal: "nothing",
    skipped: [],
    ...over,
  });

// Every item failed.
const failed = run({ skipped: [skip(false), skip(false)] });
assert.equal(failed.kind, "failed");
assert.equal(failed.summary, "対象: orphan-containers / 削除できませんでした (失敗 2 件)");
assert.doesNotMatch(failed.summary + failed.hint, /完全削除|ごみ箱へ移動|解放済み|実行が完了/);
assert.match(failed.hint, /^削除できませんでした。/);

// Some items failed.
const partial = run({
  freedText: "5 B",
  usesTrash: true,
  removal: "something",
  skipped: [skip(false)],
});
assert.equal(partial.kind, "partial");
assert.equal(partial.summary, "対象: orphan-containers / 解放済み: 5 B / ごみ箱へ移動 / 失敗 1 件");
assert.match(partial.hint, /一部の項目を削除できませんでした/);
// A removal that freed 0 bytes (an empty entry, an unchanged free-space
// reading) is still a partial success.
assert.equal(
  run({ removal: "something", skipped: [skip(false)] }).summary,
  "対象: orphan-containers / 解放済み: 0 B / 完全削除 / 失敗 1 件",
);

// Without knowledge of what was removed, nothing claims that everything failed.
for (const removal of ["unknown", undefined]) {
  const unknown = run({ removal, skipped: [skip(false)] });
  assert.equal(unknown.kind, "unknown");
  assert.equal(unknown.summary, "対象: orphan-containers / 削除できなかった項目があります (失敗 1 件)");
  assert.doesNotMatch(unknown.summary + unknown.hint, /削除できませんでした|実行が完了/);
}

// Everything succeeded: unchanged wording.
const ok = run({ freedText: "5 B", removal: "something" });
assert.equal(ok.kind, "success");
assert.equal(ok.summary, "対象: orphan-containers / 解放済み: 5 B / 完全削除");
assert.equal(ok.hint, "実行が完了しました。もう一度実行する場合は「プレビュー」からやり直してください。");

// A dry run's predicted skip is not a failure.
assert.deepEqual(failedSkips([skip(true), skip(false)]), [skip(false)]);
assert.equal(run({ skipped: [skip(true)] }).kind, "success");

assert.equal(skipLine(skip(false)), "/p/a — 理由");

const explore = (over) =>
  exploreResultText({
    freedText: "0 B",
    usesTrash: false,
    removal: "nothing",
    failedCount: 0,
    ...over,
  });
assert.equal(explore({ failedCount: 1 }).summary, "削除できませんでした (失敗 1 件)");
assert.equal(
  explore({ freedText: "5 B", usesTrash: true, removal: "something", failedCount: 2 }).summary,
  "ごみ箱へ移動 / 解放済み: 5 B / 失敗 2 件",
);
assert.equal(explore({ freedText: "5 B", removal: "something" }).summary, "完全削除 / 解放済み: 5 B");

console.log("check-gui-run-outcome: all pins passed");
