(() => {
  document.querySelector('[data-error-summary]')?.focus();
  const preview = document.querySelector('[data-appearance]');
  if (!preview) return;
  const color = preview.querySelector('[data-preview-color]');
  preview.style.setProperty('--preview-accent', color.value);

  const form = document.querySelector('[data-page-fields]');
  if (!form) return;
  const logo = preview.querySelector('[data-preview-logo]');
  const title = preview.querySelector('[data-preview-title]');
  const description = preview.querySelector('[data-preview-description]');
  function refreshPreview() {
    const path = form.elements.logo_url.value;
    const imagePath = /^\/[A-Za-z0-9._-]+(?:\/[A-Za-z0-9._-]+)*$/.test(path)
      && !path.split('/').some(segment => segment === '.' || segment === '..');
    if (imagePath) {
      if (logo.getAttribute('src') !== path) logo.src = path;
    } else {
      logo.removeAttribute('src');
    }
    logo.hidden = !imagePath;
    title.textContent = form.elements.title.value || title.dataset.placeholder;
    description.textContent = form.elements.description.value;
    description.hidden = !description.textContent;
    const accent = form.elements.accent_color.value;
    color.value = /^#[0-9A-Fa-f]{6}$/.test(accent) ? accent : '#28664d';
    preview.style.setProperty('--preview-accent', color.value);
  }
  form.addEventListener('input', refreshPreview);
  refreshPreview();

  const links = form.querySelector('[data-footer-links]');
  const add = form.querySelector('[data-add-link]');
  const template = form.querySelector('[data-link-template]');
  let index = links.childElementCount;
  add.addEventListener('click', event => {
    event.preventDefault();
    const row = template.content.firstElementChild.cloneNode(true);
    const kinds = ['label', 'url'];
    row.querySelectorAll('input').forEach((input, position) => {
      const kind = kinds[position];
      input.name = `footer_${kind}_${index}`;
      input.id = `footer-${kind}-${index}`;
      input.previousElementSibling.htmlFor = input.id;
    });
    index += 1;
    links.append(row);
    row.querySelector('input').focus();
  });
  links.addEventListener('click', event => {
    const button = event.target.closest('[data-remove-link]');
    if (!button) return;
    event.preventDefault();
    button.closest('.status-link-pair').remove();
    add.focus();
  });
})();
