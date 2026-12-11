"use strict";

const view = document.querySelector("#view");
const screen = document.body.dataset.screen;
const params = new URLSearchParams(location.search);
const preview = params.get("apercu");
const dateTime = new Intl.DateTimeFormat("fr-FR", {
  dateStyle: "long", timeStyle: "short", timeZone: "UTC",
});
const fullDate = new Intl.DateTimeFormat("fr-FR", { dateStyle: "long", timeZone: "UTC" });
const axisDate = new Intl.DateTimeFormat("fr-FR", { day: "numeric", month: "short", timeZone: "UTC" });
const clockTime = new Intl.DateTimeFormat("fr-FR", { timeStyle: "short", timeZone: "UTC" });
const monthName = new Intl.DateTimeFormat("fr-FR", { month: "long", year: "numeric", timeZone: "UTC" });
const percent = new Intl.NumberFormat("fr-FR", { style: "percent", maximumFractionDigits: 2 });
const componentStates = {
  operational: ["green", "Opérationnel"],
  degraded_performance: ["amber", "Performances dégradées"],
  partial_outage: ["orange", "Panne partielle"],
  major_outage: ["red", "Panne majeure"],
  under_maintenance: ["blue", "En maintenance"],
  unknown: ["gray", "Données manquantes"],
};
const eventStates = {
  investigating: ["orange", "En cours d’analyse"],
  identified: ["amber", "Cause identifiée"],
  monitoring: ["amber", "Sous surveillance"],
  resolved: ["green", "Résolu"],
  scheduled: ["blue", "Planifiée"],
  in_progress: ["blue", "En cours"],
  verifying: ["blue", "Vérifications en cours"],
  completed: ["green", "Terminée"],
};
const indicators = {
  none: ["green", "m6 12 4 4 8-8"],
  minor: ["amber", "M4 13h4l3-6 4 10 3-4h2"],
  major: ["orange", "M12 7v6m0 4h.01"],
  critical: ["red", "m8 8 8 8m0-8-8 8"],
  maintenance: ["blue", "M12 6v6l4 2"],
  unknown: ["gray", "M9 9a3 3 0 1 1 4.7 2.5c-1.6 1-1.7 1.5-1.7 2.5m0 3h.01"],
};
const impacts = {
  none: "Aucun impact", minor: "Impact mineur", major: "Impact majeur", critical: "Impact critique",
};

function node(tag, className = "", content) {
  const element = document.createElement(tag);
  if (className) element.className = className;
  if (content !== undefined) element.textContent = content;
  return element;
}

function link(href, text) {
  const element = node("a", "", text);
  element.href = href;
  return element;
}

function timestamp(value, formatter = dateTime) {
  const element = node("time", "", `${formatter.format(new Date(value))}\u00a0UTC`);
  element.dateTime = value;
  return element;
}

function formatPercent(value) {
  return value == null ? "Non mesurée" : percent.format(value / 100);
}

function state(key, vocabulary, delayed = false) {
  const [tone, label] = vocabulary[key];
  const element = node("span", "state", delayed ? `${label} · Données retardées` : label);
  element.dataset.tone = tone;
  return element;
}

function banner(status) {
  const [tone, path] = indicators[status.indicator];
  const section = node("section", "banner");
  section.dataset.tone = tone;
  const mark = node("span", "status-mark");
  mark.setAttribute("aria-hidden", "true");
  const namespace = "http://www.w3.org/2000/svg";
  const icon = document.createElementNS(namespace, "svg");
  icon.setAttribute("viewBox", "0 0 24 24");
  const line = document.createElementNS(namespace, "path");
  line.setAttribute("d", path);
  icon.append(line);
  mark.append(icon);
  section.append(mark, node("h2", "", status.description));
  return section;
}

function eventLink(event) {
  return link(`incident.html?id=${encodeURIComponent(event.id)}`, event.name);
}

function eventWhen(event) {
  const line = node("p", "meta");
  if (event.scheduled_for) {
    const sameDay = event.scheduled_for.slice(0, 10) === event.scheduled_until.slice(0, 10);
    if (sameDay) {
      line.append(
        "Le ", fullDate.format(new Date(event.scheduled_for)), ", de ",
        timestamp(event.scheduled_for, clockTime), " à ", timestamp(event.scheduled_until, clockTime),
      );
    } else {
      line.append("Du ", timestamp(event.scheduled_for), " au ", timestamp(event.scheduled_until));
    }
  } else {
    line.append(event.resolved_at ? "Résolu le " : "Mis à jour le ", timestamp(event.updated_at));
  }
  return line;
}

