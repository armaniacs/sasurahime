// scanView.js — Scan tab conductor: loads the scan, owns the scan live watch
// (poll + SSE through a watch factory instance), renders the summary, doctor
// banner, stale badge and the step shell that hosts the guided flow built by
// scanList.js (step 1) and wizard.js (steps 2/3). Also renders the doctor tab.
import { req, clearNode, formatBytes, subscribeScanEvents } from "./api.js";
import { T } from "./i18n.js";
import { focusStepCard, parseDigest } from "./flow.js";
import { buildTable, el, errorText, showError, tdText } from "./dom.js";
import { createWatch } from "./watch.js";
import { setActivityDigest, setActivityIdle } from "./activity.js";
import {
  lastScanData,
  latestScanDigest,
  scanRefreshPending,
  setLatestScanDigest,
  setScanData,
  setScanRefreshPending,
} from "./appState.js";
import {
  batchRunning,
  currentStep,
  scanFilter,
  setCurrentStep,
  setScanFilter,
  targetItemsCache,
} from "./flowState.js";
import {
  buildScanToolbar,
  renderAnalysis,
  renderSelectionBar,
  renderScanTable,
  updateScanToolbarState,
} from "./scanList.js";
import { renderStep2Card, renderStep3Card, renderWizardBar } from "./wizard.js";
import { selectTab } from "./tabs.js";

// WHY a factory instance: the scan watch owns the tab's only poll timer and
// SSE controller; stop -> ensure round-trips invalidate in-flight callbacks
// through the generation token, so no double timer can survive a restart.
const scanWatch = createWatch({ pollDelayMs: 1000 });

let lastDoctorData = null;

export async function loadScan() {
  const root = document.getElementById("scan-root");
  if (!lastScanData) {
    clearNode(root);
    root.appendChild(el("p", T.loading, "muted"));
  }
  try {
    const data = await req("GET", "/api/views/scan");
    setScanData(data);
    setScanRefreshPending(Boolean(data.stale));
    renderStaleBadge(Boolean(data.stale));
    if (data.stale) {
      renderScanView();
      ensureScanWatch();
    } else {
      stopScanWatch();
      setLatestScanDigest(null);
      setActivityIdle(Date.now());
      renderScanView();
    }
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

export function stopScanWatch() {
  scanWatch.stop();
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
  const afterStopToken = scanWatch.currentToken();
  try {
    const data = await req("GET", "/api/views/scan");
    if (afterStopToken !== scanWatch.currentToken() || document.getElementById("app-view").hidden) {
      return;
    }
    setScanData(data);
    targetItemsCache.clear();
    setScanRefreshPending(Boolean(data.stale));
    renderStaleBadge(Boolean(data.stale));
    if (!data.stale) {
      setLatestScanDigest(null);
      setActivityIdle(Date.now());
      renderScanView();
    } else {
      renderScanView();
      ensureScanWatch();
    }
  } catch (e) {
    if (afterStopToken !== scanWatch.currentToken() || document.getElementById("app-view").hidden) {
      return;
    }
    setScanRefreshPending(false);
    updateScanToolbarState();
    renderScanSummaryAndStatus(errorText(e));
    setActivityIdle();
  }
}

export function ensureScanWatch() {
  stopScanWatch();
  const myToken = scanWatch.currentToken();
  const targets =
    lastScanData && Array.isArray(lastScanData.targets) ? lastScanData.targets : [];
  const initialMsg =
    lastScanData && lastScanData.stale && targets.length === 0
      ? T.initialScanning
      : T.refreshing;
  setActivityDigest("scan", latestScanDigest, initialMsg);

  let finished = false;
  const scheduleScanPoll = () => {
    if (finished || myToken !== scanWatch.currentToken()) {
      return;
    }
    scanWatch.schedulePoll(pollScanStatus);
  };

  const pollScanStatus = async () => {
    if (finished || myToken !== scanWatch.currentToken()) {
      return;
    }
    try {
      const st = await req("GET", "/api/views/scan/status");
      if (finished || myToken !== scanWatch.currentToken()) {
        return;
      }
      if (st && st.digest) {
        const parsed = parseDigest(st.digest);
        if (parsed) {
          setLatestScanDigest(parsed);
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
      if (finished || myToken !== scanWatch.currentToken()) {
        return;
      }
      updateScanNoticeText(errorText(e));
      if (!e || (e.code !== "unauthorized" && e.code !== "invalid_code")) {
        scheduleScanPoll();
      } else {
        setScanRefreshPending(false);
        updateScanToolbarState();
        stopScanWatch();
      }
    }
  };

  const fallbackToPoll = () => {
    if (finished || myToken !== scanWatch.currentToken()) {
      return;
    }
    scanWatch.abortEvents();
    void pollScanStatus();
  };

  try {
    scanWatch.attach(
      subscribeScanEvents(
        (kind, rawData) => {
          if (finished || myToken !== scanWatch.currentToken()) {
            return;
          }
          if (kind === "digest") {
            const parsed = parseDigest(rawData);
            if (parsed) {
              setLatestScanDigest(parsed);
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
      )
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

export function renderScanView(opts) {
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

export function renderScanSummaryAndStatus(errMsg) {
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

export function renderStaleBadge(stale) {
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

export async function renderDoctor() {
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

export function openScanTabForTarget(targetName) {
  setCurrentStep(1);
  setScanFilter({ onlyPruneable: false, query: targetName || "" });
  const searchInput = document.getElementById("scan-keyword-input");
  if (searchInput) {
    searchInput.value = scanFilter.query;
  }
  selectTab("scan");
  renderScanView();
}
