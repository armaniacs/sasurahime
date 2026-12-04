// scanList.js — Step 1 of the guided scan flow: toolbar (refresh / filter /
// search), the target table with per-target item drawers, the selection bar
// and the analysis (advisories, notes, hint apps) card.
import { req, clearNode, formatBytes } from "./api.js";
import { T } from "./i18n.js";
import {
  MULTI_SELECT_REQUIRED_TARGETS,
  SELECTABLE_ITEM_TARGETS,
  filterScanTargets,
  focusStepCard,
  isServingFamilyAppName,
  isServingFamilyPath,
  isValidApfsThinSize,
  riskClass,
  riskLabel,
  scanStatusClass,
  scanStatusLabel,
} from "./flow.js";
import {
  buildCopyCommandRow,
  buildScanTable,
  buildTable,
  el,
  errorText,
  tdCheckbox,
  tdText,
} from "./dom.js";
import { setActivityDigest, setActivityIdle } from "./activity.js";
import {
  frozenMode,
  lastScanData,
  scanRefreshPending,
  setLatestScanDigest,
  setScanRefreshPending,
} from "./appState.js";
import {
  apfsThinDraft,
  batchRunning,
  createEmptySelectionState,
  previewBusy,
  scanFilter,
  selectionState,
  setSelectionState,
  setStep1Notice,
  step1Notice,
  targetItemsCache,
} from "./flowState.js";
import { ensureScanWatch, renderScanSummaryAndStatus, stopScanWatch } from "./scanView.js";
import { startPreviewFlow } from "./wizard.js";

let expandedItemTargets = new Set();
let expandedHints = false;

function apfsThinActive(targetName) {
  return targetName === "apfs-snapshot" && Boolean(selectionState.apfsThin);
}

function selectedItemCount(targetName) {
  const set = selectionState.targetItems.get(targetName);
  return set ? set.size : 0;
}

export function hasSubItemsOrThin(targetName) {
  return selectedItemCount(targetName) > 0 || apfsThinActive(targetName);
}

function hasReadySelection() {
  if (selectionState.apps.size > 0) {
    return true;
  }
  for (const name of selectionState.targets) {
    if (!MULTI_SELECT_REQUIRED_TARGETS.has(name) || hasSubItemsOrThin(name)) {
      return true;
    }
  }
  return false;
}

function targetDomKey(targetName) {
  return String(targetName).replace(/[^a-zA-Z0-9_-]/g, "_");
}

function renderTargetBadgeInto(host, targetName) {
  clearNode(host);
  const count = selectedItemCount(targetName);
  if (count > 0) {
    host.appendChild(
      el("span", String(count) + T.itemsSelectedSuffix, "badge badge-ok target-badge")
    );
  } else if (apfsThinActive(targetName)) {
    const thin = selectionState.apfsThin;
    host.appendChild(
      el(
        "span",
        T.apfsThinSelectedBadge + ": " + thin.size + " (u" + String(thin.urgency) + ")",
        "badge badge-ok target-badge"
      )
    );
  }
}

function syncTargetRowControls(targetName) {
  const key = targetDomKey(targetName);
  const cb = document.getElementById("target-cb-" + key);
  if (cb) {
    cb.checked = selectionState.targets.has(targetName);
  }
  const badgeHost = document.getElementById("target-badge-" + key);
  if (badgeHost) {
    renderTargetBadgeInto(badgeHost, targetName);
  }
  const noticeEl = document.getElementById("scan-step1-notice");
  if (noticeEl) {
    if (step1Notice) {
      noticeEl.hidden = false;
      noticeEl.textContent = step1Notice;
    } else {
      noticeEl.hidden = true;
      noticeEl.textContent = "";
    }
  }
}

