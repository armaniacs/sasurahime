// sasurahime GUI — run-result wording (pure logic).
//
// Zero-build constraint: no imports, no DOM access, no window. app.js imports
// this module in the WebView, and scripts/check-gui-run-outcome.mjs imports it
// under plain node.

const REPREVIEW = "もう一度実行する場合は「プレビュー」からやり直してください。";

const HINTS = {
  success: `実行が完了しました。${REPREVIEW}`,
  partial: `一部の項目を削除できませんでした。理由を確認してください。${REPREVIEW}`,
  failed: `削除できませんでした。理由を確認してください。${REPREVIEW}`,
  unknown: `削除できなかった項目があります。理由を確認してください。${REPREVIEW}`,
};

// A dry run's predicted skip was never attempted.
export function failedSkips(skipped) {
  return (skipped || []).filter((skip) => !skip.planned);
}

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

function modeText(usesTrash) {
  return usesTrash ? "ごみ箱へ移動" : "完全削除";
}

function failedText(kind, count) {
  const lead = kind === "failed" ? "削除できませんでした" : "削除できなかった項目があります";
  return `${lead} (失敗 ${count} 件)`;
}

export function runResultText({ name, freedText, usesTrash, removal, skipped }) {
  const count = failedSkips(skipped).length;
  const kind = outcomeKind(count, removal);
  const parts = [`対象: ${name || "-"}`];
  if (kind === "failed" || kind === "unknown") {
    parts.push(failedText(kind, count));
  } else {
    parts.push(`解放済み: ${freedText}`, modeText(usesTrash));
    if (kind === "partial") {
      parts.push(`失敗 ${count} 件`);
    }
  }
  return { kind, summary: parts.join(" / "), hint: HINTS[kind] };
}

export function exploreResultText({ freedText, usesTrash, removal, failedCount }) {
  const kind = outcomeKind(failedCount, removal);
  if (kind === "failed" || kind === "unknown") {
    return { kind, summary: failedText(kind, failedCount) };
  }
  const parts = [modeText(usesTrash), `解放済み: ${freedText}`];
  if (kind === "partial") {
    parts.push(`失敗 ${failedCount} 件`);
  }
  return { kind, summary: parts.join(" / ") };
}

export function skipLine(skip) {
  return `${skip.path} — ${skip.reason}`;
}
