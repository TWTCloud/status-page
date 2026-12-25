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

async function platformUpdates(page, fixture, width) {
  const updates = '/app/platform/updates';
  const checkButton = '[data-update-check] button[type="submit"]';
  const copyButton = '[data-update-copy="server-update-command"]';
  const { identifier } = await page.send('Page.addScriptToEvaluateOnNewDocument', { source: `
    Object.defineProperty(navigator, 'clipboard', { value: {
      writeText: async text => { window.uiAuditCopiedUpdate = text; },
    } });
  ` });
  try {
    await page.visit(updates, 200, '#update-version-heading');
    await fits(page, width, 'Platform updates without Docker');
    assert.ok(await page.evaluate(`{
      const active = document.querySelector('#app-sidebar a[aria-current="page"]');
      active?.pathname === ${quoted(updates)} &&
        document.querySelector('button[aria-describedby="update-docker-reason"]').disabled;
    }`));
    const navigation = await page.evaluate('performance.timeOrigin');
    await activate(page, checkButton);
    await page.waitFor(`
      document.querySelector('#update-check-feedback[role="status"]')?.textContent.includes('Update available') &&
      document.querySelector('#update-check-feedback').textContent.includes('1.3.0-test.42') &&
      !document.querySelector(${quoted(checkButton)}).disabled &&
      document.activeElement.matches(${quoted(checkButton)})
    `, 'Update check announced with the available version and focus restored');
    assert.equal(await page.evaluate('performance.timeOrigin'), navigation, 'Checking for updates keeps the page open');
    // The swapped copy control starts hidden and is initialized at HTMX settle time.
    await page.waitFor(`Boolean(document.querySelector(${quoted(`${copyButton}:not([hidden]):enabled`)}))`,
      'Copy button available after the update panel swap');
    await activate(page, copyButton);
    await page.waitFor(`window.uiAuditCopiedUpdate?.includes('status-page-demo') &&
      window.uiAuditCopiedUpdate === document.querySelector('#server-update-command').textContent`);
    await page.send('Network.setBlockedURLs', { urls: [new URL(`${updates}/check`, fixture.origin).href] });
    try {
      await activate(page, checkButton);
      await page.waitFor(`(() => {
        const button = document.querySelector(${quoted(checkButton)});
        const alert = document.querySelector('[data-request-problem][role="alert"]');
        return alert.textContent === alert.dataset.offline &&
          button === document.activeElement && !button.disabled && !button.hasAttribute('aria-busy');
      })()`, 'Update check restores focus and announces the network problem');
      assert.equal(await page.evaluate('performance.timeOrigin'), navigation, 'A failed update request keeps the page open');
    } finally {
      await page.send('Network.setBlockedURLs', { urls: [] });
    }
  } finally {
    await page.send('Page.removeScriptToEvaluateOnNewDocument', { identifier });
  }

  for (const id of ['updates-docker', 'updates-check-failed', 'updates-rollback',
    'updates-result-current', 'updates-result-available', 'updates-result-error']) {
    const { path } = fixture.screens.find(screen => screen.id === id);
    await page.visit(path, 200, '#update-version-heading');
    await fits(page, width, id);
  }
  const { path } = fixture.screens.find(screen => screen.id === 'updates-available');
  await page.visit(path, 200, '.update-confirm[open]');
  await fits(page, width, 'Update confirmation');
  await activate(page, '.update-confirm summary');
  await page.waitFor('!document.querySelector(".update-confirm").open');
  await key(page, 'Enter', 13);
  await page.waitFor('document.querySelector(".update-confirm").open');
  await tabTo(page, '.update-confirm button[type="submit"]');
  assert.ok(await page.evaluate(`{
    const form = document.activeElement.form;
    form.elements.confirm.value === 'true' &&
      /^sha256:[a-f0-9]{64}$/.test(form.elements.digest.value) &&
      Boolean(form.elements.csrf_token.value);
  }`), 'The update confirmation submits the specific digest with CSRF proof');
}

async function appearance(page, fixture, width) {
  for (const id of ['appearance-empty', 'appearance-error', 'appearance-populated']) {
    const { path, status = 200 } = fixture.screens.find(screen => screen.id === id);
    await page.visit(path, status, '#page-appearance');
    await fits(page, width, id);
    if (id === 'appearance-populated') {
      await page.waitFor(`
        document.querySelector('img[data-preview-logo]:not([hidden])')?.naturalWidth > 0 &&
        document.querySelector('img[data-preview-favicon]:not([hidden])')?.naturalWidth > 0
      `, 'both branding previews load');
    }
  }
}

