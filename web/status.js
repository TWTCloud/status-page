// Renders <tenant>.json (current state) and <tenant>-history.json (90 daily
// bars, published events). Text from the data is only ever set with
// textContent. A stale document never shows as operational.
const CURRENT_REFRESH = 60 * 1000;
const HISTORY_REFRESH = 5 * 60 * 1000;
const DEFAULT_STALE_SECONDS = 300;
const LABELS = {
  up: 'Operational', down: 'Failing', unknown: 'Unknown',
  investigating: 'Investigating', identified: 'Identified', monitoring: 'Monitoring', resolved: 'Resolved',
  scheduled: 'Scheduled', in_progress: 'In progress', completed: 'Completed',
};
const settings = window.STATUS_CONFIG || {};
const urls = { current: settings.current || 'api/v1/status.json', history: settings.history || 'api/v1/history.json' };
const $ = selector => document.querySelector(selector);
const refreshButton = $('#refresh');
const list = $('#services');
const events = $('#events');
const overall = $('#overall');
const overviewIcon = $('.overview-icon svg');
let currentData = null;
let historyData = null;
let currentFailed = false;
let historyLoadedAt = 0;

const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const optionalString = value => value === undefined || value === null || typeof value === 'string';
const STATES = ['up', 'down', 'unknown'];

function validCurrent(data) {
  return record(data) && typeof data.tenant === 'string' && typeof data.collectedAt === 'string' &&
    Array.isArray(data.services) && data.services.every(s => record(s) && typeof s.id === 'string' &&
      typeof s.name === 'string' && STATES.includes(s.state) && optionalString(s.checkedAt) && optionalString(s.downSince));
}
function validHistory(data) {
  return record(data) && Array.isArray(data.services) && Array.isArray(data.events) &&
    data.services.every(s => record(s) && typeof s.id === 'string' && Array.isArray(s.days) &&
      s.days.every(d => record(d) && typeof d.date === 'string' && (d.uptime === null || typeof d.uptime === 'number'))) &&
    data.events.every(e => record(e) && typeof e.title === 'string' && typeof e.state === 'string' &&
      ['incident', 'maintenance'].includes(e.kind) && ['startsAt', 'endsAt', 'createdAt', 'updatedAt'].every(k => optionalString(e[k])) &&
      Array.isArray(e.updates) && e.updates.every(u => record(u) && typeof u.message === 'string' &&
        typeof u.state === 'string' && optionalString(u.createdAt)));
}

function age(value) {
  const time = Date.parse(value);
  return Number.isFinite(time) ? (Date.now() - time) / 1000 : Infinity;
}
function fresh(value, limit) {
  const seconds = age(value);
  return seconds >= -30 && seconds <= limit;
}
function niceTime(value) {
  const time = value ? new Date(value) : null;
  return time && Number.isFinite(time.getTime()) ? time.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }) : 'unavailable';
}
function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}
function message(target, text) {
  target.replaceChildren(element('p', 'list-message', text));
}
function setOverall(kind, heading, detail, tag) {
  overall.className = `overview is-${kind}`;
  $('#overall-title').textContent = heading;
  $('#overall-detail').textContent = detail;
  $('#overall-indicator').textContent = tag;
  // Constant markup only.
  overviewIcon.innerHTML = kind === 'up'
    ? '<circle cx="12" cy="12" r="9"/><path d="m8.5 12 2.5 2.5 4.5-5"/>'
    : '<circle cx="12" cy="12" r="9"/><path d="M12 8v4m0 4h.01"/>';
}

function serviceState(service, stale, limit) {
  if (stale || !fresh(service.checkedAt, limit)) return 'unknown';
  return service.state;
}
function dayClass(uptime) {
  if (uptime === null) return 'day-none';
  if (uptime >= 99.9) return 'day-up';
  if (uptime >= 95) return 'day-partial';
  return 'day-down';
}
function uptimeBar(days) {
  const bar = element('div', 'uptime-bar');
  bar.setAttribute('aria-hidden', 'true');
  for (const day of days) {
    const cell = element('span', dayClass(day.uptime));
    cell.setAttribute('title', `${day.date}: ${day.uptime === null ? 'no data' : `${day.uptime}%`}`);
    bar.append(cell);
  }
  return bar;
}
function average(days) {
  const known = days.filter(d => d.uptime !== null);
  if (!known.length) return 'no data';
  return `${(known.reduce((sum, d) => sum + d.uptime, 0) / known.length).toFixed(2)}% uptime`;
}
function serviceRow(service, state) {
  const row = element('div', 'service-row');
  const main = element('div', 'service-main');
  const head = element('div', 'service-head');
  const badge = element('span', `service-state state-${state}`);
  const dot = element('span', 'state-dot');
  dot.setAttribute('aria-hidden', 'true');
  badge.append(dot, element('span', '', LABELS[state]));
  head.append(element('span', 'service-name', service.name), badge);
  main.append(head);
  const days = historyData?.services.find(s => s.id === service.id)?.days;
  if (days) {
    const legend = element('div', 'uptime-legend');
    legend.append(element('span', '', '90 days ago'), element('span', '', average(days)), element('span', '', 'Today'));
    main.append(uptimeBar(days), legend);
  }
  row.append(main);
  return row;
}

