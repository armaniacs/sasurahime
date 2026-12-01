// Tab views, live activity bar, 3-step guided scan flow, config+policy, explore, and shutdown UI. DOM APIs only.
import {
  req,
  reqBlob,
  subscribeEvents,
  subscribeScanEvents,
  subscribeBatchEvents,
  subscribeExploreEvents,
  clearNode,
  formatBytes,
} from "./api.js";
import { renderTimeseries } from "./charts.js";
import { T } from "./i18n.js";
import {
  SELECTABLE_ITEM_TARGETS,
  MULTI_SELECT_REQUIRED_TARGETS,
  scanStatusLabel,
  scanStatusClass,
  jobStatusLabel,
  jobStatusClass,
  riskLabel,
  riskClass,
  skippedCategoryLabel,
  skippedCategoryClass,
  dedupeConfirmations,
  isValidApfsThinSize,
  activityPhaseLabel,
  parseDigest,
  filterScanTargets,
  buildWizardBar,
  focusStepCard,
  getServingBrowser,
  isServingFamilyAppName,
  isServingFamilyPath,
} from "./flow.js";

function createEmptySelectionState() {
  return {
    targets: new Set(),
    apps: new Set(),
    targetItems: new Map(),
    apfsThin: null,
  };
}

let scanPollTimer = null;
let scanEventCtrl = null;
let latestScanDigest = null;
let scanWatchToken = 0;

let previewPollTimer = null;
let previewEventCtrl = null;
let activePreviewSettle = null;
let previewDigest = null;
let previewWatchToken = 0;

let jobPollTimer = null;
let eventCtrl = null;
let activeJobSettle = null;
let frozenMode = false;

let exploreWatchToken = 0;
let explorePollTimer = null;
let exploreEventCtrl = null;
let exploreCleanPollTimer = null;
let explorePreset = "default";
let exploreResultsData = null;
let exploreDigest = null;
let exploreMapData = null;
let exploreSelectedPaths = new Set();
let exploreDryRunPreview = null;
let exploreCleanOutcome = null;
let exploreBusyClean = false;
let exploreNoticeMsg = "";
let exploreErrorMsg = "";

let activityAgeTimer = null;
let activityState = {
  mode: "idle",
  phase: "scan",
  summary: "",
  completed: 0,
  total: 0,
  bytesSoFar: 0,
  elapsedSecs: 0,
  recentItems: [],
  updatedAtMs: null,
};

let lastScanData = null;
let lastDoctorData = null;
let scanRefreshPending = false;
let currentStep = 1;
let scanFilter = { onlyPruneable: false, query: "" };
let selectionState = createEmptySelectionState();
let apfsThinDraft = { enabled: false, size: "1GB", urgency: 1 };
let expandedItemTargets = new Set();
let targetItemsCache = new Map();
let step1Notice = "";
let expandedHints = false;

let lastCandidates = [];
let previewErrors = [];
let previewFetchedAt = null;
let previewBusy = false;
let confirmedWarningIds = new Set();
let batchOutcome = [];
let batchRunning = false;

export function bindGate(handler) {
  const btn = document.getElementById("gate-submit");
  const input = document.getElementById("gate-code");
  btn.addEventListener("click", async () => {
    const errBox = document.getElementById("gate-error");
    clearNode(errBox);
    const code = input.value.trim();
    if (!code) {
      errBox.textContent = T.gateMissing;
      return;
    }
    btn.disabled = true;
    try {
      await handler(code);
    } finally {
      btn.disabled = false;
    }
  });
}

export function bindShutdown(handler) {
  const btn = document.getElementById("shutdown-btn");
  const bar = document.getElementById("shutdown-confirm");
  const confirmBtn = document.getElementById("shutdown-confirm-btn");
  const cancelBtn = document.getElementById("shutdown-cancel-btn");
  const errBox = document.getElementById("shutdown-error");

  btn.addEventListener("click", () => {
    clearNode(errBox);
    bar.classList.remove("banner-hidden");
    cancelBtn.focus();
  });

  cancelBtn.addEventListener("click", () => {
    clearNode(errBox);
    bar.classList.add("banner-hidden");
    btn.focus();
  });

  confirmBtn.addEventListener("click", async () => {
    clearNode(errBox);
    confirmBtn.disabled = true;
    cancelBtn.disabled = true;
    try {
      await handler();
    } catch (e) {
      errBox.textContent = errorText(e);
      confirmBtn.disabled = false;
      cancelBtn.disabled = false;
    }
  });
}

export function showGate(message) {
  stopActivityAgeTicker();
  stopScanWatch();
  stopPreviewWatch();
  stopJobWatch();
  stopExploreWatch();
  stopExploreCleanPoll();
  resetExploreState();
  targetItemsCache.clear();
  confirmedWarningIds.clear();
  previewBusy = false;
  batchRunning = false;
  scanRefreshPending = false;
  setActivityIdle(null);
  document.getElementById("gate-view").hidden = false;
  document.getElementById("app-view").hidden = true;
  document.getElementById("shutdown-view").hidden = true;
  document.getElementById("shutdown-btn").hidden = true;
  document.getElementById("shutdown-confirm").classList.add("banner-hidden");
  if (message) {
    document.getElementById("gate-message").textContent = message;
  }
}

export function showApp() {
  document.getElementById("gate-view").hidden = true;
  document.getElementById("app-view").hidden = false;
  document.getElementById("shutdown-view").hidden = true;
  document.getElementById("shutdown-btn").hidden = false;
  document.getElementById("shutdown-confirm").classList.add("banner-hidden");
  renderActivityBar();
  startActivityAgeTicker();
}

export function showShutdownDone() {
  stopActivityAgeTicker();
  stopScanWatch();
  stopPreviewWatch();
  stopJobWatch();
  stopExploreWatch();
  stopExploreCleanPoll();
  resetExploreState();
  targetItemsCache.clear();
  confirmedWarningIds.clear();
  previewBusy = false;
  batchRunning = false;
  scanRefreshPending = false;
  document.getElementById("gate-view").hidden = true;
  document.getElementById("app-view").hidden = true;
  document.getElementById("shutdown-btn").hidden = true;
  document.getElementById("shutdown-confirm").classList.add("banner-hidden");
  document.getElementById("frozen-banner").classList.add("banner-hidden");
  const servingBadge = document.getElementById("serving-browser-badge");
  servingBadge.classList.add("badge-hidden");
  servingBadge.textContent = "";
  document.getElementById("shutdown-view").hidden = false;
}

export function renderServingBadge() {
  const badge = document.getElementById("serving-browser-badge");
  if (!badge) {
    return;
  }
  const family = getServingBrowser();
  if (family === "unknown" || !T.servingFamily[family]) {
    badge.classList.add("badge-hidden");
    badge.textContent = "";
    return;
  }
  badge.classList.remove("badge-hidden");
  badge.textContent = T.servingBadgePrefix + T.servingFamily[family];
}

export function setFrozen(frozen) {
  frozenMode = Boolean(frozen);
  const banner = document.getElementById("frozen-banner");
  clearNode(banner);
  if (frozen) {
    banner.textContent = T.frozen;
    banner.classList.remove("banner-hidden");
  } else {
    banner.classList.add("banner-hidden");
  }
}

export function setMetaSummary(meta) {
  const box = document.getElementById("meta-summary");
  clearNode(box);
  if (!meta) {
    return;
  }
  const parts = [];
  if (meta.version) {
    parts.push("v" + String(meta.version));
  }
  if (typeof meta.target_count === "number") {
    parts.push(String(meta.target_count));
  }
  box.textContent = parts.join(" / ");
}

export function initTabs() {
  const buttons = document.querySelectorAll(".tab-button");
  buttons.forEach((btn) => {
    btn.addEventListener("click", () => selectTab(btn.getAttribute("data-tab")));
  });
  selectTab("scan");
}

export function selectTab(name) {
  const buttons = document.querySelectorAll(".tab-button");
  buttons.forEach((btn) => {
    btn.setAttribute("aria-selected", String(btn.getAttribute("data-tab") === name));
  });
  const panels = document.querySelectorAll(".panel");
  panels.forEach((p) => {
    p.hidden = p.getAttribute("data-panel") !== name;
  });
}

export async function loadAll() {
  await Promise.all([loadScan(), renderDoctor()]);
  await renderTargets();
  await renderHistory();
  await renderExplore();
  await renderConfig();
}

// ---------- live activity bar ----------

function formatActivityAge() {
  if (typeof activityState.updatedAtMs !== "number") {
    return "";
  }
  const secs = Math.max(0, Math.floor((Date.now() - activityState.updatedAtMs) / 1000));
  return T.activityUpdatedAgoPrefix + String(secs) + T.activityUpdatedAgoSuffix;
}

function updateActivityAgeText() {
  const ageEl = document.getElementById("activity-age");
  if (!ageEl) {
    return;
  }
  ageEl.textContent = formatActivityAge();
}

function startActivityAgeTicker() {
  if (activityAgeTimer) {
    return;
  }
  activityAgeTimer = window.setInterval(updateActivityAgeText, 1000);
}

function stopActivityAgeTicker() {
  if (activityAgeTimer) {
    window.clearInterval(activityAgeTimer);
    activityAgeTimer = null;
  }
}

function buildIdleActivitySummary() {
  if (!lastScanData) {
    return T.activityIdleWaiting;
  }
  const targets = Array.isArray(lastScanData.targets) ? lastScanData.targets : [];
  const countText =
    T.activityIdleSummaryPrefix + String(targets.length) + T.activityIdleSummaryCountSuffix;
  const totalText =
    T.totalReclaimable + ": " + formatBytes(lastScanData.total_reclaimable_bytes || 0);
  if (typeof lastScanData.computed_at_secs === "number" && lastScanData.computed_at_secs > 0) {
    const at = new Date(lastScanData.computed_at_secs * 1000).toLocaleString();
    return countText + " ・ " + totalText + " ・ " + T.activityIdleLastScan + ": " + at;
  }
  return countText + " ・ " + totalText;
}

function setActivityIdle(updatedAtMs) {
  let nextUpdatedAt = null;
  if (updatedAtMs === null) {
    nextUpdatedAt = null;
  } else if (typeof updatedAtMs === "number") {
    nextUpdatedAt = updatedAtMs;
  } else if (typeof activityState.updatedAtMs === "number") {
    nextUpdatedAt = activityState.updatedAtMs;
  } else if (lastScanData) {
    nextUpdatedAt = Date.now();
  }
  activityState = {
    mode: "idle",
    phase: "scan",
    summary: buildIdleActivitySummary(),
    completed: 0,
    total: 0,
    bytesSoFar: 0,
    elapsedSecs: 0,
    recentItems: [],
    updatedAtMs: nextUpdatedAt,
  };
  renderActivityBar();
}

function setActivityDigest(phase, digestOrRaw, fallbackSummary) {
  const parsed = parseDigest(digestOrRaw);
  const resolvedPhase = (parsed && parsed.phase) || phase || "scan";
  activityState = {
    mode: "active",
    phase: resolvedPhase,
    summary:
      (parsed && parsed.summary) || fallbackSummary || activityPhaseLabel(resolvedPhase),
    completed: parsed ? parsed.completed : 0,
    total: parsed ? parsed.total : 0,
    bytesSoFar: parsed ? parsed.bytes_so_far : 0,
    elapsedSecs: parsed ? parsed.elapsed_secs : 0,
    recentItems: parsed ? parsed.recent_items : [],
    updatedAtMs: Date.now(),
  };
  renderActivityBar();
}

function renderActivityBar() {
  const bar = document.getElementById("activity-bar");
  if (!bar) {
    return;
  }
  clearNode(bar);

  const isActive = activityState.mode === "active";
  if (isActive) {
    bar.classList.add("activity-active");
  } else {
    bar.classList.remove("activity-active");
  }

  const head = el("div", null, "activity-head");
  const left = el("div", null, "row");
  const badgeCls = isActive ? "badge" : "badge badge-ok";
  const badgeLabel = isActive ? activityPhaseLabel(activityState.phase) : T.activityIdle;
  left.appendChild(el("span", badgeLabel, badgeCls));
  left.appendChild(
    el(
      "span",
      activityState.summary ||
        (isActive ? activityPhaseLabel(activityState.phase) : buildIdleActivitySummary()),
      "activity-summary"
    )
  );
  head.appendChild(left);

  const age = el("span", formatActivityAge(), "activity-age");
  age.setAttribute("id", "activity-age");
  head.appendChild(age);
  bar.appendChild(head);

  if (isActive) {
    if (activityState.total > 0) {
      const clamped = Math.min(activityState.completed, activityState.total);
      const prog = document.createElement("progress");
      prog.setAttribute("class", "activity-progress");
      prog.setAttribute("max", String(activityState.total));
      prog.setAttribute("value", String(clamped));
      bar.appendChild(prog);
    }

    const meta = el("div", null, "activity-meta");
    if (activityState.total > 0) {
      const pct = Math.min(
        100,
        Math.round((activityState.completed / activityState.total) * 100)
      );
      meta.appendChild(
        el(
          "span",
          String(activityState.completed) +
            "/" +
            String(activityState.total) +
            " (" +
            String(pct) +
            "%)"
        )
      );
    }
    if (activityState.bytesSoFar > 0) {
      meta.appendChild(el("span", formatBytes(activityState.bytesSoFar)));
    }
    meta.appendChild(
      el(
        "span",
        T.activityElapsedPrefix +
          String(activityState.elapsedSecs) +
          T.activityElapsedSuffix
      )
    );
    bar.appendChild(meta);

    if (activityState.recentItems.length > 0) {
      const chips = el("div", null, "activity-chips");
      chips.appendChild(el("span", T.activityRecentItems + ":", "muted"));
      for (const item of activityState.recentItems.slice(0, 5)) {
        chips.appendChild(el("span", item, "activity-chip"));
      }
      bar.appendChild(chips);
    }
  }
}

// ---------- shared helpers ----------

function el(tag, text, cls) {
  const n = document.createElement(tag);
  if (cls) {
    n.setAttribute("class", cls);
  }
  if (text !== undefined && text !== null) {
    n.textContent = String(text);
  }
  return n;
}

function showError(container, err) {
  clearNode(container);
  const p = el("p", errorText(err), "error");
  container.appendChild(p);
}

function errorText(err) {
  if (!err) {
    return T.requestFailed;
  }
  if (err.code === "unauthorized" || err.code === "invalid_code") {
    return T.unauthorized;
  }
  if (err.code === "frozen" || err.code === "frozen_mode") {
    return T.frozen;
  }
  if (err.code === "version_conflict" || err.code === "conflict" || err.code === "config_conflict") {
    return T.configConflict;
  }
  if (err.code === "serving_browser") {
    return T.servingBrowserDenied;
  }
  if (err.message) {
    return String(err.message);
  }
  return T.requestFailed;
}

function buildTable(headers, rows) {
  const table = document.createElement("table");
  const thead = document.createElement("thead");
  const hr = document.createElement("tr");
  for (const h of headers) {
    hr.appendChild(el("th", h));
  }
  thead.appendChild(hr);
  table.appendChild(thead);
  const tb = document.createElement("tbody");
  for (const cells of rows) {
    const tr = document.createElement("tr");
    for (const c of cells) {
      tr.appendChild(c);
    }
    tb.appendChild(tr);
  }
  table.appendChild(tb);
  return table;
}

function buildScanTable(headers, entryRows) {
  const table = el("table", null, "scan-table");
  const thead = document.createElement("thead");
  const hr = document.createElement("tr");
  for (const h of headers) {
    hr.appendChild(el("th", h));
  }
  thead.appendChild(hr);
  table.appendChild(thead);
  const tb = document.createElement("tbody");
  for (const entry of entryRows) {
    const tr = document.createElement("tr");
    for (const c of entry.cells) {
      tr.appendChild(c);
    }
    tb.appendChild(tr);
    if (entry.drawerNode) {
      const drawerTr = el("tr", null, "item-drawer-row");
      const drawerTd = document.createElement("td");
      drawerTd.setAttribute("colspan", String(headers.length));
      drawerTd.appendChild(entry.drawerNode);
      drawerTr.appendChild(drawerTd);
      tb.appendChild(drawerTr);
    }
  }
  table.appendChild(tb);
  return table;
}

