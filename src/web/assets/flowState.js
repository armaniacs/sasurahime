// flowState.js — Mutable state of the 3-step guided scan flow, shared by the
// scan view conductor (scanView.js), the step-1 list renderers (scanList.js)
// and the step-2/3 wizard (wizard.js). Writes go through the setters; readers
// use live ES module bindings. The two collections are only mutated in place,
// so they are exported as constants.
export function createEmptySelectionState() {
  return {
    targets: new Set(),
    apps: new Set(),
    targetItems: new Map(),
    apfsThin: null,
  };
}

export let currentStep = 1;
export let scanFilter = { onlyPruneable: false, query: "" };
export let selectionState = createEmptySelectionState();
export let apfsThinDraft = { enabled: false, size: "1GB", urgency: 1 };
export let step1Notice = "";
export let previewBusy = false;
export let batchRunning = false;
export const targetItemsCache = new Map();
export const confirmedWarningIds = new Set();

export function setCurrentStep(step) {
  currentStep = step;
}

export function setScanFilter(filter) {
  scanFilter = filter;
}

export function setSelectionState(next) {
  selectionState = next;
}

export function setApfsThinDraft(draft) {
  apfsThinDraft = draft;
}

export function setStep1Notice(notice) {
  step1Notice = notice;
}

export function setPreviewBusy(busy) {
  previewBusy = busy;
}

export function setBatchRunning(running) {
  batchRunning = running;
}
