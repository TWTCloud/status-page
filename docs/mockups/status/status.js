"use strict";

const view = document.querySelector("#view");
const screen = document.body.dataset.screen;
const params = new URLSearchParams(location.search);
const preview = params.get("apercu");
const snapshotLifetime = 24 * 60 * 60 * 1000;
let dismissDailyTooltip;
const dateTime = new Intl.DateTimeFormat("fr-FR", {
  dateStyle: "medium", timeStyle: "short", timeZone: "UTC",
});
const fullDate = new Intl.DateTimeFormat("fr-FR", { dateStyle: "long", timeZone: "UTC" });
const shortDate = new Intl.DateTimeFormat("fr-FR", { day: "numeric", month: "short", timeZone: "UTC" });
const yearDate = new Intl.DateTimeFormat("fr-FR", {
  day: "numeric", month: "short", year: "numeric", timeZone: "UTC",
});
const clockTime = new Intl.DateTimeFormat("fr-FR", { timeStyle: "short", timeZone: "UTC" });
const percent = new Intl.NumberFormat("fr-FR", { style: "percent", maximumFractionDigits: 2 });

const componentStates = {
  operational: ["ok", "check", "Opérationnel"],
  degraded_performance: ["warn", "pulse", "Performances dégradées"],
  partial_outage: ["partial", "minus", "Panne partielle"],
  major_outage: ["outage", "cross", "Panne majeure"],
  under_maintenance: ["info", "clock", "En maintenance"],
  unknown: ["unknown", "question", "Données manquantes"],
};
const eventStates = {
  investigating: ["info", "search", "En cours d’analyse"],
  identified: ["warn", "target", "Cause identifiée"],
  monitoring: ["info", "pulse", "Sous surveillance"],
  resolved: ["ok", "check", "Résolu"],
  scheduled: ["info", "clock", "Planifiée"],
  in_progress: ["info", "clock", "En cours"],
  verifying: ["info", "search", "Vérifications en cours"],
  completed: ["ok", "check", "Terminée"],
};
const indicators = {
  none: componentStates.operational,
  minor: componentStates.degraded_performance,
  major: componentStates.partial_outage,
  critical: componentStates.major_outage,
  maintenance: componentStates.under_maintenance,
  unknown: componentStates.unknown,
};
const impacts = {
  none: "Aucun impact", minor: "Impact mineur", major: "Impact majeur", critical: "Impact critique",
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
};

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
  const path = document.createElementNS(namespace, "path");
  path.setAttribute("d", paths[name]);
  svg.append(path);
  return svg;
}

function timestamp(value, formatter = dateTime) {
  const time = node("time", "", `${formatter.format(new Date(value))}\u00a0UTC`);
  time.dateTime = value;
  return time;
}

function dateLabel(value, formatter) {
  const time = node("time", "", formatter.format(new Date(value)));
  time.dateTime = value;
  return time;
}

function formatPercent(value) {
  return value == null ? "Non mesurée" : percent.format(value / 100);
}

function banner(status, updatedAt) {
  const [tone, symbol] = indicators[status.indicator];
  const box = node("div", "card status-banner");
  box.dataset.tone = tone;
  const message = node("p", "status-line");
  message.append(icon(symbol), node("span", "", status.description));
  box.append(message);
  if (updatedAt) {
    const meta = node("p", "meta");
    meta.append("Mis à jour le ", timestamp(updatedAt));
    box.append(meta);
  }
  return box;
}

function eventLink(event) {
  const anchor = node("a", "", event.name);
  anchor.href = `incident.html?id=${encodeURIComponent(event.id)}`;
  return anchor;
}

function eventWhen(event) {
  const when = node("span");
  if (!event.scheduled_for) {
    when.append(timestamp(event.created_at));
  } else if (event.scheduled_for.slice(0, 10) === event.scheduled_until.slice(0, 10)) {
    when.append(
      dateLabel(event.scheduled_for.slice(0, 10), yearDate),
      ", de ", timestamp(event.scheduled_for, clockTime), " à ", timestamp(event.scheduled_until, clockTime),
    );
  } else {
    when.append("Du ", timestamp(event.scheduled_for), " au ", timestamp(event.scheduled_until));
  }
  return when;
}

function eventTag(status) {
  const [tone, symbol, label] = eventStates[status];
  const tag = node("span", "event-tag");
  tag.dataset.tone = tone;
  tag.append(icon(symbol), node("span", "", label));
  return tag;
}

