import assert from 'node:assert/strict';
import { parseArgs } from 'node:util';
import { withBrowser } from './browser.mjs';
import { buildFixture, withFixture } from './capture.mjs';

const { values } = parseArgs({ options: {
  chrome: { type: 'string' },
  fixture: { type: 'string' },
} });
if (!values.chrome) throw new Error('Usage: node tools/ui-audit/check.mjs --chrome PATH [--fixture PATH]');

const workspace = '/app/o/default';
const quoted = JSON.stringify;
const viewports = [
  { width: 1440, height: 900, theme: 'light' },
  { width: 390, height: 844, theme: 'dark' },
];

async function key(page, key, windowsVirtualKeyCode) {
  const event = { key, code: key === ' ' ? 'Space' : key, windowsVirtualKeyCode };
  await page.send('Input.dispatchKeyEvent', {
    ...event, type: 'keyDown', ...(key === 'Enter' ? { text: '\r' } : {}),
  });
  await page.send('Input.dispatchKeyEvent', { ...event, type: 'keyUp' });
}

async function tabTo(page, selector) {
  const condition = `document.activeElement?.matches(${quoted(`${selector}:focus-visible`)})`;
  for (let tabs = 0; tabs < 90; tabs++) {
    await key(page, 'Tab', 9);
    if (await page.evaluate(condition)) return;
  }
  throw new Error(`Keyboard focus did not reach ${selector}`);
}

async function activate(page, selector) {
  await tabTo(page, selector);
  await key(page, 'Enter', 13);
}

async function type(page, selector, text) {
  await tabTo(page, selector);
  assert.ok(await page.evaluate('document.activeElement.labels?.length'), `${selector} has a label`);
  await page.send('Input.insertText', { text });
  assert.ok(await page.evaluate('document.activeElement.value') === text, `${selector} accepts typing`);
}

async function fits(page, width, name) {
  const { viewport, content } = await page.evaluate(`({
    viewport: innerWidth,
    content: document.documentElement.scrollWidth,
  })`);
  assert.equal(viewport, width);
  assert.ok(content <= viewport, `${name} overflows at ${width}px (${content}px)`);
}

async function heading(page, text) {
  await page.waitFor(`document.querySelector('h1')?.textContent.trim().includes(${quoted(text)})`);
}

async function signIn(page, account, width) {
  await page.visit('/app/sign-in', 200, '#email');
  await fits(page, width, 'Sign-in');
  await activate(page, 'a[href="#content"]');
  assert.equal(await page.evaluate('document.activeElement.id'), 'content', 'Skip link enters main');
  await type(page, '#email', account.email);
  await type(page, '#password', account.password);
  await activate(page, 'form[action="/app/sign-in"] button[type="submit"]');
  await page.waitFor('location.pathname === "/app/organisations" && document.readyState === "complete"');
}

async function monitor(page, width) {
  await page.visit(`${workspace}/monitors/new?kind=push`, 200, '#monitor-form');
  await fits(page, width, 'Monitor form');
  if (width === 390) {
    await activate(page, '[data-nav-toggle]');
    assert.equal(await page.evaluate('document.activeElement.getAttribute("aria-expanded")'), 'true');
    await key(page, 'Escape', 27);
    assert.equal(await page.evaluate('document.activeElement.getAttribute("aria-expanded")'), 'false');
    assert.equal(await page.evaluate('document.activeElement.matches("[data-nav-toggle]:focus-visible")'), true);
  }
  const name = `Keyboard monitor ${width}`;
  await type(page, '#field-name', name);
  await activate(page, '[data-save-monitor]');
  await heading(page, name);
  await fits(page, width, 'Monitor detail');
}

