for (const row of document.querySelectorAll('[data-component-choice]')) {
  const affected = row.querySelector('input[type="checkbox"]');
  const override = row.querySelector('select');
  const sync = () => { override.disabled = !affected.checked; };
  affected.addEventListener('change', sync);
  window.addEventListener('pageshow', sync);
  sync();
}