function eventTimeline(event, isDetail) {
  const sequence = node("div", "event-timeline");
  if (isDetail) sequence.append(node("h2", "", "Chronologie"));
  const list = node("ol", "timeline");
  list.setAttribute("role", "list");
  list.setAttribute("aria-label", "Mises à jour, les plus récentes en premier");
  for (const update of event.incident_updates) {
    const [tone, symbol, label] = eventStates[update.status];
    const marker = node("span", "timeline-marker");
    marker.dataset.tone = tone;
    marker.setAttribute("aria-hidden", "true");
    marker.append(icon(symbol));
    const time = timestamp(update.display_at);
    time.className = "meta";
    const step = node("li", "timeline-step");
    step.append(marker, node(isDetail ? "h3" : "h4", "", label), time, node("p", "", update.body));
    list.append(step);
  }
  sequence.append(list);
  return sequence;
}

function eventCard(event, mode) {
  const isDetail = mode === "detail";
  const card = node("article", mode === "summary" ? "card event-card" : "card event-card timeline-card");
  const heading = node("header", "event-heading");
  const headerText = node("div");
  const title = node(isDetail ? "h1" : "h3");
  title.append(isDetail ? event.name : eventLink(event));
  const when = node("p", "meta event-meta");
  when.append(eventWhen(event));
  if (isDetail) when.append(node("span", "", impacts[event.impact]));
  headerText.append(title, when);
  if (event.components.length) {
    const affected = node("p", "meta affected");
    const names = event.components.map((component) => component.name).join(", ");
    affected.append(node("strong", "", "Composants concernés"), ` : ${names}`);
    headerText.append(affected);
  }
  heading.append(headerText, eventTag(event.status));
  card.append(heading);
  if (mode === "summary") {
    card.append(node("p", "event-excerpt", event.incident_updates[0].body));
  } else {
    card.append(eventTimeline(event, isDetail));
  }
  return card;
}

function activeSection(title, events) {
  const section = node("section", "page-section");
  const cards = node("div", "events");
  cards.append(...events.map((event) => eventCard(event, "summary")));
  section.append(node("h2", "", title), cards);
  return section;
}

function chart(service, series) {
  if (!series) return node("p", "meta", "Historique de disponibilité indisponible.");

  const scrubber = node("div", "scrubber");
  const bars = node("div", "daily-bars");
  bars.setAttribute("aria-hidden", "true");
  const days = series.days.map((day) => {
    const bar = node("span", "day-bar");
    bar.dataset.tone = componentStates[day.status][0];
    return bar;
  });
  bars.append(...days);

  const control = node("input", "day-input");
  control.type = "range";
  control.min = "0";
  control.max = String(days.length - 1);
  control.value = control.max;
  control.setAttribute("aria-label", `Disponibilité quotidienne · ${service.name}`);

  const tooltip = node("div", "day-tooltip");
  tooltip.hidden = true;
  tooltip.setAttribute("aria-hidden", "true");
  let activeBar;
  let pointerInside = false;
  const dismiss = () => select(control.valueAsNumber, false);

  function select(index, show) {
    const day = series.days[index];
    const date = fullDate.format(new Date(day.date));
    const [tone, , state] = componentStates[day.status];
    const uptime = `Disponibilité : ${formatPercent(day.uptime_percent)}`;
    const downtime = `Panne : ${day.downtime_minutes == null ? "durée inconnue" : `${day.downtime_minutes} min`}`;
    const incidents = day.incidents.map((incident) => incident.name).join(", ") || "Aucun événement publié";
    control.value = String(index);
    control.setAttribute("aria-valuetext", `${date}. ${state}. ${uptime}. ${downtime}. ${incidents}.`);
    activeBar?.classList.remove("is-selected");
    tooltip.hidden = !show;
    if (show) {
      if (dismissDailyTooltip !== dismiss) dismissDailyTooltip?.();
      dismissDailyTooltip = dismiss;
      activeBar = days[index];
      activeBar.classList.add("is-selected");
      tooltip.dataset.tone = tone;
      tooltip.style.setProperty("--bar-position", `${100 * (index + 0.5) / days.length}%`);
      tooltip.replaceChildren(
        node("strong", "", date),
        node("span", "day-state", state),
        node("span", "", `${uptime} · ${downtime}`),
        node("span", "", incidents),
      );
    } else if (dismissDailyTooltip === dismiss) {
      dismissDailyTooltip = undefined;
    }
  }

  const showSelected = () => select(control.valueAsNumber, true);
  control.addEventListener("input", showSelected);
  control.addEventListener("focus", showSelected);
  control.addEventListener("blur", () => select(control.valueAsNumber, pointerInside));
  control.addEventListener("pointermove", (event) => {
    if (event.pointerType !== "mouse" || event.buttons) return;
    pointerInside = true;
    const rect = bars.getBoundingClientRect();
    const relative = Math.floor((event.clientX - rect.left) / rect.width * days.length);
    select(Math.max(0, Math.min(relative, days.length - 1)), true);
  });
  control.addEventListener("pointerup", (event) => {
    if (event.pointerType !== "mouse") showSelected();
  });
  scrubber.addEventListener("pointerleave", (event) => {
    if (event.pointerType !== "mouse") return;
    pointerInside = false;
    select(control.valueAsNumber, control.matches(":focus-visible"));
  });
  select(days.length - 1, false);
  scrubber.append(bars, control, tooltip);
  return scrubber;
}

