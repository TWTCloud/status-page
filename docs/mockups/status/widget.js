"use strict";

async function loadWidget(widget) {
  const label = widget.querySelector("[data-widget-label]");
  try {
    const response = await fetch(widget.dataset.statusWidget, {
      credentials: "omit",
      signal: AbortSignal.timeout(5000),
    });
    if (!response.ok) throw new Error("Widget state unavailable");
    const state = await response.json();
    if (typeof state.label !== "string" || !/^#[a-f0-9]{6}$/i.test(state.color)) {
      throw new Error("Invalid widget state");
    }
    widget.style.setProperty("--widget-indicator", state.color);
    label.textContent = state.data_delayed ? `${state.label} · Données retardées` : state.label;
  } catch {
    label.textContent = "État des services indisponible";
  }
}

document.querySelectorAll("[data-status-widget]").forEach(loadWidget);
