/*!
 * TWT Status widget. It may be used and copied on any site under the MIT License:
 * https://github.com/TWTCloud/twt-status/blob/main/web/public-status/LICENSE-widget
 * Copyright (C) 2026 TWT Cloud
 * SPDX-License-Identifier: MIT
 */
(() => {
  "use strict";

  const endpointPath = /^\/(?:p\/[a-z0-9][a-z0-9-]{0,62}\/)?components\/[a-z0-9][a-z0-9-]{0,62}\.json$/;

  async function loadWidget(widget) {
    const label = widget.querySelector("[data-widget-label]");
    if (!label) return;
    const lang = widget.closest("[lang]")?.lang.toLowerCase() ?? "en";
    const french = lang === "fr" || lang.startsWith("fr-");
    const delayed = french ? " · Données retardées" : " · Data delayed";
    label.setAttribute("aria-live", "polite");
    try {
      const endpoint = new URL(widget.dataset.statusWidget, document.baseURI);
      if (!["https:", "http:"].includes(endpoint.protocol) || endpoint.username || endpoint.password ||
          endpoint.search || endpoint.hash || !endpointPath.test(endpoint.pathname)) {
        throw new Error("Invalid widget endpoint");
      }
      widget.href = new URL("../", endpoint).href;

      const response = await fetch(endpoint, {
        credentials: "omit", mode: "cors", redirect: "error", referrerPolicy: "no-referrer",
        signal: AbortSignal.timeout(5000),
      });
      if (!response.ok) throw new Error("Widget state unavailable");
      const state = await response.json();
      if (typeof state.label !== "string" || !state.label || !/^#[a-f0-9]{6}$/i.test(state.color)) {
        throw new Error("Invalid widget state");
      }

      const namespace = "http://www.w3.org/2000/svg";
      const dot = document.createElementNS(namespace, "svg");
      dot.setAttribute("width", "6");
      dot.setAttribute("height", "6");
      dot.setAttribute("viewBox", "0 0 6 6");
      dot.setAttribute("aria-hidden", "true");
      dot.setAttribute("focusable", "false");
      const circle = document.createElementNS(namespace, "circle");
      circle.setAttribute("cx", "3");
      circle.setAttribute("cy", "3");
      circle.setAttribute("r", "3");
      circle.setAttribute("fill", state.color);
      dot.append(circle);
      label.before(dot, " ");
      label.textContent = state.label + (state.data_delayed ? delayed : "");
    } catch {
      label.textContent = french ? "État des services indisponible" : "Service status unavailable";
    }
  }

  document.querySelectorAll("a[data-status-widget]").forEach(loadWidget);
})();