async function platformSettings(page, width) {
  await activate(page, 'a[href="/platform/settings"]');
  await heading(page, 'Platform settings');
  await fits(page, width, 'Platform settings');
  assert.ok(await page.evaluate(`{
    const url = document.querySelector('#platform-public-url');
    url.matches(':disabled') && url.labels.length &&
      document.getElementById('platform-public-url-source').textContent.includes('settings.json');
  }`), 'The public address is labelled and read-only with its file source');
  await type(page, '#platform-trusted-proxies', '192.0.2.1');
  await activate(page, 'form[action="/platform/settings/connection"] button[type="submit"]');
  await page.waitFor('document.activeElement?.id === "platform-trusted-proxies" && document.activeElement.matches("[aria-invalid=true]")');
  assert.equal(await page.evaluate('document.activeElement.value'), '192.0.2.1');
  assert.match(await page.evaluate('document.activeElement.getAttribute("aria-describedby")'), /-error/);
}

async function incident(page, width) {
  await page.visit(`${workspace}/incidents/new`, 200, '#incident-title');
  await fits(page, width, 'Incident form');
  const title = `Keyboard incident ${width}`;
  await type(page, '#incident-title', title);
  await type(page, '#incident-message', 'This message belongs to the disposable fixture.');
  await activate(page, 'form.status-editor .form-actions button[type="submit"]');
  await heading(page, title);
  await fits(page, width, 'Incident detail');
}

async function statusPage(page, width) {
  await page.visit(`${workspace}/pages/new`, 200, '[data-page-fields]');
  await fits(page, width, 'Page form');
  const title = `Keyboard status page ${width}`;
  await type(page, '#title', title);
  await type(page, '#slug', `keyboard-${width}`);
  await activate(page, '[data-page-fields] .form-actions button[type="submit"]');
  await page.waitFor('new URLSearchParams(location.search).get("notice") === "created"');
  assert.equal(await page.evaluate('document.querySelector("#title").value'), title, 'Draft title survived saving');
  await fits(page, width, 'Page settings');

  await page.visit('/p/example-services/', 200, '.status-banner');
  await fits(page, width, 'Public overview');
  await activate(page, 'a[href="#main"]');
  assert.equal(await page.evaluate('document.activeElement.id'), 'main', 'Public skip link enters main');
  await activate(page, '#screen-link');
  await page.waitFor('location.pathname.endsWith("/history") && document.querySelector("#view .day-group")');
  await fits(page, width, 'Public history');
}

async function setupStep(page, step, width) {
  const selector = `[data-setup-step="${step}"]`;
  await page.waitFor(`Boolean(document.querySelector(${quoted(selector)}))`);
  await fits(page, width, `Setup ${step}`);
  assert.equal(await page.evaluate('document.documentElement.lang'), 'fr');
  const unlabelled = await page.evaluate(`[...document.querySelectorAll(
    ${quoted(selector + ' :is(input:not([type=hidden]), textarea, select, button)')}
  )].filter(control => control.matches('button')
    ? !control.textContent.trim()
    : ![...control.labels].some(label => label.textContent.trim()))
    .map(control => control.name)`);
  assert.deepEqual(unlabelled, [], `Every control is named in setup step ${step}`);
}

async function setupNext(page, step, width) {
  await activate(page, 'form[action="/setup"] button[type="submit"].primary');
  await setupStep(page, step, width);
}

