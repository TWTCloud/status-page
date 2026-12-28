import { appearance, lastDays, responsePlot, responseSeries } from "./appearance.js";
import { strings } from "./i18n.js";
import { dataSource, pageAsset, publicId } from "./source.js";
import { confirmationToken, subscriptionForm, subscriptionPrompt } from "./subscribe.js";

const view = document.querySelector("#view");
const loading = document.querySelector("#loading");
const screenTitle = document.querySelector("#screen-title");
const headingRow = document.querySelector("#heading-row");
const historyControls = document.querySelector("#history-controls");
const snapshotLifetime = 24 * 60 * 60 * 1000;
// Matches the CDN cache of the public JSON: reading sooner returns the same copy.
const refreshInterval = 60_000;
const narrow = matchMedia("(max-width: 640px)");
const theme = window.statusTheme;
const themeToggle = document.querySelector("#theme-toggle");

const route = pageRoute(location.pathname);
const path = (endpoint = "") => route.scope + "/" + endpoint;
const source = dataSource(
  document.querySelector('meta[name="status-api"]')?.content,
  document.querySelector('meta[name="status-page"]')?.content,
);
const dataPath = (endpoint = "") => source.origin + (route.scope || source.scope) + "/" + endpoint;
const archiveFilter = readArchiveFilter(new URLSearchParams(location.search));
const endpoint = source ? pageEndpoint(route) : null;
const announcement = node("p", "sr-only");
// Outlives views without these elements, such as the unavailable message.
const openDetails = new Map();
const responsePeriods = new Map();
let copy, formats;
let activeChart;
let expiresAt = 0;
let expiryTimer;
let refreshTimer;
let lastRead = 0;
let readCount = 0;
let shown;
let shownResult;
let shownState;

const componentStates = {
  operational: ["ok", "check"],
  degraded_performance: ["warn", "pulse"],
  partial_outage: ["partial", "minus"],
  major_outage: ["outage", "cross"],
  under_maintenance: ["info", "clock"],
  unknown: ["unknown", "question"],
};
const eventStates = {
  investigating: ["info", "search"],
  identified: ["warn", "target"],
  monitoring: ["info", "pulse"],
  resolved: ["ok", "check"],
  scheduled: ["info", "clock"],
  in_progress: ["info", "clock"],
  verifying: ["info", "search"],
  completed: ["ok", "check"],
};
const indicators = {
  none: "operational",
  minor: "degraded_performance",
  major: "partial_outage",
  critical: "major_outage",
  maintenance: "under_maintenance",
  unknown: "unknown",
};

const circle = "M18 10a8 8 0 1 1-16 0 8 8 0 0 1 16 0Z";
const paths = {
  check: circle + " M6.5 10 9 12.5l4.8-5",
  pulse: circle + " M5.5 10.5h2.3l1.5-3 2 5 1.2-2h2",
  minus: circle + " M6.5 10h7",
  cross: circle + " M7.5 7.5l5 5m0-5-5 5",
  clock: circle + " M10 6v4.3l2.7 1.6",
  question: circle + " M8 7.5a2 2 0 1 1 3.2 1.7c-.8.6-1.2 1.2-1.2 2m0 2.7h.01",
  info: circle + " M10 9v4.6m0-7.2h.01",
  search: "M13.5 8.5a5 5 0 1 1-10 0 5 5 0 0 1 10 0Zm-1.5 3.5 4 4",
  target: circle + " M12.7 10a2.7 2.7 0 1 1-5.4 0 2.7 2.7 0 0 1 5.4 0Z",
  chevron: "m5.5 8 4.5 4.5L14.5 8",
  back: "m11 5-5 5 5 5m-5-5h10",
  sun: "M13.5 10a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0ZM10 1.8v1.7m0 13v1.7M1.8 10h1.7m13 0h1.7M4.2 4.2l1.2 1.2m9.2 9.2 1.2 1.2m0-11.6-1.2 1.2m-9.2 9.2-1.2 1.2",
  moon: "M17 11.8A7.3 7.3 0 0 1 8.2 3a7.3 7.3 0 1 0 8.8 8.8Z",
};

function pageRoute(pathname) {
  const scope = pathname.match(/^\/p\/[a-z0-9][a-z0-9-]{0,62}(?=\/|$)/)?.[0] ?? "";
  const relative = pathname.slice(scope.length).replace(/\/$/, "");
  if (!relative) return { scope, screen: "summary" };
  if (relative === "/history") return { scope, screen: "archive" };
  const id = relative.match(/^\/incidents\/([^/]+)$/)?.[1];
  if (id && publicId.test(id)) return { scope, screen: "detail", id };
  return { scope, screen: "missing" };
}

function pageEndpoint({ screen, id }) {
  if (screen === "summary") return "summary.json";
  if (screen === "detail") return "incidents/" + id + ".json";
  if (screen === "archive") return withQuery("incidents.json", { cursor: archiveFilter.cursor, month: archiveFilter.month });
  return null;
}

function node(tag, className = "", content) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (content !== undefined) element.textContent = content;
  return element;
}

function icon(name) {
  const namespace = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(namespace, "svg");
  svg.setAttribute("class", "icon");
  svg.setAttribute("viewBox", "0 0 20 20");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  const stroke = document.createElementNS(namespace, "path");
  stroke.setAttribute("d", paths[name]);
  svg.append(stroke);
  return svg;
}

