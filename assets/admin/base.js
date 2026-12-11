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
})();
