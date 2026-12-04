// activity.js — Live activity bar: idle/active summary, progress meta, recent
// chips and the age ticker. The ticker's interval is owned by a watch factory
// instance like every other watcher.
import { clearNode, formatBytes } from "./api.js";
import { T } from "./i18n.js";
import { activityPhaseLabel, parseDigest } from "./flow.js";
import { el } from "./dom.js";
import { createWatch } from "./watch.js";
import { lastScanData } from "./appState.js";

const activityTicker = createWatch({ repeat: true, pollDelayMs: 1000 });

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

export function startActivityAgeTicker() {
  activityTicker.schedulePoll(updateActivityAgeText);
}

export function stopActivityAgeTicker() {
  activityTicker.stop();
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

export function setActivityIdle(updatedAtMs) {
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

export function setActivityDigest(phase, digestOrRaw, fallbackSummary) {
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

export function renderActivityBar() {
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