async function fetchTargetItems(targetName) {
  targetItemsCache.set(targetName, { loading: true, items: [], error: null });
  renderScanTable();
  try {
    const data = await req(
      "GET",
      "/api/targets/" + encodeURIComponent(targetName) + "/items"
    );
    if (document.getElementById("app-view").hidden) {
      return;
    }
    const items = Array.isArray(data && data.items) ? data.items : [];
    targetItemsCache.set(targetName, { loading: false, items, error: null });
  } catch (e) {
    if (document.getElementById("app-view").hidden) {
      return;
    }
    targetItemsCache.set(targetName, {
      loading: false,
      items: [],
      error: errorText(e),
    });
  }
  renderScanTable();
  renderSelectionBar();
}

export function openTargetItemsDrawer(targetName, opts) {
  expandedItemTargets.add(targetName);
  const cached = targetItemsCache.get(targetName);
  if (!cached || (!cached.loading && cached.error)) {
    void fetchTargetItems(targetName);
  } else {
    renderScanTable();
  }
  if (opts && opts.focus) {
    const drawer = document.getElementById("item-drawer-" + targetDomKey(targetName));
    if (drawer) {
      focusStepCard(drawer);
    }
  }
}

function applyItemSelectionUpdate(targetName, nextSet) {
  const hadApps = selectionState.apps.size > 0;
  if (nextSet.size > 0) {
    selectionState.targetItems.set(targetName, nextSet);
    selectionState.apps.clear();
    selectionState.targets.add(targetName);
    if (targetName === "apfs-snapshot") {
      selectionState.apfsThin = null;
      apfsThinDraft.enabled = false;
    }
    setStep1Notice("");
  } else {
    selectionState.targetItems.delete(targetName);
    if (!apfsThinActive(targetName)) {
      selectionState.targets.delete(targetName);
    }
  }
  syncTargetRowControls(targetName);
  renderSelectionBar();
  if (hadApps || targetName === "hints") {
    renderAnalysis();
  }
}

