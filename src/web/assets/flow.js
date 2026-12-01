// Guided 3-step scan flow helpers: status/risk badges, filtering, wizard bar, digest parsing, PBI 03 helpers.
import { T } from "./i18n.js";

// ---------- serving browser (self-cache skip) ----------
let servingBrowserFamily = "unknown";

const FAMILY_BY_APP_NAME = {
  "Brave Browser": "brave",
  "Google Chrome": "chrome",
  "Microsoft Edge": "edge",
};

const FAMILY_BY_PATH_SUFFIX = [
  ["brave", "BraveSoftware"],
  ["chrome", "Google/Chrome"],
  ["edge", "Microsoft Edge"],
];

export function setServingBrowser(family) {
  servingBrowserFamily = typeof family === "string" ? family : "unknown";
}

export function getServingBrowser() {
  return servingBrowserFamily;
}

export function isServingFamilyAppName(name) {
  return Boolean(name) && FAMILY_BY_APP_NAME[name] === servingBrowserFamily;
}

export function isServingFamilyPath(id) {
  return FAMILY_BY_PATH_SUFFIX.some(
    ([family, suffix]) => family === servingBrowserFamily && String(id).includes(suffix)
  );
}

export const SELECTABLE_ITEM_TARGETS = new Set([
  "library-caches",
  "library-logs",
  "app-support",
  "orphan-containers",
  "ios-backup",
  "ollama",
  "apfs-snapshot",
  "xcode",
  "hints",
]);

export const MULTI_SELECT_REQUIRED_TARGETS = new Set([
  "library-caches",
  "library-logs",
  "app-support",
  "orphan-containers",
  "ios-backup",
  "ollama",
  "apfs-snapshot",
]);

const SCAN_STATUS_MAP = {
  pruneable: { label: "削除可能", cls: "status status-ok status-pruneable" },
  clean: { label: "クリーン", cls: "status status-clean" },
  "not found": { label: "未導入", cls: "status status-muted" },
  unavailable: { label: "権限不足", cls: "status status-warn" },
  unknown: { label: "サイズ非計測", cls: "status status-info" },
};

const JOB_STATUS_MAP = {
  ok: { label: "取得済み", cls: "status status-ok" },
  skipped: { label: "除外", cls: "status status-skip" },
  error: { label: "失敗", cls: "status status-err" },
  failed: { label: "失敗", cls: "status status-err" },
  done: { label: "完了", cls: "status status-ok" },
  running: { label: "実行中", cls: "status status-warn" },
  preview: { label: "試算済み", cls: "status status-info" },
  cancelled: { label: "取り消し", cls: "status status-skip" },
};

const RISK_MAP = {
  Safe: { label: "安全", cls: "risk-badge risk-safe" },
  Moderate: { label: "中程度", cls: "risk-badge risk-moderate" },
  Risky: { label: "要注意", cls: "risk-badge risk-risky" },
  Manual: { label: "手動確認", cls: "risk-badge risk-manual" },
};

export function scanStatusLabel(status) {
  const key = String(status || "");
  if (Object.prototype.hasOwnProperty.call(SCAN_STATUS_MAP, key)) {
    return SCAN_STATUS_MAP[key].label;
  }
  return jobStatusLabel(key);
}

export function scanStatusClass(status) {
  const key = String(status || "");
  if (Object.prototype.hasOwnProperty.call(SCAN_STATUS_MAP, key)) {
    return SCAN_STATUS_MAP[key].cls;
  }
  return jobStatusClass(key);
}

export function jobStatusLabel(status) {
  const key = String(status || "");
  if (Object.prototype.hasOwnProperty.call(JOB_STATUS_MAP, key)) {
    return JOB_STATUS_MAP[key].label;
  }
  return key;
}

export function jobStatusClass(status) {
  const key = String(status || "");
  if (Object.prototype.hasOwnProperty.call(JOB_STATUS_MAP, key)) {
    return JOB_STATUS_MAP[key].cls;
  }
  return "status status-skip";
}

export function riskLabel(risk) {
  const key = String(risk || "");
  if (Object.prototype.hasOwnProperty.call(RISK_MAP, key)) {
    return RISK_MAP[key].label;
  }
  return key || "-";
}

export function riskClass(risk) {
  const key = String(risk || "");
  if (Object.prototype.hasOwnProperty.call(RISK_MAP, key)) {
    return RISK_MAP[key].cls;
  }
  return "risk-badge";
}

export function skippedCategoryLabel(category) {
  switch (String(category || "")) {
    case "permission_denied":
      return T.skipCategoryPermission;
    case "busy":
      return T.skipCategoryBusy;
    case "trash_refused":
      return T.skipCategoryTrashRefused;
    default:
      return T.skipCategoryReason;
  }
}

export function skippedCategoryClass(category) {
  switch (String(category || "")) {
    case "permission_denied":
      return "status status-err";
    case "busy":
      return "status status-warn";
    case "trash_refused":
      return "status status-warn";
    default:
      return "status status-skip";
  }
}

export function dedupeConfirmations(candidates) {
  const list = Array.isArray(candidates) ? candidates : [];
  const seen = new Set();
  const out = [];
  for (const cand of list) {
    const reqs = Array.isArray(cand && cand.confirmationsRequired)
      ? cand.confirmationsRequired
      : Array.isArray(cand && cand.preview && cand.preview.confirmations_required)
      ? cand.preview.confirmations_required
      : [];
    for (const req of reqs) {
      if (!req || typeof req.id !== "string" || !req.id || seen.has(req.id)) {
        continue;
      }
      seen.add(req.id);
      out.push({
        id: req.id,
        target: String(req.target || (cand && cand.target) || ""),
        title: String(req.title || req.id),
        message: String(req.message || ""),
      });
    }
  }
  return out;
}

