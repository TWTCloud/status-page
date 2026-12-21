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
  const memberRole = document.querySelector('[data-access-member-role]');
  if (memberSelect && memberRole) {
    const roles = new Map();
    const showCurrentRole = () => {
      memberRole.value = roles.get(memberSelect.value) ?? '';
    };
    memberSelect.addEventListener('change', showCurrentRole);
    for (const link of document.querySelectorAll('[data-access-member]')) {
      roles.set(link.dataset.accessMember, link.dataset.accessRole);
      link.addEventListener('click', () => {
        memberSelect.value = link.dataset.accessMember;
        showCurrentRole();
      });
    }
  }

  const createOrganisation = document.querySelector('[data-access-create-organisation]');
  if (createOrganisation) {
    const name = createOrganisation.elements.namedItem('name');
    const slug = createOrganisation.elements.namedItem('slug');
    let edited = slug.value !== '';
    slug.addEventListener('input', () => { edited = slug.value !== ''; });
    name.addEventListener('input', () => {
      if (edited) return;
      slug.value = name.value.normalize('NFKD').replace(/\p{Mark}/gu, '').toLowerCase()
        .replace(/[^a-z0-9]+/g, '-').replace(/^-/, '').slice(0, 64).replace(/-$/, '');
    });
  }

  const done = document.querySelector('[data-access-issued-done]');
  if (done) {
    window.addEventListener('pageshow', event => {
      if (event.persisted) window.location.replace(done.href);
    });
  }
})();