function renderApfsModeSection(drawer, targetName) {
  const modeBox = el("div", null, "apfs-mode-box");
  const modeRow = el("div", null, "row");
  modeRow.appendChild(el("strong", T.apfsModeLabel + ":"));

  const indivBtn = el(
    "button",
    T.apfsModeIndividual,
    apfsThinDraft.enabled ? "btn-sm" : "btn-sm primary"
  );
  indivBtn.setAttribute("type", "button");
  indivBtn.disabled = previewBusy || batchRunning;
  indivBtn.addEventListener("click", () => {
    apfsThinDraft.enabled = false;
    if (selectionState.apfsThin) {
      selectionState.apfsThin = null;
      if (selectedItemCount(targetName) === 0) {
        selectionState.targets.delete(targetName);
      }
    }
    renderSelectionBar();
    renderScanTable();
  });

  const thinBtn = el(
    "button",
    T.apfsModeThin,
    apfsThinDraft.enabled ? "btn-sm primary" : "btn-sm"
  );
  thinBtn.setAttribute("type", "button");
  thinBtn.disabled = previewBusy || batchRunning;
  thinBtn.addEventListener("click", () => {
    apfsThinDraft.enabled = true;
    renderScanTable();
  });

  modeRow.appendChild(indivBtn);
  modeRow.appendChild(thinBtn);
  modeBox.appendChild(modeRow);

  if (apfsThinDraft.enabled) {
    const controls = el("div", null, "row");
    const sizeLabel = el("label", T.apfsThinSize);
    const sizeInput = document.createElement("input");
    sizeInput.setAttribute("type", "text");
    sizeInput.setAttribute("placeholder", "1GB");
    sizeInput.value = apfsThinDraft.size;
    sizeInput.disabled = frozenMode || previewBusy || batchRunning;

    const presets = el("div", null, "filter-group");
    for (const preset of ["1GB", "5GB", "10GB", "20GB"]) {
      const pBtn = el("button", preset, "btn-sm");
      pBtn.setAttribute("type", "button");
      pBtn.disabled = frozenMode || previewBusy || batchRunning;
      pBtn.addEventListener("click", () => {
        apfsThinDraft.size = preset;
        sizeInput.value = preset;
      });
      presets.appendChild(pBtn);
    }

    const urgLabel = el("label", T.apfsThinUrgency);
    const urgSelect = document.createElement("select");
    urgSelect.disabled = frozenMode || previewBusy || batchRunning;
    for (const u of [1, 2, 3, 4]) {
      const opt = el("option", String(u));
      opt.setAttribute("value", String(u));
      if (Number(apfsThinDraft.urgency) === u) {
        opt.selected = true;
      }
      urgSelect.appendChild(opt);
    }

    const errEl = el("p", "", "error");
    errEl.hidden = true;

    const applyBtn = el("button", T.apfsThinApply, "btn-sm primary");
    applyBtn.setAttribute("type", "button");
    applyBtn.disabled = frozenMode || previewBusy || batchRunning;

    sizeInput.addEventListener("input", () => {
      apfsThinDraft.size = sizeInput.value;
      errEl.hidden = true;
    });
    urgSelect.addEventListener("change", () => {
      apfsThinDraft.urgency = Number(urgSelect.value) || 1;
      if (selectionState.apfsThin && isValidApfsThinSize(apfsThinDraft.size)) {
        selectionState.apfsThin = {
          size: apfsThinDraft.size.trim(),
          urgency: apfsThinDraft.urgency,
        };
        syncTargetRowControls(targetName);
      }
    });
    applyBtn.addEventListener("click", () => {
      const raw = String(sizeInput.value || "").trim();
      if (!isValidApfsThinSize(raw)) {
        errEl.textContent = T.apfsThinInvalidSize;
        errEl.hidden = false;
        return;
      }
      errEl.hidden = true;
      const hadApps = selectionState.apps.size > 0;
      apfsThinDraft.size = raw;
      apfsThinDraft.urgency = Number(urgSelect.value) || 1;
      selectionState.apfsThin = {
        size: raw,
        urgency: apfsThinDraft.urgency,
      };
      selectionState.targetItems.delete(targetName);
      selectionState.targets.add(targetName);
      selectionState.apps.clear();
      setStep1Notice("");
      renderSelectionBar();
      renderScanTable();
      if (hadApps) {
        renderAnalysis();
      }
    });

    controls.appendChild(sizeLabel);
    controls.appendChild(sizeInput);
    controls.appendChild(presets);
    controls.appendChild(urgLabel);
    controls.appendChild(urgSelect);
    controls.appendChild(applyBtn);
    modeBox.appendChild(controls);
    modeBox.appendChild(el("p", T.apfsUrgency4Note, "warn-text"));
    modeBox.appendChild(errEl);
  }

  drawer.appendChild(modeBox);
}