export function isValidApfsThinSize(raw) {
  const s = String(raw || "").trim().toUpperCase();
  const m = s.match(/^([0-9]+(?:\.[0-9]+)?)\s*(KB|MB|GB)$/);
  if (!m) {
    return false;
  }
  const v = Number(m[1]);
  if (!Number.isFinite(v) || v <= 0) {
    return false;
  }
  const mult = m[2] === "GB" ? 1e9 : m[2] === "MB" ? 1e6 : 1e3;
  return v * mult < 1e15;
}

export function activityPhaseLabel(phase) {
  switch (String(phase || "")) {
    case "scan":
      return T.activityPhaseScan;
    case "preview":
      return T.activityPhasePreview;
    case "clean":
      return T.activityPhaseClean;
    case "explore":
      return T.activityPhaseExplore;
    default:
      return T.activityIdle;
  }
}

export function parseDigest(raw) {
  let obj = raw;
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) {
      return null;
    }
    try {
      obj = JSON.parse(trimmed);
    } catch (_e) {
      return null;
    }
  }
  if (!obj || typeof obj !== "object" || Array.isArray(obj)) {
    return null;
  }
  if (
    typeof obj.summary !== "string" &&
    typeof obj.phase !== "string" &&
    typeof obj.completed !== "number"
  ) {
    return null;
  }
  const recentRaw = Array.isArray(obj.recent_items) ? obj.recent_items : [];
  const recent_items = recentRaw
    .map((item) => String(item || "").trim())
    .filter((item) => item.length > 0)
    .slice(0, 5);
  return {
    phase: typeof obj.phase === "string" ? obj.phase : "",
    current_target: typeof obj.current_target === "string" ? obj.current_target : "",
    completed:
      typeof obj.completed === "number" && Number.isFinite(obj.completed)
        ? Math.max(0, obj.completed)
        : 0,
    total:
      typeof obj.total === "number" && Number.isFinite(obj.total)
        ? Math.max(0, obj.total)
        : 0,
    bytes_so_far:
      typeof obj.bytes_so_far === "number" && Number.isFinite(obj.bytes_so_far)
        ? Math.max(0, obj.bytes_so_far)
        : 0,
    elapsed_secs:
      typeof obj.elapsed_secs === "number" && Number.isFinite(obj.elapsed_secs)
        ? Math.max(0, obj.elapsed_secs)
        : 0,
    summary: typeof obj.summary === "string" ? obj.summary : "",
    recent_items,
    seq:
      typeof obj.seq === "number" && Number.isFinite(obj.seq)
        ? obj.seq
        : 0,
  };
}

export function filterScanTargets(targets, filterState) {
  const list = Array.isArray(targets) ? targets : [];
  const onlyPruneable = Boolean(filterState && filterState.onlyPruneable);
  const query = String((filterState && filterState.query) || "")
    .trim()
    .toLowerCase();

  return list.filter((t) => {
    if (onlyPruneable && t.status !== "pruneable") {
      return false;
    }
    if (!query) {
      return true;
    }
    const name = String(t.name || "").toLowerCase();
    const st = scanStatusLabel(t.status).toLowerCase();
    const rk = riskLabel(t.risk).toLowerCase();
    return name.includes(query) || st.includes(query) || rk.includes(query);
  });
}

export function buildWizardBar(currentStep, options) {
  const opts = options || {};
  const hasCandidates = Boolean(opts.hasCandidates);
  const hasOutcome = Boolean(opts.hasOutcome);
  const onSelectStep = typeof opts.onSelectStep === "function" ? opts.onSelectStep : () => {};

  const nav = document.createElement("ol");
  nav.setAttribute("class", "wizard-bar");
  nav.setAttribute("aria-label", T.wizardLabel);

  const steps = [
    { num: 1, label: T.step1, enabled: currentStep !== 1 },
    { num: 2, label: T.step2, enabled: hasCandidates && currentStep !== 2 },
    { num: 3, label: T.step3, enabled: hasOutcome && currentStep !== 3 },
  ];

  for (const step of steps) {
    const li = document.createElement("li");
    const cls = ["wizard-step"];
    if (step.num === currentStep) {
      cls.push("step-active");
    } else if (step.num < currentStep) {
      cls.push("step-done");
    }
    li.setAttribute("class", cls.join(" "));
    li.setAttribute("data-step", String(step.num));
    if (step.num === currentStep) {
      li.setAttribute("aria-current", "step");
    }

    if (step.enabled) {
      const btn = document.createElement("button");
      btn.setAttribute("type", "button");
      btn.setAttribute("class", "wizard-step-btn");
      btn.textContent = step.label;
      btn.addEventListener("click", () => onSelectStep(step.num));
      li.appendChild(btn);
    } else {
      const span = document.createElement("span");
      span.setAttribute("class", "wizard-step-label");
      span.textContent = step.label;
      li.appendChild(span);
    }
    nav.appendChild(li);
  }
  return nav;
}

export function focusStepCard(node) {
  if (!node) {
    return;
  }
  node.setAttribute("tabindex", "-1");
  try {
    node.focus({ preventScroll: true });
  } catch (_e) {
    // Ignore focus errors in non-interactive DOM environments.
  }
  try {
    if (typeof node.scrollIntoView === "function") {
      node.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  } catch (_e) {
    // Ignore scrollIntoView errors.
  }
}