function componentRow(component, series) {
  const [tone, symbol, label] = componentStates[component.status];
  const status = component.data_delayed ? `${label} · Données retardées` : label;
  const row = node("article", "component-row");
  const heading = node("div", "component-heading");
  const name = node("div", "component-label");
  name.dataset.tone = tone;
  const title = node("h3", "", component.name);
  title.append(node("span", "sr-only", ` · ${status}`));

  const info = node("details", "component-info");
  info.setAttribute("name", "component-information");
  const trigger = node("summary");
  trigger.append(icon("info"), node("span", "sr-only", `Informations sur ${component.name}`));
  const popover = node("div", "component-popover");
  popover.append(node("strong", "", status));
  if (component.description) popover.append(node("p", "", component.description));
  info.append(trigger, popover);
  info.addEventListener("keydown", (event) => {
    if (event.key === "Escape") info.open = false;
  });
  name.append(icon(symbol), title, info);
  const availability = series?.uptime_percent == null ? "Disponibilité non mesurée" : `${formatPercent(series.uptime_percent)} de disponibilité`;
  heading.append(name, node("p", "availability", availability));
  row.append(heading, chart(component, series));
  return row;
}

function systemPanel(summary, history) {
  const section = node("section", "system-panel");
  section.setAttribute("aria-labelledby", "system-title");
  const panel = node("div", "card");
  const header = node("div", "system-heading");
  const heading = node("h2", "", "État du système");
  heading.id = "system-title";
  header.append(heading);
  const historyDays = history?.components[0]?.days;
  if (historyDays?.length) {
    const from = historyDays[0].date;
    const to = historyDays.at(-1).date;
    const date = node("p", "period");
    date.append(
      node("span", "sr-only", "Période en UTC : "),
      dateLabel(from, from.slice(0, 4) === to.slice(0, 4) ? shortDate : yearDate), " – ", dateLabel(to, yearDate),
    );
    header.append(date);
  }
  panel.append(header);

  const seriesById = new Map((history?.components ?? []).map((series) => [series.id, series]));
  const components = [...summary.components].sort((a, b) => a.position - b.position);
  for (const entry of components.filter((item) => item.group_id === null)) {
    if (!entry.group) {
      panel.append(componentRow(entry, seriesById.get(entry.id)));
      continue;
    }
    const children = components.filter((item) => item.group_id === entry.id);
    const group = node("details", "component-group");
    group.open = true;
    const label = node("summary");
    label.append(
      node("strong", "", entry.name), icon("chevron"),
      node("span", "meta", `${children.length} composant${children.length === 1 ? "" : "s"}`),
    );
    group.append(label, ...children.map((child) => componentRow(child, seriesById.get(child.id))));
    panel.append(group);
  }

  const legend = node("ul", "legend");
  legend.setAttribute("role", "list");
  legend.setAttribute("aria-label", "Légende des états quotidiens");
  for (const [tone, , label] of Object.values(componentStates)) {
    const entry = node("li");
    entry.dataset.tone = tone;
    const bar = node("i");
    bar.setAttribute("aria-hidden", "true");
    entry.append(bar, label);
    legend.append(entry);
  }
  section.append(panel, legend);
  return section;
}

function mainPage(data) {
  const { summary, history } = data;
  const frozen = preview === "copie";
  if (frozen) {
    const snapshotTimestamp = Date.parse(summary.page.updated_at);
    const simulatedNow = params.has("heure") ? Date.parse(params.get("heure")) : snapshotTimestamp + 60 * 60 * 1000;
    const age = simulatedNow - snapshotTimestamp;
    if (!Number.isFinite(age) || age < 0 || age >= snapshotLifetime) {
      unavailable();
      return;
    }
    const notice = node("div", "frozen");
    const text = node("p");
    text.append(node("strong", "", "Copie de secours"), " · figée le ", timestamp(summary.page.updated_at));
    notice.append(icon("clock"), text);
    view.append(notice);
    setTimeout(unavailable, snapshotLifetime - age);
  }
  view.append(banner(summary.status, frozen ? null : summary.page.updated_at));
  if (summary.incidents.length) view.append(activeSection("Incidents en cours", summary.incidents));
  if (summary.scheduled_maintenances.length) {
    view.append(activeSection("Maintenances annoncées", summary.scheduled_maintenances));
  }
  view.append(systemPanel(summary, history));
}

