(() => {
  const root = document.documentElement;
  const preference = matchMedia('(prefers-color-scheme: dark)');
  const navToggle = document.querySelector('[data-nav-toggle]');
  if (navToggle) {
    const sidebar = document.getElementById(navToggle.getAttribute('aria-controls'));
    const setExpanded = expanded => {
      sidebar.dataset.expanded = String(expanded);
      navToggle.setAttribute('aria-expanded', String(expanded));
    };
    setExpanded(false);
    navToggle.hidden = false;
    navToggle.addEventListener('click', () => {
      setExpanded(navToggle.getAttribute('aria-expanded') === 'false');
    });
    document.addEventListener('keydown', event => {
      if (event.key !== 'Escape' || navToggle.getAttribute('aria-expanded') !== 'true') return;
      if (!navToggle.getClientRects().length || (event.target !== navToggle && !sidebar.contains(event.target))) return;
      setExpanded(false);
      navToggle.focus();
    });
  }

  document.querySelectorAll('form[data-demo]').forEach(form => {
    form.addEventListener('submit', event => {
      event.preventDefault();
      if (form.dataset.destination) {
        location.assign(form.dataset.destination);
        return;
      }
      const output = form.querySelector('[role="status"]');
      if (output) output.textContent = form.dataset.demo;
    });
  });

  document.querySelectorAll('button[data-feedback]').forEach(button => {
    button.addEventListener('click', () => {
      const output = document.getElementById(button.dataset.feedback);
      if (output) output.textContent = button.dataset.message;
    });
  });

  document.querySelectorAll('select[data-variants]').forEach(select => {
    const scope = select.form;
    const sections = [...scope.querySelectorAll('[data-when]')];
    const test = scope.querySelector('[data-probe-test]');
    const locationChoice = scope.querySelector('[data-location]');
    const locationTestHelp = scope.querySelector('[data-location-test-help]');
    const refresh = () => {
      sections.forEach(section => {
        const shown = section.dataset.when.split(' ').includes(select.value);
        section.hidden = !shown;
        section.disabled = !shown;
      });
      const serverOnly = ['push', 'group'].includes(select.value);
      if (locationChoice) {
        if (serverOnly) locationChoice.value = 'local';
        locationChoice.querySelectorAll('optgroup').forEach(group => { group.disabled = serverOnly; });
      }
      const remote = locationChoice && locationChoice.value !== 'local';
      if (test) test.disabled = serverOnly || remote;
      if (locationTestHelp) locationTestHelp.hidden = !remote;
    };
    const preselected = new URLSearchParams(location.search).get('emplacement');
    if (locationChoice && [...locationChoice.options].some(option => option.value === preselected)) {
      locationChoice.value = preselected;
    }
    select.addEventListener('change', refresh);
    locationChoice?.addEventListener('change', refresh);
    refresh();
  });

  const dashboard = document.querySelector('[data-monitor-list]');
  if (dashboard) {
    const rows = [...dashboard.querySelectorAll('[data-monitor]')];
    const search = document.getElementById('monitor-search');
    const status = document.getElementById('monitor-status');
    const tag = document.getElementById('monitor-tag');
    const pause = document.getElementById('bulk-pause');
    const resume = document.getElementById('bulk-resume');
    const feedback = document.getElementById('monitor-feedback');
    const labels = {
      up: 'Disponible', down: 'En panne', pending: 'En attente',
      maintenance: 'En maintenance', paused: 'En pause'
    };
    function updateList() {
      const term = search.value.trim().toLocaleLowerCase('fr');
      let visible = 0;
      rows.forEach(row => {
        row.hidden = !(row.textContent.toLocaleLowerCase('fr').includes(term)
          && (!status.value || status.value === row.dataset.status)
          && (!tag.value || tag.value === row.dataset.tag));
        if (row.hidden) row.querySelector('input').checked = false;
        else visible += 1;
      });
      document.getElementById('monitor-count').textContent = `${visible} sur ${rows.length}`;
      document.getElementById('monitor-empty').hidden = visible > 0;
      document.querySelectorAll('[data-count]').forEach(count => {
        count.textContent = rows.filter(row => row.dataset.status === count.dataset.count).length;
      });
      pause.disabled = !rows.some(row => row.querySelector('input').checked && row.dataset.status !== 'paused');
      resume.disabled = !rows.some(row => row.querySelector('input').checked && row.dataset.status === 'paused');
    }
    function changeSelection(paused) {
      let changed = 0;
      rows.forEach(row => {
        const check = row.querySelector('input');
        if (!check.checked || (row.dataset.status === 'paused') === paused) return;
        const next = paused ? 'paused' : row.dataset.original;
        row.dataset.status = next;
        row.querySelector('.dot').className = `dot ${next}`;
        row.querySelector('[data-status-name]').textContent = labels[next];
        const preview = document.getElementById('preview-status');
        if (preview && row.dataset.name === document.getElementById('preview-name').textContent) {
          preview.textContent = labels[next];
          preview.className = `status ${next}`;
        }
        check.checked = false;
        changed += 1;
      });
      feedback.textContent = `${changed} ${changed === 1 ? 'sonde' : 'sondes'} ${paused ? (changed === 1 ? 'mise en pause' : 'mises en pause') : (changed === 1 ? 'réactivée' : 'réactivées')}.`;
      updateList();
    }
    search.addEventListener('input', updateList);
    [status, tag, dashboard].forEach(control => control.addEventListener('change', updateList));
    pause.addEventListener('click', () => changeSelection(true));
    resume.addEventListener('click', () => changeSelection(false));
    dashboard.querySelectorAll('[data-preview]').forEach(link => {
      link.addEventListener('click', event => {
        if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
        event.preventDefault();
        const row = link.closest('[data-monitor]');
        rows.forEach(item => {
          item.classList.toggle('selected', item === row);
          item.querySelector('a').removeAttribute('aria-current');
        });
        link.setAttribute('aria-current', 'true');
        document.getElementById('preview-name').textContent = row.dataset.name;
        document.getElementById('preview-type').textContent = row.dataset.type;
        const preview = document.getElementById('preview-status');
        preview.textContent = labels[row.dataset.status];
        preview.className = `status ${row.dataset.status}`;
        document.getElementById('preview-default').hidden = row.dataset.primary !== 'true';
        document.getElementById('preview-other').hidden = row.dataset.primary === 'true';
        document.getElementById('preview-url').hidden = row.dataset.primary !== 'true';
        document.getElementById('preview-target').textContent = row.dataset.target;
        document.getElementById('preview-name').focus();
        redrawCharts();
      });
    });
    updateList();
  }

  const pairingForm = document.querySelector('[data-pairing-form]');
  if (pairingForm) {
    const result = document.querySelector('[data-pairing-result]');
    const secret = document.getElementById('pairing-token');
    const title = document.querySelector('[data-pairing-title]');
    const intro = document.querySelector('[data-pairing-intro]');
    pairingForm.addEventListener('submit', event => {
      event.preventDefault();
      const name = document.getElementById('collector-name').value.trim();
      if (!name) {
        document.getElementById('collector-name').focus();
        return;
      }
      title.textContent = 'Appairer le collecteur';
      document.querySelector('[data-pairing-crumb]').textContent = 'Appairage';
      intro.textContent = name;
      secret.textContent = '[JETON DE DÉMONSTRATION]';
      pairingForm.hidden = true;
      result.hidden = false;
      title.tabIndex = -1;
      title.focus();
    });
    result.querySelectorAll('[data-copy]').forEach(button => {
      button.addEventListener('click', async () => {
        const source = document.getElementById(button.dataset.copy);
        const feedback = source === secret
          ? document.querySelector('[data-pairing-token-feedback]')
          : document.querySelector('[data-pairing-feedback]');
        try {
          await navigator.clipboard.writeText(source.textContent);
          feedback.textContent = source === secret ? 'Jeton de démonstration copié.' : 'Commande copiée.';
        } catch {
          getSelection().selectAllChildren(source);
          feedback.textContent = 'Texte sélectionné. Copiez-le avec le raccourci de votre clavier.';
        }
      });
    });
    addEventListener('pagehide', () => {
      secret.textContent = '';
      result.hidden = true;
    });
    addEventListener('pageshow', event => {
      if (event.persisted && pairingForm.hidden) location.replace('collecteurs.html');
    });
  }

  const tokenForm = document.querySelector('[data-token-form]');
  const tokenResult = document.querySelector('[data-token-result]');
  const tokenValue = document.querySelector('[data-token-value]');
  function clearToken() {
    if (!tokenResult) return;
    tokenValue.textContent = '';
    tokenResult.hidden = true;
  }
  tokenForm?.addEventListener('submit', event => {
    event.preventDefault();
    tokenValue.textContent = '[secret de démonstration]';
    tokenResult.hidden = false;
    tokenResult.focus();
  });
  document.querySelector('[data-token-close]')?.addEventListener('click', () => {
    clearToken();
    tokenForm.querySelector('button').focus();
  });
  addEventListener('pagehide', clearToken);

  const values = [112, 109, 124, 101, 121, 115, 98, 107, 108, 132, 119, 108, 101, 110, 93, 113, 127, 114, 94, 106, 170, 142, 128, 119, 108, 113, 106, 96, 120, 103, 99, 112, 120, 109, 118, 110, 108, 96, 111, 124, 137, 124, 108, 104, 110, 108, 117, 118];
  const periods = {
    '24 h': { labels: ['14 h', '20 h', '02 h', '08 h', '14 h'], factor: 1, peak: 170 },
    '7 j': { labels: ['5 déc.', '7 déc.', '9 déc.', '11 déc.'], factor: 1.16, peak: 197 },
    '30 j': { labels: ['12 nov.', '22 nov.', '2 déc.', '11 déc.'], factor: 1.3, peak: 221 },
    '1 an': { labels: ['Déc. 2025', 'Avr.', 'Août', 'Déc. 2026'], factor: 1.43, peak: 243 }
  };
  const charts = [...document.querySelectorAll('[data-chart]')];
  function redrawCharts() {
    charts.forEach(canvas => {
      const width = canvas.clientWidth;
      const height = canvas.clientHeight;
      if (!width || !height) return;
      const ctx = canvas.getContext('2d');
      if (!ctx) return;
      const scale = devicePixelRatio || 1;
      canvas.width = width * scale;
      canvas.height = height * scale;
      ctx.scale(scale, scale);
      const css = getComputedStyle(root);
      const period = periods[canvas.dataset.period || '24 h'];
      const left = 32;
      const right = width - 8;
      const top = 8;
      const bottom = height - 23;
      const x = fraction => left + fraction * (right - left);
      const y = ms => bottom - ms / 250 * (bottom - top);
      ctx.font = '12px -apple-system, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif';
      ctx.strokeStyle = css.getPropertyValue('--line').trim();
      ctx.fillStyle = css.getPropertyValue('--muted').trim();
      [0, 60, 120, 180, 240].forEach(ms => {
        const line = y(ms);
        ctx.beginPath();
        ctx.moveTo(left, line);
        ctx.lineTo(right, line);
        ctx.stroke();
        ctx.fillText(String(ms), 1, line + 4);
      });
      period.labels.forEach((label, index) => {
        const location = x(index / (period.labels.length - 1));
        const offset = ctx.measureText(label).width / 2;
        ctx.fillText(label, Math.min(Math.max(0, location - offset), width - 2 * offset), height - 5);
      });
      ctx.strokeStyle = css.getPropertyValue('--muted').trim();
      ctx.lineWidth = 1.5;
      ctx.lineJoin = 'round';
      ctx.beginPath();
      values.forEach((value, index) => {
        const px = x(index / (values.length - 1));
        const py = y(value * period.factor);
        if (index === 0) ctx.moveTo(px, py);
        else ctx.lineTo(px, py);
      });
      ctx.stroke();
    });
  }
  document.querySelectorAll('[data-periods]').forEach(group => {
    group.querySelectorAll('button').forEach(button => button.addEventListener('click', () => {
      const canvas = document.getElementById(group.dataset.periods);
      const label = button.textContent.trim();
      canvas.dataset.period = label;
      group.querySelectorAll('button').forEach(other => other.setAttribute('aria-pressed', other === button));
      const summary = canvas.parentElement.querySelector('[data-chart-summary]');
      summary.textContent = `${label} · pic de ${periods[label].peak} ms`;
      redrawCharts();
    }));
  });
  if (charts.length) {
    const observer = new ResizeObserver(redrawCharts);
    charts.forEach(chart => observer.observe(chart));
    preference.addEventListener('change', redrawCharts);
    redrawCharts();
  }
})();