async function setup(page, fixture, width) {
  await page.send('Network.setExtraHTTPHeaders', { headers: { 'Accept-Language': 'fr-FR,fr;q=0.9' } });
  await page.visit('/setup', 200, '[data-setup-step=code]');
  await setupStep(page, 'code', width);
  await type(page, '#code', fixture.code);
  await tabTo(page, '#lang');
  assert.equal(await page.evaluate('document.activeElement.value'), 'fr', 'Locale follows the browser');
  await setupNext(page, 'connection', width);
  await page.send('Network.setExtraHTTPHeaders', { headers: { 'Accept-Language': 'en' } });
  assert.equal(await page.evaluate('document.querySelector("#public_url").value'), fixture.origin);

  await type(page, '#trusted_proxies', '192.0.2.1');
  await activate(page, 'form[action="/setup"] button[type="submit"].primary');
  await page.waitFor('document.activeElement?.id === "trusted_proxies" && document.activeElement.matches("[aria-invalid=true]")');
  assert.equal(await page.evaluate('document.activeElement.value'), '192.0.2.1');
  assert.match(await page.evaluate('document.activeElement.getAttribute("aria-describedby")'), /trusted_proxies-error/);
  const selectAll = { key: 'a', code: 'KeyA', windowsVirtualKeyCode: 65, modifiers: process.platform === 'darwin' ? 4 : 2 };
  await page.send('Input.dispatchKeyEvent', { ...selectAll, type: 'keyDown', commands: ['SelectAll'] });
  await page.send('Input.dispatchKeyEvent', { ...selectAll, type: 'keyUp' });
  await page.send('Input.insertText', { text: '192.0.2.0/24' });
  assert.equal(await page.evaluate('document.activeElement.value'), '192.0.2.0/24');
  await setupNext(page, 'account', width);

  await type(page, '#email', fixture.account.email);
  await type(page, '#password', fixture.account.password);
  await setupNext(page, 'organisation', width);
  await type(page, '#organisation', 'Example Operations');
  await setupNext(page, 'smtp', width);
  await type(page, '#smtp_host', 'smtp.example.com');
  await type(page, '#smtp_from', 'status@example.com');
  await setupNext(page, 'telegram', width);
  await type(page, '#telegram_token', '123:example-bot');
  await type(page, '#telegram_chat', '192001');
  await setupNext(page, 'oidc', width);
  await type(page, '#oidc_issuer', 'https://identity.example.com/');
  await type(page, '#oidc_client_id', 'example-workspace');
  await type(page, '#oidc_client_secret', 'fictitious-oidc-secret');
  await setupNext(page, 'monitor', width);
  await type(page, '#monitor_name', 'Example Portal');
  await type(page, '#monitor_url', 'https://example.com/health');
  await setupNext(page, 'page', width);
  await type(page, '#page_title', 'Example Services');
  await tabTo(page, 'input[name="publish_page"]');
  await key(page, ' ', 32);
  assert.ok(await page.evaluate('document.activeElement.checked'), 'Publication can be selected with the keyboard');
  await setupNext(page, 'review', width);
  assert.ok(await page.evaluate('document.querySelector("dl").textContent.includes("Example Services")'));
  await setupNext(page, 'completed', width);

  await activate(page, 'a[href$="/app/sign-in?lang=fr"]');
  await page.waitFor('location.pathname === "/app/sign-in" && document.querySelector("#email")');
  assert.equal(await page.evaluate('document.documentElement.lang'), 'fr');
  await type(page, '#email', fixture.account.email);
  await type(page, '#password', fixture.account.password);
  await activate(page, 'form[action="/app/sign-in"] button[type="submit"]');
  await page.waitFor('location.pathname === "/app/organisations" && document.readyState === "complete"');
  assert.equal(await page.evaluate('document.documentElement.lang'), 'fr');
  assert.ok(await page.evaluate('document.querySelector("main").textContent.includes("Example Operations")'));
}

const binary = values.fixture ?? await buildFixture();
await withFixture(binary, async fixture => {
  await withBrowser(values.chrome, fixture, async browser => {
    for (const viewport of viewports) {
      const { width, theme } = viewport;
      const page = await browser.page(viewport);
      try {
        await signIn(page, fixture.account, width);
        await platformSettings(page, width);
        await monitor(page, width);
        await incident(page, width);
        await statusPage(page, width);
        console.log(`Keyboard, focus and overflow checks passed at ${width}px (${theme}).`);
      } finally {
        await page.close();
      }
    }
  });
});

for (const viewport of viewports) {
  await withFixture(binary, async fixture => {
    await withBrowser(values.chrome, fixture, async browser => {
      const page = await browser.page(viewport);
      try {
        await setup(page, fixture, viewport.width);
        console.log(`HTTPS setup keyboard and sign-in checks passed at ${viewport.width}px (${viewport.theme}).`);
      } finally {
        await page.close();
      }
    });
  }, 'setup::serve_setup_audit');
}
