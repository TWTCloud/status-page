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
})();
