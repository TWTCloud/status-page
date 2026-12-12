for (const select of document.querySelectorAll("[data-channel-variants]")) {
  const form = select.form;
  const providerFields = form.querySelectorAll("[data-channel-provider]");
  const configuredHints = form.querySelectorAll("[data-channel-configured]");
  const originalType = select.value;

  const applySelection = () => {
    for (const fields of providerFields) {
      const current = fields.dataset.channelProvider.split(" ").includes(select.value);
      fields.hidden = !current;
      fields.disabled = !current;
    }
    for (const hint of configuredHints) {
      const sameProvider = select.value === originalType;
      hint.hidden = !sameProvider;
      hint.querySelector("input").disabled = !sameProvider;
    }
  };

  select.addEventListener("change", applySelection);
  applySelection();
}
