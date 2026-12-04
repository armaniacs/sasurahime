// tabs.js — Tab bar wiring and panel switching.
export function initTabs() {
  const buttons = document.querySelectorAll(".tab-button");
  buttons.forEach((btn) => {
    btn.addEventListener("click", () => selectTab(btn.getAttribute("data-tab")));
  });
  selectTab("scan");
}

export function selectTab(name) {
  const buttons = document.querySelectorAll(".tab-button");
  buttons.forEach((btn) => {
    btn.setAttribute("aria-selected", String(btn.getAttribute("data-tab") === name));
  });
  const panels = document.querySelectorAll(".panel");
  panels.forEach((p) => {
    p.hidden = p.getAttribute("data-panel") !== name;
  });
}
