import assert from 'node:assert/strict';
import { parseArgs } from 'node:util';
import { withBrowser } from './browser.mjs';
import { withFixture } from './capture.mjs';

const { values } = parseArgs({ options: {
  chrome: { type: 'string' },
  fixture: { type: 'string' },
} });
if (!values.chrome) throw new Error('Usage: node tools/ui-audit/check.mjs --chrome PATH [--fixture PATH]');

const workspace = '/app/o/default';
const quoted = JSON.stringify;

async function key(page, key, windowsVirtualKeyCode) {
  const event = { key, code: key, windowsVirtualKeyCode };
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
  assert.equal(await page.evaluate('document.activeElement.value'), text, `${selector} accepts typing`);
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

await withFixture(values.fixture, async fixture => {
  await withBrowser(values.chrome, fixture, async browser => {
    for (const viewport of [
      { width: 1440, height: 900, theme: 'light' },
      { width: 390, height: 844, theme: 'dark' },
    ]) {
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
