// sasurahime GUI — zero-build frontend (ES Modules, window.__TAURI__ bridge).
// Rendering hygiene: every string from the backend (names, paths, errors)
// goes through textContent — never innerHTML.

// Run-gate predicates live in run-gate.js (pure logic, no DOM) so
// scripts/check-gui-run-gate.mjs can pin the BDD scenarios under plain node.
import {
  missingConfirmationTitles,
  runGateDecision,
} from "./run-gate.js";
// The preview summary's byte-source decision is pure too (no DOM) so
// scripts/check-gui-preview-summary.mjs can pin it under plain node.
import { previewSummaryDecision } from "./preview-summary.js";
// Run-result wording, pinned by scripts/check-gui-run-outcome.mjs.
import { exploreResultText, runResultText, skipLine } from "./run-outcome.js";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const PROGRESS_EVENT = "sasurahime://progress";

// Same vocabulary as the web UI (src/web/assets/flow.js).
const STATUS_MAP = {
  pruneable: { label: "削除可能", cls: "status status-ok" },
  clean: { label: "クリーン", cls: "status status-clean" },
  "not found": { label: "未導入", cls: "status status-muted" },
  unavailable: { label: "権限不足", cls: "status status-warn" },
  unknown: { label: "サイズ非計測", cls: "status status-info" },
};

const RISK_MAP = {
  Safe: { label: "安全", cls: "risk-badge risk-safe" },
  Moderate: { label: "中程度", cls: "risk-badge risk-moderate" },
  Risky: { label: "要注意", cls: "risk-badge risk-risky" },
  Manual: { label: "手動確認", cls: "risk-badge risk-manual" },
  unknown: { label: "-", cls: "risk-badge" },
};

// Shared byte formatter: same units as the web UI (api.js formatBytes).
function formatBytes(v) {
  const n = Number(v) || 0;
  if (n >= 1073741824) {
    return (n / 1073741824).toFixed(1) + " GiB";
  }
  if (n >= 1048576) {
    return (n / 1048576).toFixed(1) + " MiB";
  }
  if (n >= 1024) {
    return (n / 1024).toFixed(1) + " KiB";
  }
  return String(n) + " B";
}

function el(tag, text, className) {
  const node = document.createElement(tag);
  if (text !== undefined && text !== null) {
    node.textContent = String(text);
  }
  if (className) {
    node.className = className;
  }
  return node;
}

function badge(text, map, fallbackKey) {
  const entry = map[String(text)] || map[fallbackKey] || { label: String(text), cls: "status" };
  return el("span", entry.label, entry.cls);
}

function setHidden(node, hidden) {
  if (hidden) {
    node.setAttribute("hidden", "");
  } else {
    node.removeAttribute("hidden");
  }
}

// ---------------------------------------------------------------------------
// Tabs
// ---------------------------------------------------------------------------

const TAB_IDS = ["scan", "config", "history", "explore"];

function switchTab(name) {
  for (const id of TAB_IDS) {
    document.getElementById(`tab-${id}`).classList.toggle("is-active", id === name);
    setHidden(document.getElementById(`view-${id}`), id !== name);
  }
  // Load on every switch: the views always show the file's current truth
  // (a finished clean is visible the moment 履歴 opens; an externally
  // edited config.toml is picked up before the next save).
  if (name === "config") {
    loadConfig();
  } else if (name === "history") {
    loadHistory();
  }
}

// ---------------------------------------------------------------------------
// Scan flow
// ---------------------------------------------------------------------------

const scanState = {
  seq: 0, // race guard: only the latest scan may render
  rows: [],
};

async function runScan() {
  const seq = ++scanState.seq;
  const button = document.getElementById("scan-button");
  const progress = document.getElementById("scan-progress");
  const errorLine = document.getElementById("scan-error");
  const emptyLine = document.getElementById("scan-empty");
  button.disabled = true;
  setHidden(errorLine, true);
  setHidden(emptyLine, true);
  progress.textContent = "スキャンを実行しています...";
  setHidden(progress, false);
  try {
    const documentJson = await invoke("run_scan");
    if (seq !== scanState.seq) {
      return; // a newer scan superseded this one
    }
    const doc = JSON.parse(documentJson);
    renderScan(doc);
    if (!doc.targets || doc.targets.length === 0) {
      setHidden(emptyLine, false);
    }
  } catch (err) {
    if (seq === scanState.seq) {
      errorLine.textContent = typeof err === "string" ? err : String(err);
      setHidden(errorLine, false);
    }
  } finally {
    if (seq === scanState.seq) {
      button.disabled = false;
      setHidden(progress, true);
    }
  }
}

function renderScan(doc) {
  const tbody = document.getElementById("scan-tbody");
  while (tbody.firstChild) {
    tbody.removeChild(tbody.firstChild);
  }
  scanState.rows = doc.targets || [];
  for (const target of scanState.rows) {
    tbody.appendChild(buildScanRow(target));
  }
  const total = document.getElementById("scan-total");
  total.textContent = formatBytes(doc.total_reclaimable_bytes || 0);
}

// Target metadata joined by name (list_targets): the scan document carries
// no description field, so the scan view and the detail header take the
// description from this once-at-boot fetch — the same descriptions the web
// scan view shows. Missing entries (a target list_targets does not know)
// simply render without a description.
const targetMeta = new Map();

function descriptionFor(name) {
  return targetMeta.get(name)?.description || "";
}

async function loadTargetMeta() {
  try {
    const infos = await invoke("list_targets");
    for (const info of infos || []) {
      targetMeta.set(info.name, info);
    }
  } catch {
    // Non-fatal: descriptions stay empty, like the version badge.
  }
}

