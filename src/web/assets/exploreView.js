// exploreView.js — Explore tab: preset scan, live progress (poll + SSE through
// a watch factory instance), unmanaged path selection, dry-run preview, clean
// execution with its own interval watch, and the pattern map. Also hosts the
// reveal action and the clean outcome card.
import { req, clearNode, formatBytes, subscribeExploreEvents } from "./api.js";
import { T } from "./i18n.js";
import { focusStepCard, parseDigest, skippedCategoryLabel, skippedCategoryClass } from "./flow.js";
import { buildTable, el, errorText, tdCheckbox, tdText, showError, skipReasonCell } from "./dom.js";
import { exploreOutcomeView } from "./runOutcome.js";
import { createWatch } from "./watch.js";
import { setActivityDigest, setActivityIdle } from "./activity.js";
import { frozenMode } from "./appState.js";
import { openScanTabForTarget } from "./scanView.js";
import { renderHistory } from "./historyView.js";

// The explore watch skips scheduling a poll while the app view is hidden
// (canPoll), mirroring the pre-refactor hidden checks in scheduleExplorePoll.
const exploreWatch = createWatch({
  pollDelayMs: 1000,
  canPoll: () => !document.getElementById("app-view").hidden,
});
// The clean-progress ticker is a plain repeating interval like the original
// exploreCleanPollTimer; the busy/hidden guards live inside its callback.
const exploreCleanWatch = createWatch({ repeat: true, pollDelayMs: 1000 });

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

// 第2層 (parent_size_bytes が Some) の表示: ファイル名部分だけを `↳ {name}` に
// 置き換え、末尾に `(親の{percent}%)` を付ける。parent が 0/欠損のときは割合なし。
// TUI (`explorer.rs` の display_path_indented) と同じ式にする。
export function exploreChildLabel(pathStr, sizeBytes, parentSize) {
  const name = pathStr.includes("/") ? pathStr.slice(pathStr.lastIndexOf("/") + 1) : pathStr;
  const dir = pathStr.includes("/") ? pathStr.slice(0, pathStr.lastIndexOf("/")) : "";
  const indented = dir ? `${dir}/↳ ${name}` : `↳ ${name}`;
  if (!parentSize) {
    return indented;
  }
  const percent = Math.floor(((Number(sizeBytes) || 0) * 100) / parentSize);
  return `${indented} (親の${percent}%)`;
}

export function exploreParentSizeOf(item) {
  if (!item) {
    return null;
  }
  const v = item.parent_size_bytes ?? item.parentSizeBytes;
  return typeof v === "number" && Number.isFinite(v) ? v : null;
}

export function resetExploreState() {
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

export function stopExploreWatch() {
  exploreWatch.stop();
}

export function stopExploreCleanPoll() {
  exploreCleanWatch.stop();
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
  const afterStopToken = exploreWatch.currentToken();
  try {
    const res = prefetchedResults || (await req("GET", "/api/explore/results"));
    if (afterStopToken !== exploreWatch.currentToken() || document.getElementById("app-view").hidden) {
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
    if (afterStopToken !== exploreWatch.currentToken() || document.getElementById("app-view").hidden) {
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

export function ensureExploreWatch() {
  stopExploreWatch();
  const myToken = exploreWatch.currentToken();
  setActivityDigest("explore", exploreDigest, T.exploreScanning);

  let finished = false;
  let sseDone = false;

  const scheduleExplorePoll = () => {
    if (finished || myToken !== exploreWatch.currentToken()) {
      return;
    }
    // The watch factory additionally refuses to schedule while a timer is
    // pending or the app view is hidden (canPoll), matching the original
    // scheduleExplorePoll guards.
    exploreWatch.schedulePoll(pollExploreStatus);
  };

  const pollExploreStatus = async () => {
    if (
      finished ||
      myToken !== exploreWatch.currentToken() ||
      document.getElementById("app-view").hidden
    ) {
      return;
    }
    try {
      const res = await req("GET", "/api/explore/results");
      if (
        finished ||
        myToken !== exploreWatch.currentToken() ||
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
        myToken !== exploreWatch.currentToken() ||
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
    if (finished || myToken !== exploreWatch.currentToken()) {
      return;
    }
    exploreWatch.abortEvents();
    void pollExploreStatus();
  };

  try {
    exploreWatch.attach(
      subscribeExploreEvents(
        (kind, rawData) => {
          if (finished || myToken !== exploreWatch.currentToken()) {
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
            exploreWatch.abortEvents();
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
      )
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
  exploreCleanWatch.schedulePoll(pollCleanProgress);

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

function renderExploreCleanOutcome(root) {
  if (!exploreCleanOutcome) {
    return;
  }
  const card = el("div", null, "outcome-card");
  card.setAttribute("id", "explore-clean-outcome");

  const head = el("div", null, "outcome-head");
  const left = el("div", null, "row");
  const usesTrash = Boolean(exploreCleanOutcome.uses_trash);
  const view = exploreOutcomeView(
    {
      usesTrash,
      removal: exploreCleanOutcome.removal,
      failedCount: Number(exploreCleanOutcome.skipped_count) || 0,
    },
    T
  );
  left.appendChild(el("h3", view.title));
  if (view.method) {
    left.appendChild(
      el("span", view.method, usesTrash ? "badge badge-ok" : "badge badge-warn")
    );
  }
  head.appendChild(left);

  const right = el("div", null, "row");
  if (view.showFreed) {
    right.appendChild(
      el("span", T.freed + ": " + formatBytes(exploreCleanOutcome.freed_bytes || 0), "num")
    );
  }
  if (view.failedText) {
    right.appendChild(el("span", view.failedText, "badge badge-warn"));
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
    card.appendChild(el("h4", T.failedDetailsTitle));
    const rows = skippedDetails.map((d) => {
      const catTd = document.createElement("td");
      catTd.appendChild(
        el("span", skippedCategoryLabel(d.category), skippedCategoryClass(d.category))
      );
      const pathTd = document.createElement("td");
      pathTd.appendChild(el("code", d.path || ""));
      const reasonTd = skipReasonCell(d, T);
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
        document.createTextNode(" ― " + formatBytes(item.size_bytes || 0))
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
    const parentSize = exploreParentSizeOf(item);
    const shownPath = parentSize !== null ? exploreChildLabel(pathStr, item && item.size_bytes, parentSize) : pathStr;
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
    pathWrap.appendChild(el("code", shownPath));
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
    const parentSize = exploreParentSizeOf(item);
    const shownPath = parentSize !== null ? exploreChildLabel(pathStr, item && item.size_bytes, parentSize) : pathStr;

    const pathTd = document.createElement("td");
    const pathWrap = el("div", null, "explore-path-cell");
    pathWrap.appendChild(el("code", shownPath));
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

export async function renderExplore() {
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
