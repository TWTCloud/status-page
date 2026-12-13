(() => {
  const page = document.querySelector('.page-layout');
  if (!page) return;

  const problem = page.querySelector('[data-layout-focus]');
  if (problem) {
    problem.focus();
    return;
  }

  const feedback = page.querySelector('[data-focus-item]');
  if (feedback?.dataset.focusItem) {
    document.getElementById(feedback.dataset.focusItem)?.focus();
    return;
  }

  const fragment = location.hash.slice(1);
  const panel = document.getElementById(fragment);
  if (panel?.matches('.page-layout details')) {
    panel.open = true;
    const field = fragment === 'component-editor' && location.search.includes('panel=edit_component')
      ? panel.querySelector('#component-name')
      : panel.querySelector('summary');
    field?.focus();
  }
})();
