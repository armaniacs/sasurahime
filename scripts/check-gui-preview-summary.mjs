#!/usr/bin/env node
// Pin test for the GUI preview-summary decision (gui/dist/preview-summary.js)
// — plain node + node:assert/strict, no test framework (same approach as
// check-gui-run-gate.mjs). Pins the smoke-fix wave (プレビュー表示, 2026-12-05):
// the dry-run preview of a 37.6 GiB cargo cache showed 「解放見込み: 0 B」
// because the CLI-era dry-run convention reports bytesFreed = 0; the renderer
// must fall back to the scan row's size (clearly labeled) and never show a
// misleading 0 B. Exits non-zero on the first failing assertion.
import assert from "node:assert/strict";
import { previewSummaryDecision } from "../gui/dist/preview-summary.js";

// bytesFreed > 0: the cleaner DID estimate in dry-run — the preview keeps
// its own bytes (the fallback must never swallow a real estimate).
assert.deepEqual(
  previewSummaryDecision({ bytesFreed: 4096, scanSizeBytes: 37_000_000_000 }),
  { kind: "preview", bytes: 4096 },
);

// The cargo smoke case: freed 0 + a scanned 37.6 GiB row → the scan-time
// estimate with the scan row's exact bytes (never 0, never faked upstream).
assert.deepEqual(
  previewSummaryDecision({ bytesFreed: 0, scanSizeBytes: 40_367_912_960 }),
  { kind: "scan-estimate", bytes: 40_367_912_960 },
);

// Both 0 (nothing scanned, nothing estimated): "none" — the renderer shows
// no number instead of a misleading 「0 B」.
assert.deepEqual(previewSummaryDecision({ bytesFreed: 0, scanSizeBytes: 0 }), {
  kind: "none",
  bytes: 0,
});

// An unknown scan size (the scan row's size_bytes can be null / absent —
// e.g. the detail opened from the explore view without a scan) never
// fabricates an estimate either.
assert.deepEqual(
  previewSummaryDecision({ bytesFreed: 0, scanSizeBytes: null }),
  { kind: "none", bytes: 0 },
);
assert.deepEqual(
  previewSummaryDecision({ bytesFreed: 0, scanSizeBytes: undefined }),
  { kind: "none", bytes: 0 },
);

console.log("check-gui-preview-summary: all pins passed");
