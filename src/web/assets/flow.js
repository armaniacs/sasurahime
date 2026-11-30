// Guided 3-step scan flow helpers: status/risk badges, filtering, wizard bar.
import { T } from "./i18n.js";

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