function useLanguage(locale) {
  document.documentElement.lang = locale;
  copy = strings[locale];
  // The same English as the console: 24 hours, day before month.
  const region = locale === "fr" ? "fr-FR" : "en-GB";
  const date = (options) => new Intl.DateTimeFormat(region, { ...options, timeZone: "UTC" });
  formats = {
    dateTime: date({ dateStyle: "medium", timeStyle: "short" }),
    fullDate: date({ dateStyle: "long" }),
    shortDate: date({ day: "numeric", month: "short" }),
    yearDate: date({ day: "numeric", month: "short", year: "numeric" }),
    clock: date({ timeStyle: "short" }),
    percent: new Intl.NumberFormat(locale, { style: "percent", maximumFractionDigits: 2 }),
    milliseconds: new Intl.NumberFormat(locale, { style: "unit", unit: "millisecond" }),
  };
  document.querySelectorAll("[data-copy]").forEach((el) => { el.textContent = copy[el.dataset.copy]; });
  document.querySelectorAll("[data-label]").forEach((el) => {
    el.setAttribute("aria-label", copy[el.dataset.label]);
    if (el.title) el.title = copy[el.dataset.label];
  });
  const archive = route.screen === "archive";
  const detail = route.screen === "detail";
  screenTitle.textContent = archive ? copy.archiveTitle : detail ? copy.detailTitle : copy.statusTitle;
  screenTitle.classList.toggle("sr-only", !archive);
  headingRow.classList.toggle("heading-row", archive);
  headingRow.hidden = false;
  const screenLink = document.querySelector("#screen-link");
  screenLink.textContent = archive ? copy.statusTitle : copy.history;
  screenLink.href = archive ? path() : path("history");
  const back = document.querySelector("#back-link");
  back.hidden = !detail;
  back.href = path("history");
  back.replaceChildren(icon("back"), copy.archiveTitle);
  for (const feed of document.querySelectorAll("[data-feed]")) {
    if (source) feed.href = dataPath(feed.dataset.feed + ".xml");
    if (feed.localName === "link") feed.title = copy[feed.dataset.feed];
  }
}