function buildScanRow(target) {
  const tr = document.createElement("tr");

  const nameCell = el("td", "", "cell-name");
  nameCell.appendChild(el("div", target.name, "cell-name"));
  nameCell.appendChild(el("div", descriptionFor(target.name), "cell-desc"));
  tr.appendChild(nameCell);

  const sizeCell = el("td", "", "num");
  sizeCell.appendChild(
    el(
      "span",
      target.size_bytes !== null && target.size_bytes !== undefined
        ? formatBytes(target.size_bytes)
        : "-",
    ),
  );
  tr.appendChild(sizeCell);

  const statusCell = el("td");
  statusCell.appendChild(badge(target.status, STATUS_MAP, "unknown"));
  tr.appendChild(statusCell);

  const riskCell = el("td");
  riskCell.appendChild(badge(target.risk, RISK_MAP, "unknown"));
  tr.appendChild(riskCell);

  const actionCell = el("td");
  const detailButton = el("button", "試算", "btn btn-small");
  detailButton.type = "button";
  detailButton.addEventListener("click", () => openTargetDetail(target.name));
  actionCell.appendChild(detailButton);
  tr.appendChild(actionCell);

  return tr;
}

// ---------------------------------------------------------------------------
// Target detail: preview (dry-run) -> confirm -> clean, two-stage gate
// ---------------------------------------------------------------------------

// Web's exact wording (src/web/assets/i18n.js) for the run-gate refusal
// codes run-gate.js returns (the gate module itself stays text-free): the
// empty-selection refusal for a selection target, and the all-confirmed
// hint of the confirm box.
const ITEMS_REQUIRED_HINT = "この対象は削除する個別項目にチェックを入れてから試算してください。";
const CONFIRM_REQUIRED_HINT =
  "上記の必須確認項目すべてにチェックを入れると実行ボタンが有効になります。";

const GATE_REASON_TEXT = {
  "confirm-required": CONFIRM_REQUIRED_HINT,
  "items-required": ITEMS_REQUIRED_HINT,
};

const detailState = {
  target: null,
  previewed: false,
  seq: 0, // race guard: only the latest preview/clean may render
  selected: new Set(), // checked selectable-item ids (the preview's selection)
  approved: new Set(), // checked confirmation ids (approved_confirmations)
  items: [], // the preview's selectable-item checklist rows
  confirmations: [], // the preview's pending confirmation requirements
};

function openTargetDetail(name) {
  // Invalidate in-flight preview/clean renders of the PREVIOUS target: a
  // late preview for A must never pass the stale guard and enable a run
  // of B on A's result (the close handler uses the same idiom).
  detailState.seq += 1;
  // The scan row's size feeds the preview summary's honest fallback
  // (preview-summary.js): the freshest estimate the user just saw for this
  // target. A target opened without a scan (explore view) simply has none.
  const scanRow = scanState.rows.find((row) => row.name === name) || null;
  detailState.target = { name, scanSizeBytes: scanRow ? scanRow.size_bytes : null };
  detailState.previewed = false;
  detailState.selected.clear();
  detailState.approved.clear();
  detailState.items = [];
  detailState.confirmations = [];

  document.getElementById("detail-name").textContent = name;
  document.getElementById("detail-desc").textContent = descriptionFor(name);
  setHidden(document.getElementById("target-detail"), false);
  setHidden(document.getElementById("preview-result"), true);
  setHidden(document.getElementById("clean-result"), true);
  setHidden(document.getElementById("detail-error"), true);
  setHidden(document.getElementById("detail-progress"), true);
  setHidden(document.getElementById("run-gate-hint"), true);
  document.getElementById("clean-button").disabled = true;
  document.getElementById("detail-hint").textContent =
    "削除は「プレビュー」で試算を確認した後のみ実行できます。実行はごみ箱への移動が既定です。";
  document.getElementById("target-detail").scrollIntoView({ behavior: "smooth", block: "nearest" });
}

async function runPreview() {
  if (!detailState.target) {
    return;
  }
  const seq = ++detailState.seq;
  detailState.previewed = false;
  const previewButton = document.getElementById("preview-button");
  const cleanButton = document.getElementById("clean-button");
  const progress = document.getElementById("detail-progress");
  const errorLine = document.getElementById("detail-error");
  previewButton.disabled = true;
  cleanButton.disabled = true;
  setHidden(errorLine, true);
  setHidden(document.getElementById("preview-result"), true);
  setHidden(document.getElementById("clean-result"), true);
  progress.textContent = "試算 (プレビュー) を実行しています...";
  setHidden(progress, false);
  try {
    // Web parity: the preview is per-selection. Nothing checked means no
    // items field (a whole-target preview, exactly web's optional-target
    // semantics) — an empty array never leaves the frontend.
    const args = { name: detailState.target.name };
    if (detailState.selected.size > 0) {
      args.selectedItems = Array.from(detailState.selected);
    }
    const dto = await invoke("preview_target", args);
    if (seq !== detailState.seq) {
      return;
    }
    detailState.previewed = true;
    // Approvals belong to the preview they were checked on (web clears
    // confirmedWarningIds when a preview starts).
    detailState.approved.clear();
    detailState.items = Array.isArray(dto.selectableItems) ? dto.selectableItems : [];
    detailState.confirmations = Array.isArray(dto.confirmations) ? dto.confirmations : [];
    renderResult("preview-result", "preview-summary", "preview-skips", dto, true);
    renderSelectableItems();
    renderPendingConfirmations();
    updateRunGate();
    document.getElementById("detail-hint").textContent =
      "試算を確認しました。「実行する」で削除を実行します (ごみ箱モードの設定に従います)。";
  } catch (err) {
    if (seq === detailState.seq) {
      errorLine.textContent = typeof err === "string" ? err : String(err);
      setHidden(errorLine, false);
    }
  } finally {
    if (seq === detailState.seq) {
      previewButton.disabled = false;
      setHidden(progress, true);
    }
  }
}