function renderTargetItemsDrawer(targetName) {
  const drawer = el("div", null, "item-drawer");
  drawer.setAttribute("id", "item-drawer-" + targetDomKey(targetName));

  if (targetName === "apfs-snapshot") {
    renderApfsModeSection(drawer, targetName);
    if (apfsThinDraft.enabled) {
      return drawer;
    }
  }

  const cached = targetItemsCache.get(targetName);
  if (!cached || cached.loading) {
    drawer.appendChild(el("p", T.itemsLoading, "muted"));
    return drawer;
  }
  if (cached.error) {
    drawer.appendChild(el("p", cached.error, "error"));
    return drawer;
  }

  const items = Array.isArray(cached.items) ? cached.items : [];
  if (items.length === 0) {
    drawer.appendChild(el("p", T.itemsEmpty, "muted"));
    return drawer;
  }

  const head = el("div", null, "item-drawer-head");
  const quickBtns = el("div", null, "row");
  const itemCheckboxes = [];

  const selectAllBtn = el("button", T.selectAllItems, "btn-sm");
  selectAllBtn.setAttribute("type", "button");
  selectAllBtn.disabled = frozenMode || previewBusy || batchRunning;
  selectAllBtn.addEventListener("click", () => {
    const next = new Set();
    for (const entry of itemCheckboxes) {
      if (entry.cb.disabled) {
        continue;
      }
      entry.cb.checked = true;
      next.add(entry.id);
    }
    applyItemSelectionUpdate(targetName, next);
  });
  quickBtns.appendChild(selectAllBtn);

  if (items.some((item) => Boolean(item.default_selected))) {
    const recBtn = el("button", T.selectRecommendedItems, "btn-sm");
    recBtn.setAttribute("type", "button");
    recBtn.disabled = frozenMode || previewBusy || batchRunning;
    recBtn.addEventListener("click", () => {
      const disabledIds = new Set(itemCheckboxes.filter((e) => e.cb.disabled).map((e) => e.id));
      const next = new Set(
        items
          .filter((it) => Boolean(it.default_selected) && !disabledIds.has(it.id))
          .map((it) => it.id)
      );
      for (const entry of itemCheckboxes) {
        entry.cb.checked = next.has(entry.id);
      }
      applyItemSelectionUpdate(targetName, next);
    });
    quickBtns.appendChild(recBtn);
  }

  const clearBtn = el("button", T.clearTargetItems, "btn-sm");
  clearBtn.setAttribute("type", "button");
  clearBtn.disabled = frozenMode || previewBusy || batchRunning;
  clearBtn.addEventListener("click", () => {
    for (const entry of itemCheckboxes) {
      entry.cb.checked = false;
    }
    applyItemSelectionUpdate(targetName, new Set());
  });
  quickBtns.appendChild(clearBtn);

  head.appendChild(quickBtns);
  head.appendChild(el("span", T.itemsDefaultUnselectedNote, "muted"));
  drawer.appendChild(head);

  const selectedSet = selectionState.targetItems.get(targetName) || new Set();
  const subRows = items.map((item) => {
    const selfBrowser = isServingFamilyPath(item.id) || isServingFamilyAppName(item.id);
    const cbTd = document.createElement("td");
    const cb = document.createElement("input");
    cb.setAttribute("type", "checkbox");
    cb.checked = selectedSet.has(item.id);
    cb.disabled = frozenMode || previewBusy || batchRunning || selfBrowser;
    if (selfBrowser) {
      cb.setAttribute("title", T.servingBrowserSkip);
    } else if (frozenMode) {
      cb.setAttribute("title", T.frozen);
    }
    cb.addEventListener("change", () => {
      const current = new Set(selectionState.targetItems.get(targetName) || []);
      if (cb.checked) {
        current.add(item.id);
      } else {
        current.delete(item.id);
      }
      applyItemSelectionUpdate(targetName, current);
    });
    cbTd.appendChild(cb);
    itemCheckboxes.push({ id: item.id, cb });

    const labelTd = document.createElement("td");
    labelTd.appendChild(el("span", item.label || item.id));
    if (selfBrowser) {
      labelTd.appendChild(el("span", T.servingBrowserBadge, "badge"));
    }
    if (item.detail && item.detail !== item.label) {
      labelTd.appendChild(el("span", item.detail, "item-detail"));
    }

    const sizeTd = tdText(
      typeof item.size_bytes === "number" ? formatBytes(item.size_bytes) : "-",
      "num"
    );

    const warnTd = document.createElement("td");
    if (item.running) {
      warnTd.appendChild(el("span", T.runningBadge, "badge badge-warn"));
    }
    if (item.warning) {
      warnTd.appendChild(el("span", item.warning, "warn-text"));
    }

    return [cbTd, labelTd, sizeTd, warnTd];
  });

  const subTable = buildTable([T.selectHeader, T.name, T.size, T.status], subRows);
  subTable.setAttribute("class", "item-subtable");
  drawer.appendChild(subTable);
  return drawer;
}