function safeHttpUrl(value) {
  if (typeof value !== "string" || !/^https?:\/\//i.test(value)) return null;
  try {
    const url = new URL(value);
    return url.username || url.password ? null : url;
  } catch {
    return null;
  }
}

function luminance(color) {
  const channels = color.slice(1).match(/../g).map((hex) => {
    const value = parseInt(hex, 16) / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
}

function setAccent(color) {
  const style = document.documentElement.style;
  const valid = typeof color === "string" && /^#[a-f0-9]{6}$/i.test(color);
  for (const [mode, backgrounds] of [
    ["light", ["#ffffff", "#fafafa", "#f7f8f6"]],
    ["dark", ["#18251e", "#161616", "#1e1e1e", "#262626"]],
  ]) {
    const property = "--page-accent-" + mode;
    style.removeProperty(property);
    if (!valid) continue;
    const accent = luminance(color);
    if (backgrounds.every((background) => {
      const base = luminance(background);
      return (Math.max(base, accent) + 0.05) / (Math.min(base, accent) + 0.05) >= 4.5;
    })) style.setProperty(property, color);
  }
}

function labelThemeToggle() {
  const dark = theme.shown() === "dark";
  const label = dark ? copy.lightTheme : copy.darkTheme;
  themeToggle.setAttribute("aria-label", label);
  themeToggle.title = label;
  themeToggle.replaceChildren(icon(dark ? "sun" : "moon"));
}

function applyAppearance(page) {
  // Without data the page keeps the last theme it knows and offers no choice it cannot check.
  if (page) {
    const look = appearance(page);
    theme.receive(look.theme);
    themeToggle.hidden = look.theme !== "auto";
    document.querySelector("#powered-by").hidden = !look.poweredBy;
    document.querySelector("#github-link").hidden = !look.githubLink;
  } else {
    document.querySelector("#powered-by").hidden = true;
    document.querySelector("#github-link").hidden = true;
  }
  labelThemeToggle();
}

function applyPage(page) {
  applyAppearance(page);
  const name = page?.name ?? copy.statusTitle;
  document.title = page ? screenTitle.textContent + " · " + name : screenTitle.textContent;
  document.querySelector("[data-brand]").textContent = name;
  document.querySelector("[data-public-host]").textContent = safeHttpUrl(page?.url)?.host ?? location.host;
  document.querySelector('meta[name="description"]').content = page?.description ?? "";

  const mark = document.querySelector(".brand-mark");
  const initials = [...name.trim()][0]?.toLocaleUpperCase(document.documentElement.lang) ?? "";
  mark.textContent = initials;
  const assetOrigin = source?.origin || location.origin;
  const logo = pageAsset(page?.logo_url, assetOrigin);
  if (logo) {
    const image = node("img");
    image.alt = "";
    image.addEventListener("error", () => { if (image.parentNode === mark) mark.textContent = initials; });
    image.src = logo;
    mark.replaceChildren(image);
  }
  document.querySelector('link[rel="icon"]')?.remove();
  const favicon = pageAsset(page?.favicon_url, assetOrigin);
  if (favicon) {
    const link = node("link");
    link.rel = "icon";
    link.href = favicon;
    document.head.append(link);
  }
  setAccent(page?.accent_color);

  const links = document.querySelector(".footer-links");
  links.replaceChildren();
  for (const link of page?.footer_links ?? []) {
    const href = safeHttpUrl(link.url);
    if (!href) continue;
    const anchor = node("a", "", link.label);
    anchor.href = href.href;
    anchor.rel = "noreferrer";
    links.append(anchor);
  }
  links.hidden = !links.childElementCount;
}

function timeElement(value, formatter, suffix = "") {
  const time = node("time", "", formatter.format(new Date(value)) + suffix);
  time.dateTime = value;
  return time;
}

function timestamp(value, formatter = formats.dateTime) {
  return timeElement(value, formatter, "\u00a0UTC");
}

function dateLabel(value, formatter = formats.yearDate) {
  return timeElement(value, formatter);
}

function percent(value) {
  return formats.percent.format(value / 100);
}

function banner(status, updatedAt) {
  const [tone, symbol] = componentStates[indicators[status.indicator]] ?? componentStates.unknown;
  const box = node("div", "card status-banner");
  box.dataset.tone = tone;
  const message = node("p", "status-line");
  message.append(icon(symbol), node("span", "", status.description));
  box.append(message);
  if (updatedAt) {
    const meta = node("p", "meta");
    meta.append(copy.updatedAt + " ", timestamp(updatedAt));
    box.append(meta);
  }
  return box;
}

function eventLink(event) {
  if (typeof event.id !== "string" || !publicId.test(event.id)) return node("span", "", event.name);
  const anchor = node("a", "", event.name);
  anchor.href = path("incidents/" + event.id);
  return anchor;
}

function eventWhen(event) {
  const when = node("span");
  if (!event.scheduled_for) {
    when.append(timestamp(event.created_at));
  } else if (event.scheduled_for.slice(0, 10) === event.scheduled_until.slice(0, 10)) {
    when.append(
      dateLabel(event.scheduled_for.slice(0, 10)),
      copy.timeOn, timestamp(event.scheduled_for, formats.clock), copy.until, timestamp(event.scheduled_until, formats.clock),
    );
  } else {
    when.append(copy.from + " ", timestamp(event.scheduled_for), " " + copy.to.toLowerCase() + " ", timestamp(event.scheduled_until));
  }
  return when;
}

function eventTag(status) {
  const [tone, symbol] = eventStates[status];
  const tag = node("span", "event-tag");
  tag.dataset.tone = tone;
  tag.append(icon(symbol), node("span", "", copy.event[status]));
  return tag;
}

function eventTimeline(event, isDetail) {
  const sequence = node("div", "event-timeline");
  if (isDetail) sequence.append(node("h2", "", copy.timeline));
  const list = node("ol", "timeline");
  list.setAttribute("role", "list");
  list.setAttribute("aria-label", copy.updateOrder);
  for (const update of event.incident_updates) {
    const [tone, symbol] = eventStates[update.status];
    const marker = node("span", "timeline-marker");
    marker.dataset.tone = tone;
    marker.setAttribute("aria-hidden", "true");
    marker.append(icon(symbol));
    const time = timestamp(update.display_at);
    time.className = "meta";
    const step = node("li", "timeline-step");
    step.append(marker, node(isDetail ? "h3" : "h4", "", copy.event[update.status]), time);
    if (update.automatic) step.append(node("span", "meta", copy.automatic));
    step.append(node("p", "", update.body));
    list.append(step);
  }
  sequence.append(list);
  return sequence;
}

function elapsed(seconds) {
  const parts = [
    [Math.floor(seconds / 86_400), copy.report.day],
    [Math.floor(seconds / 3_600) % 24, "h"],
    [Math.floor(seconds / 60) % 60, "min"],
  ].filter(([value]) => value);
  return parts.map((part) => part.join(" ")).join(" ") || seconds + " s";
}

function eventReport(event) {
  const report = event.report;
  const section = node("section", "event-report");
  const meta = node("p", "meta event-meta");
  const ended = node("span");
  ended.append(copy.report.ended + " ", timestamp(event.resolved_at));
  meta.append(ended, node("span", "", copy.report.duration + " · " + elapsed(report.duration_seconds)));
  section.append(node("h2", "", copy.report.title), meta);
  for (const [key, label] of Object.entries(copy.report.fields)) {
    if (!report[key]) continue;
    const part = node("div");
    part.append(node("h3", "", label), node("p", "", report[key]));
    section.append(part);
  }
  return section;
}

function eventCard(event, mode) {
  const isDetail = mode === "detail";
  const card = node("article", mode === "summary" ? "card event-card" : "card event-card timeline-card");
  card.dataset.key = "event:" + event.id;
  const heading = node("header", "event-heading");
  const headerText = node("div");
  const title = node(isDetail ? "h1" : "h3");
  if (isDetail) title.textContent = event.name;
  else title.append(eventLink(event));
  const when = node("p", "meta event-meta");
  when.append(eventWhen(event));
  if (isDetail) when.append(node("span", "", copy.impact[event.impact]));
  headerText.append(title, when);
  if (event.components.length) {
    const affected = node("p", "meta affected");
    const names = event.components.map((component) => isDetail
      ? component.name + " (" + copy.component[component.status] + ")"
      : component.name);
    affected.append(node("strong", "", copy.affected), node("span", "", " · " + names.join(", ")));
    headerText.append(affected);
  }
  heading.append(headerText, eventTag(event.status));
  card.append(heading);
  if (mode === "summary") {
    card.append(node("p", "event-excerpt", event.incident_updates[0].body));
  } else {
    card.append(eventTimeline(event, isDetail));
  }
  if (isDetail && event.report) card.append(eventReport(event));
  return card;
}

function activeSection(title, events) {
  const section = node("section", "page-section");
  const cards = node("div", "events");
  for (const event of events) cards.append(eventCard(event, "summary"));
  section.append(node("h2", "", title), cards);
  return section;
}

function chart(service, series) {
  const scrubber = node("div", "scrubber");
  const bars = node("div", "daily-bars");
  bars.setAttribute("aria-hidden", "true");
  const days = series.days.map((day) => {
    const bar = node("span", "day-bar");
    bar.dataset.tone = componentStates[day.status][0];
    bar.classList.toggle("has-incident", day.incidents.length > 0);
    return bar;
  });
  bars.append(...days);

  const control = node("input", "day-input");
  control.type = "range";
  control.min = "0";
  control.max = String(days.length - 1);
  control.setAttribute("aria-label", copy.dailyAvailability + " · " + service.name);

  const tooltip = node("div", "day-tooltip");
  tooltip.hidden = true;
  tooltip.setAttribute("aria-hidden", "true");
  let activeBar;
  let mouseInside = false;
  const current = { element: scrubber, dismiss };

  function dismiss() {
    activeBar?.classList.remove("is-selected");
    tooltip.hidden = true;
    if (activeChart === current) activeChart = undefined;
  }

  function select(index, show) {
    const day = series.days[index];
    const date = formats.fullDate.format(new Date(day.date));
    const tone = componentStates[day.status][0];
    const state = copy.component[day.status];
    const uptime = day.uptime_percent == null ? copy.unknownAvailability : copy.measuredAvailability(percent(day.uptime_percent));
    // Old days keep their availability but not the duration of their outages.
    const failed = day.downtime_minutes == null ? (day.uptime_percent ?? 100) < 100 : day.downtime_minutes > 0;
    const duration = day.downtime_minutes == null ? copy.unknownDuration : day.downtime_minutes + " min";
    const measures = failed ? [uptime, copy.downtime + " · " + duration] : [uptime];
    const incidents = day.incidents.map((incident) => incident.name).join(", ") || copy.noEvents;
    control.value = String(index);
    control.setAttribute("aria-valuetext", [date, state, ...measures, incidents].join(". "));
    if (!show) return;

    activeChart?.dismiss();
    activeChart = current;
    activeBar = days[index];
    activeBar.classList.add("is-selected");
    tooltip.hidden = false;
    tooltip.dataset.tone = tone;
    tooltip.style.setProperty("--bar-position", 100 * (index + 0.5) / days.length + "%");
    tooltip.replaceChildren(
      node("strong", "", date),
      node("span", "day-state", state),
      node("span", "", measures.join(" · ")),
      node("span", "", incidents),
    );
  }

  function selectAtPointer(event) {
    const rect = bars.getBoundingClientRect();
    const relative = Math.floor((event.clientX - rect.left) / rect.width * days.length);
    select(Math.max(0, Math.min(relative, days.length - 1)), true);
  }

  const showSelected = () => select(control.valueAsNumber, true);
  control.addEventListener("input", showSelected);
  control.addEventListener("focus", showSelected);
  control.addEventListener("blur", () => { if (!mouseInside) dismiss(); });
  control.addEventListener("pointermove", (event) => {
    if (event.pointerType === "mouse") {
      mouseInside = true;
      selectAtPointer(event);
    }
  });
  control.addEventListener("pointerup", selectAtPointer);
  control.addEventListener("pointercancel", dismiss);
  scrubber.addEventListener("pointerleave", (event) => {
    if (event.pointerType !== "mouse") return;
    mouseInside = false;
    if (!control.matches(":focus-visible")) dismiss();
  });
  select(days.length - 1, false);
  scrubber.append(bars, control, tooltip);
  return scrubber;
}

function stateLabel(component) {
  const label = component.supplier && component.status === "unknown" ? copy.supplierUnknown : copy.component[component.status];
  return component.data_delayed ? label + " · " + copy.delayed : label;
}

function stateDot(component) {
  const state = node("span", "component-state");
  state.dataset.tone = componentStates[component.status][0];
  const dot = node("i", "state-dot");
  dot.setAttribute("aria-hidden", "true");
  state.append(dot, stateLabel(component));
  return state;
}

function cardMeasure(uptime, days) {
  const measure = node("p", "component-measure");
  const value = node("strong", "", percent(uptime));
  value.prepend(node("span", "sr-only", copy.measuredAvailability("")));
  measure.append(value, node("span", "meta", copy.lastDays(days)));
  return measure;
}

function chartFooter(availability, days) {
  const footer = node("div", "chart-footer");
  const rule = () => {
    const line = node("hr");
    line.setAttribute("aria-hidden", "true");
    return line;
  };
  footer.append(node("span", "", copy.days(days)), rule(), node("span", "", availability), rule(), node("span", "", copy.today));
  return footer;
}

function responseChart(component, series) {
  const details = node("details", "response-time");
  const title = node("summary", "", copy.responseTime);
  title.append(node("span", "sr-only", " · " + component.name));
  const label = node("label", "response-time-period", copy.responsePeriod);
  const period = node("select");
  period.setAttribute("aria-label", copy.responsePeriod + " · " + component.name);
  for (const [value, text] of Object.entries(copy.responsePeriods)) {
    const option = node("option", "", text);
    option.value = value;
    period.append(option);
  }
  period.value = responsePeriods.get(component.id) ?? "24h";
  label.append(period);

  const chart = node("div", "response-time-chart");
  chart.setAttribute("aria-hidden", "true");
  const scale = node("div", "response-time-scale meta");
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 640 100");
  svg.setAttribute("preserveAspectRatio", "none");
  svg.setAttribute("focusable", "false");
  const line = document.createElementNS(svg.namespaceURI, "path");
  svg.append(line);
  const dates = node("p", "response-time-dates meta");
  chart.append(scale, svg, dates);
  const empty = node("p", "meta", copy.noResponseValues);
  const measurements = node("details", "response-time-measurements");
  measurements.dataset.key = "response-measurements:" + component.id;
  measurements.open = openDetails.get(measurements.dataset.key) ?? false;
  const values = node("ul");
  values.setAttribute("role", "list");
  measurements.append(node("summary", "", copy.responseValues), values);
  details.append(title, label, chart, empty, measurements);

  let plot;
  const timeAt = (index) => {
    const iso = new Date((plot.start + index * plot.step) * 1000).toISOString();
    return period.value === "90d" ? dateLabel(iso.slice(0, 10)) : timestamp(iso);
  };
  function showValues() {
    if (!measurements.open) return;
    values.replaceChildren(...plot.values.map((value, index) => {
      const item = node("li");
      item.append(timeAt(index), node("span", "", value === null ? copy.missingResponse : formats.milliseconds.format(value)));
      return item;
    }));
  }
  function update() {
    plot = responsePlot(series, period.value);
    chart.hidden = !plot.path;
    empty.hidden = Boolean(plot.path);
    scale.replaceChildren(node("span", "", formats.milliseconds.format(plot.max)), node("span", "", formats.milliseconds.format(0)));
    line.setAttribute("d", plot.path);
    dates.replaceChildren(timeAt(0), timeAt(plot.values.length - 1));
    showValues();
  }

  period.addEventListener("change", () => {
    responsePeriods.set(component.id, period.value);
    update();
  });
  measurements.addEventListener("toggle", showValues);
  update();
  return details;
}

function componentRow(component, series, layout, responseTimes) {
  const status = stateLabel(component);
  const row = node("article", layout === "cards" ? "card component-row" : "component-row");
  row.dataset.component = component.id;
  row.dataset.key = "component:" + component.id;
  const heading = node("div", "component-heading");
  const name = node("div", "component-label");
  name.dataset.tone = componentStates[component.status][0];
  const title = node("h3", "", component.name);
  if (layout === "list" && !component.supplier) title.append(node("span", "sr-only", " · " + status));

  const info = node("details", "component-info");
  info.name = "component-information";
  const trigger = node("summary");
  trigger.append(icon("info"), node("span", "sr-only", copy.details(component.name)));
  const popover = node("div", "component-popover");
  popover.append(node("strong", "", status));
  if (component.description) popover.append(node("p", "", component.description));
  info.append(trigger, popover);
  info.addEventListener("keydown", (event) => {
    if (event.key === "Escape") info.open = false;
  });
  name.append(title, info);
  const uptime = series?.uptime_percent;
  const availability = uptime == null ? copy.unknownAvailability : copy.availability(percent(uptime));
  if (layout === "cards") {
    const identity = node("div");
    identity.append(name, stateDot(component));
    heading.append(identity);
    if (!component.supplier) {
      heading.append(uptime == null ? node("p", "availability", availability) : cardMeasure(uptime, series.days.length));
    }
  } else {
    heading.append(name, layout === "list" && !component.supplier ? node("p", "availability", availability) : stateDot(component));
  }
  row.append(heading);
  if (component.supplier) {
    const source = node("p", "meta", copy.supplierSource + " · " + component.supplier.name);
    const readAt = component.supplier.read_at;
    if (readAt != null) source.append(" · " + copy.supplierRead + " ", timestamp(readAt));
    else source.append(" · " + copy.supplierUnread);
    row.append(source);
  }
  if (series) row.append(chart(component, series));
  if (layout === "legend" && !component.supplier) {
    row.append(series ? chartFooter(availability, series.days.length) : node("p", "availability", availability));
  }
  const response = responseSeries(responseTimes, component.id);
  if (response) row.append(responseChart(component, response));
  return row;
}

function systemPanel(summary, history, responseTimes) {
  const { barStyle, layout } = appearance(summary.page);
  const section = node("section", "system-panel");
  section.dataset.bars = barStyle;
  section.dataset.layout = layout;
  section.setAttribute("aria-labelledby", "system-title");
  const panel = node("div", layout === "cards" ? "component-cards" : "card");
  const header = node("div", "system-heading");
  const heading = node("h2", "", copy.system);
  heading.id = "system-title";
  header.append(heading);
  const allSeries = (history?.components ?? []).map((series) => lastDays(series, narrow.matches ? 45 : 90));
  const seriesById = new Map(allSeries.map((series) => [series.id, series]));
  const historyDays = allSeries[0]?.days;
  if (historyDays) {
    const from = historyDays[0].date;
    const to = historyDays.at(-1).date;
    const date = node("p", "period");
    date.append(
      node("span", "sr-only", copy.utcPeriod + " · "),
      dateLabel(from, from.slice(0, 4) === to.slice(0, 4) ? formats.shortDate : formats.yearDate),
      " – ", dateLabel(to),
    );
    header.append(date);
  } else if (summary.components.some((component) => !component.group && !component.supplier)) {
    header.append(node("p", "meta history-unavailable", copy.historyUnavailable));
  }
  panel.append(header);

  const components = [...summary.components].sort((a, b) => a.position - b.position);
  const members = new Map();
  for (const component of components) {
    if (!members.has(component.group_id)) members.set(component.group_id, []);
    members.get(component.group_id).push(component);
  }
  for (const entry of members.get(null) ?? []) {
    if (!entry.group) {
      panel.append(componentRow(entry, seriesById.get(entry.id), layout, responseTimes));
      continue;
    }
    const children = members.get(entry.id) ?? [];
    const group = node("details", "component-group");
    group.dataset.key = "group:" + entry.id;
    group.open = true;
    const label = node("summary");
    label.append(node("strong", "", entry.name), icon("chevron"), node("span", "meta", copy.componentCount(children.length)), stateDot(entry));
    group.append(label);
    if (entry.description) group.append(node("p", "meta group-description", entry.description));
    for (const child of children) group.append(componentRow(child, seriesById.get(child.id), layout, responseTimes));
    panel.append(group);
  }

  section.append(panel);
  if (historyDays) {
    const legend = node("ul", "legend");
    legend.setAttribute("role", "list");
    legend.setAttribute("aria-label", copy.legend);
    for (const [status, [tone]] of Object.entries(componentStates)) {
      const entry = node("li");
      entry.dataset.tone = tone;
      const bar = node("i");
      bar.setAttribute("aria-hidden", "true");
      entry.append(bar, copy.component[status]);
      legend.append(entry);
    }
    section.append(legend);
  }
  return section;
}

function summaryView(summary, history, frozen, responseTimes) {
  // `page.updated_at` is the last edit of the page. The components hold the time of the checks.
  const checkedAt = summary.components.map((component) => component.updated_at).sort().at(-1);
  const parts = [banner(summary.status, frozen ? null : checkedAt)];
  if (summary.incidents.length) parts.push(activeSection(copy.activeIncidents, summary.incidents));
  if (summary.scheduled_maintenances.length) {
    parts.push(activeSection(copy.upcomingMaintenance, summary.scheduled_maintenances));
  }
  parts.push(systemPanel(summary, history, responseTimes));
  return parts;
}

function calendarDate(value) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) return "";
  const date = new Date(value + "T00:00:00Z");
  return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 10) === value ? value : "";
}