async function runClean() {
  if (!detailState.target || !detailState.previewed) {
    return; // two-stage gate: never clean without a confirmed preview
  }
  if (!runGateDecision(detailGateInput()).allowed) {
    return; // the run button is disabled for both; this is the belt to it
  }
  const seq = ++detailState.seq;
  const cleanButton = document.getElementById("clean-button");
  const previewButton = document.getElementById("preview-button");
  const progress = document.getElementById("detail-progress");
  const errorLine = document.getElementById("detail-error");
  cleanButton.disabled = true;
  previewButton.disabled = true;
  setHidden(errorLine, true);
  setHidden(document.getElementById("clean-result"), true);
  progress.textContent = "削除を実行しています...";
  setHidden(progress, false);
  try {
    const args = {
      name: detailState.target.name,
      approvedConfirmations: Array.from(detailState.approved),
    };
    if (detailState.selected.size > 0) {
      args.selectedItems = Array.from(detailState.selected);
    }
    const dto = await invoke("clean_target", args);
    if (seq !== detailState.seq) {
      return;
    }
    const outcome = renderResult("clean-result", "clean-summary", "clean-skips", dto, dto.dryRun);
    // A finished run invalidates the preview: re-preview before another run.
    // The selection is dropped with it — the deleted items no longer
    // enumerate, so a stale id would only preview into nothing (web's flow
    // re-enters at step 1, where re-selection happens).
    detailState.previewed = false;
    detailState.selected.clear();
    renderSelectableItems();
    document.getElementById("detail-hint").textContent = outcome.hint;
  } catch (err) {
    if (seq === detailState.seq) {
      errorLine.textContent = typeof err === "string" ? err : String(err);
      setHidden(errorLine, false);
    }
  } finally {
    if (seq === detailState.seq) {
      previewButton.disabled = false;
      updateRunGate();
      setHidden(progress, true);
    }
  }
}

// --- the preview's selectable-item checklist (web item-drawer parity) ------

// Renders from detailState.items; checkbox states come from
// detailState.selected so a re-preview keeps the user's selection.
function renderSelectableItems() {
  const box = document.getElementById("preview-items");
  const list = document.getElementById("preview-item-list");
  while (list.firstChild) {
    list.removeChild(list.firstChild);
  }
  for (const item of detailState.items) {
    list.appendChild(buildSelectableItemRow(item));
  }
  setHidden(box, detailState.items.length === 0);
  document.getElementById("preview-items-count").textContent =
    detailState.selected.size > 0
      ? `選択項目 ${detailState.selected.size} 件`
      : "";
}

function buildSelectableItemRow(item) {
  const li = document.createElement("li");
  const label = el("label", null, "item-row");
  const checkbox = document.createElement("input");
  checkbox.type = "checkbox";
  checkbox.checked = detailState.selected.has(item.id);
  checkbox.addEventListener("change", () => {
    if (checkbox.checked) {
      detailState.selected.add(item.id);
    } else {
      detailState.selected.delete(item.id);
    }
    onSelectionMutated();
  });
  label.appendChild(checkbox);

  const nameWrap = el("span", null, "item-name");
  nameWrap.appendChild(el("span", item.label || item.id));
  if (item.detail && item.detail !== item.label) {
    nameWrap.appendChild(el("span", item.detail, "item-detail"));
  }
  if (item.running) {
    nameWrap.appendChild(el("span", "実行中", "status status-warn"));
  }
  if (item.warning) {
    nameWrap.appendChild(el("span", item.warning, "item-detail"));
  }
  label.appendChild(nameWrap);

  label.appendChild(
    el(
      "span",
      item.sizeBytes !== null && item.sizeBytes !== undefined
        ? formatBytes(item.sizeBytes)
        : "-",
      "item-size",
    ),
  );
  li.appendChild(label);
  return li;
}

// Any selection change makes the previewed estimate and confirmations stale
// (web previews per selection: web returns to step 1 and re-previews), so
// the run needs a fresh preview — approvals are dropped with the preview.
function onSelectionMutated() {
  if (detailState.previewed) {
    detailState.previewed = false;
    detailState.approved.clear();
    setHidden(document.getElementById("preview-confirms"), true);
    document.getElementById("detail-hint").textContent =
      "選択を変更しました。再度「プレビュー (試算)」で試算してから実行してください。";
  }
  renderSelectableItems();
  updateRunGate();
}

// --- the preview's pending confirmations (web step-2 confirm-box parity) ---

// One checkbox per requirement; the run button enables only when ALL are
// approved. The backend keeps its own gate (「確認が必要です: …」) as the
// safety net — the UI fills approved_confirmations so the gate passes.
function renderPendingConfirmations() {
  const box = document.getElementById("preview-confirms");
  const list = document.getElementById("preview-confirm-list");
  while (list.firstChild) {
    list.removeChild(list.firstChild);
  }
  for (const req of detailState.confirmations) {
    list.appendChild(buildConfirmationRow(req));
  }
  setHidden(box, detailState.confirmations.length === 0);
  setHidden(
    document.getElementById("confirm-required-hint"),
    detailState.confirmations.length === 0,
  );
}

function buildConfirmationRow(req) {
  const li = document.createElement("li");
  const label = el("label", null, "confirm-item");
  const checkbox = document.createElement("input");
  checkbox.type = "checkbox";
  checkbox.checked = detailState.approved.has(req.id);
  checkbox.addEventListener("change", () => {
    if (checkbox.checked) {
      detailState.approved.add(req.id);
    } else {
      detailState.approved.delete(req.id);
    }
    updateRunGate();
  });
  label.appendChild(checkbox);

  const content = el("span", null, "confirm-body");
  const titleRow = el("span", null, "confirm-title");
  titleRow.appendChild(el("strong", req.title));
  if (req.target) {
    titleRow.appendChild(el("span", req.target, "status status-info"));
  }
  content.appendChild(titleRow);
  if (req.message) {
    content.appendChild(el("span", req.message, "confirm-message"));
  }
  label.appendChild(content);
  li.appendChild(label);
  return li;
}

