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
  window.addEventListener("pagehide", () => {
    target.replaceChildren();
    window.getSelection()?.removeAllRanges();
  });
  window.addEventListener("pageshow", (event) => {
    if (event.persisted) window.location.replace(pairing.dataset.pairingReturn);
  });

  const message = pairing.querySelector("[data-collector-copy-result]");
  const labels = message.closest("[data-copy-success]").dataset;
  for (const button of pairing.querySelectorAll("[data-collector-copy]")) {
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

const pairingStatus = document.querySelector("[data-pairing-status]");
if (pairingStatus) {
  const contactField = document.querySelector("[data-collector-contact]");
  const versionField = document.querySelector("[data-collector-version]");
  const updatePairingStatus = async () => {
    if (!document.hidden) {
      try {
        const reply = await fetch(pairingStatus.dataset.pairingStatus, {
          cache: "no-store",
          headers: { Accept: "application/json" },
          redirect: "error",
        });
        if ([401, 403, 404].includes(reply.status)) return;
        if (reply.ok) {
          const { state, tone, label, contact, version } = await reply.json();
          if (pairingStatus.textContent !== label) pairingStatus.textContent = label;
          pairingStatus.className = `status ${tone}`;
          if (contactField && contact) {
            const time = document.createElement("time");
            time.dateTime = contact.iso;
            time.textContent = contact.label;
            contactField.replaceChildren(time);
          }
          if (versionField && version) versionField.textContent = version;
          if (state === "online") {
            pairingStatus.dataset.pairingOnline = "";
            return;
          }
          if (state === "invalid") return;
        }
      } catch {
        // The server or its connection may be restarting during installation.
      }
    }
    window.setTimeout(updatePairingStatus, 2000);
  };
  void updatePairingStatus();
}
