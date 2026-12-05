// wizard.js — Guided-flow steps 2 and 3: the preview batch watcher, the
// confirmation form, execution with per-job live status and the outcome card.
// Both watchers (batch and per-job) run on watch factory instances; the
// factory owns their poll timers, SSE controllers and promise settles.
import {
  req,
  clearNode,
  formatBytes,
  subscribeBatchEvents,
  subscribeEvents,
} from "./api.js";
import { T } from "./i18n.js";
import { previewFreedText, previewTotalText } from "./previewText.js";
import { jobOutcomeView } from "./runOutcome.js";
import {
  MULTI_SELECT_REQUIRED_TARGETS,
  buildWizardBar,
  dedupeConfirmations,
  focusStepCard,
  jobStatusClass,
  jobStatusLabel,
  parseDigest,
  skippedCategoryClass,
  skippedCategoryLabel,
} from "./flow.js";
import { buildCopyCommandRow, buildTable, el, errorText, skipReasonCell } from "./dom.js";
import { createWatch } from "./watch.js";
import { setActivityDigest, setActivityIdle } from "./activity.js";
import { frozenMode, lastScanData, setLatestScanDigest, setScanRefreshPending } from "./appState.js";
import {
  apfsThinDraft,
  batchRunning,
  confirmedWarningIds,
  createEmptySelectionState,
  currentStep,
  previewBusy,
  selectionState,
  setApfsThinDraft,
  setBatchRunning,
  setCurrentStep,
  setPreviewBusy,
  setSelectionState,
  setStep1Notice,
  targetItemsCache,
} from "./flowState.js";
import { ensureScanWatch, renderScanView } from "./scanView.js";
import { hasSubItemsOrThin, openTargetItemsDrawer, renderSelectionBar } from "./scanList.js";
import { renderHistory } from "./historyView.js";

const previewWatch = createWatch({ pollDelayMs: 1000 });
const jobWatch = createWatch({ pollDelayMs: 1000 });

let lastCandidates = [];
let previewErrors = [];
let previewFetchedAt = null;
let previewDigest = null;
let batchOutcome = [];

async function cancelPendingCandidates(candidates) {
  for (const c of candidates) {
    try {
      await req("POST", "/api/jobs/" + encodeURIComponent(c.jobId) + "/cancel");
    } catch (_e) {
      // Best-effort cleanup of unconfirmed previews.
    }
  }
}