export function renderScanTable() {
  const wrap = document.getElementById("scan-table-wrap");
  if (!wrap || !lastScanData) {
    return;
  }
  clearNode(wrap);
  const targets = Array.isArray(lastScanData.targets) ? lastScanData.targets : [];
  if (targets.length === 0) {
    if (!lastScanData.stale) {
      wrap.appendChild(el("p", T.scanEmpty, "muted"));
    }
    return;
  }

  const noticeEl = el("div", step1Notice || "", "scan-notice");
  noticeEl.setAttribute("id", "scan-step1-notice");
  noticeEl.setAttribute("role", "status");
  noticeEl.hidden = !step1Notice;
  wrap.appendChild(noticeEl);

  const filtered = filterScanTargets(targets, scanFilter);
  if (filtered.length === 0) {
    wrap.appendChild(el("p", T.filterEmpty, "muted"));
    return;
  }

  const entryRows = filtered.map((t) => {
    const key = targetDomKey(t.name);
    const statusBadge = el("span", scanStatusLabel(t.status), scanStatusClass(t.status));
    const sc = document.createElement("td");
    sc.appendChild(statusBadge);

    const riskBadge = el("span", riskLabel(t.risk), riskClass(t.risk));
    const rc = document.createElement("td");
    rc.appendChild(riskBadge);

    const selectable = targetSelectable(t) && !frozenMode;
    const disabledReason = frozenMode
      ? T.frozen
      : T.notSelectable + scanStatusLabel(t.status) + ")";
    const cbTd = tdCheckbox(
      selectionState.targets.has(t.name),
      !selectable || previewBusy || batchRunning,
      selectable ? null : disabledReason,
      (checked) => onTargetChecked(t.name, checked),
      "target-cb-" + key
    );

    const nameTd = document.createElement("td");
    nameTd.appendChild(el("span", t.name));
    const badgeHost = document.createElement("span");
    badgeHost.setAttribute("id", "target-badge-" + key);
    renderTargetBadgeInto(badgeHost, t.name);
    nameTd.appendChild(badgeHost);

    const actionTd = document.createElement("td");
    const actionRow = el("div", null, "row scan-action-row");

    const quickBtn = el("button", T.quickPreview, "btn-sm");
    quickBtn.setAttribute("type", "button");
    quickBtn.disabled = !selectable || previewBusy || batchRunning;
    if (!selectable) {
      quickBtn.setAttribute("title", disabledReason);
    }
    quickBtn.addEventListener("click", async () => {
      if (previewBusy || batchRunning) {
        return;
      }
      if (MULTI_SELECT_REQUIRED_TARGETS.has(t.name) && !hasSubItemsOrThin(t.name)) {
        setStep1Notice(T.itemsRequiredHint);
        openTargetItemsDrawer(t.name, { focus: true });
        return;
      }
      const preservedItems = selectionState.targetItems.get(t.name);
      const nextTargetItems = new Map();
      if (preservedItems && preservedItems.size > 0) {
        nextTargetItems.set(t.name, new Set(preservedItems));
      }
      const nextThin =
        t.name === "apfs-snapshot" && selectionState.apfsThin
          ? { ...selectionState.apfsThin }
          : null;
      setSelectionState({
        targets: new Set([t.name]),
        apps: new Set(),
        targetItems: nextTargetItems,
        apfsThin: nextThin,
      });
      setStep1Notice("");
      await startPreviewFlow();
    });
    actionRow.appendChild(quickBtn);

    const canExpand =
      SELECTABLE_ITEM_TARGETS.has(t.name) &&
      t.status !== "not found" &&
      t.status !== "unavailable";
    if (canExpand) {
      const isExpanded = expandedItemTargets.has(t.name);
      const expandBtn = el(
        "button",
        isExpanded ? "▾ " + T.collapseItems : "▸ " + T.expandItems,
        "btn-sm"
      );
      expandBtn.setAttribute("type", "button");
      expandBtn.setAttribute("aria-expanded", String(isExpanded));
      expandBtn.disabled = previewBusy || batchRunning;
      expandBtn.addEventListener("click", () => {
        if (expandedItemTargets.has(t.name)) {
          expandedItemTargets.delete(t.name);
          renderScanTable();
        } else {
          openTargetItemsDrawer(t.name);
        }
      });
      actionRow.appendChild(expandBtn);
    }

    actionTd.appendChild(actionRow);

    const drawerNode =
      canExpand && expandedItemTargets.has(t.name)
        ? renderTargetItemsDrawer(t.name)
        : null;

    return {
      cells: [
        cbTd,
        nameTd,
        tdText(formatBytes(t.size_bytes), "num"),
        sc,
        rc,
        actionTd,
      ],
      drawerNode,
    };
  });

  wrap.appendChild(
    buildScanTable(
      [T.selectHeader, T.name, T.size, T.status, T.risk, T.quickActionHeader],
      entryRows
    )
  );
}