function tdText(text, cls) {
  return el("td", text, cls);
}

function buildCopyCommandRow(cmd, rowClass) {
  const row = el("div", null, rowClass || "row");
  const code = el("code", cmd);
  row.appendChild(code);
  const btn = el("button", T.copy, "btn-sm");
  btn.setAttribute("type", "button");
  btn.addEventListener("click", async () => {
    const ok = await copyText(cmd);
    btn.textContent = ok ? T.copied : T.copyFailed;
    if (ok) {
      window.setTimeout(() => {
        btn.textContent = T.copy;
      }, 2000);
    } else {
      selectNodeText(code);
    }
  });
  row.appendChild(btn);
  return row;
}

// ---------- scan tab (3-step guided flow) ----------

export async function loadScan() {
  const root = document.getElementById("scan-root");
  if (!lastScanData) {
    clearNode(root);
    root.appendChild(el("p", T.loading, "muted"));
  }
  try {
    const data = await req("GET", "/api/views/scan");
    lastScanData = data;
    scanRefreshPending = Boolean(data.stale);
    renderStaleBadge(Boolean(data.stale));
    if (data.stale) {
      renderScanView();
      ensureScanWatch();
    } else {
      stopScanWatch();
      latestScanDigest = null;
      setActivityIdle(Date.now());
      renderScanView();
    }
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

function stopScanWatch() {
  scanWatchToken += 1;
  if (scanPollTimer) {
    window.clearTimeout(scanPollTimer);
    scanPollTimer = null;
  }
  if (scanEventCtrl) {
    try {
      scanEventCtrl.abort();
    } catch (_e) {
      // Ignore abort failures.
    }
    scanEventCtrl = null;
  }
}

function updateScanNoticeText(text) {
  if (!text) {
    return;
  }
  const notice = document.getElementById("scan-live-notice");
  if (notice) {
    notice.textContent = text;
  } else {
    renderScanSummaryAndStatus();
  }
}

async function finishScanRefresh() {
  stopScanWatch();
  const afterStopToken = scanWatchToken;
  try {
    const data = await req("GET", "/api/views/scan");
    if (afterStopToken !== scanWatchToken || document.getElementById("app-view").hidden) {
      return;
    }
    lastScanData = data;
    targetItemsCache.clear();
    scanRefreshPending = Boolean(data.stale);
    renderStaleBadge(Boolean(data.stale));
    if (!data.stale) {
      latestScanDigest = null;
      setActivityIdle(Date.now());
      renderScanView();
    } else {
      renderScanView();
      ensureScanWatch();
    }
  } catch (e) {
    if (afterStopToken !== scanWatchToken || document.getElementById("app-view").hidden) {
      return;
    }
    scanRefreshPending = false;
    updateScanToolbarState();
    renderScanSummaryAndStatus(errorText(e));
    setActivityIdle();
  }
}

function ensureScanWatch() {
  stopScanWatch();
  const myToken = scanWatchToken;
  const targets =
    lastScanData && Array.isArray(lastScanData.targets) ? lastScanData.targets : [];
  const initialMsg =
    lastScanData && lastScanData.stale && targets.length === 0
      ? T.initialScanning
      : T.refreshing;
  setActivityDigest("scan", latestScanDigest, initialMsg);

  let finished = false;
  const scheduleScanPoll = () => {
    if (finished || myToken !== scanWatchToken || scanPollTimer) {
      return;
    }
    scanPollTimer = window.setTimeout(() => {
      scanPollTimer = null;
      void pollScanStatus();
    }, 1000);
  };

  const pollScanStatus = async () => {
    if (finished || myToken !== scanWatchToken) {
      return;
    }
    try {
      const st = await req("GET", "/api/views/scan/status");
      if (finished || myToken !== scanWatchToken) {
        return;
      }
      if (st && st.digest) {
        const parsed = parseDigest(st.digest);
        if (parsed) {
          latestScanDigest = parsed;
          setActivityDigest("scan", parsed);
          updateScanNoticeText(parsed.summary);
        }
      }
      if (st && !st.scanning && !st.stale) {
        finished = true;
        await finishScanRefresh();
        return;
      }
      scheduleScanPoll();
    } catch (e) {
      if (finished || myToken !== scanWatchToken) {
        return;
      }
      updateScanNoticeText(errorText(e));
      if (!e || (e.code !== "unauthorized" && e.code !== "invalid_code")) {
        scheduleScanPoll();
      } else {
        scanRefreshPending = false;
        updateScanToolbarState();
        stopScanWatch();
      }
    }
  };

  const fallbackToPoll = () => {
    if (finished || myToken !== scanWatchToken) {
      return;
    }
    if (scanEventCtrl) {
      try {
        scanEventCtrl.abort();
      } catch (_e) {
        // Ignore abort failures.
      }
      scanEventCtrl = null;
    }
    void pollScanStatus();
  };

  try {
    scanEventCtrl = subscribeScanEvents(
      (kind, rawData) => {
        if (finished || myToken !== scanWatchToken) {
          return;
        }
        if (kind === "digest") {
          const parsed = parseDigest(rawData);
          if (parsed) {
            latestScanDigest = parsed;
            setActivityDigest("scan", parsed);
            updateScanNoticeText(parsed.summary);
          }
        } else if (kind === "done") {
          finished = true;
          void finishScanRefresh();
        }
      },
      () => {
        fallbackToPoll();
      },
      () => {
        fallbackToPoll();
      }
    );
  } catch (_e) {
    fallbackToPoll();
  }
}

function ensureScanShell(root) {
  if (document.getElementById("scan-step-1")) {
    return;
  }
  clearNode(root);
  root.appendChild(el("div", null)).setAttribute("id", "scan-doctor-banner");
  root.appendChild(el("div", null)).setAttribute("id", "scan-summary");
  root.appendChild(el("div", null)).setAttribute("id", "scan-wizard-host");

  const step1 = el("div", null);
  step1.setAttribute("id", "scan-step-1");
  step1.appendChild(el("div", null)).setAttribute("id", "scan-selection-bar");
  const toolbar = buildScanToolbar();
  step1.appendChild(toolbar);
  step1.appendChild(el("div", null)).setAttribute("id", "scan-table-wrap");
  step1.appendChild(el("div", null)).setAttribute("id", "scan-analysis-wrap");
  root.appendChild(step1);

  const step2 = el("div", null, "card step-card");
  step2.setAttribute("id", "scan-step-2");
  step2.hidden = true;
  root.appendChild(step2);

  const step3 = el("div", null, "card step-card");
  step3.setAttribute("id", "scan-step-3");
  step3.hidden = true;
  root.appendChild(step3);
}

function buildScanToolbar() {
  const bar = el("div", null, "toolbar");
  bar.setAttribute("id", "scan-toolbar");

  const left = el("div", null, "row");
  const refreshBtn = el("button", T.refresh);
  refreshBtn.setAttribute("type", "button");
  refreshBtn.setAttribute("id", "scan-refresh-btn");
  refreshBtn.addEventListener("click", async () => {
    stopScanWatch();
    latestScanDigest = null;
    scanRefreshPending = true;
    updateScanToolbarState();
    renderScanSummaryAndStatus();
    setActivityDigest("scan", null, T.refreshing);
    try {
      await req("POST", "/api/views/scan/refresh");
      if (document.getElementById("app-view").hidden) {
        return;
      }
      targetItemsCache.clear();
      ensureScanWatch();
    } catch (e) {
      if (document.getElementById("app-view").hidden) {
        return;
      }
      scanRefreshPending = false;
      updateScanToolbarState();
      renderScanSummaryAndStatus(errorText(e));
      setActivityIdle();
    }
  });
  left.appendChild(refreshBtn);

  const filterGroup = el("div", null, "filter-group");
  filterGroup.setAttribute("role", "group");
  filterGroup.setAttribute("aria-label", T.status);

  const allBtn = el("button", T.filterAll);
  allBtn.setAttribute("type", "button");
  allBtn.setAttribute("id", "scan-filter-all");
  allBtn.addEventListener("click", () => {
    scanFilter.onlyPruneable = false;
    updateScanToolbarState();
    renderScanTable();
  });

  const pruneBtn = el("button", T.filterPruneableOnly);
  pruneBtn.setAttribute("type", "button");
  pruneBtn.setAttribute("id", "scan-filter-pruneable");
  pruneBtn.addEventListener("click", () => {
    scanFilter.onlyPruneable = true;
    updateScanToolbarState();
    renderScanTable();
  });

  filterGroup.appendChild(allBtn);
  filterGroup.appendChild(pruneBtn);
  left.appendChild(filterGroup);

  const search = document.createElement("input");
  search.setAttribute("type", "search");
  search.setAttribute("id", "scan-keyword-input");
  search.setAttribute("class", "search-input");
  search.setAttribute("placeholder", T.filterSearchPlaceholder);
  search.setAttribute("aria-label", T.filterSearchPlaceholder);
  search.value = scanFilter.query;
  search.addEventListener("input", () => {
    scanFilter.query = search.value;
    renderScanTable();
  });

  bar.appendChild(left);
  bar.appendChild(search);
  return bar;
}

function updateScanToolbarState() {
  const refreshBtn = document.getElementById("scan-refresh-btn");
  const allBtn = document.getElementById("scan-filter-all");
  const pruneBtn = document.getElementById("scan-filter-pruneable");
  if (refreshBtn) {
    refreshBtn.disabled = scanRefreshPending;
  }
  if (allBtn && pruneBtn) {
    if (scanFilter.onlyPruneable) {
      allBtn.classList.remove("primary");
      allBtn.setAttribute("aria-pressed", "false");
      pruneBtn.classList.add("primary");
      pruneBtn.setAttribute("aria-pressed", "true");
    } else {
      allBtn.classList.add("primary");
      allBtn.setAttribute("aria-pressed", "true");
      pruneBtn.classList.remove("primary");
      pruneBtn.setAttribute("aria-pressed", "false");
    }
  }
}

function renderScanView(opts) {
  const root = document.getElementById("scan-root");
  if (!lastScanData) {
    return;
  }
  ensureScanShell(root);
  renderScanDoctorBanner();
  renderScanSummaryAndStatus();
  renderWizardBar();

  document.getElementById("scan-step-1").hidden = currentStep !== 1;
  const step2 = document.getElementById("scan-step-2");
  const step3 = document.getElementById("scan-step-3");
  step2.hidden = currentStep !== 2;
  step3.hidden = currentStep !== 3;

  updateScanToolbarState();
  renderSelectionBar();
  renderScanTable();
  renderAnalysis();
  renderStep2Card();
  if (!batchRunning) {
    renderStep3Card();
  }

  if (opts && opts.focusStep) {
    if (currentStep === 2) {
      focusStepCard(step2);
    } else if (currentStep === 3) {
      focusStepCard(step3);
    }
  }
}

function renderScanDoctorBanner() {
  const host = document.getElementById("scan-doctor-banner");
  if (!host) {
    return;
  }
  clearNode(host);
  const denied =
    lastDoctorData && Array.isArray(lastDoctorData.denied_paths)
      ? lastDoctorData.denied_paths
      : [];
  if (denied.length === 0) {
    return;
  }
  const box = el("div", null, "banner banner-warn");
  box.setAttribute("role", "status");
  const row = el("div", null, "banner-row");
  row.appendChild(
    el("span", T.doctorWarningPrefix + String(denied.length) + T.doctorWarningSuffix)
  );
  const btn = el("button", T.doctorWarningAction);
  btn.setAttribute("type", "button");
  btn.addEventListener("click", () => selectTab("doctor"));
  row.appendChild(btn);
  box.appendChild(row);
  host.appendChild(box);
}

function renderScanSummaryAndStatus(errMsg) {
  const host = document.getElementById("scan-summary");
  if (!host || !lastScanData) {
    return;
  }
  clearNode(host);
  const data = lastScanData;
  const targets = Array.isArray(data.targets) ? data.targets : [];
  const total = el("p", null);
  total.appendChild(
    el(
      "strong",
      T.totalReclaimable + ": " + formatBytes(data.total_reclaimable_bytes || 0)
    )
  );
  host.appendChild(total);

  if (typeof data.computed_at_secs === "number" && data.computed_at_secs > 0) {
    const at = new Date(data.computed_at_secs * 1000);
    host.appendChild(el("p", T.computedAt + ": " + at.toLocaleString(), "muted"));
  }

  const liveSummary =
    latestScanDigest && latestScanDigest.summary ? latestScanDigest.summary : "";
  if (data.stale && targets.length === 0) {
    const notice = el("div", liveSummary || T.initialScanning, "scan-notice");
    notice.setAttribute("id", "scan-live-notice");
    notice.setAttribute("role", "status");
    host.appendChild(notice);
  } else if (scanRefreshPending) {
    const notice = el("div", liveSummary || T.refreshing, "scan-notice");
    notice.setAttribute("id", "scan-live-notice");
    notice.setAttribute("role", "status");
    host.appendChild(notice);
  }

  if (errMsg) {
    host.appendChild(el("p", errMsg, "error"));
  }
}

function renderWizardBar() {
  const host = document.getElementById("scan-wizard-host");
  if (!host) {
    return;
  }
  clearNode(host);
  const bar = buildWizardBar(currentStep, {
    hasCandidates: lastCandidates.length > 0 || previewErrors.length > 0 || previewBusy,
    hasOutcome: batchOutcome.length > 0 || batchRunning,
    onSelectStep: (step) => {
      if (batchRunning || previewBusy) {
        return;
      }
      currentStep = step;
      renderScanView({ focusStep: step > 1 });
    },
  });
  host.appendChild(bar);
}

// ---------- step 1 item expansion helpers ----------

function apfsThinActive(targetName) {
  return targetName === "apfs-snapshot" && Boolean(selectionState.apfsThin);
}

function selectedItemCount(targetName) {
  const set = selectionState.targetItems.get(targetName);
  return set ? set.size : 0;
}

function hasSubItemsOrThin(targetName) {
  return selectedItemCount(targetName) > 0 || apfsThinActive(targetName);
}

function hasReadySelection() {
  if (selectionState.apps.size > 0) {
    return true;
  }
  for (const name of selectionState.targets) {
    if (!MULTI_SELECT_REQUIRED_TARGETS.has(name) || hasSubItemsOrThin(name)) {
      return true;
    }
  }
  return false;
}

function targetDomKey(targetName) {
  return String(targetName).replace(/[^a-zA-Z0-9_-]/g, "_");
}

function renderTargetBadgeInto(host, targetName) {
  clearNode(host);
  const count = selectedItemCount(targetName);
  if (count > 0) {
    host.appendChild(
      el("span", String(count) + T.itemsSelectedSuffix, "badge badge-ok target-badge")
    );
  } else if (apfsThinActive(targetName)) {
    const thin = selectionState.apfsThin;
    host.appendChild(
      el(
        "span",
        T.apfsThinSelectedBadge + ": " + thin.size + " (u" + String(thin.urgency) + ")",
        "badge badge-ok target-badge"
      )
    );
  }
}

function syncTargetRowControls(targetName) {
  const key = targetDomKey(targetName);
  const cb = document.getElementById("target-cb-" + key);
  if (cb) {
    cb.checked = selectionState.targets.has(targetName);
  }
  const badgeHost = document.getElementById("target-badge-" + key);
  if (badgeHost) {
    renderTargetBadgeInto(badgeHost, targetName);
  }
  const noticeEl = document.getElementById("scan-step1-notice");
  if (noticeEl) {
    if (step1Notice) {
      noticeEl.hidden = false;
      noticeEl.textContent = step1Notice;
    } else {
      noticeEl.hidden = true;
      noticeEl.textContent = "";
    }
  }
}

async function fetchTargetItems(targetName) {
  targetItemsCache.set(targetName, { loading: true, items: [], error: null });
  renderScanTable();
  try {
    const data = await req(
      "GET",
      "/api/targets/" + encodeURIComponent(targetName) + "/items"
    );
    if (document.getElementById("app-view").hidden) {
      return;
    }
    const items = Array.isArray(data && data.items) ? data.items : [];
    targetItemsCache.set(targetName, { loading: false, items, error: null });
  } catch (e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    targetItemsCache.set(targetName, {
      loading: false,
      items: [],
      error: errorText(e),
    });
  }
  renderScanTable();
  renderSelectionBar();
}

function openTargetItemsDrawer(targetName, opts) {
  expandedItemTargets.add(targetName);
  const cached = targetItemsCache.get(targetName);
  if (!cached || (!cached.loading && cached.error)) {
    void fetchTargetItems(targetName);
  } else {
    renderScanTable();
  }
  if (opts && opts.focus) {
    const drawer = document.getElementById("item-drawer-" + targetDomKey(targetName));
    if (drawer) {
      focusStepCard(drawer);
    }
  }
}

function applyItemSelectionUpdate(targetName, nextSet) {
  const hadApps = selectionState.apps.size > 0;
  if (nextSet.size > 0) {
    selectionState.targetItems.set(targetName, nextSet);
    selectionState.apps.clear();
    selectionState.targets.add(targetName);
    if (targetName === "apfs-snapshot") {
      selectionState.apfsThin = null;
      apfsThinDraft.enabled = false;
    }
    step1Notice = "";
  } else {
    selectionState.targetItems.delete(targetName);
    if (!apfsThinActive(targetName)) {
      selectionState.targets.delete(targetName);
    }
  }
  syncTargetRowControls(targetName);
  renderSelectionBar();
  if (hadApps || targetName === "hints") {
    renderAnalysis();
  }
}

function renderApfsModeSection(drawer, targetName) {
  const modeBox = el("div", null, "apfs-mode-box");
  const modeRow = el("div", null, "row");
  modeRow.appendChild(el("strong", T.apfsModeLabel + ":"));

  const indivBtn = el(
    "button",
    T.apfsModeIndividual,
    apfsThinDraft.enabled ? "btn-sm" : "btn-sm primary"
  );
  indivBtn.setAttribute("type", "button");
  indivBtn.disabled = previewBusy || batchRunning;
  indivBtn.addEventListener("click", () => {
    apfsThinDraft.enabled = false;
    if (selectionState.apfsThin) {
      selectionState.apfsThin = null;
      if (selectedItemCount(targetName) === 0) {
        selectionState.targets.delete(targetName);
      }
    }
    renderSelectionBar();
    renderScanTable();
  });

  const thinBtn = el(
    "button",
    T.apfsModeThin,
    apfsThinDraft.enabled ? "btn-sm primary" : "btn-sm"
  );
  thinBtn.setAttribute("type", "button");
  thinBtn.disabled = previewBusy || batchRunning;
  thinBtn.addEventListener("click", () => {
    apfsThinDraft.enabled = true;
    renderScanTable();
  });

  modeRow.appendChild(indivBtn);
  modeRow.appendChild(thinBtn);
  modeBox.appendChild(modeRow);

  if (apfsThinDraft.enabled) {
    const controls = el("div", null, "row");
    const sizeLabel = el("label", T.apfsThinSize);
    const sizeInput = document.createElement("input");
    sizeInput.setAttribute("type", "text");
    sizeInput.setAttribute("placeholder", "1GB");
    sizeInput.value = apfsThinDraft.size;
    sizeInput.disabled = frozenMode || previewBusy || batchRunning;

    const presets = el("div", null, "filter-group");
    for (const preset of ["1GB", "5GB", "10GB", "20GB"]) {
      const pBtn = el("button", preset, "btn-sm");
      pBtn.setAttribute("type", "button");
      pBtn.disabled = frozenMode || previewBusy || batchRunning;
      pBtn.addEventListener("click", () => {
        apfsThinDraft.size = preset;
        sizeInput.value = preset;
      });
      presets.appendChild(pBtn);
    }

    const urgLabel = el("label", T.apfsThinUrgency);
    const urgSelect = document.createElement("select");
    urgSelect.disabled = frozenMode || previewBusy || batchRunning;
    for (const u of [1, 2, 3, 4]) {
      const opt = el("option", String(u));
      opt.setAttribute("value", String(u));
      if (Number(apfsThinDraft.urgency) === u) {
        opt.selected = true;
      }
      urgSelect.appendChild(opt);
    }

    const errEl = el("p", "", "error");
    errEl.hidden = true;

    const applyBtn = el("button", T.apfsThinApply, "btn-sm primary");
    applyBtn.setAttribute("type", "button");
    applyBtn.disabled = frozenMode || previewBusy || batchRunning;

    sizeInput.addEventListener("input", () => {
      apfsThinDraft.size = sizeInput.value;
      errEl.hidden = true;
    });
    urgSelect.addEventListener("change", () => {
      apfsThinDraft.urgency = Number(urgSelect.value) || 1;
      if (selectionState.apfsThin && isValidApfsThinSize(apfsThinDraft.size)) {
        selectionState.apfsThin = {
          size: apfsThinDraft.size.trim(),
          urgency: apfsThinDraft.urgency,
        };
        syncTargetRowControls(targetName);
      }
    });
    applyBtn.addEventListener("click", () => {
      const raw = String(sizeInput.value || "").trim();
      if (!isValidApfsThinSize(raw)) {
        errEl.textContent = T.apfsThinInvalidSize;
        errEl.hidden = false;
        return;
      }
      errEl.hidden = true;
      const hadApps = selectionState.apps.size > 0;
      apfsThinDraft.size = raw;
      apfsThinDraft.urgency = Number(urgSelect.value) || 1;
      selectionState.apfsThin = {
        size: raw,
        urgency: apfsThinDraft.urgency,
      };
      selectionState.targetItems.delete(targetName);
      selectionState.targets.add(targetName);
      selectionState.apps.clear();
      step1Notice = "";
      renderSelectionBar();
      renderScanTable();
      if (hadApps) {
        renderAnalysis();
      }
    });

    controls.appendChild(sizeLabel);
    controls.appendChild(sizeInput);
    controls.appendChild(presets);
    controls.appendChild(urgLabel);
    controls.appendChild(urgSelect);
    controls.appendChild(applyBtn);
    modeBox.appendChild(controls);
    modeBox.appendChild(el("p", T.apfsUrgency4Note, "warn-text"));
    modeBox.appendChild(errEl);
  }

  drawer.appendChild(modeBox);
}

function renderTargetItemsDrawer(targetName) {
  const drawer = el("div", null, "item-drawer");
  drawer.setAttribute("id", "item-drawer-" + targetDomKey(targetName));

  if (targetName === "apfs-snapshot") {
    renderApfsModeSection(drawer, targetName);
    if (apfsThinDraft.enabled) {
      return drawer;
    }
  }

  const cached = targetItemsCache.get(targetName);
  if (!cached || cached.loading) {
    drawer.appendChild(el("p", T.itemsLoading, "muted"));
    return drawer;
  }
  if (cached.error) {
    drawer.appendChild(el("p", cached.error, "error"));
    return drawer;
  }

  const items = Array.isArray(cached.items) ? cached.items : [];
  if (items.length === 0) {
    drawer.appendChild(el("p", T.itemsEmpty, "muted"));
    return drawer;
  }

  const head = el("div", null, "item-drawer-head");
  const quickBtns = el("div", null, "row");
  const itemCheckboxes = [];

  const selectAllBtn = el("button", T.selectAllItems, "btn-sm");
  selectAllBtn.setAttribute("type", "button");
  selectAllBtn.disabled = frozenMode || previewBusy || batchRunning;
  selectAllBtn.addEventListener("click", () => {
    const next = new Set();
    for (const entry of itemCheckboxes) {
      if (entry.cb.disabled) {
        continue;
      }
      entry.cb.checked = true;
      next.add(entry.id);
    }
    applyItemSelectionUpdate(targetName, next);
  });
  quickBtns.appendChild(selectAllBtn);

  if (items.some((item) => Boolean(item.default_selected))) {
    const recBtn = el("button", T.selectRecommendedItems, "btn-sm");
    recBtn.setAttribute("type", "button");
    recBtn.disabled = frozenMode || previewBusy || batchRunning;
    recBtn.addEventListener("click", () => {
      const disabledIds = new Set(itemCheckboxes.filter((e) => e.cb.disabled).map((e) => e.id));
      const next = new Set(
        items
          .filter((it) => Boolean(it.default_selected) && !disabledIds.has(it.id))
          .map((it) => it.id)
      );
      for (const entry of itemCheckboxes) {
        entry.cb.checked = next.has(entry.id);
      }
      applyItemSelectionUpdate(targetName, next);
    });
    quickBtns.appendChild(recBtn);
  }

  const clearBtn = el("button", T.clearTargetItems, "btn-sm");
  clearBtn.setAttribute("type", "button");
  clearBtn.disabled = frozenMode || previewBusy || batchRunning;
  clearBtn.addEventListener("click", () => {
    for (const entry of itemCheckboxes) {
      entry.cb.checked = false;
    }
    applyItemSelectionUpdate(targetName, new Set());
  });
  quickBtns.appendChild(clearBtn);

  head.appendChild(quickBtns);
  head.appendChild(el("span", T.itemsDefaultUnselectedNote, "muted"));
  drawer.appendChild(head);

  const selectedSet = selectionState.targetItems.get(targetName) || new Set();
  const subRows = items.map((item) => {
    const selfBrowser = isServingFamilyPath(item.id) || isServingFamilyAppName(item.id);
    const cbTd = document.createElement("td");
    const cb = document.createElement("input");
    cb.setAttribute("type", "checkbox");
    cb.checked = selectedSet.has(item.id);
    cb.disabled = frozenMode || previewBusy || batchRunning || selfBrowser;
    if (selfBrowser) {
      cb.setAttribute("title", T.servingBrowserSkip);
    } else if (frozenMode) {
      cb.setAttribute("title", T.frozen);
    }
    cb.addEventListener("change", () => {
      const current = new Set(selectionState.targetItems.get(targetName) || []);
      if (cb.checked) {
        current.add(item.id);
      } else {
        current.delete(item.id);
      }
      applyItemSelectionUpdate(targetName, current);
    });
    cbTd.appendChild(cb);
    itemCheckboxes.push({ id: item.id, cb });

    const labelTd = document.createElement("td");
    labelTd.appendChild(el("span", item.label || item.id));
    if (selfBrowser) {
      labelTd.appendChild(el("span", T.servingBrowserBadge, "badge"));
    }
    if (item.detail && item.detail !== item.label) {
      labelTd.appendChild(el("span", item.detail, "item-detail"));
    }

    const sizeTd = tdText(
      typeof item.size_bytes === "number" ? formatBytes(item.size_bytes) : "-",
      "num"
    );

    const warnTd = document.createElement("td");
    if (item.running) {
      warnTd.appendChild(el("span", T.runningBadge, "badge badge-warn"));
    }
    if (item.warning) {
      warnTd.appendChild(el("span", item.warning, "warn-text"));
    }

    return [cbTd, labelTd, sizeTd, warnTd];
  });

  const subTable = buildTable([T.selectHeader, T.name, T.size, T.status], subRows);
  subTable.setAttribute("class", "item-subtable");
  drawer.appendChild(subTable);
  return drawer;
}

function renderScanTable() {
  const wrap = document.getElementById("scan-table-wrap");
  if (!wrap || !lastScanData) {
    return;
  }
  clearNode(wrap);
  const targets = Array.isArray(lastScanData.targets) ? lastScanData.targets : [];
  if (targets.length === 0) {
    if (!lastScanData.stale) {
      wrap.appendChild(el("p", T.scanEmpty, "muted"));
    }
    return;
  }

  const noticeEl = el("div", step1Notice || "", "scan-notice");
  noticeEl.setAttribute("id", "scan-step1-notice");
  noticeEl.setAttribute("role", "status");
  noticeEl.hidden = !step1Notice;
  wrap.appendChild(noticeEl);

  const filtered = filterScanTargets(targets, scanFilter);
  if (filtered.length === 0) {
    wrap.appendChild(el("p", T.filterEmpty, "muted"));
    return;
  }

  const entryRows = filtered.map((t) => {
    const key = targetDomKey(t.name);
    const statusBadge = el("span", scanStatusLabel(t.status), scanStatusClass(t.status));
    const sc = document.createElement("td");
    sc.appendChild(statusBadge);

    const riskBadge = el("span", riskLabel(t.risk), riskClass(t.risk));
    const rc = document.createElement("td");
    rc.appendChild(riskBadge);

    const selectable = targetSelectable(t) && !frozenMode;
    const disabledReason = frozenMode
      ? T.frozen
      : T.notSelectable + scanStatusLabel(t.status) + ")";
    const cbTd = tdCheckbox(
      selectionState.targets.has(t.name),
      !selectable || previewBusy || batchRunning,
      selectable ? null : disabledReason,
      (checked) => onTargetChecked(t.name, checked),
      "target-cb-" + key
    );

    const nameTd = document.createElement("td");
    nameTd.appendChild(el("span", t.name));
    const badgeHost = document.createElement("span");
    badgeHost.setAttribute("id", "target-badge-" + key);
    renderTargetBadgeInto(badgeHost, t.name);
    nameTd.appendChild(badgeHost);

    const actionTd = document.createElement("td");
    const actionRow = el("div", null, "row scan-action-row");

    const quickBtn = el("button", T.quickPreview, "btn-sm");
    quickBtn.setAttribute("type", "button");
    quickBtn.disabled = !selectable || previewBusy || batchRunning;
    if (!selectable) {
      quickBtn.setAttribute("title", disabledReason);
    }
    quickBtn.addEventListener("click", async () => {
      if (previewBusy || batchRunning) {
        return;
      }
      if (MULTI_SELECT_REQUIRED_TARGETS.has(t.name) && !hasSubItemsOrThin(t.name)) {
        step1Notice = T.itemsRequiredHint;
        openTargetItemsDrawer(t.name, { focus: true });
        return;
      }
      const preservedItems = selectionState.targetItems.get(t.name);
      const nextTargetItems = new Map();
      if (preservedItems && preservedItems.size > 0) {
        nextTargetItems.set(t.name, new Set(preservedItems));
      }
      const nextThin =
        t.name === "apfs-snapshot" && selectionState.apfsThin
          ? { ...selectionState.apfsThin }
          : null;
      selectionState = {
        targets: new Set([t.name]),
        apps: new Set(),
        targetItems: nextTargetItems,
        apfsThin: nextThin,
      };
      step1Notice = "";
      await startPreviewFlow();
    });
    actionRow.appendChild(quickBtn);

    const canExpand =
      SELECTABLE_ITEM_TARGETS.has(t.name) &&
      t.status !== "not found" &&
      t.status !== "unavailable";
    if (canExpand) {
      const isExpanded = expandedItemTargets.has(t.name);
      const expandBtn = el(
        "button",
        isExpanded ? "▾ " + T.collapseItems : "▸ " + T.expandItems,
        "btn-sm"
      );
      expandBtn.setAttribute("type", "button");
      expandBtn.setAttribute("aria-expanded", String(isExpanded));
      expandBtn.disabled = previewBusy || batchRunning;
      expandBtn.addEventListener("click", () => {
        if (expandedItemTargets.has(t.name)) {
          expandedItemTargets.delete(t.name);
          renderScanTable();
        } else {
          openTargetItemsDrawer(t.name);
        }
      });
      actionRow.appendChild(expandBtn);
    }

    actionTd.appendChild(actionRow);

    const drawerNode =
      canExpand && expandedItemTargets.has(t.name)
        ? renderTargetItemsDrawer(t.name)
        : null;

    return {
      cells: [
        cbTd,
        nameTd,
        tdText(formatBytes(t.size_bytes), "num"),
        sc,
        rc,
        actionTd,
      ],
      drawerNode,
    };
  });

  wrap.appendChild(
    buildScanTable(
      [T.selectHeader, T.name, T.size, T.status, T.risk, T.quickActionHeader],
      entryRows
    )
  );
}

function renderStaleBadge(stale) {
  const badge = document.getElementById("stale-badge");
  clearNode(badge);
  if (stale) {
    badge.textContent = T.stale;
    badge.classList.remove("badge-hidden");
    badge.classList.remove("badge-ok");
  } else {
    badge.textContent = T.fresh;
    badge.classList.remove("badge-hidden");
    badge.classList.add("badge-ok");
  }
}

// ---------- selection (checkboxes + bar) ----------

function tdCheckbox(checked, disabled, title, onChange, inputId) {
  const td = document.createElement("td");
  const cb = document.createElement("input");
  cb.setAttribute("type", "checkbox");
  if (inputId) {
    cb.setAttribute("id", inputId);
  }
  cb.checked = checked;
  cb.disabled = disabled;
  if (title) {
    cb.setAttribute("title", title);
  }
  cb.addEventListener("change", () => onChange(cb.checked));
  td.appendChild(cb);
  return td;
}

function targetSelectable(t) {
  return t.status === "pruneable";
}

function onTargetChecked(name, checked) {
  if (checked) {
    // 排他ルール: アプリ選択があれば解除してからターゲットを選ぶ。
    selectionState.apps.clear();
    selectionState.targets.add(name);
    if (MULTI_SELECT_REQUIRED_TARGETS.has(name) && !hasSubItemsOrThin(name)) {
      step1Notice = T.itemsRequiredHint;
      renderSelectionBar();
      renderAnalysis();
      openTargetItemsDrawer(name);
      return;
    }
    step1Notice = "";
  } else {
    selectionState.targets.delete(name);
    selectionState.targetItems.delete(name);
    if (name === "apfs-snapshot") {
      selectionState.apfsThin = null;
      apfsThinDraft.enabled = false;
    }
    step1Notice = "";
  }
  renderSelectionBar();
  renderScanTable();
  renderAnalysis();
}

function onAppChecked(name, checked) {
  if (checked) {
    // 排他ルール: hints 行 (トップ5一括) の選択を解除してからアプリを選ぶ。
    selectionState.targets.delete("hints");
    selectionState.targetItems.delete("hints");
    selectionState.apps.add(name);
  } else {
    selectionState.apps.delete(name);
  }
  renderSelectionBar();
  renderScanTable();
  renderAnalysis();
}

function selectionSize() {
  const data = lastScanData || {};
  const targets = Array.isArray(data.targets) ? data.targets : [];
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  let total = 0;
  for (const name of selectionState.targets) {
    const subSet = selectionState.targetItems.get(name);
    const cached = targetItemsCache.get(name);
    if (
      subSet &&
      subSet.size > 0 &&
      cached &&
      Array.isArray(cached.items) &&
      cached.items.length > 0
    ) {
      for (const item of cached.items) {
        if (subSet.has(item.id) && typeof item.size_bytes === "number") {
          total += item.size_bytes;
        }
      }
      continue;
    }
    if (MULTI_SELECT_REQUIRED_TARGETS.has(name) && !hasSubItemsOrThin(name)) {
      continue;
    }
    const t = targets.find((x) => x.name === name);
    total += t && typeof t.size_bytes === "number" ? t.size_bytes : 0;
  }
  for (const name of selectionState.apps) {
    const a = apps.find((x) => x.name === name);
    total += a && typeof a.size_bytes === "number" ? a.size_bytes : 0;
  }
  return total;
}

function renderSelectionBar() {
  const host = document.getElementById("scan-selection-bar");
  if (!host) {
    return;
  }
  clearNode(host);
  const count = selectionState.targets.size + selectionState.apps.size;
  const bar = el("div", null, "card");
  bar.appendChild(
    el("p", T.selectedCount + ": " + count + " / " + formatBytes(selectionSize()))
  );

  const onlyUnconfiguredMulti = count > 0 && !hasReadySelection();
  const row = el("div", null, "row");
  if (count > 0 && !frozenMode) {
    const previewBtn = el("button", T.previewSelected, "primary");
    previewBtn.setAttribute("type", "button");
    previewBtn.disabled = previewBusy || batchRunning || onlyUnconfiguredMulti;
    if (onlyUnconfiguredMulti) {
      previewBtn.setAttribute("title", T.itemsRequiredHint);
    }
    previewBtn.addEventListener("click", async () => {
      await startPreviewFlow();
    });
    row.appendChild(previewBtn);
  }

  const allBtn = el("button", T.selectAll);
  allBtn.setAttribute("type", "button");
  allBtn.disabled = frozenMode || previewBusy || batchRunning;
  allBtn.addEventListener("click", () => {
    const data = lastScanData || {};
    const targets = Array.isArray(data.targets) ? data.targets : [];
    const nextTargets = new Set();
    for (const t of targets) {
      if (!targetSelectable(t) || frozenMode) {
        continue;
      }
      if (!MULTI_SELECT_REQUIRED_TARGETS.has(t.name) || hasSubItemsOrThin(t.name)) {
        nextTargets.add(t.name);
      }
    }
    selectionState.targets = nextTargets;
    selectionState.apps.clear();
    const hasUnselectedMulti = targets.some(
      (t) =>
        targetSelectable(t) &&
        MULTI_SELECT_REQUIRED_TARGETS.has(t.name) &&
        !hasSubItemsOrThin(t.name)
    );
    step1Notice = hasUnselectedMulti ? T.selectAllMultiNote : "";
    renderSelectionBar();
    renderScanTable();
    renderAnalysis();
  });

  const clearBtn = el("button", T.clearAll);
  clearBtn.setAttribute("type", "button");
  clearBtn.disabled =
    (count === 0 && selectionState.targetItems.size === 0 && !selectionState.apfsThin) ||
    previewBusy ||
    batchRunning;
  clearBtn.addEventListener("click", () => {
    selectionState = createEmptySelectionState();
    apfsThinDraft.enabled = false;
    step1Notice = "";
    renderSelectionBar();
    renderScanTable();
    renderAnalysis();
  });

  row.appendChild(allBtn);
  row.appendChild(clearBtn);
  bar.appendChild(row);
  if (onlyUnconfiguredMulti) {
    bar.appendChild(el("p", T.itemsRequiredHint, "warn-text"));
  }
  host.appendChild(bar);
}

// ---------- step 2 (async batch preview) & step 3 (execute + outcome) ----------

async function cancelPendingCandidates(candidates) {
  for (const c of candidates) {
    try {
      await req("POST", "/api/jobs/" + encodeURIComponent(c.jobId) + "/cancel");
    } catch (_e) {
      // Best-effort cleanup of unconfirmed previews.
    }
  }
}

function stopPreviewWatch() {
  previewWatchToken += 1;
  if (previewPollTimer) {
    window.clearTimeout(previewPollTimer);
    previewPollTimer = null;
  }
  if (previewEventCtrl) {
    try {
      previewEventCtrl.abort();
    } catch (_e) {
      // Ignore abort failures.
    }
    previewEventCtrl = null;
  }
  if (activePreviewSettle) {
    const settle = activePreviewSettle;
    activePreviewSettle = null;
    settle();
  }
}

function updateStep2PreviewProgress(digest) {
  const box = document.getElementById("preview-progress-box");
  if (!box || !digest) {
    return;
  }
  const sumEl = document.getElementById("preview-progress-summary");
  const metaEl = document.getElementById("preview-progress-meta");
  const progEl = document.getElementById("preview-progress-bar");
  if (sumEl && digest.summary) {
    sumEl.textContent = digest.summary;
  }
  if (metaEl) {
    const parts = [];
    if (digest.total > 0) {
      parts.push(String(digest.completed) + "/" + String(digest.total));
    }
    parts.push(
      T.activityElapsedPrefix + String(digest.elapsed_secs) + T.activityElapsedSuffix
    );
    metaEl.textContent = parts.join(" ・ ");
  }
  if (progEl) {
    if (digest.total > 0) {
      progEl.hidden = false;
      progEl.setAttribute("max", String(digest.total));
      progEl.setAttribute("value", String(Math.min(digest.completed, digest.total)));
    } else {
      progEl.hidden = true;
    }
  }
}

function watchBatchUntilDone(batchId) {
  return new Promise((resolve, reject) => {
    let settled = false;
    let sseDone = false;
    const myToken = previewWatchToken;
    const finish = (batch, err) => {
      if (settled) {
        return;
      }
      settled = true;
      activePreviewSettle = null;
      if (previewPollTimer) {
        window.clearTimeout(previewPollTimer);
        previewPollTimer = null;
      }
      if (previewEventCtrl) {
        try {
          previewEventCtrl.abort();
        } catch (_e) {
          // Ignore abort failures.
        }
        previewEventCtrl = null;
      }
      if (err) {
        reject(err);
      } else {
        resolve(batch);
      }
    };
    activePreviewSettle = () => finish(null, null);

    const applyPreviewDigest = (rawDigest) => {
      const parsed = parseDigest(rawDigest);
      if (!parsed) {
        return;
      }
      previewDigest = parsed;
      setActivityDigest("preview", parsed);
      updateStep2PreviewProgress(parsed);
    };

    const schedulePoll = () => {
      if (settled || previewPollTimer || myToken !== previewWatchToken) {
        return;
      }
      previewPollTimer = window.setTimeout(() => {
        previewPollTimer = null;
        void pollBatchStatus();
      }, 1000);
    };

    const pollBatchStatus = async () => {
      if (settled || myToken !== previewWatchToken) {
        return;
      }
      try {
        const resp = await req("GET", "/api/batches/" + encodeURIComponent(batchId));
        if (settled || myToken !== previewWatchToken) {
          return;
        }
        const batch = resp && resp.batch ? resp.batch : null;
        if (!batch) {
          finish(null, new Error(T.previewBatchFailed));
          return;
        }
        if (batch.latest_digest) {
          applyPreviewDigest(batch.latest_digest);
        }
        if (batch.state === "ready" || batch.state === "error") {
          finish(batch, null);
          return;
        }
        schedulePoll();
      } catch (e) {
        if (settled || myToken !== previewWatchToken) {
          return;
        }
        if (
          e &&
          (e.code === "unauthorized" ||
            e.code === "invalid_code" ||
            e.status === 404)
        ) {
          finish(null, e);
          return;
        }
        schedulePoll();
      }
    };

    const fallbackToPoll = () => {
      if (settled || myToken !== previewWatchToken) {
        return;
      }
      if (previewEventCtrl) {
        try {
          previewEventCtrl.abort();
        } catch (_e) {
          // Ignore abort failures.
        }
        previewEventCtrl = null;
      }
      void pollBatchStatus();
    };

    try {
      previewEventCtrl = subscribeBatchEvents(
        batchId,
        (kind, rawData) => {
          if (settled || myToken !== previewWatchToken) {
            return;
          }
          if (kind === "digest") {
            applyPreviewDigest(rawData);
          } else if (kind === "done") {
            sseDone = true;
            if (previewEventCtrl) {
              try {
                previewEventCtrl.abort();
              } catch (_e) {
                // Ignore abort failures.
              }
              previewEventCtrl = null;
            }
            void pollBatchStatus();
          }
        },
        () => {
          fallbackToPoll();
        },
        () => {
          if (!sseDone) {
            fallbackToPoll();
          }
        }
      );
    } catch (_e) {
      fallbackToPoll();
    }
  });
}

async function startPreviewFlow() {
  if (previewBusy || batchRunning) {
    return;
  }
  if (selectionState.targets.size === 0 && selectionState.apps.size === 0) {
    return;
  }
  for (const name of selectionState.targets) {
    if (MULTI_SELECT_REQUIRED_TARGETS.has(name) && !hasSubItemsOrThin(name)) {
      step1Notice = T.itemsRequiredHint;
      openTargetItemsDrawer(name, { focus: true });
      renderSelectionBar();
      return;
    }
  }
  stopPreviewWatch();
  const prevCandidates = lastCandidates.slice();
  confirmedWarningIds.clear();
  step1Notice = "";
  previewBusy = true;
  currentStep = 2;
  lastCandidates = [];
  previewErrors = [];
  previewFetchedAt = null;
  previewDigest = null;
  setActivityDigest("preview", null, T.previewRunning);
  renderScanView({ focusStep: true });

  try {
    if (prevCandidates.length > 0) {
      await cancelPendingCandidates(prevCandidates);
    }
    if (document.getElementById("app-view").hidden) {
      return;
    }
    const result = await createSelectionPreviews();
    if (!result || document.getElementById("app-view").hidden) {
      return;
    }
    lastCandidates = result.candidates;
    previewErrors = result.errors;
    previewFetchedAt = new Date().toLocaleString();
    setActivityIdle(Date.now());
  } catch (e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    previewErrors = [{ label: T.step2, error: errorText(e), errorSummary: null }];
    setActivityIdle(Date.now());
  } finally {
    previewBusy = false;
  }
  if (!document.getElementById("app-view").hidden) {
    renderScanView({ focusStep: currentStep === 2 });
  }
}

async function createSelectionPreviews() {
  batchOutcome = [];
  const items = [];
  for (const name of selectionState.targets) {
    if (name === "apfs-snapshot" && selectionState.apfsThin) {
      items.push({ target: "apfs-snapshot", thin: selectionState.apfsThin });
      continue;
    }
    const subSet = selectionState.targetItems.get(name);
    if (subSet && subSet.size > 0) {
      items.push({ target: name, items: Array.from(subSet) });
    } else {
      items.push({ target: name });
    }
  }
  for (const app of selectionState.apps) {
    items.push({ target: "hints", sub: app });
  }
  if (items.length === 0) {
    return { candidates: [], errors: [] };
  }
  const created = await req("POST", "/api/batches", { items });
  if (document.getElementById("app-view").hidden) {
    return null;
  }
  const batchId = created && created.batch_id;
  const batch = await watchBatchUntilDone(batchId);
  if (!batch) {
    return null;
  }
  const candidates = [];
  const errors = [];
  const results = Array.isArray(batch.results) ? batch.results : [];
  for (const r of results) {
    const label = r.sub || r.target || "";
    if (r.job_id !== null && r.job_id !== undefined && r.preview) {
      const subSet = !r.sub ? selectionState.targetItems.get(r.target) : null;
      const itemCount = subSet ? subSet.size : 0;
      const thin =
        r.target === "apfs-snapshot" && !r.sub && selectionState.apfsThin
          ? { ...selectionState.apfsThin }
          : null;
      const confirmationsRequired = Array.isArray(r.preview.confirmations_required)
        ? r.preview.confirmations_required
        : [];
      candidates.push({
        jobId: r.job_id,
        target: r.target,
        sub: r.sub || null,
        label,
        itemCount,
        thin,
        preview: r.preview,
        confirmationsRequired,
      });
    } else if (r.error || r.error_summary) {
      errors.push({
        label,
        error: r.error
          ? String(r.error)
          : (r.error_summary && r.error_summary.message) || T.previewBatchFailed,
        errorSummary: r.error_summary || null,
      });
    }
  }
  if (batch.state === "error" && candidates.length === 0 && errors.length === 0) {
    errors.push({ label: T.step2, error: T.previewBatchFailed, errorSummary: null });
  }
  return { candidates, errors };
}

function extractFreedBytes(data) {
  if (data && typeof data === "object" && typeof data.freed_bytes === "number") {
    return data.freed_bytes;
  }
  const raw = String(data || "").trim();
  if (!raw) {
    return null;
  }
  if (raw.startsWith("{")) {
    try {
      const obj = JSON.parse(raw);
      if (obj && typeof obj.freed_bytes === "number") {
        return obj.freed_bytes;
      }
    } catch (_e) {
      // Fall through to text check.
    }
  }
  const parts = raw.split(/\s+/);
  const idx = parts.indexOf("freed_bytes");
  if (idx >= 0 && idx + 1 < parts.length) {
    const num = Number(parts[idx + 1]);
    if (Number.isFinite(num)) {
      return num;
    }
  }
  return null;
}

function formatJobLiveText(kind, data) {
  if (kind === "digest") {
    const parsed = parseDigest(data);
    if (parsed && parsed.summary) {
      return parsed.summary;
    }
    return jobStatusLabel("running");
  }
  if (kind === "started") {
    return jobStatusLabel("running");
  }
  const label = jobStatusLabel(kind);
  if (kind === "done" || kind === "preview") {
    const freed = extractFreedBytes(data);
    if (freed !== null) {
      return label + " (" + formatBytes(freed) + ")";
    }
    return label;
  }
  const detail = String(data || "").trim().slice(0, 200);
  if (detail && !detail.startsWith("{")) {
    return label + ": " + detail;
  }
  return label;
}

function watchJobUntilDone(jobId, onFrame) {
  return new Promise((resolve) => {
    let settled = false;
    const finish = (outcome) => {
      if (settled) {
        return;
      }
      settled = true;
      activeJobSettle = null;
      stopJobWatch();
      resolve(outcome);
    };
    activeJobSettle = () => finish("error");

    const schedulePoll = () => {
      if (settled || jobPollTimer) {
        return;
      }
      jobPollTimer = window.setTimeout(() => {
        jobPollTimer = null;
        void checkJobStatus();
      }, 1000);
    };

    const checkJobStatus = async () => {
      if (settled) {
        return;
      }
      try {
        const resp = await req("GET", "/api/jobs/" + encodeURIComponent(jobId));
        if (settled) {
          return;
        }
        const job = resp && resp.job ? resp.job : {};
        const st = String(job.state || "");
        if (st === "done") {
          const freedText =
            typeof job.freed_bytes === "number"
              ? " (" + formatBytes(job.freed_bytes) + ")"
              : "";
          onFrame(jobStatusLabel("done") + freedText);
          finish("done");
          return;
        }
        if (st === "cancelled" || st === "failed" || st === "error") {
          onFrame(jobStatusLabel(st));
          finish("error");
          return;
        }
        if (st === "running" && job.latest_digest) {
          const parsed = parseDigest(job.latest_digest);
          if (parsed) {
            setActivityDigest("clean", parsed);
            onFrame(parsed.summary || jobStatusLabel(st));
          } else {
            onFrame(jobStatusLabel(st));
          }
        } else if (st) {
          onFrame(jobStatusLabel(st));
        }
        schedulePoll();
      } catch (_e) {
        if (settled) {
          return;
        }
        onFrame(T.requestFailed);
        finish("error");
      }
    };

    const fallbackToPoll = () => {
      if (settled) {
        return;
      }
      if (eventCtrl) {
        try {
          eventCtrl.abort();
        } catch (_e) {
          // Ignore abort failures.
        }
        eventCtrl = null;
      }
      void checkJobStatus();
    };

    try {
      eventCtrl = subscribeEvents(
        jobId,
        (kind, data) => {
          if (settled) {
            return;
          }
          if (kind === "digest") {
            const parsed = parseDigest(data);
            if (parsed) {
              setActivityDigest("clean", parsed);
              onFrame(parsed.summary || jobStatusLabel("running"));
            } else {
              onFrame(jobStatusLabel("running"));
            }
            return;
          }
          onFrame(formatJobLiveText(kind, data));
          if (kind === "done") {
            finish("done");
          } else if (kind === "error") {
            finish("error");
          }
        },
        () => {
          fallbackToPoll();
        },
        () => {
          fallbackToPoll();
        }
      );
    } catch (_e) {
      fallbackToPoll();
    }
  });
}

function batchSummaryLines(candidates) {
  const lines = [];
  const data = lastScanData || {};
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  const runningApps = apps.filter(
    (a) => a.running && candidates.some((c) => c.sub === a.name)
  );
  if (runningApps.length > 0) {
    const names = runningApps.map((a) => a.name).join(", ");
    lines.push(T.runningWarn + " (" + names + ")");
  }
  const advisories = Array.isArray(data.advisories) ? data.advisories : [];
  const targets = new Set(candidates.map((c) => c.target));
  const rel = advisories.find((a) => targets.has(a.target));
  if (rel) {
    lines.push(rel.target + ": " + rel.note);
  }
  return lines;
}

function allWarningsConfirmed(reqs) {
  return reqs.every((r) => confirmedWarningIds.has(r.id));
}

function renderStep2Card() {
  const card = document.getElementById("scan-step-2");
  if (!card) {
    return;
  }
  clearNode(card);

  const headerRow = el("div", null, "banner-row");
  headerRow.appendChild(el("h3", T.candidatesTitle));
  const backBtn = el("button", T.backToStep1);
  backBtn.setAttribute("type", "button");
  backBtn.disabled = previewBusy || batchRunning;
  backBtn.addEventListener("click", () => {
    if (previewBusy || batchRunning) {
      return;
    }
    currentStep = 1;
    renderScanView();
  });
  headerRow.appendChild(backBtn);
  card.appendChild(headerRow);

  if (previewBusy) {
    const box = el("div", null, "step-progress");
    box.setAttribute("id", "preview-progress-box");
    box.setAttribute("role", "status");
    box.appendChild(el("p", T.previewRunning));

    const summaryText =
      previewDigest && previewDigest.summary ? previewDigest.summary : T.previewRunning;
    const sumEl = el("p", summaryText, "muted");
    sumEl.setAttribute("id", "preview-progress-summary");
    box.appendChild(sumEl);

    const progEl = document.createElement("progress");
    progEl.setAttribute("class", "activity-progress");
    progEl.setAttribute("id", "preview-progress-bar");
    if (previewDigest && previewDigest.total > 0) {
      progEl.hidden = false;
      progEl.setAttribute("max", String(previewDigest.total));
      progEl.setAttribute(
        "value",
        String(Math.min(previewDigest.completed, previewDigest.total))
      );
    } else {
      progEl.hidden = true;
    }
    box.appendChild(progEl);

    const metaParts = [];
    if (previewDigest) {
      if (previewDigest.total > 0) {
        metaParts.push(
          String(previewDigest.completed) + "/" + String(previewDigest.total)
        );
      }
      metaParts.push(
        T.activityElapsedPrefix +
          String(previewDigest.elapsed_secs) +
          T.activityElapsedSuffix
      );
    }
    const metaEl = el("p", metaParts.join(" ・ "), "muted");
    metaEl.setAttribute("id", "preview-progress-meta");
    box.appendChild(metaEl);

    card.appendChild(box);
    return;
  }

  if (previewFetchedAt) {
    card.appendChild(el("p", T.previewAt + ": " + previewFetchedAt, "muted"));
  }
  for (const err of previewErrors) {
    if (err.errorSummary) {
      const box = el("div", null, "outcome-error");
      box.appendChild(el("strong", err.label + " — " + err.errorSummary.message));
      if (err.errorSummary.advice) {
        box.appendChild(el("p", T.errorAdvicePrefix + err.errorSummary.advice, "muted"));
      }
      card.appendChild(box);
    } else {
      card.appendChild(el("p", err.label + " — " + err.error, "error"));
    }
  }
  if (lastCandidates.length === 0) {
    if (previewErrors.length === 0) {
      card.appendChild(el("p", T.policyEmpty, "muted"));
    }
    return;
  }

  const total = lastCandidates.reduce(
    (sum, c) => sum + (typeof c.preview.freed_bytes === "number" ? c.preview.freed_bytes : 0),
    0
  );
  const hasSub = lastCandidates.some((c) => c.sub);
  card.appendChild(
    el(
      "p",
      T.totalPreview +
        ": " +
        formatBytes(total) +
        (hasSub ? " (" + T.previewNotEstimated + ")" : ""),
      "muted"
    )
  );
  for (const line of batchSummaryLines(lastCandidates)) {
    card.appendChild(el("p", line, "muted"));
  }

  const apps =
    lastScanData && Array.isArray(lastScanData.hints_apps) ? lastScanData.hints_apps : [];
  const ul = document.createElement("ul");
  for (const c of lastCandidates) {
    let label = c.sub ? c.target + " / " + c.label : c.target;
    if (c.itemCount > 0) {
      label +=
        " (" +
        T.selectedItemsCountPrefix +
        String(c.itemCount) +
        T.selectedItemsCountSuffix +
        ")";
    } else if (c.thin) {
      label += " (thin: " + c.thin.size + ")";
    }
    const app = c.sub ? apps.find((a) => a.name === c.sub) : null;
    let line;
    if (app && typeof app.size_bytes === "number") {
      line =
        label +
        " — " +
        T.scannedSize +
        ": " +
        formatBytes(app.size_bytes) +
        " (" +
        T.previewNotEstimated +
        ")";
    } else {
      const parts = [];
      if (typeof c.preview.freed_bytes === "number") {
        parts.push(T.freed + ": " + formatBytes(c.preview.freed_bytes));
      }
      if (typeof c.preview.skipped === "number") {
        parts.push(T.jobSkipped + ": " + String(c.preview.skipped));
      }
      line = parts.length > 0 ? label + " — " + parts.join(" / ") : label;
    }
    ul.appendChild(el("li", line));
  }
  card.appendChild(ul);

  const reqs = dedupeConfirmations(lastCandidates);
  const actions = el("div", null, "row");
  const confirmBtn = el("button", T.batchConfirm, "primary");
  confirmBtn.setAttribute("type", "button");
  confirmBtn.setAttribute("id", "batch-confirm-btn");
  confirmBtn.disabled = frozenMode || batchRunning || !allWarningsConfirmed(reqs);
  confirmBtn.addEventListener("click", async () => {
    await startBatchExecution();
  });

  if (reqs.length > 0) {
    const confirmBox = el("div", null, "confirm-box");
    confirmBox.setAttribute("id", "step2-confirmations");
    confirmBox.appendChild(el("h4", T.confirmSectionTitle));
    confirmBox.appendChild(el("p", T.confirmSectionNote, "muted"));

    const hintEl = el("p", T.confirmRequiredHint, "warn-text");
    hintEl.setAttribute("id", "confirm-required-hint");
    hintEl.hidden = allWarningsConfirmed(reqs);

    for (const reqItem of reqs) {
      const itemLabel = el("label", null, "confirm-item");
      const cb = document.createElement("input");
      cb.setAttribute("type", "checkbox");
      cb.setAttribute("data-warning-id", reqItem.id);
      cb.checked = confirmedWarningIds.has(reqItem.id);
      cb.disabled = frozenMode || batchRunning;
      if (frozenMode) {
        cb.setAttribute("title", T.frozen);
      }
      cb.addEventListener("change", () => {
        if (cb.checked) {
          confirmedWarningIds.add(reqItem.id);
        } else {
          confirmedWarningIds.delete(reqItem.id);
        }
        const ready = allWarningsConfirmed(reqs);
        confirmBtn.disabled = frozenMode || batchRunning || !ready;
        hintEl.hidden = ready;
      });
      itemLabel.appendChild(cb);

      const content = el("div", null);
      const titleRow = el("div", null, "row");
      titleRow.appendChild(el("strong", reqItem.title));
      if (reqItem.target) {
        titleRow.appendChild(el("span", reqItem.target, "badge"));
      }
      content.appendChild(titleRow);
      if (reqItem.message) {
        content.appendChild(el("p", reqItem.message, "confirm-message"));
      }
      itemLabel.appendChild(content);
      confirmBox.appendChild(itemLabel);
    }

    confirmBox.appendChild(hintEl);
    card.appendChild(confirmBox);
  }

  const cancelPreviewBtn = el("button", T.batchCancelPreview, "danger");
  cancelPreviewBtn.setAttribute("type", "button");
  cancelPreviewBtn.disabled = batchRunning;
  cancelPreviewBtn.addEventListener("click", async () => {
    cancelPreviewBtn.disabled = true;
    await cancelPendingCandidates(lastCandidates);
    lastCandidates = [];
    previewFetchedAt = null;
    previewErrors = [];
    confirmedWarningIds.clear();
    currentStep = 1;
    renderScanView();
  });

  actions.appendChild(confirmBtn);
  actions.appendChild(cancelPreviewBtn);
  card.appendChild(actions);
}

async function startBatchExecution() {
  const candidates = lastCandidates.slice();
  if (candidates.length === 0 || batchRunning) {
    return;
  }
  const approvedIds = new Set(confirmedWarningIds);
  confirmedWarningIds.clear();
  targetItemsCache.clear();
  batchRunning = true;
  batchOutcome = [];
  currentStep = 3;
  setActivityDigest("clean", null, T.jobRunning);

  const step3 = document.getElementById("scan-step-3");
  clearNode(step3);
  step3.appendChild(el("h3", T.jobResult));
  step3.appendChild(el("p", T.jobRunning, "muted"));
  const statusBox = el("div", null);
  step3.appendChild(statusBox);
  renderScanView({ focusStep: true });

  try {
    const result = await runBatchConfirm(candidates, statusBox, approvedIds);
    const completedIds = new Set(result.entries.map((entry) => entry.jobId));
    const rest = candidates.filter((c) => !completedIds.has(c.jobId));
    const outcome = result.entries.slice();
    for (const c of rest) {
      outcome.push({
        label: c.label,
        target: c.target,
        jobId: c.jobId,
        status: "not_run",
        freedBytes: 0,
        skipped: 0,
        skippedDetails: [],
        errorSummary: null,
        sudoCommands: [],
        fallbackError: null,
      });
    }
    batchOutcome = outcome;
    lastCandidates = [];
    previewFetchedAt = null;
    previewErrors = [];
    selectionState = createEmptySelectionState();
    apfsThinDraft = { enabled: false, size: "1GB", urgency: 1 };
    targetItemsCache.clear();
  } finally {
    batchRunning = false;
  }

  if (document.getElementById("app-view").hidden) {
    return;
  }

  try {
    await req("POST", "/api/views/scan/refresh");
    if (document.getElementById("app-view").hidden) {
      return;
    }
    scanRefreshPending = true;
    latestScanDigest = null;
    ensureScanWatch();
  } catch (_e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    setActivityIdle(Date.now());
  }
  renderScanView({ focusStep: true });
  renderHistory();
}

function renderStep3Card() {
  const card = document.getElementById("scan-step-3");
  if (!card) {
    return;
  }
  clearNode(card);
  const headerRow = el("div", null, "banner-row");
  headerRow.appendChild(el("h3", T.jobResult));
  const backBtn = el("button", T.backToStep1);
  backBtn.setAttribute("type", "button");
  backBtn.addEventListener("click", () => {
    currentStep = 1;
    renderScanView();
  });
  headerRow.appendChild(backBtn);
  card.appendChild(headerRow);

  if (batchOutcome.length === 0) {
    card.appendChild(el("p", T.policyEmpty, "muted"));
    return;
  }

  for (const entry of batchOutcome) {
    const outCard = el("div", null, "outcome-card");
    const head = el("div", null, "outcome-head");
    const left = el("div", null, "row");
    left.appendChild(el("strong", entry.label));
    if (entry.status === "done") {
      left.appendChild(el("span", jobStatusLabel("done"), jobStatusClass("done")));
    } else if (entry.status === "failed") {
      left.appendChild(el("span", jobStatusLabel("failed"), jobStatusClass("failed")));
    } else {
      left.appendChild(el("span", T.batchNotRun, "status status-skip"));
    }
    head.appendChild(left);

    const right = el("div", null, "row");
    if (entry.status === "done" && typeof entry.freedBytes === "number") {
      right.appendChild(
        el("span", T.freed + ": " + formatBytes(entry.freedBytes), "num")
      );
    }
    if (entry.skipped > 0) {
      right.appendChild(
        el("span", T.jobSkipped + ": " + String(entry.skipped), "badge badge-warn")
      );
    }
    head.appendChild(right);
    outCard.appendChild(head);

    if (entry.errorSummary) {
      const errBox = el("div", null, "outcome-error");
      errBox.appendChild(el("strong", T.errorSummaryTitle));
      errBox.appendChild(el("p", entry.errorSummary.message));
      if (entry.errorSummary.advice) {
        errBox.appendChild(
          el("p", T.errorAdvicePrefix + entry.errorSummary.advice, "muted")
        );
      }
      outCard.appendChild(errBox);
    } else if (entry.fallbackError) {
      outCard.appendChild(el("p", entry.fallbackError, "error"));
    }

    if (Array.isArray(entry.skippedDetails) && entry.skippedDetails.length > 0) {
      outCard.appendChild(el("h4", T.skippedDetailsTitle));
      const rows = entry.skippedDetails.map((d) => {
        const catTd = document.createElement("td");
        catTd.appendChild(
          el("span", skippedCategoryLabel(d.category), skippedCategoryClass(d.category))
        );
        const pathTd = document.createElement("td");
        pathTd.appendChild(el("code", d.path || ""));
        const reasonTd = tdText(d.reason || "");
        return [catTd, pathTd, reasonTd];
      });
      outCard.appendChild(
        buildTable([T.status, T.skippedPathHeader, T.reason], rows)
      );
    }

    if (Array.isArray(entry.sudoCommands) && entry.sudoCommands.length > 0) {
      const sudoBox = el("div", null, "sudo-box");
      sudoBox.appendChild(el("h4", T.sudoCommandsTitle));
      sudoBox.appendChild(el("p", T.sudoCommandsNote, "muted"));
      for (const cmd of entry.sudoCommands) {
        sudoBox.appendChild(buildCopyCommandRow(cmd, "row sudo-cmd-row"));
      }
      outCard.appendChild(sudoBox);
    }

    card.appendChild(outCard);
  }
}

async function runBatchConfirm(candidates, statusBox, approvedIds) {
  const entries = [];
  for (const cand of candidates) {
    const line = el("p", cand.label + " ...");
    statusBox.appendChild(line);
    setActivityDigest("clean", null, cand.label + " — " + T.jobRunning);
    try {
      const reqIds = Array.isArray(cand.confirmationsRequired)
        ? cand.confirmationsRequired.map((r) => r.id)
        : [];
      const body =
        reqIds.length > 0
          ? { confirmed_warnings: reqIds.filter((id) => approvedIds.has(id)) }
          : {};
      await req(
        "POST",
        "/api/jobs/" + encodeURIComponent(cand.jobId) + "/confirm",
        body
      );
      const kind = await watchJobUntilDone(cand.jobId, (frame) => {
        line.textContent = cand.label + " " + frame;
      });
      let jobView = null;
      let fetchError = null;
      try {
        const resp = await req("GET", "/api/jobs/" + encodeURIComponent(cand.jobId));
        jobView = resp && resp.job ? resp.job : null;
      } catch (fetchErr) {
        jobView = null;
        fetchError = errorText(fetchErr) || T.requestFailed;
      }
      const errorSummary = (jobView && jobView.error_summary) || null;
      const skippedDetails =
        jobView && Array.isArray(jobView.skipped_details) ? jobView.skipped_details : [];
      const sudoCommands =
        jobView && Array.isArray(jobView.sudo_commands) ? jobView.sudo_commands : [];
      const freedBytes =
        jobView && typeof jobView.freed_bytes === "number"
          ? jobView.freed_bytes
          : fetchError
          ? null
          : 0;
      const skipped =
        jobView && typeof jobView.skipped === "number" ? jobView.skipped : 0;
      const ok = kind === "done" && !errorSummary;
      entries.push({
        label: cand.label,
        target: cand.target,
        jobId: cand.jobId,
        status: ok ? "done" : "failed",
        freedBytes,
        skipped,
        skippedDetails,
        errorSummary,
        sudoCommands,
        fallbackError:
          fetchError || (ok ? null : errorSummary ? errorSummary.message : T.jobFailed),
      });
      if (!ok) {
        line.textContent = cand.label + " — " + T.batchFailed;
        return { entries, stoppedAt: cand };
      }
      line.textContent = cand.label + " — " + T.batchDone;
    } catch (e) {
      line.textContent = cand.label + " — " + T.batchFailed + " (" + errorText(e) + ")";
      entries.push({
        label: cand.label,
        target: cand.target,
        jobId: cand.jobId,
        status: "failed",
        freedBytes: 0,
        skipped: 0,
        skippedDetails: [],
        errorSummary: null,
        sudoCommands: [],
        fallbackError: errorText(e),
      });
      return { entries, stoppedAt: cand };
    }
  }
  return { entries, stoppedAt: null };
}

function stopJobWatch() {
  if (jobPollTimer) {
    window.clearTimeout(jobPollTimer);
    jobPollTimer = null;
  }
  if (eventCtrl) {
    try {
      eventCtrl.abort();
    } catch (_e) {
      // Ignore abort failures.
    }
    eventCtrl = null;
  }
  if (activeJobSettle) {
    const settle = activeJobSettle;
    activeJobSettle = null;
    settle();
  }
}

// ---------- analysis (notes + hint apps) ----------

function renderAnalysis() {
  const wrap = document.getElementById("scan-analysis-wrap");
  if (!wrap || !lastScanData) {
    return;
  }
  clearNode(wrap);
  const data = lastScanData;
  const advisories = Array.isArray(data.advisories) ? data.advisories : [];
  const notes = Array.isArray(data.notes) ? data.notes : [];
  if (advisories.length > 0 || notes.length > 0) {
    const card = el("div", null, "card");
    card.appendChild(el("h3", T.notesTitle));
    const ul = document.createElement("ul");
    for (const a of advisories) {
      ul.appendChild(el("li", (a.target || "") + ": " + (a.note || ""), "muted"));
    }
    for (const n of notes) {
      ul.appendChild(el("li", n, "muted"));
    }
    card.appendChild(ul);
    wrap.appendChild(card);
  }
  renderHintAppsCard(wrap, data);
}

function renderHintAppsCard(wrap, data) {
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  if (apps.length === 0) {
    return;
  }
  const card = el("div", null, "card");
  const head = el("div", null, "row");
  const toggle = el("button", expandedHints ? "▾ " + T.hintAppsTitle : "▸ " + T.hintAppsTitle);
  toggle.setAttribute("type", "button");
  toggle.addEventListener("click", () => {
    expandedHints = !expandedHints;
    renderAnalysis();
  });
  head.appendChild(toggle);
  card.appendChild(head);
  card.appendChild(el("p", T.hintsOverlapNote, "muted"));
  if (expandedHints) {
    const rows = apps.map((a) => {
      const selfBrowser = isServingFamilyAppName(a.name);
      const cbTd = tdCheckbox(
        selectionState.apps.has(a.name),
        frozenMode || selfBrowser,
        selfBrowser ? T.servingBrowserSkip : frozenMode ? T.frozen : T.appSelectable,
        (checked) => onAppChecked(a.name, checked)
      );
      const runningTd = document.createElement("td");
      if (a.running) {
        runningTd.appendChild(el("span", T.runningBadge, "badge badge-warn"));
      }
      const nameTd = tdText(a.name);
      if (selfBrowser) {
        nameTd.appendChild(el("span", T.servingBrowserBadge, "badge"));
      }
      return [cbTd, nameTd, tdText(formatBytes(a.size_bytes), "num"), runningTd, commandCell(a)];
    });
    card.appendChild(
      buildTable([T.selectHeader, T.name, T.size, T.runningHeader, T.commandsHeader], rows)
    );
  }
  wrap.appendChild(card);
}

function commandCell(app) {
  const td = document.createElement("td");
  const commands = Array.isArray(app.commands) ? app.commands : [];
  for (const cmd of commands) {
    td.appendChild(buildCopyCommandRow(cmd, "row"));
  }
  return td;
}

async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (_e) {
    return false;
  }
}

function selectNodeText(node) {
  const range = document.createRange();
  range.selectNodeContents(node);
  const sel = window.getSelection();
  sel.removeAllRanges();
  sel.addRange(range);
}

// ---------- exports (in history tab) ----------

function renderExports(root) {
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.exportTitle));
  const row = el("div", null, "row");
  const specs = [
    ["/api/export/scan.csv", "scan.csv", T.exportCsv],
    ["/api/export/scan.json", "scan.json", T.exportJson],
    ["/api/export/snapshot.html", "snapshot.html", T.exportHtml],
  ];
  for (const [path, filename, label] of specs) {
    const b = el("button", label);
    b.setAttribute("type", "button");
    b.addEventListener("click", async () => {
      b.disabled = true;
      try {
        const res = await reqBlob(path);
        const blob = await res.blob();
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.setAttribute("href", url);
        a.setAttribute("download", filename);
        document.body.appendChild(a);
        a.click();
        a.remove();
        window.setTimeout(() => URL.revokeObjectURL(url), 5000);
      } catch (e) {
        card.appendChild(el("p", errorText(e), "error"));
      } finally {
        b.disabled = false;
      }
    });
    row.appendChild(b);
  }
  card.appendChild(row);
  root.appendChild(card);
}