function readArchiveFilter(params) {
  const month = params.get("month") ?? "";
  const from = calendarDate(params.get("from"));
  const to = calendarDate(params.get("to"));
  return {
    month: /^\d{4}-(0[1-9]|1[0-2])$/.test(month) ? month : monthOfRange(from, to),
    cursor: params.get("cursor") ?? "",
    from,
    to,
  };
}

function monthOfRange(from, to) {
  return from && to && from.slice(0, 7) === to.slice(0, 7) ? from.slice(0, 7) : "";
}

function withQuery(endpoint, params) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) if (value) query.set(key, value);
  return query.size ? endpoint + "?" + query : endpoint;
}

function archiveUrl(filter) {
  return withQuery(path("history"), filter);
}

function dateField(name, text, value) {
  const label = node("label", "", text);
  const input = node("input");
  input.type = "date";
  input.name = name;
  input.value = value;
  label.append(input);
  return { label, input };
}

function buildDateFilter({ from, to }) {
  const form = node("form", "history-filter");
  form.setAttribute("aria-label", copy.dateFilter);
  const start = dateField("from", copy.from, from);
  const end = dateField("to", copy.to, to);
  const apply = node("button", "button button-outline", copy.applyFilter);
  apply.type = "submit";
  form.append(start.label, end.label, apply);
  form.addEventListener("input", () => end.input.setCustomValidity(""));
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const from = start.input.value;
    const to = end.input.value;
    if (from && to && from > to) {
      end.input.setCustomValidity(copy.invalidRange);
      end.input.reportValidity();
      return;
    }
    location.assign(archiveUrl({ month: monthOfRange(from, to), from, to }));
  });
  historyControls.replaceChildren(form);
  historyControls.hidden = false;
}