function dateField(text, value) {
  const label = node("label", "", text);
  const input = node("input");
  input.type = "date";
  input.value = value;
  label.append(input);
  return { label, input };
}

function archive(list) {
  const byDay = new Map();
  const events = [...list.incidents, ...list.scheduled_maintenances]
    .sort((a, b) => (b.scheduled_for ?? b.created_at).localeCompare(a.scheduled_for ?? a.created_at));
  for (const event of events) {
    const day = (event.scheduled_for ?? event.created_at).slice(0, 10);
    if (!byDay.has(day)) byDay.set(day, []);
    byDay.get(day).push(event);
  }

  const feedback = node("p", "card message", "Aucun incident ni maintenance dans les archives.");
  feedback.setAttribute("role", "status");
  if (!byDay.size) {
    view.append(feedback);
    return;
  }

  const days = [...byDay.keys()];
  const from = dateField("Du", days.at(-1));
  const to = dateField("Au", days[0]);
  const filter = document.querySelector("#history-controls");
  filter.className = "history-filter";
  filter.setAttribute("role", "group");
  filter.setAttribute("aria-label", "Filtrer par date en UTC");
  filter.append(from.label, to.label);
  filter.hidden = false;

  const sections = [];
  for (const [day, entries] of byDay) {
    const section = node("section", "day-group");
    const heading = node("h2", "day-heading");
    heading.append(dateLabel(day, yearDate));
    const cards = node("div", "events");
    cards.append(...entries.map((event) => eventCard(event, "history")));
    section.append(heading, cards);
    sections.push([day, section]);
    view.append(section);
  }
  feedback.hidden = true;
  view.append(feedback);

  function applyDateFilter() {
    const start = from.input.value;
    const end = to.input.value;
    const invalid = !!start && !!end && start > end;
    let visible = 0;
    for (const [day, section] of sections) {
      section.hidden = invalid || (!!start && day < start) || (!!end && day > end);
      if (!section.hidden) visible += 1;
    }
    feedback.textContent = invalid
      ? "La date de début doit précéder la date de fin."
      : "Aucun incident ni maintenance sur cette période.";
    feedback.hidden = visible > 0;
  }
  from.input.addEventListener("change", applyDateFilter);
  to.input.addEventListener("change", applyDateFilter);
}

function incidentDetail(event, name) {
  if (!event) {
    view.append(node("p", "card message", "Cet incident est introuvable."));
    return;
  }
  document.querySelector("#detail-placeholder-title").hidden = true;
  document.title = `${event.name} · ${name}`;
  view.append(eventCard(event, "detail"));
}

function unavailable() {
  const box = node("div", "card message");
  const detail = node("p", "", "Impossible de récupérer l’état des services.");
  detail.setAttribute("role", "status");
  const retry = node("button", "button button-outline", "Réessayer");
  retry.type = "button";
  retry.addEventListener("click", () => {
    if (preview) location.href = "page.html";
    else location.reload();
  });
  box.append(node("h2", "", "Données indisponibles"), detail, retry);
  view.replaceChildren(box);
}

async function start() {
  if (preview === "chargement") return;
  try {
    if (preview === "indisponible") {
      unavailable();
      return;
    }
    const response = await fetch("data/example.json", { credentials: "omit", signal: AbortSignal.timeout(8000) });
    if (!response.ok) throw new Error("Status data unavailable");
    const data = await response.json();
    const page = data.summary.page;
    document.querySelector("[data-brand]").textContent = page.name;
    document.querySelector("[data-public-host]").textContent = new URL(page.url).host;
    view.replaceChildren();

    if (screen === "page") mainPage(data);
    if (screen === "history") archive(data.incidents);
    if (screen === "incident") {
      const events = [data.summary, data.incidents].flatMap((set) => [...set.incidents, ...set.scheduled_maintenances]);
      incidentDetail(events.find((event) => event.id === params.get("id")), page.name);
    }
    if (screen === "banners") {
      const list = node("div", "banner-list");
      list.append(...data.banner_variants.map((status) => banner(status)));
      view.append(list);
    }
  } catch {
    unavailable();
  } finally {
    view.setAttribute("aria-busy", "false");
  }
}

document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") dismissDailyTooltip?.();
});
start();