// --- the run button's gate (web step-2 parity) ------------------------------

// The gate predicates live in run-gate.js (pure, pinned by
// scripts/check-gui-run-gate.mjs); these adapters feed them detailState —
// the single owner of the gate's state — and render the refusal text.
function allConfirmationsApproved() {
  return (
    missingConfirmationTitles(detailState.confirmations, detailState.approved).length === 0
  );
}

function detailGateInput() {
  return {
    previewed: detailState.previewed,
    targetName: detailState.target && detailState.target.name,
    items: detailState.items,
    selected: detailState.selected,
    confirmations: detailState.confirmations,
    approved: detailState.approved,
  };
}

function updateRunGate() {
  const runButton = document.getElementById("clean-button");
  const hint = document.getElementById("run-gate-hint");
  const decision = runGateDecision(detailGateInput());
  const reason = decision.reason === null ? "" : GATE_REASON_TEXT[decision.reason];
  runButton.disabled = !decision.allowed;
  hint.textContent = reason;
  setHidden(hint, reason === "");
  setHidden(
    document.getElementById("confirm-required-hint"),
    detailState.confirmations.length === 0 || allConfirmationsApproved(),
  );
}

// The preview summary's not-estimated note, shown with the scan-time
// fallback only (web i18n vocabulary spirit: scannedSize + previewNotEstimated,
// GUI wording).
const PREVIEW_SCAN_ESTIMATE_NOTE = "スキャン時の試算値です（実行時に再計測されます）";

// The 解放見込み part of the PREVIEW summary, decided by the pure
// preview-summary decision (pinned by scripts/check-gui-preview-summary.mjs):
// a real dry-run estimate keeps 「解放見込み」, a 0 B estimate falls back to
// the scan row's size labeled as a scan-time estimate, and 0/0 shows no
// number at all. The RUN result (解放済み) never goes through this.
function previewBytesPart(dto) {
  const decision = previewSummaryDecision({
    bytesFreed: dto.bytesFreed,
    scanSizeBytes: detailState.target && detailState.target.scanSizeBytes,
  });
  if (decision.kind === "preview") {
    return `解放見込み: ${formatBytes(decision.bytes)}`;
  }
  if (decision.kind === "scan-estimate") {
    return `解放見込み (スキャン値): ${formatBytes(decision.bytes)} ― ${PREVIEW_SCAN_ESTIMATE_NOTE}`;
  }
  return "解放見込み: 試算なし";
}

function renderSkipList(listId, skipped) {
  const list = document.getElementById(listId);
  while (list.firstChild) {
    list.removeChild(list.firstChild);
  }
  for (const skip of skipped || []) {
    list.appendChild(buildSkipRow(skip));
  }
}

function buildSkipRow(skip) {
  const li = el("li", skipLine(skip));
  if (skip.advice) {
    li.appendChild(el("div", `対処: ${skip.advice}`));
  }
  if (skip.detail) {
    const details = document.createElement("details");
    details.appendChild(el("summary", "詳細"));
    details.appendChild(el("div", skip.detail, "skip-detail"));
    li.appendChild(details);
  }
  return li;
}

// Returns the run's outcome wording (null for a preview).
function renderResult(boxId, summaryId, listId, dto, isPreview) {
  const summary = document.getElementById(summaryId);
  let outcome = null;
  if (isPreview) {
    summary.textContent = [
      `対象: ${dto.name || "-"}`,
      previewBytesPart(dto),
      dto.usesTrash ? "ごみ箱へ移動" : "完全削除",
    ].join(" / ");
  } else {
    outcome = runResultText({
      name: dto.name,
      freedText: formatBytes(dto.bytesFreed),
      usesTrash: dto.usesTrash,
      removal: dto.removal,
      skipped: dto.skipped,
    });
    summary.textContent = outcome.summary;
  }

  renderSkipList(listId, dto.skipped);
  setHidden(document.getElementById(boxId), false);
  return outcome;
}

// ---------------------------------------------------------------------------
// Config view: load -> edit -> explicit save (the web tab's confirm flow)
// ---------------------------------------------------------------------------

const configState = {
  seq: 0, // race guard: only the latest load/save may render
  dto: null, // the config the form was last filled from (version guard)
};

function fillConfigForm(dto) {
  configState.dto = dto;
  document.getElementById("config-trash-mode").checked = Boolean(dto.trashMode);
  document.getElementById("config-suppress").checked = Boolean(dto.suppress);
  document.getElementById("config-deep-suppress").checked = Boolean(dto.deepSuppress);
  document.getElementById("config-keep-days").value =
    dto.logsKeepDays === null || dto.logsKeepDays === undefined
      ? ""
      : String(dto.logsKeepDays);
  const exclude = Array.isArray(dto.exclude) ? dto.exclude : [];
  document.getElementById("config-exclude").value = exclude.join("\n");
  document.getElementById("config-exclude-label").textContent =
    `除外リスト (${exclude.length} 件・1 行に 1 件)`;
  const openButton = document.getElementById("config-open-file");
  if (dto.configPath) {
    openButton.title = dto.configPath;
  }
}

async function loadConfig() {
  const seq = ++configState.seq;
  const status = document.getElementById("config-status");
  const errorLine = document.getElementById("config-error");
  const form = document.getElementById("config-form");
  setHidden(errorLine, true);
  setHidden(document.getElementById("config-saved"), true);
  status.textContent = "設定を読み込んでいます...";
  setHidden(status, false);
  try {
    const dto = await invoke("get_config");
    if (seq !== configState.seq) {
      return;
    }
    fillConfigForm(dto);
    setHidden(form, false);
  } catch (err) {
    if (seq === configState.seq) {
      errorLine.textContent = typeof err === "string" ? err : String(err);
      setHidden(errorLine, false);
    }
  } finally {
    if (seq === configState.seq) {
      setHidden(status, true);
    }
  }
}