function eventDate(event) {
  return event.scheduled_for ?? event.created_at;
}

function archiveView(list, summary) {
  const ongoing = summary?.page?.id === list.page.id ? summary.incidents : [];
  const parts = ongoing.length ? [activeSection(copy.activeIncidents, ongoing)] : [];
  const byDay = new Map();
  const events = [...list.incidents, ...list.scheduled_maintenances]
    .sort((a, b) => Date.parse(eventDate(b)) - Date.parse(eventDate(a)));
  const { from, to, cursor } = archiveFilter;
  for (const event of events) {
    const day = eventDate(event).slice(0, 10);
    if ((from && day < from) || (to && day > to)) continue;
    if (!byDay.has(day)) byDay.set(day, []);
    byDay.get(day).push(event);
  }

  // A refresh keeps the form the reader may be filling in.
  if (historyControls.hidden) buildDateFilter(archiveFilter);
  for (const [day, entries] of byDay) {
    const section = node("section", "day-group");
    section.dataset.key = "day:" + day;
    const heading = node("h2", "day-heading");
    heading.append(dateLabel(day));
    const cards = node("div", "events");
    for (const event of entries) cards.append(eventCard(event, "archive"));
    section.append(heading, cards);
    parts.push(section);
  }
  if (!byDay.size) {
    const message = from && to && from > to ? copy.invalidRange : list.next_cursor || cursor ? copy.emptyPage : copy.emptyPeriod;
    const feedback = node("p", "card message", message);
    feedback.setAttribute("role", "status");
    parts.push(feedback);
  }
  if (cursor || list.next_cursor) {
    const pager = node("nav", "archive-pager");
    pager.dataset.key = "pager";
    pager.setAttribute("aria-label", copy.pagination);
    if (cursor) {
      const first = node("a", "button button-outline", copy.firstPage);
      first.href = archiveUrl({ ...archiveFilter, cursor: "" });
      pager.append(first);
    }
    if (list.next_cursor) {
      const next = node("a", "button button-outline archive-next", copy.nextPage);
      next.href = archiveUrl({ ...archiveFilter, cursor: list.next_cursor });
      pager.append(next);
    }
    parts.push(pager);
  }
  return parts;
}