async function organisationRoles(page, fixture, width) {
  for (const id of ['roles', 'role-edit', 'role-duplicate', 'role-delete', 'role-delete-in-use', 'members', 'platform-users',
    'platform-groups', 'platform-group']) {
    const { path } = fixture.screens.find(screen => screen.id === id);
    await page.visit(path, 200, 'main');
    await fits(page, width, id);
  }
  const { path } = fixture.screens.find(screen => screen.id === 'role-create');
  await page.visit(path, 200, '#role-name');
  await fits(page, width, 'Role creation');
  const name = `Keyboard support ${width}`;
  await type(page, '#role-name', name);
  await tabTo(page, 'input[name="permissions"][value="manage_incidents"]');
  await key(page, ' ', 32);
  assert.ok(await page.evaluate('document.activeElement.checked'), 'The incident permission can be selected');
  await activate(page, 'form[action$="/roles/new"] button[type="submit"]');
  await page.waitFor(`location.pathname.endsWith('/roles') && document.querySelector('main')?.textContent.includes(${quoted(name)})`);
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

  await page.visit(`${workspace}/monitors/new`, 200, '#http-url');
  await fits(page, width, 'HTTP monitor form');
  const httpName = `Keyboard HTTP monitor ${width}`;
  await type(page, '#field-name', httpName);
  await type(page, '#http-url', 'example.com');
  await tabTo(page, '#monitor-form input[name="active"]');
  await key(page, ' ', 32);
  assert.equal(await page.evaluate('document.activeElement.checked'), false);
  await activate(page, '[data-save-monitor]');
  await heading(page, httpName);
  const detail = await page.evaluate('location.pathname');
  assert.ok(await page.evaluate('document.querySelector("h1").parentElement.textContent.includes("https://example.com")'));
  await fits(page, width, 'HTTP monitor detail');
  await page.visit(`${detail}/edit`, 200, '#http-url');
  assert.equal(await page.evaluate('document.querySelector("#http-url").value'), 'https://example.com/');
}