async function saveConfig(event) {
  event.preventDefault(); // the ONLY write path: this explicit submit
  if (!configState.dto) {
    return;
  }
  const seq = ++configState.seq;
  const saveButton = document.getElementById("config-save");
  const errorLine = document.getElementById("config-error");
  const keepDaysRaw = document.getElementById("config-keep-days").value.trim();
  const excludeRaw = document.getElementById("config-exclude").value;
  // Empty lines are layout noise, not intended items: the backend rejects
  // empty exclude strings, so they never leave the textarea.
  const exclude = excludeRaw
    .split("\n")
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  // A number the IPC JSON cannot represent exactly would die as an English
  // serde error; refuse it here with the same message the backend uses.
  // The 1〜3650 range itself stays backend-enforced (the authority).
  const keepDays = keepDaysRaw === "" ? null : Number(keepDaysRaw);
  if (keepDays !== null && !Number.isSafeInteger(keepDays)) {
    errorLine.textContent = "ログ保持日数は 1〜3650 の範囲で指定してください。";
    setHidden(errorLine, false);
    return;
  }
  setHidden(errorLine, true);
  setHidden(document.getElementById("config-saved"), true);
  saveButton.disabled = true;
  try {
    const patch = {
      configVersion: configState.dto.configVersion,
      trashMode: document.getElementById("config-trash-mode").checked,
      suppress: document.getElementById("config-suppress").checked,
      deepSuppress: document.getElementById("config-deep-suppress").checked,
      // An empty field means "leave unchanged" (the shared write path's
      // None); anything else goes through the backend's range validation.
      logsKeepDays: keepDays,
      exclude,
    };
    const dto = await invoke("set_config", { patch });
    if (seq !== configState.seq) {
      return;
    }
    // Refill from the backend's re-read: the form now shows the file's
    // truth, and the next save guards with the new version.
    fillConfigForm(dto);
    setHidden(document.getElementById("config-saved"), false);
  } catch (err) {
    if (seq === configState.seq) {
      errorLine.textContent = typeof err === "string" ? err : String(err);
      setHidden(errorLine, false);
    }
  } finally {
    if (seq === configState.seq) {
      saveButton.disabled = false;
    }
  }
}

async function openConfigFile() {
  const path = configState.dto && configState.dto.configPath;
  if (!path) {
    return;
  }
  const errorLine = document.getElementById("config-error");
  setHidden(errorLine, true);
  try {
    await invoke("reveal_in_finder", { path });
  } catch (err) {
    errorLine.textContent = typeof err === "string" ? err : String(err);
    setHidden(errorLine, false);
  }
}

// ---------------------------------------------------------------------------
// History view: the real history.json (newest first) + totals
// ---------------------------------------------------------------------------

const historyState = {
  seq: 0, // race guard: only the latest load may render
};

function historyWhen(timestamp) {
  // RFC3339 local-offset timestamps from history.rs; show YYYY-MM-DD HH:MM.
  const s = typeof timestamp === "string" ? timestamp : "";
  return s.length >= 16 ? s.slice(0, 16).replace("T", " ") : s;
}

function buildHistoryRow(entry) {
  const tr = document.createElement("tr");
  tr.appendChild(el("td", historyWhen(entry.timestamp)));
  tr.appendChild(el("td", entry.cleaner || "-", "cell-name"));
  tr.appendChild(el("td", formatBytes(entry.freedBytes), "num"));
  const methodCell = el("td");
  methodCell.appendChild(
    entry.movedToTrash
      ? el("span", "ごみ箱", "status status-ok")
      : el("span", "完全削除", "status status-muted"),
  );
  tr.appendChild(methodCell);
  return tr;
}

async function loadHistory() {
  const seq = ++historyState.seq;
  const status = document.getElementById("history-status");
  const errorLine = document.getElementById("history-error");
  const emptyLine = document.getElementById("history-empty");
  const tbody = document.getElementById("history-tbody");
  const reloadButton = document.getElementById("history-reload");
  setHidden(errorLine, true);
  setHidden(emptyLine, true);
  status.textContent = "履歴を読み込んでいます...";
  setHidden(status, false);
  reloadButton.disabled = true;
  try {
    const dto = await invoke("get_history");
    if (seq !== historyState.seq) {
      return;
    }
    document.getElementById("history-total").textContent = formatBytes(dto.totalFreed || 0);
    document.getElementById("history-runs").textContent = String(dto.runCount || 0);
    while (tbody.firstChild) {
      tbody.removeChild(tbody.firstChild);
    }
    const entries = Array.isArray(dto.entries) ? dto.entries : [];
    for (const entry of entries) {
      tbody.appendChild(buildHistoryRow(entry));
    }
    setHidden(emptyLine, entries.length > 0);
  } catch (err) {
    if (seq === historyState.seq) {
      errorLine.textContent = typeof err === "string" ? err : String(err);
      setHidden(errorLine, false);
    }
  } finally {
    if (seq === historyState.seq) {
      setHidden(status, true);
      reloadButton.disabled = false;
    }
  }
}

// ---------------------------------------------------------------------------
// Explore view: preset 走査 → 選択 → 試算 → 確認 (2 段構え) → 個別削除.
// The backend resolves every requested path through the web's shared gate
// (managed rows are refused; only the latest scan results qualify), so this
// code sends display paths and renders what comes back — no local deletion
// logic, no innerHTML.
// ---------------------------------------------------------------------------

