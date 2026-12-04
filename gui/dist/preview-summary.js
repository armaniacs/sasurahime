// sasurahime GUI — preview-summary decision (pure logic).
//
// Zero-build constraint: no imports, no DOM access, no window. app.js imports
// this module in the WebView, and scripts/check-gui-preview-summary.mjs
// imports it under plain node to pin the decision (same split as
// run-gate.js: this module is text-free, the renderer owns every label).

// The 解放見込み byte source, decided honestly. WHY: the CLI-era dry-run
// convention reports `bytesFreed: 0` for most targets (the plan is printed,
// not measured), so a preview of a target the scan just measured at 37.6 GiB
// rendered 「解放見込み: 0 B」 (smoke-test bug). The backend stays honest —
// the seam's 0 travels over IPC untouched; this is a DISPLAY-side fallback:
//   - bytesFreed > 0           -> "preview": the cleaner DID estimate in
//                                 dry-run; its bytes are the real preview.
//   - bytesFreed == 0, scanned -> "scan-estimate": fall back to the scan
//                                 row's size; the renderer labels it a
//                                 scan-time estimate (web's
//                                 previewNotEstimated vocabulary).
//   - both 0                   -> "none": no number at all — never a
//                                 misleading 「0 B」.
export function previewSummaryDecision({ bytesFreed, scanSizeBytes }) {
  const freed = Number(bytesFreed) || 0;
  const scanned = Number(scanSizeBytes) || 0;
  if (freed > 0) {
    return { kind: "preview", bytes: freed };
  }
  if (scanned > 0) {
    return { kind: "scan-estimate", bytes: scanned };
  }
  return { kind: "none", bytes: 0 };
}