export function buildScanToolbar() {
  const bar = el("div", null, "toolbar");
  bar.setAttribute("id", "scan-toolbar");

  const left = el("div", null, "row");
  const refreshBtn = el("button", T.refresh);
  refreshBtn.setAttribute("type", "button");
  refreshBtn.setAttribute("id", "scan-refresh-btn");
  refreshBtn.addEventListener("click", async () => {
    stopScanWatch();
    setLatestScanDigest(null);
    setScanRefreshPending(true);
    updateScanToolbarState();
    renderScanSummaryAndStatus();
    setActivityDigest("scan", null, T.refreshing);
    try {
      await req("POST", "/api/views/scan/refresh");
      if (document.getElementById("app-view").hidden) {
        return;
      }
      targetItemsCache.clear();
      ensureScanWatch();
    } catch (e) {
      if (document.getElementById("app-view").hidden) {
        return;
      }
      setScanRefreshPending(false);
      updateScanToolbarState();
      renderScanSummaryAndStatus(errorText(e));
      setActivityIdle();
    }
  });
  left.appendChild(refreshBtn);

  const filterGroup = el("div", null, "filter-group");
  filterGroup.setAttribute("role", "group");
  filterGroup.setAttribute("aria-label", T.status);

  const allBtn = el("button", T.filterAll);
  allBtn.setAttribute("type", "button");
  allBtn.setAttribute("id", "scan-filter-all");
  allBtn.addEventListener("click", () => {
    scanFilter.onlyPruneable = false;
    updateScanToolbarState();
    renderScanTable();
  });

  const pruneBtn = el("button", T.filterPruneableOnly);
  pruneBtn.setAttribute("type", "button");
  pruneBtn.setAttribute("id", "scan-filter-pruneable");
  pruneBtn.addEventListener("click", () => {
    scanFilter.onlyPruneable = true;
    updateScanToolbarState();
    renderScanTable();
  });

  filterGroup.appendChild(allBtn);
  filterGroup.appendChild(pruneBtn);
  left.appendChild(filterGroup);

  const search = document.createElement("input");
  search.setAttribute("type", "search");
  search.setAttribute("id", "scan-keyword-input");
  search.setAttribute("class", "search-input");
  search.setAttribute("placeholder", T.filterSearchPlaceholder);
  search.setAttribute("aria-label", T.filterSearchPlaceholder);
  search.value = scanFilter.query;
  search.addEventListener("input", () => {
    scanFilter.query = search.value;
    renderScanTable();
  });

  bar.appendChild(left);
  bar.appendChild(search);
  return bar;
}

