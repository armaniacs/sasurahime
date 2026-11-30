// Tab views and job/policy/config forms. DOM APIs only.
import { req, reqBlob, subscribeEvents, clearNode, formatBytes } from "./api.js";
import { renderTimeseries } from "./charts.js";
import { T } from "./i18n.js";

let gateSubmitHandler = null;
let pollTimer = null;
let eventCtrl = null;

export function bindGate(handler) {
  gateSubmitHandler = handler;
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

export function showGate(message) {
  const gate = document.getElementById("gate-view");
  const app = document.getElementById("app-view");
  gate.hidden = false;
  app.hidden = true;
  if (message) {
    document.getElementById("gate-message").textContent = message;
  }
}

export function showApp() {
  document.getElementById("gate-view").hidden = true;
  document.getElementById("app-view").hidden = false;
}

export function setFrozen(frozen) {
  // Also feeds the selection section's frozenMode (below): frozen rows must
  // not offer checkboxes, matching the server-side 409 guard (二重ガード).
  frozenMode = Boolean(frozen);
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

export function initTabs() {
  const buttons = document.querySelectorAll(".tab-button");
  buttons.forEach((btn) => {
    btn.addEventListener("click", () => selectTab(btn.getAttribute("data-tab")));
  });
  selectTab("scan");
}

function selectTab(name) {
  const buttons = document.querySelectorAll(".tab-button");
  buttons.forEach((btn) => {
    btn.setAttribute("aria-selected", String(btn.getAttribute("data-tab") === name));
  });
  const panels = document.querySelectorAll(".panel");
  panels.forEach((p) => {
    p.hidden = p.getAttribute("data-panel") !== name;
  });
}

export async function loadAll() {
  await renderScan();
  await renderTargets();
  await renderHistory();
  await renderDoctor();
  await renderExplore();
  await renderConfig();
}

// ---------- shared helpers ----------

function el(tag, text, cls) {
  const n = document.createElement(tag);
  if (cls) {
    n.setAttribute("class", cls);
  }
  if (text !== undefined && text !== null) {
    n.textContent = String(text);
  }
  return n;
}

function showError(container, err) {
  clearNode(container);
  const p = el("p", errorText(err), "error");
  container.appendChild(p);
}

function errorText(err) {
  if (!err) {
    return T.requestFailed;
  }
  if (err.code === "unauthorized" || err.code === "invalid_code") {
    return T.unauthorized;
  }
  if (err.code === "frozen") {
    return T.frozen;
  }
  if (err.code === "version_conflict" || err.code === "conflict") {
    return T.configConflict;
  }
  if (err.message) {
    return String(err.message);
  }
  return T.requestFailed;
}

function statusLabel(status) {
  const map = T.statusLabels || {};
  if (status === "ok") {
    return map.ok || "ok";
  }
  if (status === "skipped") {
    return map.skipped || "skipped";
  }
  if (status === "error") {
    return map.error || "error";
  }
  return String(status);
}

function statusClass(status) {
  if (status === "ok") {
    return "status status-ok";
  }
  if (status === "error") {
    return "status status-err";
  }
  return "status status-skip";
}

function buildTable(headers, rows) {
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

function tdText(text, cls) {
  return el("td", text, cls);
}

// ---------- scan tab ----------

async function renderScan() {
  const root = document.getElementById("scan-root");
  clearNode(root);
  const loading = el("p", T.loading, "muted");
  root.appendChild(loading);
  try {
    const data = await req("GET", "/api/views/scan");
    clearNode(root);
    renderStaleBadge(Boolean(data.stale));
    const targets = Array.isArray(data.targets) ? data.targets : [];
    const total = el("p", null);
    const strong = el("strong", T.totalReclaimable + ": " + formatBytes(data.total_reclaimable_bytes || 0));
    total.appendChild(strong);
    root.appendChild(total);
    if (typeof data.computed_at_secs === "number" && data.computed_at_secs > 0) {
      const at = new Date(data.computed_at_secs * 1000);
      root.appendChild(el("p", T.computedAt + ": " + at.toLocaleString(), "muted"));
    }
    if (targets.length === 0) {
      root.appendChild(el("p", T.scanEmpty, "muted"));
    } else {
      const rows = targets.map((t) => {
        const badge = el("span", statusLabel(t.status), statusClass(t.status));
        const sc = document.createElement("td");
        sc.appendChild(badge);
        const selectable = targetSelectable(t) && !frozenMode;
        const cbTd = tdCheckbox(
          selectionState.targets.has(t.name),
          !selectable,
          selectable ? null : frozenMode ? T.frozen : T.notSelectable + statusLabel(t.status) + ")",
          (checked) => onTargetChecked(t.name, checked)
        );
        return [
          cbTd,
          tdText(t.name),
          tdText(formatBytes(t.size_bytes), "num"),
          sc,
          tdText(t.risk),
        ];
      });
      root.appendChild(
        buildTable([T.selectHeader, T.name, T.size, T.status, T.risk], rows)
      );
    }
    const btn = el("button", T.refresh);
    btn.setAttribute("type", "button");
    btn.addEventListener("click", async () => {
      btn.disabled = true;
      try {
        await req("POST", "/api/views/scan/refresh");
        root.appendChild(el("p", T.refreshing, "muted"));
        pollScanUntilFresh(root);
      } catch (e) {
        root.appendChild(el("p", errorText(e), "error"));
        btn.disabled = false;
      }
    });
    root.appendChild(btn);
    renderAnalysis(root, data);
    renderSelectionBar(root);
    renderCandidatesCard(root);
    renderBatchOutcome(root);
    renderExports(root);
    renderJobs(root);
    renderPolicyPreview(root);
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

function renderStaleBadge(stale) {
  const badge = document.getElementById("stale-badge");
  clearNode(badge);
  if (stale) {
    badge.textContent = T.stale;
    badge.classList.remove("badge-hidden");
    badge.classList.remove("badge-ok");
  } else {
    badge.textContent = T.fresh;
    badge.classList.remove("badge-hidden");
    badge.classList.add("badge-ok");
  }
}

function pollScanUntilFresh(root) {
  const attempt = async () => {
    try {
      const data = await req("GET", "/api/views/scan");
      if (!data.stale) {
        await renderScan();
        return;
      }
      renderStaleBadge(true);
      pollTimer = window.setTimeout(attempt, 2000);
    } catch (e) {
      root.appendChild(el("p", errorText(e), "error"));
    }
  };
  if (pollTimer) {
    window.clearTimeout(pollTimer);
  }
  pollTimer = window.setTimeout(attempt, 2000);
}

// ---------- selection (checkboxes + bar) ----------
// Selection lives in module state: renderScan's clearNode would otherwise
// drop it on every refresh (dig 項目 17).

let selectionState = { targets: new Set(), apps: new Set() };
// app.js / gate 側から frozen を伝える入口。frozen ではサーバが 409 を返す
// 既存ガードと合わせて UI も無効化する (二重ガード)。
let frozenMode = false;

function tdCheckbox(checked, disabled, title, onChange) {
  const td = document.createElement("td");
  const cb = document.createElement("input");
  cb.setAttribute("type", "checkbox");
  cb.checked = checked;
  cb.disabled = disabled;
  if (title) {
    cb.setAttribute("title", title);
  }
  cb.addEventListener("change", () => onChange(cb.checked));
  td.appendChild(cb);
  return td;
}

function targetSelectable(t) {
  return t.status === "pruneable";
}

function onTargetChecked(name, checked) {
  if (checked) {
    // 排他ルール: アプリ選択があれば解除してからターゲットを選ぶ。
    selectionState.apps.clear();
    selectionState.targets.add(name);
  } else {
    selectionState.targets.delete(name);
  }
  renderScan();
}

function onAppChecked(name, checked) {
  if (checked) {
    // 排他ルール: hints 行 (トップ5一括) の選択を解除してからアプリを選ぶ。
    selectionState.targets.delete("hints");
    selectionState.apps.add(name);
  } else {
    selectionState.apps.delete(name);
  }
  renderScan();
}

function selectionSize() {
  const data = lastScanData || {};
  const targets = Array.isArray(data.targets) ? data.targets : [];
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  let total = 0;
  for (const name of selectionState.targets) {
    const t = targets.find((x) => x.name === name);
    total += t && typeof t.size_bytes === "number" ? t.size_bytes : 0;
  }
  for (const name of selectionState.apps) {
    const a = apps.find((x) => x.name === name);
    total += a && typeof a.size_bytes === "number" ? a.size_bytes : 0;
  }
  return total;
}

function renderSelectionBar(root) {
  const count = selectionState.targets.size + selectionState.apps.size;
  const bar = el("div", null, "card");
  bar.appendChild(
    el("p", T.selectedCount + ": " + count + " / " + formatBytes(selectionSize()))
  );
  if (count > 0) {
    const row = el("div", null, "row");
    const previewBtn = el("button", T.previewSelected, "primary");
    previewBtn.setAttribute("type", "button");
    previewBtn.addEventListener("click", async () => {
      previewBtn.disabled = true;
      lastCandidates = await createSelectionPreviews(root);
      renderScan();
    });
    row.appendChild(previewBtn);
    bar.appendChild(row);
  }
  const allRow = el("div", null, "row");
  const allBtn = el("button", T.selectAll);
  allBtn.setAttribute("type", "button");
  allBtn.addEventListener("click", () => {
    const data = lastScanData || {};
    const targets = Array.isArray(data.targets) ? data.targets : [];
    selectionState = { targets: new Set(), apps: new Set() };
    for (const t of targets) {
      if (targetSelectable(t) && !frozenMode) {
        selectionState.targets.add(t.name);
      }
    }
    renderScan();
  });
  const clearBtn = el("button", T.clearAll);
  clearBtn.setAttribute("type", "button");
  clearBtn.addEventListener("click", () => {
    selectionState = { targets: new Set(), apps: new Set() };
    renderScan();
  });
  allRow.appendChild(allBtn);
  allRow.appendChild(clearBtn);
  bar.appendChild(allRow);
  root.insertBefore(bar, root.firstChild);
}

// ---------- candidates (preview -> batch confirm) ----------

let lastCandidates = [];
// プレビュー作成に失敗した候補のエラー行。候補カードの中に表示する (設計 §58)。
let previewErrors = [];
// プレビュー取得時刻。プレビュー実行ごとに 1 度だけ刻印する (設計 §37:
// 再描画のたびに時刻が進むと鮮度の目安にならないため)。
let previewFetchedAt = null;
// 前回バッチ確認の結果行。renderScan の再描画でも消えないようモジュールに持つ (設計 §57)。
let batchOutcome = [];

function watchJobUntilDone(jobId, onFrame) {
  return new Promise((resolve) => {
    let ctrl;
    try {
      ctrl = subscribeEvents(
        jobId,
        (kind, data) => {
          onFrame(String(kind) + ": " + String(data).slice(0, 500));
          if (kind === "done" || kind === "error") {
            try {
              ctrl.abort();
            } catch (_e) {
              // Ignore abort failures.
            }
            resolve(kind);
          }
        },
        () => {
          onFrame(T.requestFailed);
          resolve("error");
        }
      );
    } catch (_e) {
      resolve("error");
    }
  });
}

async function createSelectionPreviews(_root) {
  const created = [];
  // プレビュー失敗は候補ごとに独立: 1 つ失敗しても残りを作り続ける (設計 §5)。
  // 失敗行は root に直接出さず previewErrors に積み、候補カードの中に表示する
  // (設計 §58: renderScan の再描画で消えないようにするため)。
  previewErrors = [];
  batchOutcome = [];
  for (const name of selectionState.targets) {
    try {
      const r = await req("POST", "/api/jobs", { target: name, dry_run: true });
      created.push({ jobId: r.job_id, target: name, sub: null, label: name, preview: r.preview || {} });
    } catch (e) {
      previewErrors.push({ label: name, error: errorText(e) });
    }
  }
  for (const app of selectionState.apps) {
    try {
      const r = await req("POST", "/api/jobs", { target: "hints", sub: app, dry_run: true });
      created.push({ jobId: r.job_id, target: "hints", sub: app, label: app, preview: r.preview || {} });
    } catch (e) {
      previewErrors.push({ label: app, error: errorText(e) });
    }
  }
  previewFetchedAt = new Date().toLocaleString();
  return created;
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

function renderCandidatesCard(root) {
  if (lastCandidates.length === 0 && previewErrors.length === 0) {
    return;
  }
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.candidatesTitle));
  if (previewFetchedAt) {
    card.appendChild(el("p", T.previewAt + ": " + previewFetchedAt, "muted"));
  }
  for (const err of previewErrors) {
    card.appendChild(el("p", err.label + " — " + err.error, "error"));
  }
  if (lastCandidates.length === 0) {
    // すべてのプレビュー取得に失敗: エラー行だけを候補カードに見せる (設計 §58)。
    root.appendChild(card);
    return;
  }
  const total = lastCandidates.reduce(
    (sum, c) => sum + (typeof c.preview.freed_bytes === "number" ? c.preview.freed_bytes : 0),
    0
  );
  // KnownAppHintsCleaner は dry-run で常に freed_bytes = 0 を返す (CLI と同じ契約)。
  // サブ候補を含むバッチでは合計 0 B が誤解を招くため、注記を添える。
  const hasSub = lastCandidates.some((c) => c.sub);
  card.appendChild(
    el(
      "p",
      T.totalPreview +
        ": " +
        formatBytes(total) +
        (hasSub ? " (" + T.previewNotEstimated + ")" : ""),
      "muted"
    )
  );
  for (const line of batchSummaryLines(lastCandidates)) {
    card.appendChild(el("p", line, "muted"));
  }
  const apps =
    lastScanData && Array.isArray(lastScanData.hints_apps) ? lastScanData.hints_apps : [];
  const ul = document.createElement("ul");
  for (const c of lastCandidates) {
    const label = c.sub ? c.target + " / " + c.label : c.target;
    const app = c.sub ? apps.find((a) => a.name === c.sub) : null;
    let line;
    if (app && typeof app.size_bytes === "number") {
      // サブ候補のプレビュー値は常に 0 B なので、誤解を避けてスキャン値を出す。
      line =
        label +
        " — " +
        T.scannedSize +
        ": " +
        formatBytes(app.size_bytes) +
        " (" +
        T.previewNotEstimated +
        ")";
    } else {
      const parts = [];
      if (typeof c.preview.freed_bytes === "number") {
        parts.push(T.freed + ": " + formatBytes(c.preview.freed_bytes));
      }
      if (typeof c.preview.skipped === "number") {
        parts.push(T.jobSkipped + ": " + String(c.preview.skipped));
      }
      line = parts.length > 0 ? label + " — " + parts.join(" / ") : label;
    }
    ul.appendChild(el("li", line));
  }
  card.appendChild(ul);
  const confirmBtn = el("button", T.batchConfirm, "primary");
  confirmBtn.setAttribute("type", "button");
  const statusBox = el("div", null);
  confirmBtn.addEventListener("click", async () => {
    confirmBtn.disabled = true;
    const result = await runBatchConfirm(lastCandidates, statusBox);
    const rest = lastCandidates.filter(
      (c) => !result.ran.includes(c) && c !== result.stoppedAt
    );
    for (const c of rest) {
      statusBox.appendChild(el("p", c.label + " — " + T.batchNotRun, "muted"));
    }
    // 結果行はこの後の renderScan で壊れるため batchOutcome に写し、
    // 再描画後も「成功 / 失敗 / 未実行」の一覧を表示し続ける (設計 §57)。
    const outcome = [];
    for (const c of result.ran) {
      outcome.push(c.label + " — " + T.batchDone);
    }
    if (result.stoppedAt) {
      outcome.push(result.stoppedAt.label + " — " + T.batchFailed);
    }
    for (const c of rest) {
      outcome.push(c.label + " — " + T.batchNotRun);
    }
    batchOutcome = outcome;
    lastCandidates = [];
    previewFetchedAt = null;
    previewErrors = [];
    try {
      await req("POST", "/api/views/scan/refresh");
    } catch (_e) {
      // refresh は最善努力。失敗しても候補の結果表示は済んでいる。
    }
    renderScan();
  });
  card.appendChild(confirmBtn);
  card.appendChild(statusBox);
  root.appendChild(card);
}

// バッチ確認の結果 (成功 / 失敗 / 未実行)。refresh 後の再描画でも消えないよう
// モジュール状態から描く (設計 §57)。次のプレビュー作成でクリアされる。
function renderBatchOutcome(root) {
  if (batchOutcome.length === 0) {
    return;
  }
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.jobResult));
  const ul = document.createElement("ul");
  for (const line of batchOutcome) {
    ul.appendChild(el("li", line));
  }
  card.appendChild(ul);
  root.appendChild(card);
}

async function runBatchConfirm(candidates, statusBox) {
  const ran = [];
  for (const cand of candidates) {
    const line = el("p", cand.label + " ...");
    statusBox.appendChild(line);
    try {
      await req("POST", "/api/jobs/" + encodeURIComponent(cand.jobId) + "/confirm");
      const kind = await watchJobUntilDone(cand.jobId, (frame) => {
        line.textContent = cand.label + " " + frame;
      });
      if (kind !== "done") {
        line.textContent = cand.label + " — " + T.batchFailed;
        return { stoppedAt: cand, ran };
      }
      line.textContent = cand.label + " — " + T.batchDone;
      ran.push(cand);
    } catch (e) {
      line.textContent = cand.label + " — " + T.batchFailed + " (" + errorText(e) + ")";
      return { stoppedAt: cand, ran };
    }
  }
  return { stoppedAt: null, ran };
}

// ---------- analysis (notes + hint apps) ----------

let expandedHints = false;
let lastScanData = null;

function renderAnalysis(root, data) {
  lastScanData = data;
  const advisories = Array.isArray(data.advisories) ? data.advisories : [];
  const notes = Array.isArray(data.notes) ? data.notes : [];
  if (advisories.length > 0 || notes.length > 0) {
    const card = el("div", null, "card");
    card.appendChild(el("h3", T.notesTitle));
    const ul = document.createElement("ul");
    for (const a of advisories) {
      ul.appendChild(el("li", (a.target || "") + ": " + (a.note || ""), "muted"));
    }
    for (const n of notes) {
      ul.appendChild(el("li", n, "muted"));
    }
    card.appendChild(ul);
    root.appendChild(card);
  }
  renderHintAppsCard(root, data);
}

function renderHintAppsCard(root, data) {
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  if (apps.length === 0) {
    return;
  }
  const card = el("div", null, "card");
  const head = el("div", null, "row");
  const toggle = el("button", expandedHints ? "▾ " + T.hintAppsTitle : "▸ " + T.hintAppsTitle);
  toggle.setAttribute("type", "button");
  toggle.addEventListener("click", () => {
    expandedHints = !expandedHints;
    renderScan();
  });
  head.appendChild(toggle);
  card.appendChild(head);
  card.appendChild(el("p", T.hintsOverlapNote, "muted"));
  if (expandedHints) {
    const rows = apps.map((a) => {
      const cbTd = tdCheckbox(
        selectionState.apps.has(a.name),
        frozenMode,
        frozenMode ? T.frozen : T.appSelectable,
        (checked) => onAppChecked(a.name, checked)
      );
      const runningTd = document.createElement("td");
      if (a.running) {
        runningTd.appendChild(el("span", T.runningBadge, "badge badge-warn"));
      }
      return [
        cbTd,
        tdText(a.name),
        tdText(formatBytes(a.size_bytes), "num"),
        runningTd,
        commandCell(a),
      ];
    });
    card.appendChild(
      buildTable([T.selectHeader, T.name, T.size, T.runningHeader, T.commandsHeader], rows)
    );
  }
  root.appendChild(card);
}

function commandCell(app) {
  const td = document.createElement("td");
  const commands = Array.isArray(app.commands) ? app.commands : [];
  for (const cmd of commands) {
    const row = el("div", null, "row");
    const code = el("code", cmd);
    row.appendChild(code);
    const btn = el("button", T.copy);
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
    td.appendChild(row);
  }
  return td;
}

// Clipboard write with a text-selection fallback for denied permission.
async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (_e) {
    return false;
  }
}

function selectNodeText(node) {
  const range = document.createRange();
  range.selectNodeContents(node);
  const sel = window.getSelection();
  sel.removeAllRanges();
  sel.addRange(range);
}

// ---------- exports ----------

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

// ---------- jobs ----------

function renderJobs(root) {
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.jobsTitle));
  const form = document.createElement("form");
  const row = el("div", null, "row");
  const field = el("div", null, "field");
  field.appendChild(el("label", T.jobTarget));
  const select = document.createElement("select");
  form.appendChild(row);
  row.appendChild(field);
  field.appendChild(select);
  const startBtn = el("button", T.jobStart, "primary");
  startBtn.setAttribute("type", "submit");
  row.appendChild(startBtn);
  const previewBox = el("div", null);
  const liveBox = el("div", null);
  card.appendChild(form);
  card.appendChild(previewBox);
  card.appendChild(liveBox);
  root.appendChild(card);

  req("GET", "/api/views/targets")
    .then((data) => {
      const list = Array.isArray(data.targets) ? data.targets : [];
      clearNode(select);
      for (const t of list) {
        const opt = document.createElement("option");
        opt.setAttribute("value", t.name);
        opt.textContent = t.name;
        select.appendChild(opt);
      }
      if (list.length === 0) {
        startBtn.disabled = true;
      }
    })
    .catch((e) => {
      previewBox.appendChild(el("p", errorText(e), "error"));
    });

  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    clearNode(previewBox);
    clearNode(liveBox);
    stopJobWatch();
    const target = select.value;
    if (!target) {
      return;
    }
    startBtn.disabled = true;
    try {
      const created = await req("POST", "/api/jobs", { target, dry_run: true });
      renderJobPreview(previewBox, liveBox, created);
    } catch (e) {
      previewBox.appendChild(el("p", errorText(e), "error"));
    } finally {
      startBtn.disabled = false;
    }
  });
}

