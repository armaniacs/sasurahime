// views.js — App chrome and boot orchestration. The tab bodies live in
// per-concern modules (dom, watch, activity, scanView, scanList, wizard,
// exploreView, configView, historyView, targetsView) and are composed here:
// gate/shutdown wiring, frozen + serving badges, meta summary, tab init and
// the loadAll fan-out. DOM APIs only.
import { clearNode } from "./api.js";
import { T } from "./i18n.js";
import { getServingBrowser } from "./flow.js";
import { errorText } from "./dom.js";
import {
  renderActivityBar,
  startActivityAgeTicker,
  stopActivityAgeTicker,
  setActivityIdle,
} from "./activity.js";
import { stopScanWatch, renderDoctor, loadScan } from "./scanView.js";
import { stopPreviewWatch, stopJobWatch } from "./wizard.js";
import {
  renderExplore,
  resetExploreState,
  stopExploreCleanPoll,
  stopExploreWatch,
} from "./exploreView.js";
import { renderConfig } from "./configView.js";
import { renderHistory } from "./historyView.js";
import { renderTargets } from "./targetsView.js";
import { setFrozenMode, setScanRefreshPending } from "./appState.js";
import {
  confirmedWarningIds,
  setBatchRunning,
  setPreviewBusy,
  targetItemsCache,
} from "./flowState.js";

export { initTabs, selectTab } from "./tabs.js";

// Stops every live watcher and resets the shared flow state. Called when the
// app leaves the authenticated view (gate or shutdown screen).
function stopAllWatches() {
  stopActivityAgeTicker();
  stopScanWatch();
  stopPreviewWatch();
  stopJobWatch();
  stopExploreWatch();
  stopExploreCleanPoll();
  resetExploreState();
  targetItemsCache.clear();
  confirmedWarningIds.clear();
  setPreviewBusy(false);
  setBatchRunning(false);
  setScanRefreshPending(false);
}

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
  stopAllWatches();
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
  stopAllWatches();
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
  setFrozenMode(frozen);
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

export async function loadAll() {
  await Promise.all([loadScan(), renderDoctor()]);
  await renderTargets();
  await renderHistory();
  await renderExplore();
  await renderConfig();
}
