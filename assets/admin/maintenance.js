for (const form of document.querySelectorAll('[data-maintenance-form]')) {
  const strategy = form.querySelector('[data-variants]');
  const fields = form.querySelectorAll('fieldset[data-when]');
  const showFields = () => {
    for (const field of fields) {
      const shown = field.dataset.when.split(' ').includes(strategy.value);
      field.hidden = !shown;
      field.disabled = !shown;
    }
  };
  showFields();
  strategy.addEventListener('change', showFields);
}
document.querySelector('[data-maintenance-error]')?.focus();