function renderJobPreview(box, liveBox, created) {
  const jobId = created.job_id;
  const preview = created.preview || {};
  box.appendChild(el("h4", T.jobPreview));
  const lines = [];
  if (typeof preview.freed_bytes === "number") {
    lines.push(T.freed + ": " + formatBytes(preview.freed_bytes));
  }
  if (typeof preview.skipped === "number") {
    lines.push(T.jobSkipped + ": " + String(preview.skipped));
  }
  if (lines.length === 0) {
    box.appendChild(el("p", T.policyEmpty, "muted"));
  } else {
    const ul = document.createElement("ul");
    for (const line of lines) {
      ul.appendChild(el("li", line));
    }
    box.appendChild(ul);
  }
  const row = el("div", null, "row");
  const confirmBtn = el("button", T.jobConfirm, "primary");
  confirmBtn.setAttribute("type", "button");
  const cancelBtn = el("button", T.jobCancel, "danger");
  cancelBtn.setAttribute("type", "button");
  row.appendChild(confirmBtn);
  row.appendChild(cancelBtn);
  box.appendChild(row);

  confirmBtn.addEventListener("click", async () => {
    confirmBtn.disabled = true;
    try {
      await req("POST", "/api/jobs/" + encodeURIComponent(jobId) + "/confirm");
      watchJob(liveBox, jobId);
    } catch (e) {
      liveBox.appendChild(el("p", errorText(e), "error"));
      confirmBtn.disabled = false;
    }
  });
  cancelBtn.addEventListener("click", async () => {
    try {
      await req("POST", "/api/jobs/" + encodeURIComponent(jobId) + "/cancel");
      stopJobWatch();
      liveBox.appendChild(el("p", T.jobCancel, "muted"));
    } catch (e) {
      liveBox.appendChild(el("p", errorText(e), "error"));
    }
  });
}