export function stopPreviewWatch() {
  previewWatch.stop();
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
    const myToken = previewWatch.currentToken();
    const finish = (batch, err) => {
      if (settled) {
        return;
      }
      settled = true;
      previewWatch.clearSettle();
      previewWatch.stop();
      if (err) {
        reject(err);
      } else {
        resolve(batch);
      }
    };
    previewWatch.setSettle(() => finish(null, null));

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
      if (settled || myToken !== previewWatch.currentToken()) {
        return;
      }
      previewWatch.schedulePoll(pollBatchStatus);
    };

    const pollBatchStatus = async () => {
      if (settled || myToken !== previewWatch.currentToken()) {
        return;
      }
      try {
        const resp = await req("GET", "/api/batches/" + encodeURIComponent(batchId));
        if (settled || myToken !== previewWatch.currentToken()) {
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
        if (settled || myToken !== previewWatch.currentToken()) {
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
      if (settled || myToken !== previewWatch.currentToken()) {
        return;
      }
      previewWatch.abortEvents();
      void pollBatchStatus();
    };

    try {
      previewWatch.attach(
        subscribeBatchEvents(
          batchId,
          (kind, rawData) => {
            if (settled || myToken !== previewWatch.currentToken()) {
              return;
            }
            if (kind === "digest") {
              applyPreviewDigest(rawData);
            } else if (kind === "done") {
              sseDone = true;
              previewWatch.abortEvents();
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
        )
      );
    } catch (_e) {
      fallbackToPoll();
    }
  });
}

export async function startPreviewFlow() {
  if (previewBusy || batchRunning) {
    return;
  }
  if (selectionState.targets.size === 0 && selectionState.apps.size === 0) {
    return;
  }
  for (const name of selectionState.targets) {
    if (MULTI_SELECT_REQUIRED_TARGETS.has(name) && !hasSubItemsOrThin(name)) {
      setStep1Notice(T.itemsRequiredHint);
      openTargetItemsDrawer(name, { focus: true });
      renderSelectionBar();
      return;
    }
  }
  stopPreviewWatch();
  const prevCandidates = lastCandidates.slice();
  confirmedWarningIds.clear();
  setStep1Notice("");
  setPreviewBusy(true);
  setCurrentStep(2);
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
    setPreviewBusy(false);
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
      jobWatch.clearSettle();
      jobWatch.stop();
      resolve(outcome);
    };
    jobWatch.setSettle(() => finish("error"));

    const schedulePoll = () => {
      if (settled) {
        return;
      }
      jobWatch.schedulePoll(checkJobStatus);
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
          onFrame(T.jobSettled);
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
      jobWatch.abortEvents();
      void checkJobStatus();
    };

    try {
      jobWatch.attach(
        subscribeEvents(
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
            onFrame(kind === "done" ? T.jobSettled : formatJobLiveText(kind, data));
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
        )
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

export function renderStep2Card() {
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
    setCurrentStep(1);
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
      box.appendChild(el("strong", err.label + " ― " + err.errorSummary.message));
      if (err.errorSummary.advice) {
        box.appendChild(el("p", T.errorAdvicePrefix + err.errorSummary.advice, "muted"));
      }
      card.appendChild(box);
    } else {
      card.appendChild(el("p", err.label + " ― " + err.error, "error"));
    }
  }
  if (lastCandidates.length === 0) {
    if (previewErrors.length === 0) {
      card.appendChild(el("p", T.policyEmpty, "muted"));
    }
    return;
  }

  const totalText = previewTotalText(lastCandidates, T, formatBytes);
  card.appendChild(el("p", T.totalPreview + ": " + totalText, "muted"));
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
        " ― " +
        T.scannedSize +
        ": " +
        formatBytes(app.size_bytes) +
        " (" +
        T.previewNotEstimated +
        ")";
    } else {
      const parts = [];
      if (typeof c.preview.freed_bytes === "number") {
        parts.push(previewFreedText(c.preview.freed_bytes, T, formatBytes));
      }
      if (typeof c.preview.skipped === "number") {
        parts.push(T.jobSkipped + ": " + String(c.preview.skipped));
      }
      line = parts.length > 0 ? label + " ― " + parts.join(" / ") : label;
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
    setCurrentStep(1);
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
  setBatchRunning(true);
  batchOutcome = [];
  setCurrentStep(3);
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
        usesTrash: false,
        removal: "unknown",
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
    setSelectionState(createEmptySelectionState());
    setApfsThinDraft({ enabled: false, size: "1GB", urgency: 1 });
    targetItemsCache.clear();
  } finally {
    setBatchRunning(false);
  }

  if (document.getElementById("app-view").hidden) {
    return;
  }

  try {
    await req("POST", "/api/views/scan/refresh");
    if (document.getElementById("app-view").hidden) {
      return;
    }
    setScanRefreshPending(true);
    setLatestScanDigest(null);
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

export function renderStep3Card() {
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
    setCurrentStep(1);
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
    const view =
      entry.fetchFailed || (entry.status === "done" && typeof entry.freedBytes === "number")
        ? jobOutcomeView(
            {
              fetchFailed: entry.fetchFailed,
              usesTrash: entry.usesTrash,
              removal: entry.removal,
              failedCount: entry.skipped,
            },
            T
          )
        : null;
    if (view && view.badge) {
      left.appendChild(el("span", view.badge.label, view.badge.cls));
    } else if (entry.status === "done") {
      left.appendChild(el("span", jobStatusLabel("done"), jobStatusClass("done")));
    } else if (entry.status === "failed") {
      left.appendChild(el("span", jobStatusLabel("failed"), jobStatusClass("failed")));
    } else {
      left.appendChild(el("span", T.batchNotRun, "status status-skip"));
    }
    head.appendChild(left);

    const right = el("div", null, "row");
    if (view && view.showFreed) {
      right.appendChild(
        el("span", T.freed + ": " + formatBytes(entry.freedBytes), "num")
      );
    }
    if (view && view.method) {
      right.appendChild(el("span", view.method, "badge"));
    }
    if (view && view.failedText) {
      right.appendChild(el("span", view.failedText, "badge badge-warn"));
    } else if (!view && entry.skipped > 0) {
      const text = T.failedCountPrefix + String(entry.skipped) + T.failedCountSuffix;
      right.appendChild(el("span", text, "badge badge-warn"));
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
      outCard.appendChild(el("h4", T.failedDetailsTitle));
      const rows = entry.skippedDetails.map((d) => {
        const catTd = document.createElement("td");
        catTd.appendChild(
          el("span", skippedCategoryLabel(d.category), skippedCategoryClass(d.category))
        );
        const pathTd = document.createElement("td");
        pathTd.appendChild(el("code", d.path || ""));
        const reasonTd = skipReasonCell(d, T);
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
    setActivityDigest("clean", null, cand.label + " ― " + T.jobRunning);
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
      const usesTrash = Boolean(jobView && jobView.uses_trash);
      const removal = jobView ? jobView.removal : "unknown";
      const ok = kind === "done" && !errorSummary;
      entries.push({
        label: cand.label,
        target: cand.target,
        jobId: cand.jobId,
        status: ok ? "done" : "failed",
        freedBytes,
        skipped,
        usesTrash,
        removal,
        fetchFailed: Boolean(fetchError),
        skippedDetails,
        errorSummary,
        sudoCommands,
        fallbackError:
          fetchError || (ok ? null : errorSummary ? errorSummary.message : T.jobFailed),
      });
      if (!ok) {
        line.textContent =
          cand.label + " ― " + (fetchError ? T.resultUnavailable : T.batchFailed);
        return { entries, stoppedAt: cand };
      }
      const view = jobOutcomeView(
        { usesTrash, removal, failedCount: skipped, fetchFailed: Boolean(fetchError) },
        T
      );
      line.textContent = cand.label + " ― " + view.line;
    } catch (e) {
      line.textContent = cand.label + " ― " + T.batchFailed + " (" + errorText(e) + ")";
      entries.push({
        label: cand.label,
        target: cand.target,
        jobId: cand.jobId,
        status: "failed",
        freedBytes: 0,
        skipped: 0,
        usesTrash: false,
        removal: "unknown",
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

export function stopJobWatch() {
  jobWatch.stop();
}

export function renderWizardBar() {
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
      setCurrentStep(step);
      renderScanView({ focusStep: step > 1 });
    },
  });
  host.appendChild(bar);
}
