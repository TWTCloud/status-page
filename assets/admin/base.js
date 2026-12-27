(() => {
  const toggle = document.querySelector('[data-nav-toggle]');
  const sidebar = toggle && document.getElementById(toggle.getAttribute('aria-controls'));
  if (sidebar) {
    const setExpanded = expanded => {
      sidebar.dataset.expanded = String(expanded);
      toggle.setAttribute('aria-expanded', String(expanded));
    };
    setExpanded(false);
    toggle.hidden = false;
    toggle.addEventListener('click', () => {
      setExpanded(toggle.getAttribute('aria-expanded') === 'false');
    });
    document.addEventListener('keydown', event => {
      if (event.key !== 'Escape' || toggle.getAttribute('aria-expanded') !== 'true') return;
      if (!toggle.getClientRects().length || (event.target !== toggle && !sidebar.contains(event.target))) return;
      setExpanded(false);
      toggle.focus();
    });
  }

  document.addEventListener('htmx:configRequest', ({ detail }) => {
    const token = document.querySelector('meta[name="csrf-token"]')?.content;
    const method = detail.verb.toUpperCase();
    if (!token || ['GET', 'HEAD', 'OPTIONS', 'TRACE'].includes(method)) return;
    if (new URL(detail.path, location.href).origin === location.origin) {
      detail.headers['X-CSRF-Token'] = token;
    }
  });

  const problem = document.querySelector('[data-request-problem]');
  if (problem) {
    // On window, so a screen that handles the failure on document can prevent the message.
    window.addEventListener('htmx:responseError', event => {
      if (event.defaultPrevented) return;
      const expired = event.detail.xhr.status === 401;
      problem.textContent = expired ? problem.dataset.expired : problem.dataset.failed;
      if (!expired) return;
      const link = document.createElement('a');
      link.href = '/app/sign-in';
      link.textContent = problem.dataset.signIn;
      problem.append(' ', link);
    });
    window.addEventListener('htmx:sendError', () => {
      problem.textContent = problem.dataset.offline;
    });
    window.addEventListener('htmx:afterRequest', ({ detail }) => {
      if (detail.successful) problem.textContent = '';
    });
  }

  // Words to type in a confirmation (ui::copy_word): a click copies them and returns focus to the input.
  // The console is often served over HTTP on a LAN, where navigator.clipboard does not exist.
  const copyWithSelection = (word, host) => {
    const buffer = document.createElement('textarea');
    buffer.value = word;
    buffer.readOnly = true;
    buffer.className = 'copy-word-buffer';
    // Next to the button, so that a modal dialog does not take the focus back.
    host.append(buffer);
    buffer.focus({ preventScroll: true });
    buffer.select();
    let copied = false;
    try { copied = document.execCommand('copy'); } catch { /* Refused by the browser. */ }
    buffer.remove();
    return copied;
  };

  const statusTimers = new WeakMap();
  let pressed = { x: 0, y: 0 };
  document.addEventListener('pointerdown', event => { pressed = { x: event.clientX, y: event.clientY }; }, true);
  document.addEventListener('click', async event => {
    const button = event.target.closest?.('[data-copy-word]');
    if (!button) return;
    // A mouse drag or a double click selects the word: leave the focus where it is.
    const dragged = Math.hypot(event.clientX - pressed.x, event.clientY - pressed.y) > 4;
    if (event.detail > 1 || (event.detail === 1 && dragged)) return;

    const word = button.dataset.copyWord;
    const status = button.parentElement.querySelector('[role="status"]');
    let copied = false;
    if (navigator.clipboard) {
      try { await navigator.clipboard.writeText(word); copied = true; } catch { /* Fall back below. */ }
    }
    if (!copied) copied = copyWithSelection(word, button.parentElement);

    clearTimeout(statusTimers.get(status));
    if (!copied) {
      status.textContent = '';
      button.focus({ preventScroll: true });
      getSelection().selectAllChildren(button);
      return;
    }
    status.textContent = button.dataset.copied;
    statusTimers.set(status, setTimeout(() => { status.textContent = ''; }, 2000));
    button.closest('label')?.control?.focus({ preventScroll: true });
  });
})();