function stopJobWatch() {
  if (pollTimer) {
    window.clearTimeout(pollTimer);
    pollTimer = null;
  }
  if (eventCtrl) {
    try {
      eventCtrl.abort();
    } catch (_e) {
      // Ignore abort failures.
    }
    eventCtrl = null;
  }
}

function watchJob(box, jobId) {
  clearNode(box);
  box.appendChild(el("h4", T.jobLive));
  const list = document.createElement("ul");
  box.appendChild(list);
  const push = (text) => {
    list.appendChild(el("li", text));
  };
  try {
    eventCtrl = subscribeEvents(
      jobId,
      (kind, data) => {
        push(String(kind) + ": " + String(data).slice(0, 500));
        if (kind === "done" || kind === "error") {
          stopJobWatch();
          fetchJobOnce(box, jobId);
        }
      },
      () => {
        push(T.requestFailed);
      }
    );
  } catch (_e) {
    // Event stream is best effort; polling still runs.
  }
  const poll = async () => {
    try {
      const data = await req("GET", "/api/jobs/" + encodeURIComponent(jobId));
      const job = data.job || {};
      if (job.state === "done" || job.state === "failed" || job.finished) {
        stopJobWatch();
        renderJobResult(box, job);
        return;
      }
      pollTimer = window.setTimeout(poll, 2000);
    } catch (e) {
      box.appendChild(el("p", errorText(e), "error"));
    }
  };
  pollTimer = window.setTimeout(poll, 2000);
}