function renderEvents() {
  if (!historyData) { message(events, 'Incident history unavailable.'); return; }
  if (!historyData.events.length) { message(events, 'No incident or maintenance published in the last 90 days.'); return; }
  events.replaceChildren(...historyData.events.map(event => {
    const article = element('article', 'event');
    const kind = event.kind === 'maintenance' ? 'Maintenance' : 'Incident';
    article.append(element('h3', '', event.title),
      element('p', 'event-meta', `${kind} · ${LABELS[event.state] || 'Unknown state'} · Updated ${niceTime(event.updatedAt)}`));
    if (event.startsAt) {
      const range = event.endsAt ? `From ${niceTime(event.startsAt)} to ${niceTime(event.endsAt)}` : `Since ${niceTime(event.startsAt)}`;
      article.append(element('p', 'event-meta', range));
    }
    for (const update of event.updates) {
      const item = element('div', 'event-update');
      item.append(element('p', '', update.message), element('p', 'event-meta', `${LABELS[update.state] || 'Update'} · ${niceTime(update.createdAt)}`));
      article.append(item);
    }
    return article;
  }));
}

function render() {
  renderEvents();
  if (!currentData) {
    setOverall('unknown', 'Status temporarily unavailable', 'The status data cannot be reached right now.', 'Unknown');
    $('#freshness').textContent = 'Last check: unavailable';
    $('#service-count').textContent = '—';
    message(list, 'Services cannot be loaded. Try again in a moment.');
    return;
  }
  for (const id of ['#page-title', '#brand-name', '#footer-name']) $(id).textContent = `${currentData.name || currentData.tenant} status`;
  const limit = Number.isFinite(currentData.staleAfterSeconds) ? currentData.staleAfterSeconds : DEFAULT_STALE_SECONDS;
  const stale = !fresh(currentData.collectedAt, limit);
  const states = currentData.services.map(s => serviceState(s, stale, limit));
  const open = historyData?.events ?? [];
  const activeIncident = open.some(e => e.kind === 'incident' && ['investigating', 'identified', 'monitoring'].includes(e.state));
  const activeMaintenance = open.some(e => e.kind === 'maintenance' && e.state === 'in_progress');
  if (stale) setOverall('unknown', 'Data is out of date', 'The latest checks are too old to confirm the current state.', 'Stale');
  else if (states.includes('down')) setOverall('down', 'Some services are failing', 'One or more checks do not pass.', 'Disruption');
  else if (activeIncident) setOverall('down', 'An incident is ongoing', 'See the published updates below.', 'Incident');
  else if (activeMaintenance) setOverall('unknown', 'Maintenance in progress', 'See the published details below.', 'Maintenance');
  else if (!states.length || states.includes('unknown')) setOverall('unknown', 'Status partly unknown', 'Some services cannot be confirmed right now.', 'Checking');
  else setOverall('up', 'All services are operational', 'The latest checks all pass.', 'Operational');
  $('#freshness').textContent = `Last check: ${niceTime(currentData.collectedAt)}${stale ? ' · out of date' : ''}${currentFailed ? ' · refresh failed' : ''}`;
  $('#service-count').textContent = `${currentData.services.length} ${currentData.services.length === 1 ? 'service' : 'services'}`;
  if (currentData.services.length) list.replaceChildren(...currentData.services.map((s, i) => serviceRow(s, states[i])));
  else message(list, 'No service is configured.');
}

async function load(url, valid) {
  const response = await fetch(url, { cache: 'no-cache' });
  if (!response.ok) throw new Error('unavailable');
  const data = await response.json();
  if (!valid(data)) throw new Error('invalid');
  return data;
}
async function refresh(force = false) {
  refreshButton.disabled = true;
  try {
    try { currentData = await load(urls.current, validCurrent); currentFailed = false; } catch { currentFailed = true; }
    if (force || Date.now() - historyLoadedAt >= HISTORY_REFRESH) {
      try { historyData = await load(urls.history, validHistory); historyLoadedAt = Date.now(); } catch { /* keep the last history */ }
    }
  } finally {
    try { render(); } finally { refreshButton.disabled = false; }
  }
}
refreshButton.addEventListener('click', () => refresh(true));
setInterval(() => refresh(false), CURRENT_REFRESH);
refresh(true);
