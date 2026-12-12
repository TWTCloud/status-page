(() => {
  const scope = document.querySelector('[data-access-scope]');
  const binding = document.querySelector('[data-access-binding]');
  if (scope && binding) {
    const monitor = binding.querySelector('select');
    const sync = () => {
      const push = scope.value === 'push';
      binding.hidden = !push;
      monitor.disabled = !push;
      monitor.required = push;
    };
    scope.addEventListener('change', sync);
    sync();
  }

  const memberSelect = document.querySelector('[data-access-member-select]');
  if (memberSelect) {
    for (const link of document.querySelectorAll('[data-access-member]')) {
      link.addEventListener('click', () => {
        memberSelect.value = link.dataset.accessMember;
      });
    }
  }

  const done = document.querySelector('[data-access-issued-done]');
  if (done) {
    window.addEventListener('pageshow', event => {
      if (event.persisted) window.location.replace(done.href);
    });
  }
})();
