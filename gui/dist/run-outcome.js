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
};

// A dry run's predicted skip was never attempted.
export function failedSkips(skipped) {
  return (skipped || []).filter((skip) => !skip.planned);
}

function outcomeKind(failedCount, succeeded) {
  if (failedCount === 0) {
    return "success";
  }
  return succeeded ? "partial" : "failed";
}

function modeText(usesTrash) {
  return usesTrash ? "ごみ箱へ移動" : "完全削除";
}

function failedText(count) {
  return `削除できませんでした (失敗 ${count} 件)`;
}

export function runResultText({ name, freedText, bytesFreed, usesTrash, skipped }) {
  const count = failedSkips(skipped).length;
  // The result carries no success count. Freed bytes or a trash move (set only
  // by a successful deletion) is the evidence, matching the CLI's exit rule.
  const kind = outcomeKind(count, Number(bytesFreed) > 0 || Boolean(usesTrash));
  const parts = [`対象: ${name || "-"}`];
  if (kind === "failed") {
    parts.push(failedText(count));
  } else {
    parts.push(`解放済み: ${freedText}`, modeText(usesTrash));
    if (kind === "partial") {
      parts.push(`失敗 ${count} 件`);
    }
  }
  return { kind, summary: parts.join(" / "), hint: HINTS[kind] };
}

export function exploreResultText({ freedText, usesTrash, cleanedCount, failedCount }) {
  const kind = outcomeKind(failedCount, cleanedCount > 0);
  if (kind === "failed") {
    return { kind, summary: failedText(failedCount) };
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
