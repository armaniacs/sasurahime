// appState.js — App-wide UI state shared across view modules: frozen mode,
// the last scan snapshot and the scan refresh bookkeeping. Each variable has
// exactly one owning writer; readers get live ES module bindings, writers go
// through the setters below.
export let frozenMode = false;
export let lastScanData = null;
export let scanRefreshPending = false;
export let latestScanDigest = null;

export function setFrozenMode(frozen) {
  frozenMode = Boolean(frozen);
}

export function setScanData(data) {
  lastScanData = data;
}

export function setScanRefreshPending(pending) {
  scanRefreshPending = pending;
}

export function setLatestScanDigest(digest) {
  latestScanDigest = digest;
}
