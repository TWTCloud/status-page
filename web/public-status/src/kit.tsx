/**
 * The components of Kumo, with their real classes and the elements of the browser for what moves:
 * `extract.mjs` reads the classes when the page is built. No `style` attribute in the shell: the CSP refuses it.
 */
import type { ComponentChildren, JSX, TargetedToggleEvent } from "preact";
import icons from "./generated/icons.json";
import kumo from "./generated/kumo.json";

export type IconName =
  | "ok" | "warn" | "partial" | "outage" | "info" | "unknown" | "search" | "target" | "pulse" | "clock"
  | "sun" | "moon" | "rss" | "details" | "offline" | "github";
type Children = { children?: ComponentChildren };

const parts = (name: keyof typeof kumo): string[] => kumo[name];

// The mark of GitHub: the drawing of Phosphor is hard to recognise at this size.
const github = "M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8z";

function Drawing({ path, size = 256 }: { path: string; size?: number }) {
  return <svg class="icon" viewBox={`0 0 ${size} ${size}`} aria-hidden="true"><path d={path} /></svg>;
}
export function Icon({ name, filled }: { name: IconName; filled?: boolean }) {
  if (name === "github") return <Drawing path={github} size={16} />;
  return <Drawing path={(icons as Record<string, string>)[filled ? `${name}-fill` : name]!} />;
}

/** The arrow of the menu of twtstatus.com. */
export const Chevron = ({ back }: { back?: boolean }) => (
  <svg class="icon chevron" viewBox="0 0 24 24" aria-hidden="true"><path d={back ? "m15 6-6 6 6 6" : "m9 6 6 6-6 6"} /></svg>
);

interface ButtonProps extends Children {
  primary?: boolean;
  id?: string;
  class?: string;
  /** A square button only has an icon: its name is required. */
  icon?: { name: IconName; label: string };
  /** Turns the button into a link. */
  href?: string;
  rel?: string;
  submit?: boolean;
  onClick?: () => void;
}
export function Button({ primary, id, class: extra, icon, href, rel, submit, onClick, children }: ButtonProps) {
  const [root, shade, content] = parts(`${href === undefined ? "button" : "link"}-${primary ? "primary" : "secondary"}${icon ? "-square" : ""}`);
  const label = icon ? <Icon name={icon.name} /> : children;
  const inside = primary ? <><span aria-hidden="true" class={shade} /><span class={content}>{label}</span></> : label;
  const common = { id, class: extra ? `${root} ${extra}` : root, "aria-label": icon?.label, title: icon?.label };
  return href === undefined
    ? <button type={submit ? "submit" : "button"} onClick={onClick} {...common}>{inside}</button>
    : <a href={href} rel={rel} {...common}>{inside}</a>;
}

export const Tag = ({ children }: Children) => <span class={`${parts("badge")[0]} event-tag`}>{children}</span>;
export const Surface = ({ children }: Children) => <div class={parts("surface")[0]}>{children}</div>;

interface FoldProps extends Children {
  open: boolean;
  onToggle: (open: boolean) => void;
  summary: ComponentChildren;
  class: string;
}
export function Fold({ open, onToggle, summary, class: name, children }: FoldProps) {
  const toggle = ({ currentTarget }: TargetedToggleEvent<HTMLDetailsElement>) => {
    if (currentTarget.open !== open) onToggle(currentTarget.open);
  };
  return <details open={open} class={name} onToggle={toggle}><summary>{summary}</summary>{children}</details>;
}

export interface ChoiceProps<Value extends string> {
  name: string;
  legend: string;
  value: Value;
  options: { value: Value; label: string }[];
  onChange: (value: Value) => void;
}
/** One choice in a row of joined buttons, or in a list. */
export function Choice<Value extends string>({ name, legend, value, options, onChange, joined }: ChoiceProps<Value> & { joined?: boolean }) {
  const [root, title, list, item, dot, , point, text] = parts(joined ? "segments" : "radios");
  return (
    <fieldset class={root}>
      <legend class={joined ? "sr-only" : title}>{legend}</legend>
      <div class={list}>
        {options.map((option) => {
          const checked = option.value === value;
          const state = checked ? { "data-checked": "" } : {};
          const input = <input type="radio" name={name} value={option.value} checked={checked} onChange={() => onChange(option.value)} class="sr-only" {...(joined && state)} />;
          return (
            <label key={option.value} class={item}>
              {input}
              {joined ? option.label : <><span aria-hidden="true" class={dot} {...state}>{checked && <span class={point} />}</span><span class={text}>{option.label}</span></>}
            </label>
          );
        })}
      </div>
    </fieldset>
  );
}

export function Checkbox({ label, checked, onChange }: { label: string; checked: boolean; onChange: (checked: boolean) => void }) {
  const [root, row, box, mark, text] = parts("checkbox");
  return (
    <div class={root}>
      <label class={row}>
        <input type="checkbox" checked={checked} onChange={(event) => onChange(event.currentTarget.checked)} class="sr-only" />
        <span aria-hidden="true" class={box} {...(checked && { "data-checked": "" })}>{checked && <span class={mark}><Drawing path={icons["check-bold"]} /></span>}</span>
        <span class={text}>{label}</span>
      </label>
    </div>
  );
}

type InputProps = { label: string; name: string } & Omit<JSX.IntrinsicElements["input"], "type" | "role" | "label" | "name">;
export function EmailField({ label, ...input }: InputProps) {
  const [root, title, , control] = parts("field");
  return <label class={root}><span class={title}>{label}</span><input {...(input as object)} type="email" class={control} /></label>;
}
export function DateField({ label, ...input }: InputProps) {
  return <label class="date"><span>{label}</span><input {...(input as object)} type="date" class={parts("field")[3]!.replace("w-full ", "")} /></label>;
}

export function Empty({ icon, title, text, children }: { icon?: IconName; title: string; text?: string } & Children) {
  const [root, group, heading, sentence] = parts(text ? "empty" : "emptyTitle");
  return (
    <div class={root}>
      {icon && <Icon name={icon} />}
      <div class={group}><h2 class={heading}>{title}</h2>{text && <p class={sentence}>{text}</p>}</div>
      {children}
    </div>
  );
}

export const popover = parts("popover")[0];
