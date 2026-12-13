(() => {
  const params = new URLSearchParams(location.search);
  const state = params.get('etat');
  const page = params.get('page');
  const empty = state === 'vide';
  document.querySelectorAll('[data-list-content]').forEach(section => { section.hidden = empty; });
  document.querySelectorAll('[data-empty-state]').forEach(section => { section.hidden = !empty; });
  if (state === 'erreur') {
    const summary = document.querySelector('[data-error-summary]');
    const input = document.querySelector('[data-error-field]');
    if (summary && input) {
      summary.hidden = false;
      input.value = 'Services Publics';
      input.setAttribute('aria-invalid', 'true');
      input.setAttribute('aria-describedby', 'slug-aide slug-erreur');
      document.getElementById('slug-erreur').hidden = false;
      summary.focus();
      input.form.addEventListener('submit', () => {
        summary.hidden = true;
        input.removeAttribute('aria-invalid');
        input.setAttribute('aria-describedby', 'slug-aide');
        document.getElementById('slug-erreur').hidden = true;
      }, { once: true });
    }
  }

  const appearance = document.querySelector('[data-appearance]');
  if (appearance) {
    const form = document.querySelector('[data-page-fields]');
    const refresh = () => {
      const color = document.getElementById('accent').value.trim();
      appearance.style.setProperty('--preview-accent', /^#[\da-f]{6}$/i.test(color) ? color : '#28664d');
      appearance.querySelector('[data-logo]').hidden = !document.getElementById('logo').value.trim();
      appearance.querySelector('[data-preview-title]').textContent = document.getElementById('titre').value || 'Titre de la page';
      appearance.querySelector('[data-preview-description]').textContent = document.getElementById('description').value;
    };
    const titles = { documentation: 'Documentation', 'services-internes': 'Services internes' };
    const settings = document.querySelector('[data-page-name]');
    if (settings) {
      const current = Object.hasOwn(titles, page) ? titles[page] : 'Services publics';
      settings.textContent = current;
      if (current !== 'Services publics') {
        form.elements.title.value = current;
        form.elements.slug.value = page;
        form.elements.description.value = page === 'documentation'
          ? 'Disponibilité de la documentation publique.'
          : 'État des services réservés aux équipes.';
        form.elements.locale.value = page === 'documentation' ? 'en' : 'fr';
        form.elements.visibility.value = 'unlisted';
        document.querySelector('[data-public-address]').textContent = `status.example.com/p/${page}`;
      }
      const setPublished = published => {
        document.querySelectorAll('[data-published-page]').forEach(element => { element.hidden = !published; });
        document.querySelectorAll('[data-draft-page]').forEach(element => { element.hidden = published; });
      };
      setPublished(page !== 'services-internes');
      document.querySelectorAll('[data-page-action]').forEach(action => {
        action.addEventListener('submit', () => {
          setPublished(action.dataset.pageAction === 'publish');
          settings.setAttribute('tabindex', '-1');
          settings.focus();
        });
      });
    }
    form.addEventListener('input', refresh);
    refresh();
  }

  const links = document.querySelector('[data-footer-links]');
  if (links) {
    let count = links.children.length;
    const add = document.querySelector('[data-add-link]');
    add.addEventListener('click', () => {
      count += 1;
      const row = document.getElementById('lien-modele').content.cloneNode(true);
      row.querySelectorAll('input').forEach(input => {
        input.id = `lien-${input.dataset.kind}-${count}`;
        row.querySelector(`label[data-for="${input.dataset.kind}"]`).htmlFor = input.id;
      });
      links.append(row);
      links.lastElementChild.querySelector('input').focus();
    });
    links.addEventListener('click', event => {
      const button = event.target.closest('[data-remove-link]');
      if (!button) return;
      button.closest('.status-link-pair').remove();
      add.focus();
    });
  }

  const filter = document.querySelector('[data-incident-filter]');
  if (filter) {
    const tabs = [...document.querySelectorAll('[data-incidents-tab]')];
    const view = tabs.some(tab => tab.dataset.incidentsTab === params.get('vue')) ? params.get('vue') : 'actifs';
    if ([...filter.options].some(option => option.value === page)) filter.value = page;
    const apply = () => {
      document.querySelectorAll('[data-incident-section]').forEach(section => {
        section.hidden = section.dataset.incidentSection !== view;
        const entries = [...section.querySelectorAll('[data-page]')];
        entries.forEach(entry => { entry.hidden = Boolean(filter.value) && entry.dataset.page !== filter.value; });
        section.querySelector('[data-no-results]').hidden = entries.some(entry => !entry.hidden);
      });
      const target = new URL(location.href);
      if (filter.value) target.searchParams.set('page', filter.value);
      else target.searchParams.delete('page');
      if (location.protocol !== 'file:') window.history.replaceState(null, '', target);
      tabs.forEach(tab => {
        if (tab.dataset.incidentsTab === view) tab.setAttribute('aria-current', 'page');
        else tab.removeAttribute('aria-current');
        const target = new URL(tab.href);
        if (filter.value) target.searchParams.set('page', filter.value);
        else target.searchParams.delete('page');
        tab.href = target;
      });
    };
    filter.form.addEventListener('submit', event => {
      event.preventDefault();
      apply();
      filter.focus();
    });
    apply();
  }

  // This fixture previews text with DOM text nodes. The plan uses the real
  // server-side public converter to preview the full supported subset.
  document.querySelectorAll('[data-markdown]').forEach(editor => {
    const preview = document.getElementById(editor.dataset.markdown);
    const refresh = () => {
      const text = editor.value.trim()
        .replace(/!\[([^\]]*)\]\([^)]*\)/g, '$1')
        .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
        .replace(/\*\*([^*]+)\*\*/g, '$1')
        .replace(/^\s*[-#]+\s?/gm, '');
      preview.textContent = text || 'Le message apparaîtra ici.';
    };
    editor.addEventListener('input', refresh);
    refresh();
  });

  const base = document.querySelector('[data-template-choice]');
  if (base) {
    base.addEventListener('change', () => {
      const choice = base.selectedOptions[0];
      document.getElementById('incident-titre').value = choice.dataset.title || '';
      document.querySelector(`input[name="impact"][value="${choice.dataset.impact || 'minor'}"]`).checked = true;
      const message = document.getElementById('incident-message');
      message.value = choice.dataset.body || '';
      message.dispatchEvent(new Event('input'));
    });
  }

  const incidentPage = document.getElementById('incident-page');
  if (incidentPage) {
    incidentPage.addEventListener('change', () => {
      document.querySelector('[data-incident-destination]').textContent = incidentPage.value;
      document.querySelectorAll('[data-affected-page]').forEach(list => {
        list.hidden = list.dataset.affectedPage !== incidentPage.value;
        list.disabled = list.hidden;
      });
    });
  }

  const timeline = document.getElementById('incident-chronologie');
  if (timeline) {
    const header = document.querySelector('[data-detail-title]');
    const badge = document.querySelector('[data-incident-status]');
    const unpublishedPage = page === 'services-internes';
    const setIncidentState = next => {
      const draft = next === 'brouillon';
      const resolved = next === 'resolu';
      document.querySelectorAll('[data-draft-incident]').forEach(element => { element.hidden = !draft; });
      document.querySelectorAll('[data-public-incident]').forEach(element => { element.hidden = draft; });
      document.querySelectorAll('[data-active-incident]').forEach(element => { element.hidden = draft || resolved; });
      document.querySelectorAll('[data-resolved-incident]').forEach(element => { element.hidden = !resolved; });
      document.querySelectorAll('[data-incident-override]').forEach(element => { element.hidden = resolved; });
      document.querySelectorAll('[data-draft-blocked]').forEach(element => { element.hidden = !draft || !unpublishedPage; });
      document.querySelector('[data-timeline-form="publish"] button').disabled = unpublishedPage;
      badge.textContent = draft ? 'Brouillon' : resolved ? 'Résolu' : 'Identifié';
      badge.className = `status ${draft ? 'paused' : resolved ? 'up' : 'pending'}`;
    };
    const append = (label, text, date = 'À l’instant · simulation') => {
      const entry = document.createElement('li');
      const row = document.createElement('div');
      row.className = 'cluster spread';
      const title = document.createElement('h3');
      title.textContent = label;
      const time = document.createElement('span');
      time.className = 'small muted';
      time.textContent = date;
      const message = document.createElement('p');
      message.textContent = text;
      row.append(title, time);
      entry.append(row, message);
      timeline.prepend(entry);
    };
    if (state === 'brouillon') {
      document.querySelector('[data-active-update]').remove();
      if (unpublishedPage) {
        header.textContent = 'Erreur de recherche';
        const pageLink = document.querySelector('[data-detail-page]');
        pageLink.textContent = 'Services internes';
        pageLink.href = 'page-reglages.html?page=services-internes';
        document.querySelector('[data-detail-impact]').textContent = 'Impact mineur';
        document.querySelector('[data-detail-component]').textContent = 'Recherche';
        document.querySelector('[data-first-update] p').textContent = 'Certaines recherches échouent. Nous en examinons la cause.';
      }
    }
    if (state === 'resolu') {
      header.textContent = 'Envoi de courriels retardé';
      document.querySelector('[data-detail-impact]').textContent = 'Impact mineur';
      document.querySelector('[data-detail-component]').textContent = 'Envoi de courriels';
      timeline.replaceChildren();
      append('En cours d’analyse', 'Certains courriels prennent plus de temps à arriver.', '9 déc. · 13 h 10');
      append('Résolu', 'Tous les courriels en attente ont été envoyés.', '9 déc. · 14 h 00');
    }
    setIncidentState(state);
    document.querySelectorAll('[data-timeline-form]').forEach(form => {
      form.addEventListener('submit', () => {
        const action = form.dataset.timelineForm;
        if (action === 'update') {
          const status = document.getElementById('nouvel-etat');
          const label = status.selectedOptions[0].textContent;
          append(label, document.getElementById('apercu-suivi').textContent);
          badge.textContent = label;
          if (status.value === 'monitoring') status.querySelector('[value="identified"]')?.remove();
        } else {
          if (action === 'resolve') append('Résolu', form.elements.body_markdown.value.trim());
          setIncidentState(action === 'resolve' ? 'resolu' : 'publie');
          if (action === 'publish') badge.textContent = 'En cours d’analyse';
          header.setAttribute('tabindex', '-1');
          header.focus();
        }
      });
    });
  }

  const templateFormTitle = document.querySelector('[data-template-form-title]');
  if (templateFormTitle && (empty || params.has('mode'))) {
    const mail = params.get('mode') === 'courriel';
    templateFormTitle.textContent = mail ? 'Modifier le gabarit' : 'Créer un gabarit';
    document.getElementById('gabarit-nom').value = mail ? 'Retard de courriels' : '';
    document.getElementById('gabarit-titre').value = mail ? 'Envoi de courriels retardé' : '';
    document.getElementById('gabarit-impact').value = 'minor';
    const message = document.getElementById('gabarit-message');
    message.value = mail ? 'Certains messages sont retardés. Nous examinons la file d’attente.' : '';
    message.dispatchEvent(new Event('input'));
  }

  if (state === 'publiee') {
    document.querySelectorAll('[data-live-announcement]').forEach(element => { element.hidden = false; });
    const submit = document.querySelector('[data-announce-submit]');
    if (submit) submit.textContent = 'Mettre à jour l’annonce';
  }

  const componentEditor = document.querySelector('[data-component-editor]');
  document.querySelector('[data-add-component]')?.addEventListener('click', () => {
    componentEditor.open = true;
    componentEditor.querySelector('summary').textContent = 'Ajouter depuis une sonde';
    const form = componentEditor.querySelector('form');
    form.reset();
    form.elements.monitor.focus();
  });
  document.querySelectorAll('[data-edit-component]').forEach(button => {
    button.addEventListener('click', () => {
      const editor = componentEditor;
      editor.open = true;
      editor.querySelector('[name="component-name"]').value = button.dataset.editComponent;
      editor.querySelector('[name="component-description"]').value = button.dataset.description;
      editor.querySelector('[name="monitor"]').value = button.dataset.monitor;
      editor.querySelector('[name="group"]').value = button.dataset.group;
      editor.querySelector('[name="latency"]').value = button.dataset.latency;
      editor.querySelector('[name="published"]').checked = button.dataset.published === 'true';
      editor.querySelector('summary').textContent = 'Modifier le composant';
      editor.querySelector('[name="component-name"]').focus();
    });
  });

  const groups = document.querySelector('[data-group-order]');
  if (groups) {
    const refresh = () => {
      document.querySelectorAll('[data-component-order], [data-group-order]').forEach(list => {
        const entries = [...list.children];
        entries.forEach((entry, index) => {
          entry.querySelectorAll('[data-move]').forEach(button => {
            if (button.closest('[data-order-item]') !== entry) return;
            const edge = button.dataset.move === 'up' ? index === 0 : index === entries.length - 1;
            button.setAttribute('aria-disabled', String(edge));
          });
        });
      });
    };
    groups.addEventListener('click', event => {
      const button = event.target.closest('[data-move]');
      if (!button || button.getAttribute('aria-disabled') === 'true') return;
      const entry = button.closest('[data-order-item]');
      const parent = entry.parentElement;
      const up = button.dataset.move === 'up';
      if (up) parent.insertBefore(entry, entry.previousElementSibling);
      else parent.insertBefore(entry.nextElementSibling, entry);
      refresh();
      button.focus();
      const position = [...parent.children].indexOf(entry) + 1;
      document.getElementById('feedback-ordre').textContent = `${entry.dataset.orderItem} · position ${position} sur ${parent.children.length}.`;
    });
    refresh();
  }
})();

// Un état forcé n'a de sens que pour un composant coché : la liste suit la case.
document.querySelectorAll('.status-component-choice').forEach(row => {
  const box = row.querySelector('input[type="checkbox"]');
  const state = row.querySelector('select');
  if (!box || !state) return;
  const sync = () => { state.disabled = !box.checked; };
  box.addEventListener('change', sync);
  sync();
});
