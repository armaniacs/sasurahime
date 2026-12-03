// targetsView.js — Targets tab: the static list of supported cleanup targets.
import { req, clearNode } from "./api.js";
import { T } from "./i18n.js";
import { buildTable, el, tdText, showError } from "./dom.js";

export async function renderTargets() {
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
