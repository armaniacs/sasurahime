// runOutcome.js — Pure decision and wording for finished deletions. `labels` is
// the i18n table.

function outcomeKind(failedCount, succeeded) {
  if (failedCount === 0) {
    return "success";
  }
  return succeeded ? "partial" : "failed";
}

function modeLabel(usesTrash, labels) {
  return usesTrash ? labels.exploreUsesTrash : labels.explorePermanentDelete;
}

function failedCountText(count, labels) {
  return labels.failedCountPrefix + String(count) + labels.failedCountSuffix;
}

export function jobOutcomeView({ freedBytes, usesTrash, failedCount }, labels) {
  // A job carries no success count. Freed bytes or a trash move (set only by a
  // successful deletion) is the evidence, matching the CLI's exit rule.
  const kind = outcomeKind(failedCount, freedBytes > 0 || usesTrash);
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
  const failed = kind === "failed";
  const label = failed ? labels.deleteFailed : labels.deletePartial;
  const failedText = failedCountText(failedCount, labels);
  return {
    kind,
    badge: { label, cls: failed ? "status status-err" : "status status-warn" },
    showFreed: !failed,
    method: failed ? null : modeLabel(usesTrash, labels),
    failedText,
    line: label + " (" + failedText + ")",
  };
}

export function exploreOutcomeView({ usesTrash, cleanedCount, failedCount }, labels) {
  const kind = outcomeKind(failedCount, cleanedCount > 0);
  const failed = kind === "failed";
  return {
    kind,
    title: failed ? labels.deleteFailed : labels.exploreCleanDoneTitle,
    showFreed: !failed,
    method: failed ? null : modeLabel(usesTrash, labels),
    failedText: kind === "success" ? null : failedCountText(failedCount, labels),
  };
}
