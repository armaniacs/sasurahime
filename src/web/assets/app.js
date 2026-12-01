// Boot: exchange gate, cookie session resume, shutdown wiring, tab switching.
import { exchange, resume, req, setToken, shutdown } from "./api.js";
import {
  bindGate,
  bindShutdown,
  initTabs,
  loadAll,
  setFrozen,
  setMetaSummary,
  showApp,
  showGate,
  showShutdownDone,
} from "./views.js";
import { T } from "./i18n.js";

boot();

async function boot() {
  initTabs();
  bindGate(onManualCode);
  bindShutdown(onShutdown);
  const code = readHashCode();
  if (code) {
    scrubHash();
    await doExchange(code);
  } else {
    await tryResume();
  }
}

function readHashCode() {
  const h = window.location.hash || "";
  const prefix = "#exchange=";
  if (h.startsWith(prefix)) {
    return decodeURIComponent(h.slice(prefix.length)).trim();
  }
  return "";
}

function scrubHash() {
  try {
    history.replaceState(null, "", window.location.pathname);
  } catch (_e) {
    // Keep running even when history scrub fails.
  }
}

async function tryResume() {
  try {
    await resume();
    showApp();
    await loadMeta();
    await loadAll();
  } catch (_e) {
    setToken(null);
    showGate(T.gateMissing);
  }
}

async function doExchange(code) {
  try {
    await exchange(code);
    showApp();
    await loadMeta();
    await loadAll();
  } catch (_e) {
    setToken(null);
    showGate(T.gateInvalid);
  }
}

async function onManualCode(code) {
  await doExchange(code);
}

async function onShutdown() {
  await shutdown();
  setToken(null);
  showShutdownDone();
}

async function loadMeta() {
  try {
    const meta = await req("GET", "/api/meta");
    setFrozen(Boolean(meta && meta.frozen));
    setMetaSummary(meta);
  } catch (_e) {
    setFrozen(false);
  }
}
