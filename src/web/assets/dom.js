// dom.js — Shared DOM builders and small utilities used by every view module.
import { clearNode } from "./api.js";
import { T } from "./i18n.js";

// A skipped entry's reason cell: the sentence, the advice when there is one,
// and the original error behind a disclosure.
export function skipReasonCell(entry, labels) {
  const td = document.createElement("td");
  td.appendChild(el("div", entry.reason || ""));
  if (entry.advice) {
    td.appendChild(el("div", labels.errorAdvicePrefix + entry.advice, "muted"));
  }
  if (entry.detail) {
    const details = document.createElement("details");
    details.appendChild(el("summary", labels.rawDetail));
    details.appendChild(el("div", entry.detail, "muted"));
    td.appendChild(details);
  }
  return td;
}

export function el(tag, text, cls) {
  const n = document.createElement(tag);
  if (cls) {
    n.setAttribute("class", cls);
  }
  if (text !== undefined && text !== null) {
    n.textContent = String(text);
  }
  return n;
}

export function showError(container, err) {
  clearNode(container);
  const p = el("p", errorText(err), "error");
  container.appendChild(p);
}

export function errorText(err) {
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

export function buildTable(headers, rows) {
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

export function buildScanTable(headers, entryRows) {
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

export function tdText(text, cls) {
  return el("td", text, cls);
}

export function buildCopyCommandRow(cmd, rowClass) {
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

export function tdCheckbox(checked, disabled, title, onChange, inputId) {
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

export async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (_e) {
    return false;
  }
}

export function selectNodeText(node) {
  const range = document.createRange();
  range.selectNodeContents(node);
  const sel = window.getSelection();
  sel.removeAllRanges();
  sel.addRange(range);
}
