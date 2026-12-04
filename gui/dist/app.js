// sasurahime GUI — zero-build frontend (ES Modules, window.__TAURI__ bridge).
// Rendering hygiene: every string from the backend (names, paths, errors)
// goes through textContent — never innerHTML.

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

const detailState = {
  target: null,
  previewed: false,
  seq: 0, // race guard: only the latest preview/clean may render
};

function openTargetDetail(name) {
  // Invalidate in-flight preview/clean renders of the PREVIOUS target: a
  // late preview for A must never pass the stale guard and enable a run
  // of B on A's result (the close handler uses the same idiom).
  detailState.seq += 1;
  detailState.target = { name };
  detailState.previewed = false;

  document.getElementById("detail-name").textContent = name;
  document.getElementById("detail-desc").textContent = descriptionFor(name);
  setHidden(document.getElementById("target-detail"), false);
  setHidden(document.getElementById("preview-result"), true);
  setHidden(document.getElementById("clean-result"), true);
  setHidden(document.getElementById("detail-error"), true);
  setHidden(document.getElementById("detail-progress"), true);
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
    const dto = await invoke("preview_target", { name: detailState.target.name });
    if (seq !== detailState.seq) {
      return;
    }
    detailState.previewed = true;
    renderResult("preview-result", "preview-summary", "preview-skips", dto, true);
    renderPendingConfirmations(dto);
    cleanButton.disabled = false;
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
    const dto = await invoke("clean_target", {
      name: detailState.target.name,
      approvedConfirmations: [],
    });
    if (seq !== detailState.seq) {
      return;
    }
    renderResult("clean-result", "clean-summary", "clean-skips", dto, dto.dryRun);
    // A finished run invalidates the preview: re-preview before another run.
    detailState.previewed = false;
    document.getElementById("detail-hint").textContent =
      "実行が完了しました。もう一度実行する場合は「プレビュー」からやり直してください。";
  } catch (err) {
    if (seq === detailState.seq) {
      errorLine.textContent = typeof err === "string" ? err : String(err);
      setHidden(errorLine, false);
    }
  } finally {
    if (seq === detailState.seq) {
      cleanButton.disabled = !detailState.previewed;
      previewButton.disabled = false;
      setHidden(progress, true);
    }
  }
}

// Web parity: the preview surfaces the confirmation requirements a real
// clean must have approved. The backend refuses the clean without them
// (「確認が必要です: …」, the same decision web's confirm endpoint makes);
// item-level approval UI is a later PBI, so until then this list explains
// WHY a run is refused instead of offering checkboxes.
function renderPendingConfirmations(dto) {
  const box = document.getElementById("preview-confirms");
  const list = document.getElementById("preview-confirm-list");
  while (list.firstChild) {
    list.removeChild(list.firstChild);
  }
  const pending = Array.isArray(dto.confirmations) ? dto.confirmations : [];
  for (const req of pending) {
    list.appendChild(el("li", `${req.title} — ${req.message}`));
  }
  setHidden(box, pending.length === 0);
}

function renderResult(boxId, summaryId, listId, dto, isPreview) {
  const summary = document.getElementById(summaryId);
  const parts = [`対象: ${dto.name || "-"}`];
  parts.push(
    isPreview ? `解放見込み: ${formatBytes(dto.bytesFreed)}` : `解放済み: ${formatBytes(dto.bytesFreed)}`,
  );
  parts.push(dto.usesTrash ? "ごみ箱へ移動" : "完全削除");
  summary.textContent = parts.join(" / ");

  const skips = document.getElementById(listId);
  while (skips.firstChild) {
    skips.removeChild(skips.firstChild);
  }
  for (const skip of dto.skipped || []) {
    skips.appendChild(el("li", `${skip.path} — ${skip.reason}`));
  }
  setHidden(document.getElementById(boxId), false);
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
// Progress events
// ---------------------------------------------------------------------------

function renderProgress(payload) {
  // Stage "scan" drives the toolbar line; preview/clean drive the detail line.
  const line =
    payload.stage === "scan"
      ? document.getElementById("scan-progress")
      : document.getElementById("detail-progress");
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
  document.getElementById("detail-close").addEventListener("click", () => {
    detailState.seq += 1; // invalidate in-flight renders
    setHidden(document.getElementById("target-detail"), true);
  });
  document.getElementById("config-form").addEventListener("submit", (ev) => saveConfig(ev));
  document.getElementById("config-reload").addEventListener("click", () => loadConfig());
  document.getElementById("config-open-file").addEventListener("click", () => openConfigFile());
  document.getElementById("history-reload").addEventListener("click", () => loadHistory());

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