const exploreState = {
  seq: 0, // race guard: only the latest scan may render
  actionSeq: 0, // race guard for the preview/clean pair
  busy: false, // scan or dry-run in flight
  cleaning: false, // the confirmed deletion in flight
  managed: [],
  unmanaged: [],
  computedAtSecs: null,
  selected: new Set(), // display paths of the checked unmanaged rows
  preview: null, // the confirmed dry-run ({ totalBytes, items })
};

function exploreBusy() {
  return exploreState.busy || exploreState.cleaning;
}

function showExploreError(err) {
  const errorLine = document.getElementById("explore-error");
  errorLine.textContent = typeof err === "string" ? err : String(err);
  setHidden(errorLine, false);
}

async function runExploreScan() {
  const seq = ++exploreState.seq;
  exploreState.busy = true;
  exploreState.preview = null; // a new scan invalidates a stale preview
  exploreState.selected.clear();
  setHidden(document.getElementById("explore-preview"), true);
  setHidden(document.getElementById("explore-error"), true);
  const button = document.getElementById("explore-start");
  const progress = document.getElementById("explore-progress");
  button.disabled = true;
  progress.textContent = "探索スキャンを実行しています...";
  setHidden(progress, false);
  renderExploreResults(); // rebuild rows disabled while the scan runs
  try {
    const dto = await invoke("explore_scan", {
      preset: document.getElementById("explore-preset").value,
    });
    if (seq !== exploreState.seq) {
      return; // a newer scan superseded this one
    }
    exploreState.managed = Array.isArray(dto.managed) ? dto.managed : [];
    exploreState.unmanaged = Array.isArray(dto.unmanaged) ? dto.unmanaged : [];
    exploreState.computedAtSecs = dto.computedAtSecs || null;
    renderExploreResults();
  } catch (err) {
    if (seq === exploreState.seq) {
      showExploreError(err);
    }
  } finally {
    if (seq === exploreState.seq) {
      exploreState.busy = false;
      setHidden(progress, true);
      renderExploreResults();
    }
  }
}

function buildRevealButton(absPath) {
  const btn = el("button", "Finderで開く", "btn btn-small");
  btn.type = "button";
  btn.disabled = exploreBusy();
  btn.addEventListener("click", async () => {
    btn.disabled = true;
    setHidden(document.getElementById("explore-error"), true);
    const progress = document.getElementById("explore-progress");
    try {
      await invoke("reveal_in_finder", { path: absPath });
      progress.textContent = "Finder で表示しました";
      setHidden(progress, false);
    } catch (err) {
      showExploreError(err);
    } finally {
      btn.disabled = false;
    }
  });
  return btn;
}

// 第2層 (parentSizeBytes が Some) の表示: ファイル名部分だけを `↳ {name}` に
// 置き換え、末尾に `(親の{percent}%)` を付ける。parent が 0/欠損のときは割合なし。
// TUI (`src/explorer.rs` の display_path_indented) と同じ式にする。
function exploreChildLabel(pathStr, sizeBytes, parentSize) {
  const name = pathStr.includes("/") ? pathStr.slice(pathStr.lastIndexOf("/") + 1) : pathStr;
  const dir = pathStr.includes("/") ? pathStr.slice(0, pathStr.lastIndexOf("/")) : "";
  const indented = dir ? `${dir}/↳ ${name}` : `↳ ${name}`;
  if (!parentSize) {
    return indented;
  }
  const percent = Math.floor(((Number(sizeBytes) || 0) * 100) / parentSize);
  return `${indented} (親の${percent}%)`;
}

