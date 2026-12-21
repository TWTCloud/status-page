"use strict";

for (const command of document.querySelectorAll("[data-update-command]")) {
  const button = command.querySelector("[data-update-copy]");
  const message = command.querySelector("[data-update-copy-status]");
  const source = document.getElementById(button.dataset.updateCopy);
  button.hidden = false;
  button.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(source.textContent);
      message.textContent = command.dataset.copySuccess;
    } catch {
      const selection = window.getSelection();
      if (!selection) return;
      const range = document.createRange();
      range.selectNodeContents(source);
      selection.removeAllRanges();
      selection.addRange(range);
      message.textContent = command.dataset.copyFailed;
    }
  });
}

const operation = document.querySelector("[data-update-poll]");
if (operation) {
  const status = operation.querySelector("[data-update-operation-status]");
  const poll = async () => {
    if (!document.hidden) {
      try {
        const response = await fetch(operation.dataset.updatePoll, {
          cache: "no-store",
          redirect: "error",
          signal: AbortSignal.timeout(4000),
        });
        if (response.status === 401 || response.status === 403) return;
        if (response.ok) {
          const page = new DOMParser().parseFromString(await response.text(), "text/html");
          if (!page.querySelector("[data-update-poll]")) {
            window.location.replace(operation.dataset.updatePoll);
            return;
          }
          const next = page.querySelector("[data-update-operation-status]")?.textContent;
          if (next && next !== status.textContent) status.textContent = next;
        }
      } catch {
        // The server may be restarting while its replacement is checked.
      }
    }
    window.setTimeout(poll, 2000);
  };
  window.setTimeout(poll, 2000);
}