function eventRow(event, showUpdate) {
  const article = node("article", "event");
  const head = node("div", "event-head");
  const heading = node("h3");
  heading.append(eventLink(event));
  head.append(heading, state(event.status, eventStates));
  article.append(head, eventWhen(event));
  if (showUpdate) article.append(node("p", "event-update", event.incident_updates[0].body));
  return article;
}

function chart(service, series) {
  const result = node("div", "chart");
  if (!series) {
    result.append(node("p", "meta", "Historique de disponibilité indisponible."));
    return result;
  }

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
  let previousBar;
  let pointerInside = false;

  function select(index, show) {
    const day = series.days[index];
    const label = fullDate.format(new Date(day.date));
    const status = componentStates[day.status][1];
    const uptime = `Disponibilité : ${formatPercent(day.uptime_percent)}`;
    const downtime = `Panne : ${day.downtime_minutes == null ? "durée inconnue" : `${day.downtime_minutes} min`}`;
    const incidents = day.incidents.length
      ? day.incidents.map((incident) => incident.name).join(", ")
      : "Aucun événement publié";
    control.value = String(index);
    control.setAttribute("aria-valuetext", `${label}. ${status}. ${uptime}. ${downtime}. ${incidents}.`);
    previousBar?.classList.remove("is-selected");
    tooltip.hidden = !show;
    if (show) {
      previousBar = days[index];
      previousBar.classList.add("is-selected");
      tooltip.style.setProperty("--bar-position", `${100 * (index + 0.5) / days.length}%`);
      tooltip.replaceChildren(
        node("strong", "", label),
        node("span", "", status),
        node("span", "", `${uptime} · ${downtime}`),
        node("span", "", incidents),
      );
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
  control.addEventListener("pointerleave", () => {
    pointerInside = false;
    select(control.valueAsNumber, control.matches(":focus-visible"));
  });
  control.addEventListener("keydown", (event) => {
    if (event.key === "Escape") select(control.valueAsNumber, false);
  });
  select(days.length - 1, false);
  scrubber.append(bars, control, tooltip);

  const caption = node("div", "chart-caption");
  caption.append(
    node("span", "", axisDate.format(new Date(series.days[0].date))),
    node("strong", "", series.uptime_percent == null ? "Disponibilité non mesurée" : `${formatPercent(series.uptime_percent)} de disponibilité`),
    node("span", "", axisDate.format(new Date(series.days.at(-1).date))),
  );
  result.append(scrubber, caption);
  return result;
}

function componentRow(component, series) {
  const row = node("article", "component");
  const top = node("div", "component-head");
  top.append(node("h3", "", component.name), state(component.status, componentStates, component.data_delayed));
  row.append(top);
  if (component.description) row.append(node("p", "meta", component.description));
  row.append(chart(component, series));
  return row;
}

function uptimeSection(summary, history) {
  const section = node("section", "section");
  section.append(node("h2", "", "Disponibilité sur 90 jours"));
  const list = node("div", "component-list");
  const seriesById = new Map((history?.components ?? []).map((series) => [series.id, series]));
  const components = [...summary.components].sort((a, b) => a.position - b.position);
  for (const component of components.filter((item) => item.group_id === null)) {
    if (!component.group) {
      list.append(componentRow(component, seriesById.get(component.id)));
      continue;
    }
    const group = node("details", "component-group");
    group.open = true;
    const heading = node("summary", "", component.name);
    heading.append(state(component.status, componentStates, component.data_delayed));
    group.append(heading);
    for (const child of components.filter((item) => item.group_id === component.id)) {
      group.append(componentRow(child, seriesById.get(child.id)));
    }
    list.append(group);
  }
  section.append(list);
  const legend = node("div", "legend");
  legend.setAttribute("role", "group");
  legend.setAttribute("aria-label", "Légende des états quotidiens");
  legend.append(...Object.keys(componentStates).map((key) => state(key, componentStates)));
  section.append(legend);
  return section;
}

function mainPage(data) {
  const { summary, history } = data;
  const frozen = preview === "copie";
  if (frozen) {
    const notice = node("p", "notice frozen");
    notice.append("Copie de secours · données figées depuis le ", timestamp(summary.page.updated_at), ".");
    view.append(notice);
  }
  const last = node("p", "updated");
  last.append(frozen ? "Dernier relevé disponible le " : "Dernière mise à jour le ", timestamp(summary.page.updated_at));
  view.append(banner(summary.status), last);

  const active = summary.incidents.map((event) => eventRow(event, true));
  const maintenance = summary.scheduled_maintenances.map((event) => eventRow(event, true));
  for (const [title, rows] of [["Incidents en cours", active], ["Maintenances annoncées", maintenance]]) {
    if (!rows.length) continue;
    const section = node("section", "section");
    const list = node("div", "event-list");
    list.append(...rows);
    section.append(node("h2", "", title), list);
    view.append(section);
  }

  view.append(uptimeSection(summary, history));
  const feeds = node("nav", "subscriptions");
  feeds.setAttribute("aria-label", "Abonnement aux mises à jour");
  feeds.append(node("span", "", "S’abonner aux mises à jour"), link("data/rss.xml", "RSS"), link("data/atom.xml", "Atom"));
  view.append(feeds);
}

function archive(list) {
  const bundles = new Map();
  const events = [...list.incidents, ...list.scheduled_maintenances]
    .sort((a, b) => (b.scheduled_for ?? b.created_at).localeCompare(a.scheduled_for ?? a.created_at));
  for (const event of events) {
    const month = (event.scheduled_for ?? event.created_at).slice(0, 7);
    if (!bundles.has(month)) bundles.set(month, []);
    bundles.get(month).push(event);
  }

  const toolbar = node("div", "archive-toolbar");
  const label = node("label", "", "Mois");
  label.htmlFor = "archive-filter";
  const filter = node("select");
  filter.id = label.htmlFor;
  filter.append(new Option("Tous les mois", ""));
  const results = [];
  for (const [month, entries] of bundles) {
    const title = monthName.format(new Date(`${month}-01T00:00:00Z`));
    filter.append(new Option(title, month));
    const group = node("section", "archive-month");
    const rows = node("div", "event-list");
    rows.append(...entries.map((event) => eventRow(event, false)));
    group.append(node("h2", "", title), rows);
    results.push([month, group]);
  }
  toolbar.append(label, filter);
  if (!results.length) {
    view.append(node("p", "notice", "Aucun incident ni maintenance dans les archives."));
    return;
  }
  view.append(toolbar, ...results.map(([, group]) => group));
  filter.addEventListener("change", () => {
    for (const [month, group] of results) group.hidden = !!filter.value && filter.value !== month;
  });
}

function incidentDetail(event) {
  if (!event) {
    view.append(node("p", "notice", "Cet incident est introuvable."));
    return;
  }
  document.querySelector("#incident-title").textContent = event.name;
  document.title = `${event.name} · ${document.querySelector("[data-brand]").textContent}`;
  const meta = node("div", "event-summary");
  meta.append(state(event.status, eventStates), node("span", "meta", impacts[event.impact]));
  view.append(meta, eventWhen(event));
  if (event.components.length) {
    const names = event.components.map((component) => component.name).join(", ");
    const affected = node("p", "incident-components");
    affected.append(node("strong", "", "Services concernés"), ` · ${names}`);
    view.append(affected);
  }

  const section = node("section", "section");
  const list = node("ol", "timeline");
  for (const update of event.incident_updates) {
    const entry = node("li");
    const when = timestamp(update.display_at);
    when.className = "meta";
    entry.append(node("h3", "", eventStates[update.status][1]), when, node("p", "", update.body));
    list.append(entry);
  }
  section.append(node("h2", "", "Chronologie"), list);
  view.append(section);
}

function unavailable() {
  const notice = node("div", "notice");
  notice.setAttribute("role", "status");
  notice.append(node("p", "", "Données indisponibles"), node("p", "muted", "Impossible de récupérer l’état des services."));
  const retry = node("button", "", "Réessayer");
  retry.type = "button";
  retry.addEventListener("click", () => {
    if (preview === "indisponible") location.href = "page.html";
    else location.reload();
  });
  notice.append(retry);
  view.replaceChildren(notice);
}

async function start() {
  if (preview === "chargement") return;
  try {
    if (preview === "indisponible") throw new Error("Preview");
    const response = await fetch("data/example.json", { credentials: "omit", signal: AbortSignal.timeout(8000) });
    if (!response.ok) throw new Error("Status data unavailable");
    const data = await response.json();
    document.querySelector("[data-brand]").textContent = data.summary.page.name;
    document.querySelector("[data-description]")?.replaceChildren(data.summary.page.description);
    view.replaceChildren();

    if (screen === "page") mainPage(data);
    if (screen === "history") archive(data.incidents);
    if (screen === "incident") {
      const events = [data.summary, data.incidents].flatMap((set) => [...set.incidents, ...set.scheduled_maintenances]);
      incidentDetail(events.find((event) => event.id === params.get("id")));
    }
    if (screen === "banners") {
      const grid = node("div", "banner-grid");
      grid.append(...data.banner_variants.map(banner));
      view.append(grid);
    }
  } catch {
    unavailable();
  } finally {
    view.setAttribute("aria-busy", "false");
  }
}

start();
