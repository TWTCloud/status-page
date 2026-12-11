"use strict";

async function loadWidget(widget) {
  const label = widget.querySelector("[data-widget-label]");
  try {
    const response = await fetch(widget.dataset.statusWidget, {
      credentials: "omit",
      signal: AbortSignal.timeout(5000),
    });
    if (!response.ok) throw new Error("Widget state unavailable");
    const status = await response.json();
    if (typeof status.label !== "string" || !/^#[0-9a-f]{6}$/i.test(status.color)) {
      throw new Error("Invalid widget state");
    }
    widget.style.setProperty("--widget-color", status.color);
    label.textContent = status.data_delayed ? `${status.label} · Données retardées` : status.label;
  } catch {
    label.textContent = "État des services indisponible";
  }
}

document.querySelectorAll("[data-status-widget]").forEach(loadWidget);