class OriginUnavailable extends Error {}
class Missing extends Error {}

// A static host serves this document for every path and sends no X-Robots-Tag.
function hideFromSearch() {
  if (document.querySelector('meta[name="robots"]')) return;
  const meta = node("meta");
  meta.name = "robots";
  meta.content = "noindex, nofollow";
  document.head.append(meta);
}

async function readJson(url, cache = "default") {
  const signal = AbortSignal.timeout(8000);
  let response;
  try {
    response = await fetch(url, {
      cache, credentials: "omit", mode: source.mode, redirect: "manual", signal,
    });
  } catch {
    throw new OriginUnavailable();
  }
  if (/\bnoindex\b/i.test(response.headers.get("x-robots-tag") ?? "")) hideFromSearch();
  if (response.status >= 500) throw new OriginUnavailable();
  if (response.status === 404) throw new Missing();
  if (!response.ok) throw new Error("Public data request failed");
  try {
    return await response.json();
  } catch (error) {
    if (signal.aborted || error instanceof TypeError) throw new OriginUnavailable();
    throw error;
  }
}

function usableHistory(history, pageId) {
  if (history?.page?.id !== pageId || !Array.isArray(history.components)) return null;
  const components = history.components.filter((series) =>
    series?.days?.length === 90 && Array.isArray(series.days) && series.days.every((day) =>
      day && calendarDate(day.date) && Object.hasOwn(componentStates, day.status) && Array.isArray(day.incidents),
    ),
  );
  return { components };
}