async function fetchJobOnce(box, jobId) {
  try {
    const data = await req("GET", "/api/jobs/" + encodeURIComponent(jobId));
    renderJobResult(box, data.job || {});
  } catch (e) {
    box.appendChild(el("p", errorText(e), "error"));
  }
}

function renderJobResult(box, job) {
  box.appendChild(el("h4", T.jobResult));
  if (job.error) {
    box.appendChild(el("p", T.jobFailed + " " + String(job.error), "error"));
    return;
  }
  const ul = document.createElement("ul");
  if (typeof job.freed_bytes === "number") {
    ul.appendChild(el("li", T.freed + ": " + formatBytes(job.freed_bytes)));
  }
  if (job.state) {
    ul.appendChild(el("li", T.status + ": " + statusLabel(job.state)));
  }
  if (ul.childNodes.length === 0) {
    ul.appendChild(el("li", T.fresh));
  }
  box.appendChild(ul);
}

// ---------- policy preview ----------

function renderPolicyPreview(root) {
  const card = el("div", null, "card");
  card.appendChild(el("h3", T.policyTitle));
  const form = document.createElement("form");
  const row = el("div", null, "row");
  const f1 = el("div", null, "field");
  f1.appendChild(el("label", T.policyOlderThanDays));
  const older = document.createElement("input");
  older.setAttribute("type", "number");
  older.setAttribute("min", "0");
  older.setAttribute("placeholder", "30");
  f1.appendChild(older);
  const f2 = el("div", null, "field");
  f2.appendChild(el("label", T.policyLargerThanMb));
  const larger = document.createElement("input");
  larger.setAttribute("type", "number");
  larger.setAttribute("min", "0");
  larger.setAttribute("placeholder", "100");
  f2.appendChild(larger);
  const f3 = el("div", null, "field");
  f3.appendChild(el("label", T.policyIncludeManual));
  const manual = document.createElement("input");
  manual.setAttribute("type", "checkbox");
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

// ---------- targets tab ----------

async function renderTargets() {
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

// ---------- history tab ----------

async function renderHistory() {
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
        T.totalFreed + ": " + formatBytes(data.total_freed || 0) + " / " + T.runCount + ": " + String(data.run_count || 0)
      )
    );
    root.appendChild(totals);
    const chartBox = document.createElement("div");
    root.appendChild(chartBox);
    renderTimeseries(chartBox, Array.isArray(data.timeseries) ? data.timeseries : []);
    const entries = Array.isArray(data.entries) ? data.entries : [];
    if (entries.length === 0) {
      root.appendChild(el("p", T.historyEmpty, "muted"));
      return;
    }
    const rows = entries.map((en) => {
      const when = en.finished_at_secs ? new Date(en.finished_at_secs * 1000).toLocaleString() : "";
      return [tdText(en.target || ""), tdText(formatBytes(en.freed_bytes), "num"), tdText(when)];
    });
    root.appendChild(buildTable([T.name, T.freed, T.day], rows));
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

// ---------- doctor tab ----------

async function renderDoctor() {
  const root = document.getElementById("doctor-root");
  clearNode(root);
  root.appendChild(el("p", T.loading, "muted"));
  try {
    const data = await req("GET", "/api/views/doctor");
    clearNode(root);
    const list = Array.isArray(data.denied_paths) ? data.denied_paths : [];
    if (list.length === 0) {
      root.appendChild(el("p", T.doctorEmpty, "muted"));
      return;
    }
    const rows = list.map((p) => [tdText(String(p))]);
    root.appendChild(buildTable([T.deniedPath], rows));
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

// ---------- explore tab ----------

async function renderExplore() {
  const root = document.getElementById("explore-root");
  clearNode(root);
  root.appendChild(el("p", T.loading, "muted"));
  try {
    const data = await req("GET", "/api/views/explore-map");
    clearNode(root);
    const list = Array.isArray(data.patterns) ? data.patterns : [];
    if (list.length === 0) {
      root.appendChild(el("p", T.exploreEmpty, "muted"));
      return;
    }
    const rows = list.map((p) => [tdText(p.path_pattern), tdText(p.clean_target)]);
    root.appendChild(buildTable([T.pathPattern, T.cleanTarget], rows));
  } catch (e) {
    clearNode(root);
    showError(root, e);
  }
}

// ---------- config tab ----------

async function renderConfig() {
  const root = document.getElementById("config-root");
  clearNode(root);
  root.appendChild(el("p", T.loading, "muted"));
  try {
    const data = await req("GET", "/api/views/config");
    clearNode(root);
    renderConfigExcerpt(root, data);
    renderConfigForm(root, data);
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
  logs.value = data.logs_keep_days === null || data.logs_keep_days === undefined ? "" : String(data.logs_keep_days);
  logsField.appendChild(logs);

  const olderField = el("div", null, "field");
  olderField.appendChild(el("label", T.policyOlderThanDays));
  const older = document.createElement("input");
  older.setAttribute("type", "number");
  older.setAttribute("min", "0");
  older.value = policy.older_than_days === null || policy.older_than_days === undefined ? "" : String(policy.older_than_days);
  olderField.appendChild(older);

  const largerField = el("div", null, "field");
  largerField.appendChild(el("label", T.policyLargerThanMb));
  const larger = document.createElement("input");
  larger.setAttribute("type", "number");
  larger.setAttribute("min", "0");
  larger.value = policy.larger_than_mb === null || policy.larger_than_mb === undefined ? "" : String(policy.larger_than_mb);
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