export function updateScanToolbarState() {
  const refreshBtn = document.getElementById("scan-refresh-btn");
  const allBtn = document.getElementById("scan-filter-all");
  const pruneBtn = document.getElementById("scan-filter-pruneable");
  if (refreshBtn) {
    refreshBtn.disabled = scanRefreshPending;
  }
  if (allBtn && pruneBtn) {
    if (scanFilter.onlyPruneable) {
      allBtn.classList.remove("primary");
      allBtn.setAttribute("aria-pressed", "false");
      pruneBtn.classList.add("primary");
      pruneBtn.setAttribute("aria-pressed", "true");
    } else {
      allBtn.classList.add("primary");
      allBtn.setAttribute("aria-pressed", "true");
      pruneBtn.classList.remove("primary");
      pruneBtn.setAttribute("aria-pressed", "false");
    }
  }
}

function targetSelectable(t) {
  return t.status === "pruneable";
}

function onTargetChecked(name, checked) {
  if (checked) {
    // 排他ルール: アプリ選択があれば解除してからターゲットを選ぶ。
    selectionState.apps.clear();
    selectionState.targets.add(name);
    if (MULTI_SELECT_REQUIRED_TARGETS.has(name) && !hasSubItemsOrThin(name)) {
      setStep1Notice(T.itemsRequiredHint);
      renderSelectionBar();
      renderAnalysis();
      openTargetItemsDrawer(name);
      return;
    }
    setStep1Notice("");
  } else {
    selectionState.targets.delete(name);
    selectionState.targetItems.delete(name);
    if (name === "apfs-snapshot") {
      selectionState.apfsThin = null;
      apfsThinDraft.enabled = false;
    }
    setStep1Notice("");
  }
  renderSelectionBar();
  renderScanTable();
  renderAnalysis();
}

function onAppChecked(name, checked) {
  if (checked) {
    // 排他ルール: hints 行 (トップ5一括) の選択を解除してからアプリを選ぶ。
    selectionState.targets.delete("hints");
    selectionState.targetItems.delete("hints");
    selectionState.apps.add(name);
  } else {
    selectionState.apps.delete(name);
  }
  renderSelectionBar();
  renderScanTable();
  renderAnalysis();
}

function selectionSize() {
  const data = lastScanData || {};
  const targets = Array.isArray(data.targets) ? data.targets : [];
  const apps = Array.isArray(data.hints_apps) ? data.hints_apps : [];
  let total = 0;
  for (const name of selectionState.targets) {
    const subSet = selectionState.targetItems.get(name);
    const cached = targetItemsCache.get(name);
    if (
      subSet &&
      subSet.size > 0 &&
      cached &&
      Array.isArray(cached.items) &&
      cached.items.length > 0
    ) {
      for (const item of cached.items) {
        if (subSet.has(item.id) && typeof item.size_bytes === "number") {
          total += item.size_bytes;
        }
      }
      continue;
    }
    if (MULTI_SELECT_REQUIRED_TARGETS.has(name) && !hasSubItemsOrThin(name)) {
      continue;
    }
    const t = targets.find((x) => x.name === name);
    total += t && typeof t.size_bytes === "number" ? t.size_bytes : 0;
  }
  for (const name of selectionState.apps) {
    const a = apps.find((x) => x.name === name);
    total += a && typeof a.size_bytes === "number" ? a.size_bytes : 0;
  }
  return total;
}

