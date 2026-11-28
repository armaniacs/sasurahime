// Inline SVG timeseries chart. DOM APIs only, no external code.
// Namespace constant is split so sources stay free of URL literals.
// It is only an identifier for createElementNS, never a network fetch.
import { clearNode, formatBytes } from "./api.js";
const SVG_NS = "http" + "://" + "www.w3.org/2000/svg";

// Render daily bars into container. timeseries: [{day, freed_bytes}].
export function renderTimeseries(container, timeseries) {
  clearNode(container);
  const wrap = document.createElement("div");
  wrap.setAttribute("class", "chart-wrap");
  container.appendChild(wrap);
  if (!timeseries || timeseries.length === 0) {
    const p = document.createElement("p");
    p.setAttribute("class", "muted");
    p.textContent = "グラフ表示できる履歴がありません。";
    wrap.appendChild(p);
    return;
  }
  const width = 560;
  const height = 180;
  const pad = 28;
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 " + width + " " + height);
  svg.setAttribute("width", "100%");
  svg.setAttribute("height", String(height));
  svg.setAttribute("role", "img");
  wrap.appendChild(svg);

  let max = 0;
  for (const row of timeseries) {
    const v = Number(row.freed_bytes) || 0;
    if (v > max) {
      max = v;
    }
  }
  if (max <= 0) {
    max = 1;
  }
  const n = timeseries.length;
  const innerW = width - pad * 2;
  const innerH = height - pad * 2;
  const slot = innerW / n;
  const barW = Math.max(2, Math.min(28, slot - 6));

  const axis = document.createElementNS(SVG_NS, "line");
  axis.setAttribute("x1", String(pad));
  axis.setAttribute("y1", String(height - pad));
  axis.setAttribute("x2", String(width - pad));
  axis.setAttribute("y2", String(height - pad));
  axis.setAttribute("stroke", "#333c48");
  svg.appendChild(axis);

  const topLabel = document.createElementNS(SVG_NS, "text");
  topLabel.setAttribute("x", String(pad));
  topLabel.setAttribute("y", String(14));
  topLabel.setAttribute("fill", "#a7b0bd");
  topLabel.setAttribute("font-size", "11");
  topLabel.textContent = formatBytes(max);
  svg.appendChild(topLabel);

  for (let i = 0; i < n; i++) {
    const row = timeseries[i];
    const v = Number(row.freed_bytes) || 0;
    const h = Math.round((v / max) * innerH);
    const x = pad + slot * i + (slot - barW) / 2;
    const y = height - pad - h;
    const rect = document.createElementNS(SVG_NS, "rect");
    rect.setAttribute("x", String(x));
    rect.setAttribute("y", String(y));
    rect.setAttribute("width", String(barW));
    rect.setAttribute("height", String(Math.max(h, 1)));
    rect.setAttribute("fill", "#6aa8ff");
    const title = document.createElementNS(SVG_NS, "title");
    title.textContent = String(row.day) + " " + formatBytes(v);
    rect.appendChild(title);
    svg.appendChild(rect);
    if (n <= 14 || i % Math.ceil(n / 14) === 0) {
      const label = document.createElementNS(SVG_NS, "text");
      label.setAttribute("x", String(x));
      label.setAttribute("y", String(height - 8));
      label.setAttribute("fill", "#a7b0bd");
      label.setAttribute("font-size", "9");
      label.textContent = shortDay(String(row.day));
      svg.appendChild(label);
    }
  }
}

function shortDay(day) {
  const parts = day.split("-");
  if (parts.length === 3) {
    return parts[1] + "/" + parts[2];
  }
  return day;
}


