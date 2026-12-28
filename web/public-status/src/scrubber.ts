import { useLayoutEffect, useRef, useState } from "preact/hooks";

/** One detail at a time on the page: opening one closes the previous one. */
let closeOther: (() => void) | undefined;

/**
 * Reads a series of values with a mouse, a finger or the keyboard. An invisible range input lies over
 * the drawing: arrows, Home and End work without code, and screen readers say the value.
 */
export function useScrubber(count: number) {
  // Counted from the end, since a narrower window shows fewer days: the same day stays selected.
  const [fromEnd, move] = useState(0);
  const [open, setOpen] = useState(false);
  const area = useRef<HTMLDivElement>(null);
  const mouseInside = useRef(false);
  const close = useRef(() => setOpen(false)).current;
  const index = Math.max(0, count - 1 - fromEnd);

  // Escape and a press elsewhere close the detail: only the document hears them, from the moment it opens.
  useLayoutEffect(() => {
    if (!open) return;
    const listener = (event: Event) => {
      if (event instanceof KeyboardEvent ? event.key === "Escape" : !area.current?.contains(event.target as Node)) close();
    };
    document.addEventListener("keydown", listener);
    document.addEventListener("pointerdown", listener);
    return () => {
      document.removeEventListener("keydown", listener);
      document.removeEventListener("pointerdown", listener);
      if (closeOther === close) closeOther = undefined;
    };
  }, [open]);

  const show = (next: number) => {
    if (closeOther !== close) closeOther?.();
    closeOther = close;
    move(count - 1 - next);
    setOpen(true);
  };
  const showAt = (event: PointerEvent) => {
    const { left, width } = (event.currentTarget as Element).getBoundingClientRect();
    show(Math.max(0, Math.min(count - 1, Math.floor(((event.clientX - left) / width) * count))));
  };
  const showValue = (event: Event) => show((event.currentTarget as HTMLInputElement).valueAsNumber);
  return {
    index,
    open,
    area: {
      ref: area,
      onPointerLeave: (event: PointerEvent) => {
        if (event.pointerType !== "mouse") return;
        mouseInside.current = false;
        if (!area.current?.querySelector(":focus-visible")) close();
      },
    },
    input: {
      type: "range" as const,
      min: 0,
      max: count - 1,
      value: index,
      onInput: showValue,
      onFocus: showValue,
      onBlur: () => { if (!mouseInside.current) close(); },
      onPointerMove: (event: PointerEvent) => {
        if (event.pointerType !== "mouse") return;
        mouseInside.current = true;
        showAt(event);
      },
      onPointerUp: showAt,
      onPointerCancel: close,
    },
  };
}