// The overview draws the daily history. The archive holds closed events only, so
// it takes the ongoing incidents from the summary.
const companionEndpoint = { summary: "history.json", archive: "summary.json" }[route.screen];

async function livePage(endpoint) {
  const companion = companionEndpoint ? readJson(dataPath(companionEndpoint)).catch(() => null) : null;
  const data = await readJson(dataPath(endpoint)).catch((error) => {
    if (error instanceof Missing) hideFromSearch();
    throw error;
  });
  return { data, companion: await companion };
}

async function loadPage(endpoint) {
  try {
    return await livePage(endpoint);
  } catch (error) {
    if (!(error instanceof OriginUnavailable)) throw error;
  }

  // The gateway serves immutable documents behind a revocable manifest.
  const manifest = await readJson(dataPath("snapshot/manifest.json"), "no-store");
  const captured = Date.parse(manifest.generated_at);
  const deadline = Math.min(captured + snapshotLifetime, Date.parse(manifest.expires_at));
  if (typeof manifest.generation !== "string" || !/^[a-zA-Z0-9_-]{1,128}$/.test(manifest.generation) ||
      !Number.isFinite(deadline) || Date.now() < captured || Date.now() >= deadline) {
    throw new Error("Frozen public data is unavailable");
  }
  const base = dataPath("snapshot/" + manifest.generation + "/");
  const [data, companion] = await Promise.all([
    readJson(base + endpoint, "no-store"),
    companionEndpoint ? readJson(base + companionEndpoint, "no-store") : null,
  ]);
  if (Date.now() >= deadline || (companion && companion.page.id !== data.page.id)) {
    throw new Error("Frozen public data is unavailable");
  }
  return { data, companion, frozen: { generation: manifest.generation, capturedAt: manifest.generated_at, deadline } };
}

async function send(endpoint, body) {
  const response = await fetch(dataPath(endpoint), {
    method: "POST",
    headers: body && { "content-type": "application/json" },
    body: body && JSON.stringify(body),
    credentials: "omit", mode: source.mode, redirect: "error", signal: AbortSignal.timeout(8000),
  });
  return response.status;
}

// Both stay outside the view, which a refresh rebuilds while a visitor may be typing.
function offerSubscription(result) {
  const live = result && !result.frozen ? result.data : null;
  const offered = live?.page.email_subscriptions === true;
  document.querySelector("#subscribe-link").href = path() + (offered ? "#email-subscription" : "#subscriptions");
  if (route.screen !== "summary") return;

  const form = document.querySelector("#email-subscription");
  form.hidden = !offered;
  if (offered && !form.childElementCount) {
    form.append(subscriptionForm({ node, copy: copy.subscription, components: live.components, send }));
    if (location.hash === "#" + form.id) form.scrollIntoView();
  }

  const prompt = document.querySelector("#subscription-link");
  const token = confirmationToken(location.hash);
  if (!live || !token || prompt.dataset.token === token) return;
  prompt.dataset.token = token;
  prompt.replaceChildren(...subscriptionPrompt({
    node, copy: copy.subscription, token, page: live.page.name, send,
    done: () => history.replaceState(null, "", location.pathname + location.search),
  }));
  prompt.hidden = false;
}

function unavailable() {
  applyPage(null);
  screenTitle.hidden = false;
  historyControls.hidden = true;
  const box = node("div", "card message unavailable");
  const feedback = node("div");
  feedback.setAttribute("role", "status");
  feedback.append(node("h2", "", copy.unavailable), node("p", "", copy.failure));
  const retry = node("button", "button button-outline", copy.retry);
  retry.type = "button";
  retry.addEventListener("click", () => {
    document.querySelector("#main").focus({ preventScroll: true });
    start();
  });
  box.append(feedback, retry);
  view.replaceChildren(box);
  return copy.unavailable;
}

function checkExpiry() {
  clearTimeout(expiryTimer);
  if (!expiresAt) return;
  const remaining = expiresAt - Date.now();
  if (remaining <= 0) {
    show(null, true);
  } else {
    expiryTimer = setTimeout(checkExpiry, Math.min(remaining, 60_000));
  }
}

function frozenNotice(capturedAt) {
  const notice = node("div", "frozen");
  notice.setAttribute("role", "status");
  const text = node("p");
  text.append(node("strong", "", copy.frozen), " · " + copy.frozenAt + " ", timestamp(capturedAt));
  notice.append(icon("clock"), text);
  return notice;
}

function render({ data, companion, frozen, responseTimes }) {
  useLanguage(data.page.locale === "fr" ? "fr" : "en");
  applyPage(data.page);
  const parts = frozen ? [frozenNotice(frozen.capturedAt)] : [];
  let state;
  if (route.screen === "summary") {
    const history = usableHistory(companion, data.page.id);
    if (frozen && !history) throw new Error("Missing frozen history");
    parts.push(...summaryView(data, history, frozen, responseTimes));
    state = data.status.description;
  } else if (route.screen === "archive") {
    parts.push(...archiveView(data, companion));
  } else {
    screenTitle.hidden = true;
    document.title = data.incident.name + " · " + data.page.name;
    parts.push(eventCard(data.incident, "detail"));
    state = copy.event[data.incident.status];
  }
  view.replaceChildren(...parts);
  return [frozen ? copy.frozen : copy.live, state].filter(Boolean).join(" · ");
}