// ---------- policy preview (in config tab) ----------

function renderPolicyPreview(root, configData) {
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.policyTitle));
  card.appendChild(el("p", T.policyNote, "muted"));
  const policy = (configData && configData.policy) || {};

  const form = document.createElement("form");
  const row = el("div", null, "row");
  const f1 = el("div", null, "field");
  f1.appendChild(el("label", T.policyOlderThanDays));
  const older = document.createElement("input");
  older.setAttribute("type", "number");
  older.setAttribute("min", "0");
  older.setAttribute("placeholder", "30");
  if (policy.older_than_days !== null && policy.older_than_days !== undefined) {
    older.value = String(policy.older_than_days);
  }
  f1.appendChild(older);

  const f2 = el("div", null, "field");
  f2.appendChild(el("label", T.policyLargerThanMb));
  const larger = document.createElement("input");
  larger.setAttribute("type", "number");
  larger.setAttribute("min", "0");
  larger.setAttribute("placeholder", "100");
  if (policy.larger_than_mb !== null && policy.larger_than_mb !== undefined) {
    larger.value = String(policy.larger_than_mb);
  }
  f2.appendChild(larger);

  const f3 = el("div", null, "field");
  f3.appendChild(el("label", T.policyIncludeManual));
  const manual = document.createElement("input");
  manual.setAttribute("type", "checkbox");
  manual.checked = Boolean(policy.include_manual);
  f3.appendChild(manual);

  const go = el("button", T.policyRun, "primary");
  go.setAttribute("type", "submit");
  row.appendChild(f1);
  row.appendChild(f2);
  row.appendChild(f3);
  row.appendChild(go);
  form.appendChild(row);
  card.appendChild(form);
  const out = el("div", null);
  card.appendChild(out);
  root.appendChild(card);

  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    clearNode(out);
    const body = {
      older_than_days: older.value === "" ? null : Number(older.value),
      larger_than_mb: larger.value === "" ? null : Number(larger.value),
      include_manual: manual.checked,
    };
    try {
      const data = await req("POST", "/api/policy/preview", body);
      renderPreviewResult(out, data);
    } catch (e) {
      out.appendChild(el("p", errorText(e), "error"));
    }
  });
}

