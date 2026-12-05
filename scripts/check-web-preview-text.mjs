#!/usr/bin/env node
// Pin test for the web preview byte wording (src/web/assets/previewText.js)
// under plain node + node:assert/strict. Exits non-zero on the first failure.
import assert from "node:assert/strict";
import {
  previewFreedText,
  previewTotalText,
} from "../src/web/assets/previewText.js";
import { T } from "../src/web/assets/i18n.js";

// The shipped wording: a preview must never read as a finished deletion.
assert.equal(
  previewFreedText(5, T, (n) => n + "B"),
  "解放見込み: 5B",
);
assert.equal(T.freed, "解放済み");

const labels = {
  freed: "freed",
  previewFreed: "estimate",
  previewNoEstimate: "none",
  previewPartialEstimate: "partial",
  previewNotEstimated: "sub",
};
const bytes = (n) => n + "B";
const cand = (freed_bytes, sub) => ({ sub, preview: { freed_bytes } });

assert.equal(previewFreedText(5, labels, bytes), "estimate: 5B");
assert.equal(previewFreedText(0, labels, bytes), "none");

assert.equal(previewTotalText([cand(0)], labels, bytes), "none");
assert.equal(previewTotalText([cand(2), cand(3)], labels, bytes), "5B");
assert.equal(
  previewTotalText([cand(5), cand(0)], labels, bytes),
  "5B (partial)",
);
assert.equal(
  previewTotalText([cand(5, "app"), cand(0)], labels, bytes),
  "5B (partial / sub)",
);

console.log("check-web-preview-text: all pins passed");
