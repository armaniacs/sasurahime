// configView.js — Config tab: the config excerpt, the edit form (with version
// conflict handling through the API) and the policy preview form + result.
import { req, clearNode, formatBytes } from "./api.js";
import { T } from "./i18n.js";
import { buildTable, el, errorText, tdText, showError } from "./dom.js";

export async function renderConfig() {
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
