// historyView.js — History tab: totals, timeseries chart, entry table and the
// export buttons (CSV / JSON / HTML snapshot).
import { req, reqBlob, clearNode, formatBytes } from "./api.js";
import { T } from "./i18n.js";
import { renderTimeseries } from "./charts.js";
import { buildTable, el, errorText, tdText, showError } from "./dom.js";

function renderExports(root) {
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.exportTitle));
  const row = el("div", null, "row");
  const specs = [
    ["/api/export/scan.csv", "scan.csv", T.exportCsv],
    ["/api/export/scan.json", "scan.json", T.exportJson],
    ["/api/export/snapshot.html", "snapshot.html", T.exportHtml],
  ];
  for (const [path, filename, label] of specs) {
    const b = el("button", label);
    b.setAttribute("type", "button");
    b.addEventListener("click", async () => {
      b.disabled = true;
      try {
        const res = await reqBlob(path);
        const blob = await res.blob();
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.setAttribute("href", url);
        a.setAttribute("download", filename);
        document.body.appendChild(a);
        a.click();
        a.remove();
        window.setTimeout(() => URL.revokeObjectURL(url), 5000);
      } catch (e) {
        card.appendChild(el("p", errorText(e), "error"));
      } finally {
        b.disabled = false;
      }
    });
    row.appendChild(b);
  }
  card.appendChild(row);
  root.appendChild(card);
}

export async function renderHistory() {
  const root = document.getElementById("history-root");
  clearNode(root);
  root.appendChild(el("p", T.loading, "muted"));
  try {
    const data = await req("GET", "/api/views/history");
    clearNode(root);
    const totals = el("p", null);
    totals.appendChild(
      el(
        "strong",
        T.totalFreed +
          ": " +
          formatBytes(data.total_freed || 0) +
          " / " +
          T.runCount +
          ": " +
          String(data.run_count || 0)
      )
    );
    root.appendChild(totals);
    const chartBox = document.createElement("div");
    root.appendChild(chartBox);
    renderTimeseries(chartBox, Array.isArray(data.timeseries) ? data.timeseries : []);
    const entries = Array.isArray(data.entries) ? data.entries : [];
    if (entries.length === 0) {
      root.appendChild(el("p", T.historyEmpty, "muted"));
    } else {
      const rows = entries.map((en) => {
        const when = en.timestamp
          ? String(en.timestamp)
          : en.finished_at_secs
          ? new Date(en.finished_at_secs * 1000).toLocaleString()
          : "";
        return [
          tdText(en.cleaner || en.target || ""),
          tdText(formatBytes(en.freed_bytes), "num"),
          tdText(when),
        ];
      });
      root.appendChild(buildTable([T.name, T.freed, T.day], rows));
    }
    renderExports(root);
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}
