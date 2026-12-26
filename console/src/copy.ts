// Over HTTP on a LAN `navigator.clipboard` does not exist: the selection copy still works.
export async function copyExact(text: string, button: HTMLElement): Promise<boolean> {
  if (navigator.clipboard) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Permission refused: fall back below.
    }
  }
  const buffer = document.createElement("textarea");
  buffer.value = text;
  buffer.readOnly = true;
  buffer.className = "fixed top-0 left-0 size-px opacity-0";
  // Inside the dialog, so that its focus trap lets the textarea take the focus.
  (button.parentElement ?? button).append(buffer);
  buffer.focus({ preventScroll: true });
  buffer.select();
  let copied = false;
  try {
    copied = document.execCommand("copy");
  } catch {
    // Refused by the browser.
  }
  // Before the removal: a dialog that sees its focused element disappear takes the focus itself.
  button.focus({ preventScroll: true });
  buffer.remove();
  return copied;
}