// Rebuilt elements are found again through their nearest keyed ancestor.
function place(element) {
  if (element.dataset.key) return element.dataset.key;
  const owner = element.closest("[data-key]") ?? view;
  const index = [...owner.querySelectorAll(element.localName)].indexOf(element);
  return [owner.dataset.key, element.localName, index].join(" ");
}

function readerState() {
  for (const details of view.querySelectorAll("details")) openDetails.set(place(details), details.open);
  const focused = view.contains(document.activeElement) ? document.activeElement : null;
  const anchor = scrollY > 0
    ? [...view.querySelectorAll("[data-key]")].find((element) => element.getBoundingClientRect().top >= 0)
    : null;
  return {
    focus: focused && {
      place: place(focused),
      tag: focused.localName,
      // Counted from today, since a narrower window shows fewer days.
      daysAgo: focused.localName === "input" ? focused.max - focused.value : null,
    },
    anchor: anchor && { key: anchor.dataset.key, top: anchor.getBoundingClientRect().top },
  };
}

function restoreReader({ focus, anchor }) {
  for (const details of view.querySelectorAll("details")) {
    details.open = openDetails.get(place(details)) ?? details.open;
  }
  if (focus) {
    const target = [...view.querySelectorAll(focus.tag)].find((element) => place(element) === focus.place);
    if (target && focus.daysAgo !== null) target.value = Math.max(0, target.max - focus.daysAgo);
    (target ?? document.querySelector("#main")).focus({ preventScroll: true });
  }
  if (anchor) {
    const target = [...view.querySelectorAll("[data-key]")].find((element) => element.dataset.key === anchor.key);
    if (target) scrollBy({ top: target.getBoundingClientRect().top - anchor.top, behavior: "instant" });
  }
}

function show(result, announce) {
  const key = JSON.stringify(result);
  if (key === shownResult) return;
  shownResult = key;
  activeChart?.dismiss();
  const reader = readerState();
  let state;
  try {
    state = result ? render(result) : unavailable();
  } catch {
    result = null;
    state = unavailable();
  }
  shown = result;
  offerSubscription(result);
  restoreReader(reader);
  if (announce && state !== shownState) announcement.textContent = state;
  shownState = state;
  expiresAt = result?.frozen?.deadline ?? 0;
  checkExpiry();
}

async function read(announce) {
  const current = ++readCount;
  clearTimeout(refreshTimer);
  lastRead = Date.now();
  const result = endpoint ? await loadPage(endpoint).catch(() => null) : null;
  if (current !== readCount) return;
  const pageId = result?.data?.page?.id;
  const generation = result?.frozen?.generation;
  const sameSource = pageId === shown?.data?.page?.id && shown?.frozen?.generation === generation &&
    result?.data?.page?.updated_at === shown?.data?.page?.updated_at;
  show(result && { ...result, responseTimes: sameSource ? shown?.responseTimes ?? null : null }, announce);
  scheduleRefresh();
  if (route.screen !== "summary" || !shown || !result?.data?.page?.response_times) return;

  // Charts are optional. A late or unavailable chart must leave the overview usable.
  const chartUrl = dataPath((generation ? `snapshot/${generation}/` : "") + "response-times.json");
  readJson(chartUrl, generation ? "no-store" : "default").catch(() => null).then((charts) => {
    if (current !== readCount || !shown || (expiresAt && Date.now() >= expiresAt)) return;
    show({ ...result, responseTimes: charts?.page_id === pageId ? charts : null }, false);
  });
}

function scheduleRefresh() {
  clearTimeout(refreshTimer);
  if (!endpoint || document.hidden) return;
  refreshTimer = setTimeout(() => read(true), Math.max(0, lastRead + refreshInterval - Date.now()));
}

function resume() {
  checkExpiry();
  scheduleRefresh();
}

async function start() {
  loading.textContent = copy.loading;
  loading.hidden = false;
  view.replaceChildren();
  view.setAttribute("aria-busy", "true");
  shownResult = undefined;
  await read(false);
  loading.hidden = true;
  view.setAttribute("aria-busy", "false");
}

document.querySelector("#home-link").href = path();
document.querySelector("#subscriptions").hidden = route.screen !== "summary";
if (route.screen === "missing") hideFromSearch();
announcement.id = "status-announcement";
announcement.setAttribute("aria-live", "polite");
document.querySelector("#main").append(announcement);
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") activeChart?.dismiss();
});
document.addEventListener("pointerdown", (event) => {
  if (activeChart && !activeChart.element.contains(event.target)) activeChart.dismiss();
});
themeToggle.addEventListener("click", () => {
  theme.toggle();
  labelThemeToggle();
});
theme.onBrowserChange(labelThemeToggle);
narrow.addEventListener("change", () => {
  if (!shown) return;
  shownResult = undefined;
  show(shown, false);
});
document.addEventListener("visibilitychange", resume);
window.addEventListener("hashchange", () => offerSubscription(shown));
window.addEventListener("pageshow", resume);
window.addEventListener("focus", resume);
useLanguage(navigator.language.toLowerCase().startsWith("fr") ? "fr" : "en");
applyPage(null);
// The browser looks for the target of the address before the content pushes it down.
start().then(() => document.querySelector(":target")?.scrollIntoView());