export function renderSelectionBar() {
  const host = document.getElementById("scan-selection-bar");
  if (!host) {
    return;
  }
  clearNode(host);
  const count = selectionState.targets.size + selectionState.apps.size;
  const bar = el("div", null, "card");
  bar.appendChild(
    el("p", T.selectedCount + ": " + count + " / " + formatBytes(selectionSize()))
  );

  const onlyUnconfiguredMulti = count > 0 && !hasReadySelection();
  const row = el("div", null, "row");
  if (count > 0 && !frozenMode) {
    const previewBtn = el("button", T.previewSelected, "primary");
    previewBtn.setAttribute("type", "button");
    previewBtn.disabled = previewBusy || batchRunning || onlyUnconfiguredMulti;
    if (onlyUnconfiguredMulti) {
      previewBtn.setAttribute("title", T.itemsRequiredHint);
    }
    previewBtn.addEventListener("click", async () => {
      await startPreviewFlow();
    });
    row.appendChild(previewBtn);
  }

  const allBtn = el("button", T.selectAll);
  allBtn.setAttribute("type", "button");
  allBtn.disabled = frozenMode || previewBusy || batchRunning;
  allBtn.addEventListener("click", () => {
    const data = lastScanData || {};
    const targets = Array.isArray(data.targets) ? data.targets : [];
    const nextTargets = new Set();
    for (const t of targets) {
      if (!targetSelectable(t) || frozenMode) {
        continue;
      }
      if (!MULTI_SELECT_REQUIRED_TARGETS.has(t.name) || hasSubItemsOrThin(t.name)) {
        nextTargets.add(t.name);
      }
    }
    selectionState.targets = nextTargets;
    selectionState.apps.clear();
    const hasUnselectedMulti = targets.some(
      (t) =>
        targetSelectable(t) &&
        MULTI_SELECT_REQUIRED_TARGETS.has(t.name) &&
        !hasSubItemsOrThin(t.name)
    );
    setStep1Notice(hasUnselectedMulti ? T.selectAllMultiNote : "");
    renderSelectionBar();
    renderScanTable();
    renderAnalysis();
  });

  const clearBtn = el("button", T.clearAll);
  clearBtn.setAttribute("type", "button");
  clearBtn.disabled =
    (count === 0 && selectionState.targetItems.size === 0 && !selectionState.apfsThin) ||
    previewBusy ||
    batchRunning;
  clearBtn.addEventListener("click", () => {
    setSelectionState(createEmptySelectionState());
    apfsThinDraft.enabled = false;
    setStep1Notice("");
    renderSelectionBar();
    renderScanTable();
    renderAnalysis();
  });

  row.appendChild(allBtn);
  row.appendChild(clearBtn);
  bar.appendChild(row);
  if (onlyUnconfiguredMulti) {
    bar.appendChild(el("p", T.itemsRequiredHint, "warn-text"));
  }
  host.appendChild(bar);
}

// ---------- analysis (notes + hint apps) ----------

export function renderAnalysis() {
  const wrap = document.getElementById("scan-analysis-wrap");
  if (!wrap || !lastScanData) {
    return;
  }
  clearNode(wrap);
  const data = lastScanData;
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
    wrap.appendChild(card);
  }
  renderHintAppsCard(wrap, data);
}

function renderHintAppsCard(wrap, data) {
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
    renderAnalysis();
  });
  head.appendChild(toggle);
  card.appendChild(head);
  card.appendChild(el("p", T.hintsOverlapNote, "muted"));
  if (expandedHints) {
    const rows = apps.map((a) => {
      const selfBrowser = isServingFamilyAppName(a.name);
      const cbTd = tdCheckbox(
        selectionState.apps.has(a.name),
        frozenMode || selfBrowser,
        selfBrowser ? T.servingBrowserSkip : frozenMode ? T.frozen : T.appSelectable,
        (checked) => onAppChecked(a.name, checked)
      );
      const runningTd = document.createElement("td");
      if (a.running) {
        runningTd.appendChild(el("span", T.runningBadge, "badge badge-warn"));
      }
      const nameTd = tdText(a.name);
      if (selfBrowser) {
        nameTd.appendChild(el("span", T.servingBrowserBadge, "badge"));
      }
      return [cbTd, nameTd, tdText(formatBytes(a.size_bytes), "num"), runningTd, commandCell(a)];
    });
    card.appendChild(
      buildTable([T.selectHeader, T.name, T.size, T.runningHeader, T.commandsHeader], rows)
    );
  }
  wrap.appendChild(card);
}

function commandCell(app) {
  const td = document.createElement("td");
  const commands = Array.isArray(app.commands) ? app.commands : [];
  for (const cmd of commands) {
    td.appendChild(buildCopyCommandRow(cmd, "row"));
  }
  return td;
}
