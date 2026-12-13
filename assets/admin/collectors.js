"use strict";

for (const button of document.querySelectorAll("[data-enable-pairing]")) {
  button.disabled = false;
}

const pairing = document.querySelector("[data-pairing-return]");
const secretTemplate = pairing?.querySelector("[data-pairing-secret]");
if (secretTemplate) {
  const target = pairing.querySelector("[data-pairing-target]");
  target.append(secretTemplate.content);
  secretTemplate.remove();

  // Scrub the credential before a history snapshot or tab discard.
  window.addEventListener("pagehide", () => target.replaceChildren());
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) window.location.replace(pairing.dataset.pairingReturn);
  });

  const message = pairing.querySelector("[data-collector-copy-result]");
  const labels = message.closest("[data-copy-success]").dataset;
  for (const button of pairing.querySelectorAll("[data-collector-copy]")) {
    button.hidden = false;
    button.addEventListener("click", async () => {
      const source = document.getElementById(button.dataset.collectorCopy);
      if (!source) return;
      try {
        await navigator.clipboard.writeText(source.textContent);
        message.textContent = labels.copySuccess;
      } catch {
        const range = document.createRange();
        range.selectNodeContents(source);
        const selection = window.getSelection();
        selection?.removeAllRanges();
        selection?.addRange(range);
        message.textContent = labels.copyFailed;
      }
    });
  }
}
