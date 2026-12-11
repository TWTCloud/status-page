(() => {
  const root = document.documentElement;
  const preference = matchMedia('(prefers-color-scheme: dark)');
  const theme = document.querySelector('[data-theme-toggle]');
  try {
    const saved = localStorage.getItem('admin-theme');
    if (saved === 'dark' || saved === 'light') root.dataset.theme = saved;
  } catch { /* Local files may lack persistent storage. */ }

  function updateThemeLabel() {
    if (!theme) return;
    const dark = root.dataset.theme ? root.dataset.theme === 'dark' : preference.matches;
    theme.textContent = dark ? 'Passer en mode clair' : 'Passer en mode sombre';
  }
  theme?.addEventListener('click', () => {
    const dark = root.dataset.theme ? root.dataset.theme === 'dark' : preference.matches;
    root.dataset.theme = dark ? 'light' : 'dark';
    try { localStorage.setItem('admin-theme', root.dataset.theme); } catch { /* Apply for this page. */ }
    updateThemeLabel();
    redrawCharts();
  });
  preference.addEventListener('change', () => {
    updateThemeLabel();
    redrawCharts();
  });
  updateThemeLabel();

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
    const refresh = () => {
      sections.forEach(section => {
        const shown = section.dataset.when.split(' ').includes(select.value);
        section.hidden = !shown;
        section.disabled = !shown;
      });
      if (test) test.disabled = ['push', 'group'].includes(select.value);
    };
    select.addEventListener('change', refresh);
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
        row.querySelectorAll('.monitor-mini i').forEach(bar => bar.classList.toggle('paused', paused));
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
        document.getElementById('preview-target').textContent = row.dataset.target;
        document.getElementById('preview-name').focus();
        redrawCharts();
      });
    });
    updateList();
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
      ctx.font = '11px system-ui';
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
      const points = values.map((value, index) => [x(index / (values.length - 1)), y(value * period.factor)]);
      const gradient = ctx.createLinearGradient(0, top, 0, bottom);
      gradient.addColorStop(0, css.getPropertyValue('--chart-fill').trim());
      gradient.addColorStop(1, 'transparent');
      ctx.beginPath();
      ctx.moveTo(left, bottom);
      points.forEach(([px, py]) => ctx.lineTo(px, py));
      ctx.lineTo(right, bottom);
      ctx.closePath();
      ctx.fillStyle = gradient;
      ctx.fill();
      ctx.beginPath();
      points.forEach(([px, py], index) => index ? ctx.lineTo(px, py) : ctx.moveTo(px, py));
      ctx.strokeStyle = css.getPropertyValue('--chart').trim();
      ctx.lineWidth = 2;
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
    redrawCharts();
  }
})();
