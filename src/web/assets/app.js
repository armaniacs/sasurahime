// Boot: exchange gate, tab switching, frozen banner.
import { exchange, req, setToken } from "./api.js";
import {
  bindGate,
  initTabs,
  loadAll,
  setFrozen,
  setMetaSummary,
  showApp,
  showGate,
} from "./views.js";
import { T } from "./i18n.js";

boot();

function boot() {
  initTabs();
  bindGate(onManualCode);
  const code = readHashCode();
  if (code) {
    scrubHash();
    doExchange(code);
  } else {
    showGate(T.gateMissing);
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

async function loadMeta() {
  try {
    const meta = await req("GET", "/api/meta");
    setFrozen(Boolean(meta && meta.frozen));
    setMetaSummary(meta);
  } catch (_e) {
    setFrozen(false);
  }
}
