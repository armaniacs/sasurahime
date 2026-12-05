// previewText.js — Pure text assembly for preview byte figures. A preview
// reports 0 both when there is nothing to delete and when the amount cannot be
// computed, so a 0 is worded to cover both and never shown as "0 B".

export function previewFreedText(freed, labels, formatBytes) {
  return freed > 0
    ? labels.previewFreed + ": " + formatBytes(freed)
    : labels.previewNoEstimate;
}

export function previewTotalText(candidates, labels, formatBytes) {
  const amounts = candidates.map((c) =>
    typeof c.preview.freed_bytes === "number" ? c.preview.freed_bytes : 0
  );
  const total = amounts.reduce((sum, n) => sum + n, 0);
  if (total === 0) {
    return labels.previewNoEstimate;
  }
  const notes = [];
  if (amounts.some((n) => n === 0)) {
    notes.push(labels.previewPartialEstimate);
  }
  if (candidates.some((c) => c.sub)) {
    notes.push(labels.previewNotEstimated);
  }
  const suffix = notes.length > 0 ? " (" + notes.join(" / ") + ")" : "";
  return formatBytes(total) + suffix;
}