async function platformSettings(page, width) {
  const menu = () => page.evaluate('[...document.querySelectorAll("#app-sidebar nav a")].map(link => link.pathname)');
  await activate(page, 'form[action="/app/organisations"]:has(input[value="default"]) button');
  await page.waitFor(`location.pathname.startsWith(${quoted(workspace)}) && document.readyState === "complete"`);
  await page.visit(`${workspace}/monitors`, 200, '#app-sidebar nav');
  const workspaceMenu = await menu();
  if (width === 390) await activate(page, '[data-nav-toggle]');
  await activate(page, 'a[href="/platform/settings"]');
  await heading(page, 'Platform settings');
  await fits(page, width, 'Platform settings');
  assert.deepEqual(await menu(), workspaceMenu, 'Platform settings uses the organisation menu');
  await page.visit('/platform/collectors', 200, '#app-sidebar nav');
  assert.deepEqual(await menu(), workspaceMenu, 'Shared collectors uses the organisation menu');
  await page.visit('/platform/settings', 200, '#platform-public-url');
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

async function platformUsers(page, width) {
  if (width === 390) await activate(page, '[data-nav-toggle]');
  await activate(page, 'a[href="/platform/users"]');
  await page.waitFor('location.pathname === "/platform/users" && document.querySelector("#platform-users")');
  await fits(page, width, 'Platform users');
  assert.ok(await page.evaluate(`{
    const rows = [...document.querySelectorAll('#platform-users tbody tr')];
    const hasStatus = (email, status) => rows.some(row => row.textContent.includes(email) && row.textContent.includes(status));
    hasStatus('owner@example.test', 'Active') && hasStatus('disabled@example.test', 'Disabled') &&
      hasStatus('new-user@example.test', 'Invitation pending');
  }`), 'Active, disabled and invited accounts have their respective states');

  const form = 'form[action="/platform/users/invitations"]';
  await type(page, '#platform-invite-email', `keyboard-${width}@example.test`);
  await activate(page, `${form} button[type="submit"]`);
  await page.waitFor('Boolean(document.querySelector("#platform-invite-code")?.textContent.trim())');
  await fits(page, width, 'Platform invitation ready to share');
}

async function organisationCreation(page, fixture, width) {
  const chooser = '/app/organisations';
  const create = `${chooser}/new`;
  const link = `a[href="${create}"]`;
  await page.setCookie(fixture.sessions.viewer);
  await page.visit(chooser);
  await fits(page, width, 'Organisation chooser without creation rights');
  assert.equal(await page.evaluate(`Boolean(document.querySelector(${quoted(link)}))`), false);
  await page.visit(create, 403);

  await page.setCookie(fixture.sessions.admin);
  await page.visit(chooser);
  await fits(page, width, 'Organisation chooser with creation rights');
  await activate(page, link);
  await page.waitFor('document.readyState === "complete" && document.querySelector("#org-name")');
  await fits(page, width, 'New organisation form');
  await type(page, '#org-name', `Example Workspace ${width}`);
  const slug = `example-workspace-${width}`;
  assert.equal(await page.evaluate('document.querySelector("#org-slug").value'), slug);
  await tabTo(page, '#org-slug');
  await tabTo(page, '#org-zone');
  assert.ok(await page.evaluate('document.activeElement.labels?.length'));
  await activate(page, `form[action="${create}"] button[type="submit"]`);
  await page.waitFor(`location.pathname.startsWith(${quoted(`/app/o/${slug}/`)}) && document.readyState === 'complete'`);
}

async function collectorPairing(page, fixture, width) {
  const { path } = fixture.screens.find(screen => screen.id === 'collector-pair');
  const { identifier } = await page.send('Page.addScriptToEvaluateOnNewDocument', { source: `
    if (location.pathname === ${quoted(path)}) {
      const request = window.fetch;
      window.fetch = (url, ...args) => {
        if (!new URL(url, location.href).pathname.endsWith('/pairing-status')) return request(url, ...args);
        const status = window.uiAuditCollectorConnected
          ? { state: 'online', tone: 'up', label: 'Online' }
          : { state: 'waiting', tone: 'pending', label: 'Waiting for pairing' };
        return Promise.resolve(Response.json(status));
      };
      Object.defineProperty(navigator, 'clipboard', { value: {
        writeText: async text => { window.uiAuditCopiedCommand = text; },
      } });
    }
  ` });
  try {
    await page.visit(path, 201, '[data-copy-command]');
    await fits(page, width, 'Collector pairing');
    await activate(page, '[data-copy-command]');
    assert.ok(await page.evaluate(`({
      command: window.uiAuditCopiedCommand,
      visible: document.querySelector('#pairing-docker').textContent,
    })`).then(({ command, visible }) =>
      command === visible && command.includes('STATUS_PAGE_AGENT_PAIRING_CODE=fixture-collector-pairing-code')
    ), 'Copy uses the complete Docker command displayed on the pairing screen');
    const navigation = await page.evaluate('performance.timeOrigin');
    await page.evaluate('window.uiAuditCollectorConnected = true');
    await page.waitFor('document.querySelector("[data-pairing-online]")?.textContent === "Online"');
    assert.equal(await page.evaluate('performance.timeOrigin'), navigation, 'First contact updates without navigation');
  } finally {
    await page.send('Page.removeScriptToEvaluateOnNewDocument', { identifier });
  }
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

async function setupProgress(page, step, width) {
  const progress = await page.evaluate(`{
    const nav = document.querySelector('.setup-steps');
    const steps = [...nav.querySelectorAll('ol > li')];
    ({ name: nav.getAttribute('aria-label'), visible: !!nav.getClientRects().length,
      count: steps.length, current: steps.findIndex(item => item.matches('[aria-current="step"]')) + 1,
      currentCount: steps.filter(item => item.matches('[aria-current="step"]')).length,
      interactive: !!nav.querySelector('a, button, [tabindex]') });
  }`);
  assert.ok(progress.name, 'The setup navigation landmark is named');
  assert.equal(progress.visible, width === 1440, 'Setup progress appears at desktop width');
  assert.equal(progress.count, 4, 'Setup progress lists all four steps');
  assert.equal(progress.current, step, 'Setup progress marks the current step');
  assert.equal(progress.currentCount, 1, 'Only one step is current');
  assert.equal(progress.interactive, false, 'Setup progress has no tab stops');

  const { nodes } = await page.send('Accessibility.getFullAXTree');
  const landmark = nodes.find(node => !node.ignored && node.role?.value === 'navigation' && node.name?.value === progress.name);
  if (width === 390) {
    assert.equal(landmark, undefined, 'The desktop landmark is hidden from the mobile accessibility tree');
    assert.ok(nodes.some(node => !node.ignored && node.name?.value === `Étape ${step} sur 4`), 'Mobile exposes the step number');
    return;
  }
  assert.ok(landmark, 'Assistive technology can find the named navigation landmark');
  const list = nodes.find(node => landmark.childIds.includes(node.nodeId) && node.role?.value === 'list');
  assert.ok(list, 'The landmark exposes the ordered list');
  assert.equal(nodes.filter(node => list.childIds.includes(node.nodeId) && node.role?.value === 'listitem').length, 4);
}

async function setupReview(page, width, origin) {
  const summary = await page.evaluate(`{
    const review = document.querySelector('.setup-review');
    ({ groups: review.querySelectorAll('h2').length,
      values: [...review.querySelectorAll('dd')].map(value => value.textContent.trim()),
      edits: [...review.querySelectorAll('button[aria-label]')].map(button => button.getAttribute('aria-label')) });
  }`);
  assert.equal(summary.groups, 3);
  assert.equal(summary.values.length, 4);
  assert.ok(summary.values.includes('Example Operations'));
  assert.ok(summary.values.includes(origin));
  assert.deepEqual(summary.edits, [
    'Modifier : Administrateur', 'Modifier : Organisation',
  ], 'Group edit buttons are named with context');
  const proxy = '#trusted_proxies';
  const detected = '192.0.2.20/32';
  assert.deepEqual(await page.evaluate(`{
    const field = document.querySelector(${quoted(proxy)});
    ({ value: field.value, required: field.required, description: field.getAttribute('aria-describedby') });
  }`), { value: detected, required: false, description: 'trusted_proxies-help' });

  if (width === 1440) {
    const pageHeight = await page.evaluate('Math.max(document.documentElement.scrollHeight, document.body.scrollHeight)');
    assert.ok(pageHeight <= 900, `The complete desktop setup review fits without scrolling (${pageHeight}px)`);
  }

  const [first, ...otherEdits] = summary.edits;
  await tabTo(page, `.setup-review button[aria-label=${quoted(first)}]`);
  const back = '.setup-actions button[value="back"]';
  const submit = '.setup-actions button.primary';
  const actions = width === 1440 ? [back, submit] : [submit, back];
  for (const selector of [...otherEdits.map(label => `.setup-review button[aria-label=${quoted(label)}]`), proxy, ...actions]) {
    await key(page, 'Tab', 9);
    assert.ok(await page.evaluate(`document.activeElement.matches(${quoted(`${selector}:focus-visible`)})`), `Review tabs next to ${selector}`);
  }

  await activate(page, '.setup-review button[aria-label="Modifier : Organisation"]');
  await setupStep(page, 'organisation', width);
  assert.equal(await page.evaluate('document.querySelector("#organisation").value'), 'Example Operations');
  await tabTo(page, '#organisation');
  await key(page, 'Enter', 13);
  await setupStep(page, 'review', width);
  assert.deepEqual(await page.evaluate('[...document.querySelectorAll(".setup-review dd")].map(value => value.textContent.trim())'), summary.values);

  await tabTo(page, proxy);
  const selectAll = { key: 'a', code: 'KeyA', windowsVirtualKeyCode: 65, modifiers: process.platform === 'darwin' ? 4 : 2 };
  await page.send('Input.dispatchKeyEvent', { ...selectAll, type: 'keyDown', commands: ['SelectAll'] });
  await page.send('Input.dispatchKeyEvent', { ...selectAll, type: 'keyUp' });
  await page.send('Input.insertText', { text: '192.0.2.1' });
  await key(page, 'Enter', 13);
  await page.waitFor('document.activeElement?.id === "trusted_proxies" && document.activeElement.matches("[aria-invalid=true]")');
  await setupProgress(page, 4, width);
  assert.equal(await page.evaluate('document.activeElement.value'), '192.0.2.1');
  assert.match(await page.evaluate('document.activeElement.getAttribute("aria-describedby")'), /trusted_proxies-error/);
  await page.send('Input.dispatchKeyEvent', { ...selectAll, type: 'keyDown', commands: ['SelectAll'] });
  await page.send('Input.dispatchKeyEvent', { ...selectAll, type: 'keyUp' });
  await page.send('Input.insertText', { text: '192.0.2.0/24' });
  assert.equal(await page.evaluate('document.activeElement.value'), '192.0.2.0/24');
}

async function setupNext(page, step, width) {
  await activate(page, 'form[action="/setup"] button[type="submit"].primary');
  await setupStep(page, step, width);
}

async function setup(page, fixture, width) {
  await page.send('Network.setExtraHTTPHeaders', { headers: { 'Accept-Language': 'fr-FR,fr;q=0.9' } });
  await page.visit('/setup', 200, '[data-setup-step=code]');
  await setupStep(page, 'code', width);
  await setupProgress(page, 1, width);
  await type(page, '#code', fixture.code);
  await tabTo(page, '#lang');
  assert.equal(await page.evaluate('document.activeElement.value'), 'fr', 'Locale follows the browser');
  await setupNext(page, 'role', width);
  await setupProgress(page, 1, width);
  const { nodes: roleNodes } = await page.send('Accessibility.getFullAXTree');
  for (const [name, description] of [
    ['Serveur', /^Installe l’administration/],
    ['Collecteur pour un serveur existant', /^Ajoute une machine/],
  ]) {
    const button = roleNodes.find(node => !node.ignored && node.role?.value === 'button' && node.name?.value === name);
    assert.match(button?.description?.value ?? '', description, `${name} has an accessible description`);
  }
  await activate(page, 'button[name="role"][value="collector"]');
  await setupStep(page, 'collector', width);
  assert.ok(await page.evaluate('!document.querySelector(".setup-steps, .setup-progress")'), 'Collector setup has no server step indicators');
  await activate(page, '.setup-actions button[value="back"]');
  await setupStep(page, 'role', width);
  await activate(page, 'button[name="role"][value="server"]');
  await setupStep(page, 'account', width);
  await page.send('Network.setExtraHTTPHeaders', { headers: { 'Accept-Language': 'en' } });
  await setupProgress(page, 2, width);
  await type(page, '#email', fixture.account.email);
  await type(page, '#password', fixture.account.password);
  await setupNext(page, 'organisation', width);
  await setupProgress(page, 3, width);
  await type(page, '#organisation', 'Example Operations');
  await setupNext(page, 'review', width);
  await setupProgress(page, 4, width);
  await setupReview(page, width, fixture.origin);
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

  await page.visit(`${workspace}/monitors`, 200, '#getting-started');
  await fits(page, width, 'Getting started');
  const checklist = await page.evaluate('[...document.querySelectorAll("#getting-started li a")].map(link => link.textContent.trim())');
  assert.equal(checklist.length, 6);
  assert.ok(checklist.includes('Installer un collecteur sur une autre machine'));
  const { nodes } = await page.send('Accessibility.getFullAXTree');
  assert.ok(nodes.some(node => !node.ignored && node.role?.value === 'region' && node.name?.value === 'Premiers pas'));
  const newCollector = `${workspace}/collectors/new`;
  await activate(page, `#getting-started a[href="${newCollector}"]`);
  await page.waitFor(`location.pathname === ${quoted(newCollector)} && document.querySelector('#collector-name')`);
  await page.visit(`${workspace}/monitors`, 200, '#getting-started');
  await activate(page, '#getting-started button');
  await page.waitFor('document.readyState === "complete" && !document.querySelector("#getting-started")');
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
        await platformUsers(page, width);
        await organisationRoles(page, fixture, width);
        await platformUpdates(page, fixture, width);
        await appearance(page, fixture, width);
        await collectorPairing(page, fixture, width);
        await monitor(page, width);
        const results = fixture.screens.find(screen => screen.id === 'monitor-results');
        await page.visit(results.path, 200, '.measurement-intervals');
        await fits(page, width, 'Monitor measurements');
        if (width === 1440) {
          assert.ok(await page.evaluate(
            'document.querySelector("#app-sidebar").getBoundingClientRect().bottom + scrollY >= document.body.scrollHeight - 1'
          ), 'The desktop menu background covers the length of the page');
        }
        await incident(page, width);
        await statusPage(page, width);
        await organisationCreation(page, fixture, width);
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