function exploreParentSizeOf(item) {
  if (!item) {
    return null;
  }
  const v = item.parentSizeBytes ?? item.parent_size_bytes;
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

function exploreShownPath(item) {
  const pathStr = String((item && item.displayPath) || "");
  const parentSize = exploreParentSizeOf(item);
  return parentSize !== null
    ? exploreChildLabel(pathStr, item && item.sizeBytes, parentSize)
    : pathStr;
}

function buildExploreUnmanagedRow(item) {
  const tr = document.createElement("tr");

  const checkCell = el("td");
  const checkbox = document.createElement("input");
  checkbox.type = "checkbox";
  checkbox.checked = exploreState.selected.has(item.displayPath);
  checkbox.disabled = exploreBusy();
  checkbox.addEventListener("change", () => {
    if (checkbox.checked) {
      exploreState.selected.add(item.displayPath);
    } else {
      exploreState.selected.delete(item.displayPath);
    }
    // Selection changed → the previous preview no longer matches (web parity).
    exploreState.preview = null;
    setHidden(document.getElementById("explore-preview"), true);
    updateExploreControls();
  });
  checkCell.appendChild(checkbox);
  tr.appendChild(checkCell);

  const pathCell = el("td", "", "cell-name");
  pathCell.appendChild(el("div", exploreShownPath(item), "cell-name"));
  const badges = el("div", "", "explore-path-badges");
  badges.appendChild(el("span", "未管理", "status status-warn"));
  pathCell.appendChild(badges);
  tr.appendChild(pathCell);

  tr.appendChild(el("td", formatBytes(item.sizeBytes), "num"));

  const actionCell = el("td");
  actionCell.appendChild(buildRevealButton(item.absPath));
  tr.appendChild(actionCell);
  return tr;
}

function buildExploreManagedRow(item) {
  const tr = document.createElement("tr");

  const pathCell = el("td", "", "cell-name");
  pathCell.appendChild(el("div", exploreShownPath(item), "cell-name"));
  const badges = el("div", "", "explore-path-badges");
  badges.appendChild(el("span", "管理対象", "status status-ok"));
  if (item.managedTarget) {
    badges.appendChild(el("span", item.managedTarget, "status status-info"));
  }
  pathCell.appendChild(badges);
  tr.appendChild(pathCell);

  tr.appendChild(el("td", formatBytes(item.sizeBytes), "num"));

  const actionCell = el("td");
  const scanButton = el("button", "スキャンタブで開く", "btn btn-small");
  scanButton.type = "button";
  scanButton.addEventListener("click", () => {
    switchTab("scan");
    if (item.managedTarget) {
      openTargetDetail(item.managedTarget);
    }
  });
  actionCell.appendChild(scanButton);
  actionCell.appendChild(buildRevealButton(item.absPath));
  tr.appendChild(actionCell);
  return tr;
}

function renderExploreResults() {
  const unmanagedBody = document.getElementById("explore-unmanaged-tbody");
  const managedBody = document.getElementById("explore-managed-tbody");
  while (unmanagedBody.firstChild) {
    unmanagedBody.removeChild(unmanagedBody.firstChild);
  }
  while (managedBody.firstChild) {
    managedBody.removeChild(managedBody.firstChild);
  }

  const managed = exploreState.managed
    .slice()
    .sort((a, b) => (b.sizeBytes || 0) - (a.sizeBytes || 0));
  const unmanaged = exploreState.unmanaged
    .slice()
    .sort((a, b) => (b.sizeBytes || 0) - (a.sizeBytes || 0));

  // Selections that no longer exist in the results are dropped (web parity).
  const validPaths = new Set(unmanaged.map((item) => item.displayPath));
  for (const path of Array.from(exploreState.selected)) {
    if (!validPaths.has(path)) {
      exploreState.selected.delete(path);
    }
  }

  for (const item of unmanaged) {
    unmanagedBody.appendChild(buildExploreUnmanagedRow(item));
  }
  for (const item of managed) {
    managedBody.appendChild(buildExploreManagedRow(item));
  }

  setHidden(
    document.getElementById("explore-unmanaged-empty"),
    unmanaged.length > 0,
  );
  setHidden(document.getElementById("explore-managed-empty"), managed.length > 0);
  const hasResults = unmanaged.length > 0 || managed.length > 0;
  setHidden(document.getElementById("explore-hint"), hasResults);
  const meta = document.getElementById("explore-meta");
  if (exploreState.computedAtSecs) {
    meta.textContent = `探索日時: ${new Date(
      exploreState.computedAtSecs * 1000,
    ).toLocaleString()}`;
    setHidden(meta, false);
  } else {
    setHidden(meta, true);
  }
  updateExploreControls();
}

function updateExploreControls() {
  const busy = exploreBusy();
  document.getElementById("explore-start").disabled = busy;
  document.getElementById("explore-preset").disabled = busy;

  let selectedBytes = 0;
  for (const item of exploreState.unmanaged) {
    if (exploreState.selected.has(item.displayPath)) {
      selectedBytes += item.sizeBytes || 0;
    }
  }
  document.getElementById("explore-selected-summary").textContent =
    exploreState.selected.size > 0
      ? `選択中: ${exploreState.selected.size} 件 / ${formatBytes(selectedBytes)}`
      : "";
  document.getElementById("explore-dry-run").disabled =
    busy || exploreState.selected.size === 0;
  document.getElementById("explore-clear-selection").disabled =
    busy || exploreState.selected.size === 0;

  // Header select-all checkbox: checked when every unmanaged row is
  // selected, indeterminate on partial selection, disabled when there is
  // nothing to select or interaction is locked. Rendered rows always drive
  // from exploreState.selected, so this is the single sync point (called
  // after every render and every row toggle).
  const selectAll = document.getElementById("explore-select-all");
  if (selectAll) {
    const total = exploreState.unmanaged.length;
    let count = 0;
    for (const item of exploreState.unmanaged) {
      if (exploreState.selected.has(item.displayPath)) {
        count += 1;
      }
    }
    selectAll.checked = total > 0 && count === total;
    selectAll.indeterminate = count > 0 && count < total;
    selectAll.disabled = busy || total === 0;
  }

  // The 2-stage gate's second stage only exists while a preview stands.
  const items = exploreState.preview && exploreState.preview.items;
  document.getElementById("explore-confirm-clean").disabled =
    busy || !items || items.length === 0;
  document.getElementById("explore-cancel-clean").disabled = busy;
  const previewBox = document.getElementById("explore-preview");
  if (exploreState.preview) {
    document.getElementById("explore-preview-total").textContent =
      `プレビュー合計 (試算値): ${formatBytes(exploreState.preview.totalBytes || 0)}`;
    const list = document.getElementById("explore-preview-items");
    while (list.firstChild) {
      list.removeChild(list.firstChild);
    }
    for (const item of items || []) {
      list.appendChild(el("li", `${item.displayPath} ― ${formatBytes(item.sizeBytes)}`));
    }
    setHidden(previewBox, false);
  } else {
    setHidden(previewBox, true);
  }
}

async function runExploreDryRun() {
  const paths = Array.from(exploreState.selected);
  if (paths.length === 0 || exploreBusy()) {
    return;
  }
  const seq = ++exploreState.actionSeq;
  exploreState.busy = true;
  exploreState.preview = null;
  setHidden(document.getElementById("explore-error"), true);
  const progress = document.getElementById("explore-progress");
  progress.textContent = "選択した項目の試算を実行しています...";
  setHidden(progress, false);
  try {
    const dto = await invoke("explore_dry_run", { paths });
    if (seq !== exploreState.actionSeq) {
      return;
    }
    exploreState.preview = dto;
    updateExploreControls();
    document
      .getElementById("explore-preview")
      .scrollIntoView({ behavior: "smooth", block: "nearest" });
  } catch (err) {
    if (seq === exploreState.actionSeq) {
      showExploreError(err);
    }
  } finally {
    if (seq === exploreState.actionSeq) {
      exploreState.busy = false;
      setHidden(progress, true);
      updateExploreControls();
    }
  }
}

async function runExploreClean() {
  // 2-stage gate: the confirmed preview is the ONLY source of the paths.
  const items = exploreState.preview && exploreState.preview.items;
  const paths = (items || []).map((item) => item.displayPath).filter(Boolean);
  if (paths.length === 0 || exploreBusy()) {
    return;
  }
  const seq = ++exploreState.actionSeq;
  exploreState.cleaning = true;
  setHidden(document.getElementById("explore-error"), true);
  const progress = document.getElementById("explore-progress");
  progress.textContent = "探索対象の削除を実行しています...";
  setHidden(progress, false);
  updateExploreControls();
  try {
    const dto = await invoke("explore_clean", { paths });
    if (seq !== exploreState.actionSeq) {
      return;
    }
    exploreState.preview = null;
    // The deleted rows leave the local results too (the backend dropped
    // them from the stored latest results; a repeat request is refused).
    const cleaned = new Set(dto.cleanedPaths || []);
    exploreState.unmanaged = exploreState.unmanaged.filter(
      (item) => !cleaned.has(item.displayPath),
    );
    for (const path of cleaned) {
      exploreState.selected.delete(path);
    }
    renderExploreResults();

    document.getElementById("explore-clean-summary").textContent = exploreResultText({
      freedText: formatBytes(dto.freedBytes),
      usesTrash: dto.usesTrash,
      removal: dto.removal,
      failedCount: dto.skippedCount,
    }).summary;
    renderSkipList("explore-clean-skips", dto.skippedDetails);
    const pathList = document.getElementById("explore-clean-paths");
    while (pathList.firstChild) {
      pathList.removeChild(pathList.firstChild);
    }
    for (const path of dto.cleanedPaths || []) {
      pathList.appendChild(el("li", path));
    }
    setHidden(document.getElementById("explore-clean-outcome"), false);
  } catch (err) {
    if (seq === exploreState.actionSeq) {
      showExploreError(err);
    }
  } finally {
    if (seq === exploreState.actionSeq) {
      exploreState.cleaning = false;
      setHidden(progress, true);
      renderExploreResults(); // rebuild rows re-enabled
    }
  }
}

function clearExploreSelection() {
  exploreState.selected.clear();
  exploreState.preview = null;
  renderExploreResults();
}

// ---------------------------------------------------------------------------
// Progress events
// ---------------------------------------------------------------------------

function renderProgress(payload) {
  // Stage "scan" drives the toolbar line, "explore" the explore line;
  // preview/clean drive the detail line.
  const line =
    payload.stage === "scan"
      ? document.getElementById("scan-progress")
      : payload.stage === "explore"
        ? document.getElementById("explore-progress")
        : document.getElementById("detail-progress");
  // A progress event emitted just before a command returned can land after
  // the run's cleanup hid the line: an explore line for a run that is no
  // longer busy is stale, so it stays hidden (the next run re-shows it).
  if (payload.stage === "explore" && !exploreBusy()) {
    setHidden(line, true);
    return;
  }
  line.textContent = payload.message || "";
  setHidden(line, false);
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

async function boot() {
  for (const id of TAB_IDS) {
    document.getElementById(`tab-${id}`).addEventListener("click", () => switchTab(id));
  }
  document.getElementById("scan-button").addEventListener("click", () => runScan());
  document.getElementById("preview-button").addEventListener("click", () => runPreview());
  document.getElementById("clean-button").addEventListener("click", () => runClean());
  document.getElementById("preview-items-select-all").addEventListener("click", () => {
    for (const item of detailState.items) {
      detailState.selected.add(item.id);
    }
    onSelectionMutated();
  });
  document.getElementById("preview-items-clear").addEventListener("click", () => {
    detailState.selected.clear();
    onSelectionMutated();
  });
  document.getElementById("detail-close").addEventListener("click", () => {
    detailState.seq += 1; // invalidate in-flight renders
    setHidden(document.getElementById("target-detail"), true);
  });
  document.getElementById("config-form").addEventListener("submit", (ev) => saveConfig(ev));
  document.getElementById("config-reload").addEventListener("click", () => loadConfig());
  document.getElementById("config-open-file").addEventListener("click", () => openConfigFile());
  document.getElementById("history-reload").addEventListener("click", () => loadHistory());
  document.getElementById("explore-start").addEventListener("click", () => runExploreScan());
  document.getElementById("explore-dry-run").addEventListener("click", () => runExploreDryRun());
  document
    .getElementById("explore-clear-selection")
    .addEventListener("click", () => clearExploreSelection());
  document
    .getElementById("explore-select-all")
    .addEventListener("change", (ev) => {
      if (exploreBusy()) {
        return;
      }
      if (ev.target.checked) {
        // Select-all: same post-change flow as a row toggle (web parity),
        // then rebuild the rows so their checkboxes reflect the new
        // selection (the header alone is synced by updateExploreControls,
        // but row boxes are render-time snapshots).
        for (const item of exploreState.unmanaged) {
          exploreState.selected.add(item.displayPath);
        }
        exploreState.preview = null;
        setHidden(document.getElementById("explore-preview"), true);
        renderExploreResults();
      } else {
        clearExploreSelection();
      }
    });
  document
    .getElementById("explore-confirm-clean")
    .addEventListener("click", () => runExploreClean());
  document.getElementById("explore-cancel-clean").addEventListener("click", () => {
    exploreState.preview = null;
    updateExploreControls();
  });

  try {
    const version = await invoke("get_app_version");
    const badgeNode = document.getElementById("app-version");
    if (badgeNode && version) {
      badgeNode.textContent = `v${version}`;
    }
  } catch {
    // Non-fatal: the badge stays empty.
  }

  // Descriptions for the scan view and the detail header (the scan
  // document has none). Non-fatal on failure.
  await loadTargetMeta();

  await listen(PROGRESS_EVENT, (event) => {
    renderProgress(event.payload || {});
  });
}

boot();
