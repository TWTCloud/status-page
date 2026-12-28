(() => {
  const plots = new Map();
  let events;
  let waiting = false;
  let refreshing = false;
  let moveFocus = false;

  function drawCharts() {
    if (!window.uPlot) return;
    for (const [node, cleanup] of plots) {
      if (!node.isConnected) {
        cleanup();
        plots.delete(node);
      }
    }
    for (const node of document.querySelectorAll("[data-monitor-chart]")) {
      if (plots.has(node)) continue;
      const palette = getComputedStyle(node);
      const muted = palette.getPropertyValue("--muted").trim();
      const grid = palette.getPropertyValue("--line").trim();
      const accent = palette.getPropertyValue("--accent").trim();
      const data = JSON.parse(node.dataset.series);
      const timestamps = data[0];
      const timeZone = node.dataset.zone;
      const locale = document.documentElement.lang;
      const day = new Intl.DateTimeFormat(locale, { timeZone, day: "numeric", month: "short" });
      const time = new Intl.DateTimeFormat(locale, { timeZone, hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
      const showHours = timestamps.at(-1) - timestamps[0] <= 86_400;
      const labels = (_plot, ticks) => ticks.map((tick, index) => {
        const label = day.format(tick * 1000);
        if (!showHours) return label;
        const clock = time.format(tick * 1000);
        const firstOfDay = index === 0 || day.format(ticks[index - 1] * 1000) !== label;
        return firstOfDay ? clock + "\n" + label : clock;
      });
      node.hidden = false;
      const options = {
        width: Math.max(1, node.clientWidth),
        height: Number(node.dataset.height),
        tzDate: (timestamp) => uPlot.tzDate(new Date(timestamp * 1000), timeZone),
        legend: { show: false },
        axes: [
          { stroke: muted, grid: { stroke: grid }, values: labels },
          { stroke: muted, grid: { stroke: grid }, size: 44 },
        ],
        series: [
          {},
          { stroke: accent, width: 2, spanGaps: false, points: { show: true, size: 3, width: 0 } },
        ],
      };
      const plot = new uPlot(options, data, node);
      const resize = new ResizeObserver(() => {
        if (node.clientWidth > 0 && node.clientWidth !== plot.width) {
          plot.setSize({ width: node.clientWidth, height: options.height });
        }
      });
      resize.observe(node);
      plots.set(node, () => {
        resize.disconnect();
        plot.destroy();
      });
    }
  }

  function selected(dashboard) {
    return dashboard.querySelectorAll(".monitor-select:checked").length;
  }

  function updateBulk(dashboard) {
    if (!dashboard) return;
    const count = selected(dashboard);
    for (const button of dashboard.querySelectorAll("[data-bulk-action]")) {
      button.disabled = count === 0;
    }
    const label = dashboard.querySelector("[data-selected-count]");
    if (label) label.textContent = count ? new Intl.NumberFormat(document.documentElement.lang).format(count) : "";
  }

  function refresh() {
    const dashboard = document.querySelector("[data-monitor-dashboard]");
    if (!dashboard || !window.htmx || !waiting || refreshing || selected(dashboard)) return;
    if (dashboard.contains(document.activeElement) && !document.activeElement.matches("#preview-name")) return;
    if (dashboard.querySelector("[data-monitor-filters][data-edited]")) return;
    const focusedPreview = document.activeElement?.id === "preview-name";
    refreshing = true;
    waiting = false;
    htmx.ajax("GET", location.pathname + location.search, {
      source: dashboard,
      target: dashboard,
      select: "#monitor-dashboard",
      swap: "outerHTML show:none",
    }).then(() => {
      if (focusedPreview && document.activeElement === document.body) {
        document.querySelector("#preview-name")?.focus({ preventScroll: true });
      }
    }).catch(() => {
      // The response handler can schedule a replacement after a deleted preview.
    }).finally(() => {
      refreshing = false;
      if (waiting) refresh();
    });
  }

  function startLiveUpdates() {
    const dashboard = document.querySelector("[data-monitor-dashboard]");
    if (!dashboard || events || !window.EventSource) return;
    events = new EventSource(dashboard.dataset.events);
    events.addEventListener("monitors", () => {
      waiting = true;
      refresh();
    });
  }

  function updatePlacement(select) {
    const option = select.selectedOptions[0];
    const form = select.form;
    const proxy = Boolean(form.querySelector("[data-proxy-scheme]")?.value);
    const proxyFields = form.querySelector("[data-proxy-fields]");
    if (proxyFields) {
      proxyFields.hidden = !proxy;
      proxyFields.disabled = !proxy;
    }
    const reason = proxy ? option?.dataset.proxyReason : option?.dataset.locationReason;
    form.querySelector("[data-location-reason-output]").textContent = reason || "";
    form.querySelector("[data-save-monitor]").disabled = Boolean(option?.hasAttribute(proxy ? "data-proxy-blocked" : "data-location-blocked"));

    const remote = !option?.hasAttribute("data-local") || form.hasAttribute("data-remote-source");
    for (const control of form.querySelectorAll("[data-local-test]")) control.hidden = remote;
    const note = form.querySelector("[data-remote-test-note]");
    if (note) note.hidden = !remote;
  }

  for (const select of document.querySelectorAll("[data-location]")) updatePlacement(select);

  document.addEventListener("change", (event) => {
    const control = event.target;
    if (control.matches("[data-choose-kind]")) {
      const button = control.form.querySelector("[data-kind-submit]");
      if (button && control.form.requestSubmit) control.form.requestSubmit(button);
    }
    if (control.matches("[data-location]")) updatePlacement(control);
    if (control.matches("[data-proxy-scheme]")) updatePlacement(control.form.querySelector("[data-location]"));
    if (control.matches(".monitor-select")) {
      updateBulk(control.closest("[data-monitor-dashboard]"));
      refresh();
    }
  });

  document.addEventListener("input", (event) => {
    const filters = event.target.closest("[data-monitor-filters]");
    if (filters) filters.dataset.edited = "";
  });

  document.addEventListener("focusout", () => queueMicrotask(refresh));
  document.addEventListener("htmx:beforeRequest", (event) => {
    if (event.detail.elt.matches("[data-preview-link]")) moveFocus = true;
  });
  document.addEventListener("htmx:responseError", (event) => {
    if (!refreshing || event.detail.xhr.status !== 404 || !event.detail.elt.matches("[data-monitor-dashboard]")) return;
    const url = new URL(location.href);
    if (!url.searchParams.has("preview")) return;
    event.preventDefault();
    url.searchParams.delete("preview");
    history.replaceState(history.state, "", url);
    waiting = true;
  });
  document.addEventListener("htmx:beforeSwap", (event) => {
    if (event.detail.target?.id === "monitor-test-result" && [422, 429].includes(event.detail.xhr.status)) {
      event.detail.shouldSwap = true;
      event.detail.isError = false;
    }
  });
  document.addEventListener("htmx:afterSwap", () => {
    drawCharts();
    updateBulk(document.querySelector("[data-monitor-dashboard]"));
  });
  document.addEventListener("htmx:afterSettle", () => {
    if (moveFocus) {
      moveFocus = false;
      document.querySelector("#preview-name")?.focus();
    }
  });
  window.addEventListener("pagehide", () => {
    events?.close();
    events = undefined;
  });
  window.addEventListener("pageshow", startLiveUpdates);

  drawCharts();
  updateBulk(document.querySelector("[data-monitor-dashboard]"));
  startLiveUpdates();
})();
