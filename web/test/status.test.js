import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

const script = await readFile(new URL('../status.js', import.meta.url), 'utf8');

class Element {
  constructor(tag = 'div') { this.tag = tag; this.children = []; this.textContent = ''; this.className = ''; this.attributes = {}; this.innerHTML = ''; }
  setAttribute(name, value) { this.attributes[name] = value; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener() {}
}
const text = node => [node.textContent, ...node.children.map(text)].join(' ');

function documents(now = Date.now()) {
  const stamp = offset => new Date(now - offset * 1000).toISOString().replace(/\.\d{3}Z$/, 'Z');
  const current = {
    version: 1, tenant: 'acme', name: 'Acme', collectedAt: stamp(5), staleAfterSeconds: 300,
    services: [
      { id: 'website', name: 'Website', source: 'http', state: 'up', checkedAt: stamp(5), downSince: null },
      { id: 'mail', name: 'Mail', source: 'kuma', state: 'up', checkedAt: stamp(30), downSince: null },
    ],
  };
  const days = Array.from({ length: 90 }, (_, i) => ({ date: `d${i}`, uptime: i === 89 ? 97 : null, downSeconds: null }));
  const history = { version: 1, tenant: 'acme', generatedAt: stamp(60), days: 90, events: [],
    services: [{ id: 'website', name: 'Website', days }, { id: 'mail', name: 'Mail', days }] };
  return { current, history, stamp };
}

async function render({ current, history, failCurrent = false, failHistory = false, config }) {
  const elements = new Map();
  const get = selector => {
    if (!elements.has(selector)) elements.set(selector, new Element());
    return elements.get(selector);
  };
  const requested = [];
  const respond = (url, data, fail) => {
    requested.push(url);
    if (fail) return Promise.reject(new Error('offline'));
    return Promise.resolve({ ok: true, json: async () => structuredClone(data) });
  };
  const context = {
    document: { querySelector: get, createElement: tag => new Element(tag) },
    window: { STATUS_CONFIG: config },
    fetch: url => url.includes('history') ? respond(url, history, failHistory) : respond(url, current, failCurrent),
    setInterval: () => 0, Date, Number, Array, Error, Promise, structuredClone,
  };
  vm.runInNewContext(script, context);
  await new Promise(resolve => setImmediate(resolve));
  return { get, requested, context };
}

test('fresh data renders states, 90-day bars and the tenant name', async () => {
  const { current, history } = documents();
  const { get, requested } = await render({ current, history });
  assert.deepEqual(requested, ['api/v1/status.json', 'api/v1/history.json']);
  assert.equal(get('#overall-title').textContent, 'All services are operational');
  assert.equal(get('#page-title').textContent, 'Acme status');
  const row = get('#services').children[0];
  assert.match(text(row), /Website/);
  assert.match(text(row), /Operational/);
  const bar = row.children[0].children[1];
  assert.equal(bar.className, 'uptime-bar');
  assert.equal(bar.children.length, 90);
  assert.equal(bar.children[89].className, 'day-partial');
  assert.equal(bar.children[0].className, 'day-none');
  assert.match(text(row), /97\.00% uptime/);
});

test('configured URLs are used for a page hosted on a CDN', async () => {
  const { current, history } = documents();
  const config = { current: 'https://data.example.com/acme.json', history: 'https://data.example.com/acme-history.json' };
  const { requested } = await render({ current, history, config });
  assert.deepEqual(requested, [config.current, config.history]);
});

test('a stale document never looks operational', async () => {
  const { current, history, stamp } = documents();
  current.collectedAt = stamp(3600);
  const { get } = await render({ current, history });
  assert.equal(get('#overall-title').textContent, 'Data is out of date');
  assert.match(text(get('#services').children[0]), /Unknown/);
});

test('an old reading in a recent document is unknown', async () => {
  const { current, history, stamp } = documents();
  current.services[1].checkedAt = stamp(3600);
  const { get } = await render({ current, history });
  assert.equal(get('#overall-title').textContent, 'Status partly unknown');
  assert.match(text(get('#services').children[1]), /Unknown/);
});

test('a failing service and an open incident are shown; data is text only', async () => {
  const { current, history, stamp } = documents();
  current.services[0].state = 'down';
  history.events = [{ id: 'e1', kind: 'incident', title: '<img src=x>', state: 'investigating', startsAt: stamp(600), endsAt: null,
    createdAt: stamp(600), updatedAt: stamp(60), updates: [{ state: 'investigating', message: '<script>', createdAt: stamp(60) }] }];
  const { get } = await render({ current, history });
  assert.equal(get('#overall-title').textContent, 'Some services are failing');
  const event = get('#events').children[0];
  assert.equal(event.children[0].textContent, '<img src=x>');
  assert.equal(event.children[3].children[0].textContent, '<script>');
  current.services[0].state = 'up';
  const again = await render({ current, history });
  assert.equal(again.get('#overall-title').textContent, 'An incident is ongoing');
});

test('unreachable or invalid data gives an unavailable state, history failure is tolerated', async () => {
  const { current, history } = documents();
  assert.equal((await render({ current, history, failCurrent: true })).get('#overall-title').textContent, 'Status temporarily unavailable');
  const invalid = { ...current, services: [null] };
  assert.equal((await render({ current: invalid, history })).get('#overall-title').textContent, 'Status temporarily unavailable');
  const partial = await render({ current, history, failHistory: true });
  assert.equal(partial.get('#overall-title').textContent, 'All services are operational');
  assert.equal(partial.get('#events').children[0].textContent, 'Incident history unavailable.');
  assert.equal(partial.get('#refresh').disabled, false);
});

test('a failed refresh keeps the last good data and says so', async () => {
  const { current, history } = documents();
  const { get, context } = await render({ current, history });
  context.fetch = () => Promise.reject(new Error('offline'));
  await vm.runInNewContext('refresh(false)', context);
  assert.equal(get('#overall-title').textContent, 'All services are operational');
  assert.match(get('#freshness').textContent, /refresh failed/);
});