function renderPreviewResult(out, data) {
  const run = Array.isArray(data.run) ? data.run : [];
  const skipped = Array.isArray(data.skipped) ? data.skipped : [];
  out.appendChild(el("h4", T.policyRunList));
  if (run.length === 0) {
    out.appendChild(el("p", T.policyEmpty, "muted"));
  } else {
    const ul = document.createElement("ul");
    for (const name of run) {
      ul.appendChild(el("li", String(name)));
    }
    out.appendChild(ul);
  }
  out.appendChild(el("h4", T.policySkippedList));
  if (skipped.length === 0) {
    out.appendChild(el("p", T.policyEmpty, "muted"));
  } else {
    const rows = skipped.map((s) => [tdText(s.name), tdText(s.reason || "")]);
    out.appendChild(buildTable([T.name, T.reason], rows));
  }
  if (typeof data.total_bytes_estimate === "number") {
    out.appendChild(el("p", T.estimate + ": " + formatBytes(data.total_bytes_estimate)));
  }
}

// ---------- targets tab ----------

async function renderTargets() {
  const root = document.getElementById("targets-root");
  clearNode(root);
  root.appendChild(el("p", T.loading, "muted"));
  try {
    const data = await req("GET", "/api/views/targets");
    clearNode(root);
    const list = Array.isArray(data.targets) ? data.targets : [];
    if (list.length === 0) {
      root.appendChild(el("p", T.targetsEmpty, "muted"));
      return;
    }
    const rows = list.map((t) => [tdText(t.name), tdText(t.description || "")]);
    root.appendChild(buildTable([T.name, T.description], rows));
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

// ---------- history tab ----------

async function renderHistory() {
  const root = document.getElementById("history-root");
  clearNode(root);
  root.appendChild(el("p", T.loading, "muted"));
  try {
    const data = await req("GET", "/api/views/history");
    clearNode(root);
    const totals = el("p", null);
    totals.appendChild(
      el(
        "strong",
        T.totalFreed +
          ": " +
          formatBytes(data.total_freed || 0) +
          " / " +
          T.runCount +
          ": " +
          String(data.run_count || 0)
      )
    );
    root.appendChild(totals);
    const chartBox = document.createElement("div");
    root.appendChild(chartBox);
    renderTimeseries(chartBox, Array.isArray(data.timeseries) ? data.timeseries : []);
    const entries = Array.isArray(data.entries) ? data.entries : [];
    if (entries.length === 0) {
      root.appendChild(el("p", T.historyEmpty, "muted"));
    } else {
      const rows = entries.map((en) => {
        const when = en.timestamp
          ? String(en.timestamp)
          : en.finished_at_secs
          ? new Date(en.finished_at_secs * 1000).toLocaleString()
          : "";
        return [
          tdText(en.cleaner || en.target || ""),
          tdText(formatBytes(en.freed_bytes), "num"),
          tdText(when),
        ];
      });
      root.appendChild(buildTable([T.name, T.freed, T.day], rows));
    }
    renderExports(root);
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

// ---------- doctor tab ----------

async function renderDoctor() {
  const root = document.getElementById("doctor-root");
  clearNode(root);
  root.appendChild(el("p", T.loading, "muted"));
  try {
    const data = await req("GET", "/api/views/doctor");
    lastDoctorData = data;
    renderScanDoctorBanner();
    clearNode(root);
    const list = Array.isArray(data.denied_paths) ? data.denied_paths : [];
    if (list.length === 0) {
      root.appendChild(el("p", T.doctorEmpty, "muted"));
      return;
    }
    const rows = list.map((p) => [tdText(String(p))]);
    root.appendChild(buildTable([T.deniedPath], rows));
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

// ---------- explore tab ----------

function resetExploreState() {
  explorePreset = "default";
  exploreResultsData = null;
  exploreDigest = null;
  exploreMapData = null;
  exploreSelectedPaths.clear();
  exploreDryRunPreview = null;
  exploreCleanOutcome = null;
  exploreBusyClean = false;
  exploreNoticeMsg = "";
  exploreErrorMsg = "";
}

function stopExploreWatch() {
  exploreWatchToken += 1;
  if (explorePollTimer) {
    window.clearTimeout(explorePollTimer);
    explorePollTimer = null;
  }
  if (exploreEventCtrl) {
    try {
      exploreEventCtrl.abort();
    } catch (_e) {
      // Ignore abort failures.
    }
    exploreEventCtrl = null;
  }
}

function stopExploreCleanPoll() {
  if (exploreCleanPollTimer) {
    window.clearInterval(exploreCleanPollTimer);
    exploreCleanPollTimer = null;
  }
}

function applyExploreResultsData(res) {
  exploreResultsData = res || null;
  if (res && typeof res.preset === "string" && res.preset) {
    explorePreset = res.preset;
  }
  const unmanaged = res && Array.isArray(res.unmanaged) ? res.unmanaged : [];
  const validPaths = new Set(
    unmanaged.map((item) => item && item.display_path).filter(Boolean)
  );
  for (const path of Array.from(exploreSelectedPaths)) {
    if (!validPaths.has(path)) {
      exploreSelectedPaths.delete(path);
    }
  }
}

function populateExploreLiveNotice(notice, digest, fallbackText) {
  const sumEl = notice.querySelector("#explore-live-summary");
  const progEl = notice.querySelector("#explore-live-progress");
  const metaEl = notice.querySelector("#explore-live-meta");
  if (sumEl) {
    sumEl.textContent = (digest && digest.summary) || fallbackText || T.exploreScanning;
  }
  if (progEl) {
    if (digest && digest.total > 0) {
      progEl.hidden = false;
      progEl.setAttribute("max", String(digest.total));
      progEl.setAttribute("value", String(Math.min(digest.completed, digest.total)));
    } else {
      progEl.hidden = true;
    }
  }
  if (metaEl) {
    const parts = [];
    if (digest) {
      if (digest.total > 0) {
        parts.push(String(digest.completed) + "/" + String(digest.total));
      }
      if (digest.bytes_so_far > 0) {
        parts.push(formatBytes(digest.bytes_so_far));
      }
      parts.push(
        T.activityElapsedPrefix + String(digest.elapsed_secs) + T.activityElapsedSuffix
      );
    }
    metaEl.textContent = parts.join(" ・ ");
  }
}

function renderExploreLiveHost() {
  const host = document.getElementById("explore-live-host");
  if (!host) {
    return;
  }
  clearNode(host);
  const active = Boolean(exploreResultsData && exploreResultsData.active);
  const cleanActive = Boolean(exploreResultsData && exploreResultsData.clean_active);
  if (!active && !cleanActive && !exploreBusyClean) {
    return;
  }
  const notice = el("div", null, "step-progress");
  notice.setAttribute("id", "explore-live-notice");
  notice.setAttribute("role", "status");

  const sumEl = el("p", null);
  sumEl.setAttribute("id", "explore-live-summary");
  notice.appendChild(sumEl);

  const progEl = document.createElement("progress");
  progEl.setAttribute("class", "activity-progress");
  progEl.setAttribute("id", "explore-live-progress");
  notice.appendChild(progEl);

  const metaEl = el("p", "", "muted");
  metaEl.setAttribute("id", "explore-live-meta");
  notice.appendChild(metaEl);

  const fallbackText =
    cleanActive || exploreBusyClean ? T.exploreCleaning : T.exploreScanning;
  populateExploreLiveNotice(notice, exploreDigest, fallbackText);
  host.appendChild(notice);
}

function updateExploreLiveNotice(digest) {
  const notice = document.getElementById("explore-live-notice");
  if (!notice) {
    renderExploreLiveHost();
    return;
  }
  const cleanActive = Boolean(exploreResultsData && exploreResultsData.clean_active);
  const fallbackText =
    cleanActive || exploreBusyClean ? T.exploreCleaning : T.exploreScanning;
  populateExploreLiveNotice(notice, digest, fallbackText);
}

function renderExploreStatusHost() {
  const host = document.getElementById("explore-status-host");
  if (!host) {
    return;
  }
  clearNode(host);
  if (exploreNoticeMsg) {
    const notice = el("div", exploreNoticeMsg, "scan-notice");
    notice.setAttribute("role", "status");
    host.appendChild(notice);
  }
  if (exploreErrorMsg) {
    const err = el("p", exploreErrorMsg, "error");
    err.setAttribute("role", "alert");
    host.appendChild(err);
  }
}

function updateExploreUnmanagedToolbarState() {
  const unmanaged =
    exploreResultsData && Array.isArray(exploreResultsData.unmanaged)
      ? exploreResultsData.unmanaged
      : [];
  const active = Boolean(exploreResultsData && exploreResultsData.active);
  const cleanActive = Boolean(exploreResultsData && exploreResultsData.clean_active);
  const busy = active || cleanActive || exploreBusyClean;

  let totalBytes = 0;
  for (const item of unmanaged) {
    if (item && exploreSelectedPaths.has(item.display_path)) {
      totalBytes += Number(item.size_bytes) || 0;
    }
  }
  const sumEl = document.getElementById("explore-selected-summary");
  if (sumEl) {
    sumEl.textContent =
      T.exploreSelectedSummary +
      ": " +
      String(exploreSelectedPaths.size) +
      " / " +
      formatBytes(totalBytes);
  }
  const dryBtn = document.getElementById("explore-dry-run-btn");
  if (dryBtn) {
    dryBtn.disabled = frozenMode || exploreSelectedPaths.size === 0 || busy;
    if (frozenMode) {
      dryBtn.setAttribute("title", T.frozen);
    } else {
      dryBtn.removeAttribute("title");
    }
  }
  const clearBtn = document.getElementById("explore-clear-btn");
  if (clearBtn) {
    clearBtn.disabled = frozenMode || exploreSelectedPaths.size === 0 || busy;
  }
}

async function finishExploreWatch(prefetchedResults) {
  stopExploreWatch();
  const afterStopToken = exploreWatchToken;
  try {
    const res = prefetchedResults || (await req("GET", "/api/explore/results"));
    if (afterStopToken !== exploreWatchToken || document.getElementById("app-view").hidden) {
      return;
    }
    applyExploreResultsData(res);
    if (res && res.active) {
      renderExploreBody();
      ensureExploreWatch();
      return;
    }
    exploreDigest = null;
    setActivityIdle(Date.now());
    renderExploreBody();
  } catch (e) {
    if (afterStopToken !== exploreWatchToken || document.getElementById("app-view").hidden) {
      return;
    }
    if (exploreResultsData) {
      exploreResultsData = { ...exploreResultsData, active: false };
    }
    exploreErrorMsg = errorText(e);
    setActivityIdle(Date.now());
    renderExploreBody();
  }
}

function ensureExploreWatch() {
  stopExploreWatch();
  const myToken = exploreWatchToken;
  setActivityDigest("explore", exploreDigest, T.exploreScanning);

  let finished = false;
  let sseDone = false;

  const scheduleExplorePoll = () => {
    if (
      finished ||
      myToken !== exploreWatchToken ||
      explorePollTimer ||
      document.getElementById("app-view").hidden
    ) {
      return;
    }
    explorePollTimer = window.setTimeout(() => {
      explorePollTimer = null;
      void pollExploreStatus();
    }, 1000);
  };

  const pollExploreStatus = async () => {
    if (
      finished ||
      myToken !== exploreWatchToken ||
      document.getElementById("app-view").hidden
    ) {
      return;
    }
    try {
      const res = await req("GET", "/api/explore/results");
      if (
        finished ||
        myToken !== exploreWatchToken ||
        document.getElementById("app-view").hidden
      ) {
        return;
      }
      if (res && res.digest) {
        const parsed = parseDigest(res.digest);
        if (parsed) {
          exploreDigest = parsed;
          setActivityDigest(parsed.phase || "explore", parsed);
          updateExploreLiveNotice(parsed);
        }
      }
      if (res && !res.active) {
        finished = true;
        await finishExploreWatch(res);
        return;
      }
      scheduleExplorePoll();
    } catch (e) {
      if (
        finished ||
        myToken !== exploreWatchToken ||
        document.getElementById("app-view").hidden
      ) {
        return;
      }
      if (
        e &&
        (e.code === "unauthorized" ||
          e.code === "invalid_code" ||
          e.status === 401 ||
          e.status === 404)
      ) {
        stopExploreWatch();
        if (exploreResultsData) {
          exploreResultsData = { ...exploreResultsData, active: false };
        }
        exploreErrorMsg = errorText(e);
        setActivityIdle(Date.now());
        renderExploreBody();
        return;
      }
      scheduleExplorePoll();
    }
  };

  const fallbackToPoll = () => {
    if (finished || myToken !== exploreWatchToken) {
      return;
    }
    if (exploreEventCtrl) {
      try {
        exploreEventCtrl.abort();
      } catch (_e) {
        // Ignore abort failures.
      }
      exploreEventCtrl = null;
    }
    void pollExploreStatus();
  };

  try {
    exploreEventCtrl = subscribeExploreEvents(
      (kind, rawData) => {
        if (finished || myToken !== exploreWatchToken) {
          return;
        }
        if (kind === "digest") {
          const parsed = parseDigest(rawData);
          if (parsed) {
            exploreDigest = parsed;
            setActivityDigest(parsed.phase || "explore", parsed);
            updateExploreLiveNotice(parsed);
          }
        } else if (kind === "done") {
          sseDone = true;
          finished = true;
          if (exploreEventCtrl) {
            try {
              exploreEventCtrl.abort();
            } catch (_e) {
              // Ignore abort failures.
            }
            exploreEventCtrl = null;
          }
          void finishExploreWatch();
        }
      },
      () => {
        fallbackToPoll();
      },
      () => {
        if (!sseDone) {
          fallbackToPoll();
        }
      }
    );
  } catch (_e) {
    fallbackToPoll();
  }
}

async function startExploreScan(selectedPreset) {
  explorePreset = selectedPreset || explorePreset || "default";
  exploreDryRunPreview = null;
  exploreCleanOutcome = null;
  exploreErrorMsg = "";
  exploreNoticeMsg = "";
  exploreDigest = null;
  exploreSelectedPaths.clear();
  stopExploreWatch();

  try {
    await req("POST", "/api/explore/scan", { preset: explorePreset });
    if (document.getElementById("app-view").hidden) {
      return;
    }
    exploreResultsData = {
      ...(exploreResultsData || {}),
      active: true,
      preset: explorePreset,
    };
    setActivityDigest("explore", null, T.exploreScanning);
    renderExploreBody();
    ensureExploreWatch();
  } catch (e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    exploreErrorMsg = errorText(e);
    if (e && e.code === "already_running") {
      try {
        const res = await req("GET", "/api/explore/results");
        if (!document.getElementById("app-view").hidden) {
          applyExploreResultsData(res);
          renderExploreBody();
          if (res && res.active) {
            ensureExploreWatch();
          }
          return;
        }
      } catch (_ignored) {
        // Fall through to body re-render with original error.
      }
    }
    renderExploreBody();
  }
}

async function revealExplorePath(displayPath, btn) {
  if (!displayPath) {
    return;
  }
  if (btn) {
    btn.disabled = true;
  }
  exploreErrorMsg = "";
  exploreNoticeMsg = "";
  renderExploreStatusHost();
  try {
    const res = await req("POST", "/api/explore/reveal", { path: displayPath });
    if (document.getElementById("app-view").hidden) {
      return;
    }
    const shownPath = (res && res.path) || displayPath;
    exploreNoticeMsg = T.exploreRevealedOk + ": " + shownPath;
    renderExploreStatusHost();
  } catch (e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    exploreErrorMsg = errorText(e);
    renderExploreStatusHost();
  } finally {
    if (btn) {
      btn.disabled = false;
    }
  }
}

async function runExploreDryRun() {
  const active = Boolean(exploreResultsData && exploreResultsData.active);
  const cleanActive = Boolean(exploreResultsData && exploreResultsData.clean_active);
  if (frozenMode || exploreSelectedPaths.size === 0 || active || cleanActive || exploreBusyClean) {
    return;
  }
  exploreErrorMsg = "";
  exploreNoticeMsg = "";
  exploreCleanOutcome = null;
  const paths = Array.from(exploreSelectedPaths);
  try {
    const preview = await req("POST", "/api/explore/clean", { paths, dry_run: true });
    if (document.getElementById("app-view").hidden) {
      return;
    }
    exploreDryRunPreview = preview;
    renderExploreBody();
    const card = document.getElementById("explore-preview-card");
    if (card) {
      focusStepCard(card);
    }
  } catch (e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    exploreErrorMsg = errorText(e);
    renderExploreBody();
  }
}

async function runExploreClean(paths) {
  if (frozenMode || !Array.isArray(paths) || paths.length === 0 || exploreBusyClean) {
    return;
  }
  stopExploreCleanPoll();
  exploreBusyClean = true;
  exploreErrorMsg = "";
  exploreNoticeMsg = "";
  exploreDigest = null;
  setActivityDigest("clean", null, T.exploreCleaning);
  renderExploreBody();

  let polling = false;
  const pollCleanProgress = async () => {
    if (polling || !exploreBusyClean || document.getElementById("app-view").hidden) {
      return;
    }
    polling = true;
    try {
      const st = await req("GET", "/api/explore/results");
      if (!exploreBusyClean || document.getElementById("app-view").hidden) {
        return;
      }
      if (st && st.digest) {
        const parsed = parseDigest(st.digest);
        if (parsed) {
          exploreDigest = parsed;
          setActivityDigest(parsed.phase || "clean", parsed);
          updateExploreLiveNotice(parsed);
        }
      }
    } catch (_e) {
      // Best-effort digest polling during clean.
    } finally {
      polling = false;
    }
  };
  exploreCleanPollTimer = window.setInterval(() => {
    void pollCleanProgress();
  }, 1000);

  try {
    const outcome = await req("POST", "/api/explore/clean", { paths, dry_run: false });
    if (document.getElementById("app-view").hidden) {
      return;
    }
    exploreCleanOutcome = outcome;
    exploreDryRunPreview = null;
    const cleaned = Array.isArray(outcome && outcome.cleaned_paths)
      ? outcome.cleaned_paths
      : [];
    for (const p of cleaned) {
      exploreSelectedPaths.delete(p);
    }
    try {
      const refreshed = await req("GET", "/api/explore/results");
      if (!document.getElementById("app-view").hidden) {
        applyExploreResultsData(refreshed);
      }
    } catch (_refreshErr) {
      // Keep clean outcome visible even if refresh fails.
    }
    void renderHistory();
  } catch (e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    exploreErrorMsg = errorText(e);
  } finally {
    stopExploreCleanPoll();
    exploreBusyClean = false;
    exploreDigest = null;
    if (!document.getElementById("app-view").hidden) {
      setActivityIdle(Date.now());
      renderExploreBody();
    }
  }
}

function openScanTabForTarget(targetName) {
  currentStep = 1;
  scanFilter = { onlyPruneable: false, query: targetName || "" };
  const searchInput = document.getElementById("scan-keyword-input");
  if (searchInput) {
    searchInput.value = scanFilter.query;
  }
  selectTab("scan");
  renderScanView();
}

function renderExploreCleanOutcome(root) {
  if (!exploreCleanOutcome) {
    return;
  }
  const card = el("div", null, "outcome-card");
  card.setAttribute("id", "explore-clean-outcome");

  const head = el("div", null, "outcome-head");
  const left = el("div", null, "row");
  left.appendChild(el("h3", T.exploreCleanDoneTitle));
  const usesTrash = Boolean(exploreCleanOutcome.uses_trash);
  left.appendChild(
    el(
      "span",
      usesTrash ? T.exploreUsesTrash : T.explorePermanentDelete,
      usesTrash ? "badge badge-ok" : "badge badge-warn"
    )
  );
  head.appendChild(left);

  const right = el("div", null, "row");
  right.appendChild(
    el("span", T.freed + ": " + formatBytes(exploreCleanOutcome.freed_bytes || 0), "num")
  );
  const skippedCount = Number(exploreCleanOutcome.skipped_count) || 0;
  if (skippedCount > 0) {
    right.appendChild(
      el("span", T.jobSkipped + ": " + String(skippedCount), "badge badge-warn")
    );
  }
  head.appendChild(right);
  card.appendChild(head);

  const cleanedPaths = Array.isArray(exploreCleanOutcome.cleaned_paths)
    ? exploreCleanOutcome.cleaned_paths
    : [];
  if (cleanedPaths.length > 0) {
    const ul = document.createElement("ul");
    for (const p of cleanedPaths) {
      const li = document.createElement("li");
      li.appendChild(el("code", String(p)));
      ul.appendChild(li);
    }
    card.appendChild(ul);
  }

  const skippedDetails = Array.isArray(exploreCleanOutcome.skipped_details)
    ? exploreCleanOutcome.skipped_details
    : [];
  if (skippedDetails.length > 0) {
    card.appendChild(el("h4", T.skippedDetailsTitle));
    const rows = skippedDetails.map((d) => {
      const catTd = document.createElement("td");
      catTd.appendChild(
        el("span", skippedCategoryLabel(d.category), skippedCategoryClass(d.category))
      );
      const pathTd = document.createElement("td");
      pathTd.appendChild(el("code", d.path || ""));
      const reasonTd = tdText(d.reason || "");
      return [catTd, pathTd, reasonTd];
    });
    card.appendChild(buildTable([T.status, T.skippedPathHeader, T.reason], rows));
  }

  root.appendChild(card);
}

function renderExplorePreviewCard(parent, busy) {
  if (!exploreDryRunPreview) {
    return;
  }
  const card = el("div", null, "confirm-box");
  card.setAttribute("id", "explore-preview-card");
  card.appendChild(el("h4", T.explorePreviewTitle));
  card.appendChild(
    el(
      "p",
      T.totalPreview + ": " + formatBytes(exploreDryRunPreview.total_bytes || 0),
      "muted"
    )
  );

  const items = Array.isArray(exploreDryRunPreview.items)
    ? exploreDryRunPreview.items
    : [];
  if (items.length > 0) {
    const ul = document.createElement("ul");
    for (const item of items) {
      const li = document.createElement("li");
      li.appendChild(el("code", item.display_path || ""));
      li.appendChild(
        document.createTextNode(" — " + formatBytes(item.size_bytes || 0))
      );
      ul.appendChild(li);
    }
    card.appendChild(ul);
  }

  const actions = el("div", null, "row");
  const confirmBtn = el("button", T.exploreConfirmCleanBtn, "primary");
  confirmBtn.setAttribute("type", "button");
  confirmBtn.setAttribute("id", "explore-confirm-clean-btn");
  confirmBtn.disabled = frozenMode || busy || items.length === 0;
  if (frozenMode) {
    confirmBtn.setAttribute("title", T.frozen);
  }
  confirmBtn.addEventListener("click", () => {
    const paths = items.map((it) => it.display_path).filter(Boolean);
    void runExploreClean(paths);
  });

  const cancelBtn = el("button", T.exploreCancelCleanBtn);
  cancelBtn.setAttribute("type", "button");
  cancelBtn.setAttribute("id", "explore-cancel-clean-btn");
  cancelBtn.disabled = exploreBusyClean;
  cancelBtn.addEventListener("click", () => {
    exploreDryRunPreview = null;
    renderExploreBody();
  });

  actions.appendChild(confirmBtn);
  actions.appendChild(cancelBtn);
  card.appendChild(actions);
  parent.appendChild(card);
}

function renderExploreUnmanagedSection(root, unmanaged, busy) {
  const card = el("div", null, "card");
  const head = el("div", null, "explore-section-head");
  const left = el("div", null, "row");
  left.appendChild(el("h3", T.exploreUnmanagedTitle));
  left.appendChild(el("span", String(unmanaged.length), "badge badge-warn"));
  head.appendChild(left);
  card.appendChild(head);

  if (unmanaged.length === 0) {
    card.appendChild(el("p", T.exploreUnmanagedEmpty, "muted"));
    root.appendChild(card);
    return;
  }

  const toolbar = el("div", null, "toolbar");
  const sumEl = el("span", "", "muted");
  sumEl.setAttribute("id", "explore-selected-summary");
  toolbar.appendChild(sumEl);

  const actions = el("div", null, "row");
  const dryBtn = el("button", T.exploreDryRunBtn, "primary");
  dryBtn.setAttribute("type", "button");
  dryBtn.setAttribute("id", "explore-dry-run-btn");
  dryBtn.addEventListener("click", () => {
    void runExploreDryRun();
  });

  const clearBtn = el("button", T.clearAll);
  clearBtn.setAttribute("type", "button");
  clearBtn.setAttribute("id", "explore-clear-btn");
  clearBtn.addEventListener("click", () => {
    exploreSelectedPaths.clear();
    exploreDryRunPreview = null;
    renderExploreBody();
  });

  actions.appendChild(dryBtn);
  actions.appendChild(clearBtn);
  toolbar.appendChild(actions);
  card.appendChild(toolbar);

  renderExplorePreviewCard(card, busy);

  const sorted = unmanaged
    .slice()
    .sort((a, b) => (Number(b && b.size_bytes) || 0) - (Number(a && a.size_bytes) || 0));

  const rows = sorted.map((item) => {
    const pathStr = String((item && item.display_path) || "");
    const cbTd = tdCheckbox(
      exploreSelectedPaths.has(pathStr),
      frozenMode || busy,
      frozenMode ? T.frozen : null,
      (checked) => {
        if (checked) {
          exploreSelectedPaths.add(pathStr);
        } else {
          exploreSelectedPaths.delete(pathStr);
        }
        if (exploreDryRunPreview) {
          exploreDryRunPreview = null;
          renderExploreBody();
        } else {
          updateExploreUnmanagedToolbarState();
        }
      }
    );

    const pathTd = document.createElement("td");
    const pathWrap = el("div", null, "explore-path-cell");
    pathWrap.appendChild(el("code", pathStr));
    pathWrap.appendChild(el("span", T.exploreBadgeUnmanaged, "badge badge-warn target-badge"));
    pathTd.appendChild(pathWrap);

    const sizeTd = tdText(formatBytes(item && item.size_bytes), "num");

    const actionTd = document.createElement("td");
    const revealBtn = el("button", T.exploreRevealFinder, "btn-sm");
    revealBtn.setAttribute("type", "button");
    revealBtn.disabled = busy;
    revealBtn.addEventListener("click", () => {
      void revealExplorePath(pathStr, revealBtn);
    });
    actionTd.appendChild(revealBtn);

    return [cbTd, pathTd, sizeTd, actionTd];
  });

  card.appendChild(
    buildTable([T.selectHeader, T.explorePathHeader, T.size, T.quickActionHeader], rows)
  );
  root.appendChild(card);
  updateExploreUnmanagedToolbarState();
}

function renderExploreManagedSection(root, managed, busy) {
  const card = el("div", null, "card");
  const head = el("div", null, "explore-section-head");
  const left = el("div", null, "row");
  left.appendChild(el("h3", T.exploreManagedTitle));
  left.appendChild(el("span", String(managed.length), "badge badge-ok"));
  head.appendChild(left);
  card.appendChild(head);

  if (managed.length === 0) {
    card.appendChild(el("p", T.exploreManagedEmpty, "muted"));
    root.appendChild(card);
    return;
  }

  const sorted = managed
    .slice()
    .sort((a, b) => (Number(b && b.size_bytes) || 0) - (Number(a && a.size_bytes) || 0));

  const rows = sorted.map((item) => {
    const pathStr = String((item && item.display_path) || "");
    const targetName = item && item.managed_target ? String(item.managed_target) : "";

    const pathTd = document.createElement("td");
    const pathWrap = el("div", null, "explore-path-cell");
    pathWrap.appendChild(el("code", pathStr));
    pathWrap.appendChild(el("span", T.exploreBadgeManaged, "badge badge-ok target-badge"));
    if (targetName) {
      pathWrap.appendChild(el("span", targetName, "status status-info target-badge"));
    }
    pathTd.appendChild(pathWrap);

    const sizeTd = tdText(formatBytes(item && item.size_bytes), "num");

    const actionTd = document.createElement("td");
    const actionRow = el("div", null, "row scan-action-row");

    const scanBtn = el("button", T.exploreOpenScanTab, "btn-sm");
    scanBtn.setAttribute("type", "button");
    scanBtn.addEventListener("click", () => {
      openScanTabForTarget(targetName);
    });
    actionRow.appendChild(scanBtn);

    const revealBtn = el("button", T.exploreRevealFinder, "btn-sm");
    revealBtn.setAttribute("type", "button");
    revealBtn.disabled = busy;
    revealBtn.addEventListener("click", () => {
      void revealExplorePath(pathStr, revealBtn);
    });
    actionRow.appendChild(revealBtn);

    actionTd.appendChild(actionRow);
    return [pathTd, sizeTd, actionTd];
  });

  card.appendChild(buildTable([T.explorePathHeader, T.size, T.quickActionHeader], rows));
  root.appendChild(card);
}

function renderExplorePatternMap(root) {
  const details = el("details", null, "card explore-map-details");
  details.appendChild(el("summary", T.exploreMapToggleTitle));
  const list =
    exploreMapData && Array.isArray(exploreMapData.patterns) ? exploreMapData.patterns : [];
  if (list.length === 0) {
    details.appendChild(el("p", T.exploreEmpty, "muted"));
  } else {
    const rows = list.map((p) => [tdText(p.path_pattern), tdText(p.clean_target)]);
    details.appendChild(buildTable([T.pathPattern, T.cleanTarget], rows));
  }
  root.appendChild(details);
}

function renderExploreBody() {
  const root = document.getElementById("explore-root");
  if (!root) {
    return;
  }
  clearNode(root);

  const active = Boolean(exploreResultsData && exploreResultsData.active);
  const cleanActive = Boolean(exploreResultsData && exploreResultsData.clean_active);
  const busy = active || cleanActive || exploreBusyClean;

  const controls = el("div", null, "card explore-controls");
  const left = el("div", null, "row");
  const label = el("label", T.exploreRootLabel);
  label.setAttribute("for", "explore-preset-select");
  left.appendChild(label);

  const select = document.createElement("select");
  select.setAttribute("id", "explore-preset-select");
  select.disabled = busy;
  const presets = [
    ["default", T.explorePresetDefault],
    ["home", T.explorePresetHome],
    ["library", T.explorePresetLibrary],
    ["caches", T.explorePresetCaches],
  ];
  for (const [val, text] of presets) {
    const opt = el("option", text);
    opt.setAttribute("value", val);
    if (explorePreset === val) {
      opt.selected = true;
    }
    select.appendChild(opt);
  }
  select.addEventListener("change", () => {
    explorePreset = select.value || "default";
  });
  left.appendChild(select);
  controls.appendChild(left);

  const startBtn = el("button", T.exploreStartBtn, "primary");
  startBtn.setAttribute("type", "button");
  startBtn.setAttribute("id", "explore-start-btn");
  startBtn.disabled = busy;
  startBtn.addEventListener("click", () => {
    void startExploreScan(select.value);
  });
  controls.appendChild(startBtn);
  root.appendChild(controls);

  const liveHost = document.createElement("div");
  liveHost.setAttribute("id", "explore-live-host");
  root.appendChild(liveHost);
  renderExploreLiveHost();

  const statusHost = document.createElement("div");
  statusHost.setAttribute("id", "explore-status-host");
  root.appendChild(statusHost);
  renderExploreStatusHost();

  const computedAt =
    exploreResultsData && typeof exploreResultsData.computed_at_secs === "number"
      ? exploreResultsData.computed_at_secs
      : null;
  if (computedAt && computedAt > 0) {
    const at = new Date(computedAt * 1000).toLocaleString();
    root.appendChild(el("p", T.exploreLastScanned + ": " + at, "muted"));
  }

  renderExploreCleanOutcome(root);

  const managed =
    exploreResultsData && Array.isArray(exploreResultsData.managed)
      ? exploreResultsData.managed
      : [];
  const unmanaged =
    exploreResultsData && Array.isArray(exploreResultsData.unmanaged)
      ? exploreResultsData.unmanaged
      : [];
  const hasResults = Boolean(computedAt && computedAt > 0) || managed.length > 0 || unmanaged.length > 0;

  if (!hasResults && !active) {
    root.appendChild(el("p", T.exploreInitialHint, "muted"));
  } else {
    renderExploreUnmanagedSection(root, unmanaged, busy);
    renderExploreManagedSection(root, managed, busy);
  }

  renderExplorePatternMap(root);
}

async function renderExplore() {
  const root = document.getElementById("explore-root");
  if (!exploreResultsData && !exploreMapData) {
    clearNode(root);
    root.appendChild(el("p", T.loading, "muted"));
  }
  try {
    const mapPromise = exploreMapData
      ? Promise.resolve(exploreMapData)
      : req("GET", "/api/views/explore-map").catch(() => null);
    const [results, mapData] = await Promise.all([
      req("GET", "/api/explore/results"),
      mapPromise,
    ]);
    if (document.getElementById("app-view").hidden) {
      return;
    }
    if (mapData) {
      exploreMapData = mapData;
    }
    applyExploreResultsData(results);
    if (results && results.digest) {
      exploreDigest = parseDigest(results.digest);
    }
    renderExploreBody();
    if (results && results.active) {
      ensureExploreWatch();
    }
  } catch (e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    clearNode(root);
    showError(root, e);
  }
}

// ---------- config + policy tab ----------

async function renderConfig() {
  const root = document.getElementById("config-root");
  clearNode(root);
  root.appendChild(el("p", T.loading, "muted"));
  try {
    const data = await req("GET", "/api/views/config");
    clearNode(root);
    renderConfigExcerpt(root, data);
    renderConfigForm(root, data);
    renderPolicyPreview(root, data);
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

function renderConfigExcerpt(root, data) {
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.configTitle));
  const policy = data.policy || {};
  const rows = [
    [tdText(T.configTrashMode), tdText(String(Boolean(data.trash_mode)))],
    [tdText(T.configLogsKeepDays), tdText(String(data.logs_keep_days ?? ""))],
    [tdText(T.configExcludeCount), tdText(String(data.exclude_count ?? 0))],
    [tdText(T.configVersion), tdText(String(data.config_version ?? 0))],
    [tdText(T.configPolicyPresent), tdText(String(policy.present ?? ""))],
  ];
  card.appendChild(buildTable([T.name, "値"], rows));
  root.appendChild(card);
}

function renderConfigForm(root, data) {
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.configEditTitle));
  const form = document.createElement("form");
  const version = data.config_version || 0;
  const policy = data.policy || {};

  const trashField = el("div", null, "field");
  trashField.appendChild(el("label", T.configTrashMode));
  const trash = document.createElement("input");
  trash.setAttribute("type", "checkbox");
  trash.checked = Boolean(data.trash_mode);
  trashField.appendChild(trash);

  const logsField = el("div", null, "field");
  logsField.appendChild(el("label", T.configLogsKeepDays));
  const logs = document.createElement("input");
  logs.setAttribute("type", "number");
  logs.setAttribute("min", "0");
  logs.value =
    data.logs_keep_days === null || data.logs_keep_days === undefined
      ? ""
      : String(data.logs_keep_days);
  logsField.appendChild(logs);

  const olderField = el("div", null, "field");
  olderField.appendChild(el("label", T.policyOlderThanDays));
  const older = document.createElement("input");
  older.setAttribute("type", "number");
  older.setAttribute("min", "0");
  older.value =
    policy.older_than_days === null || policy.older_than_days === undefined
      ? ""
      : String(policy.older_than_days);
  olderField.appendChild(older);

  const largerField = el("div", null, "field");
  largerField.appendChild(el("label", T.policyLargerThanMb));
  const larger = document.createElement("input");
  larger.setAttribute("type", "number");
  larger.setAttribute("min", "0");
  larger.value =
    policy.larger_than_mb === null || policy.larger_than_mb === undefined
      ? ""
      : String(policy.larger_than_mb);
  largerField.appendChild(larger);

  const manualField = el("div", null, "field");
  manualField.appendChild(el("label", T.policyIncludeManual));
  const manual = document.createElement("input");
  manual.setAttribute("type", "checkbox");
  manual.checked = Boolean(policy.include_manual);
  manualField.appendChild(manual);

  const row = el("div", null, "row");
  row.appendChild(trashField);
  row.appendChild(logsField);
  row.appendChild(olderField);
  row.appendChild(largerField);
  row.appendChild(manualField);
  form.appendChild(row);

  const save = el("button", T.configSave, "primary");
  save.setAttribute("type", "submit");
  form.appendChild(save);
  const msg = el("div", null);
  card.appendChild(form);
  card.appendChild(msg);
  root.appendChild(card);

  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    clearNode(msg);
    const fields = {
      trash_mode: trash.checked,
      policy_older_than_days: older.value === "" ? null : Number(older.value),
      policy_larger_than_mb: larger.value === "" ? null : Number(larger.value),
      policy_include_manual: manual.checked,
    };
    if (logs.value !== "") {
      fields.logs_keep_days = Number(logs.value);
    }
    try {
      await req("PUT", "/api/config", { version, fields });
      msg.appendChild(el("p", T.configSaved));
      await renderConfig();
    } catch (e) {
      msg.appendChild(el("p", errorText(e), "error"));
    }
  });
}
