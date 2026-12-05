// runOutcome.js — Pure decision and wording for finished deletions. `labels` is
// the i18n table.

// `removal` is the backend's knowledge of whether anything was removed. Only
// "nothing" supports saying that the whole run failed.
function outcomeKind(failedCount, removal) {
  if (failedCount === 0) {
    return "success";
  }
  if (removal === "something") {
    return "partial";
  }
  return removal === "nothing" ? "failed" : "unknown";
}

function modeLabel(usesTrash, labels) {
  return usesTrash ? labels.exploreUsesTrash : labels.explorePermanentDelete;
}

function failedCountText(count, labels) {
  return labels.failedCountPrefix + String(count) + labels.failedCountSuffix;
}

function failureLabel(kind, labels) {
  if (kind === "failed") {
    return labels.deleteFailed;
  }
  return kind === "partial" ? labels.deletePartial : labels.deleteSomeFailed;
}

export function jobOutcomeView({ usesTrash, removal, failedCount, fetchFailed }, labels) {
  // Without the finished job, nothing is known about its outcome.
  if (fetchFailed) {
    return {
      kind: "unavailable",
      badge: { label: labels.resultUnavailable, cls: "status status-warn" },
      showFreed: false,
      method: null,
      failedText: null,
      line: labels.resultUnavailable,
    };
  }
  const kind = outcomeKind(failedCount, removal);
  if (kind === "success") {
    return {
      kind,
      badge: null,
      showFreed: true,
      method: null,
      failedText: null,
      line: labels.batchDone,
    };
  }
  const partial = kind === "partial";
  const label = failureLabel(kind, labels);
  const failedText = failedCountText(failedCount, labels);
  return {
    kind,
    badge: { label, cls: kind === "failed" ? "status status-err" : "status status-warn" },
    showFreed: partial,
    method: partial ? modeLabel(usesTrash, labels) : null,
    failedText,
    line: label + " (" + failedText + ")",
  };
}

export function exploreOutcomeView({ usesTrash, removal, failedCount }, labels) {
  const kind = outcomeKind(failedCount, removal);
  const removed = kind === "success" || kind === "partial";
  return {
    kind,
    title: removed ? labels.exploreCleanDoneTitle : failureLabel(kind, labels),
    showFreed: removed,
    method: removed ? modeLabel(usesTrash, labels) : null,
    failedText: kind === "success" ? null : failedCountText(failedCount, labels),
  };
}
