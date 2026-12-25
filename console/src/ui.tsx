/** The console's shared pieces, after the design mockup. */
import { Badge, Button, Collapsible, Empty, Input, InputGroup, LayerCard, LayerDialog, LinkButton, Loader, SkeletonLine, Tabs, Tooltip, cn } from "@cloudflare/kumo";
import { CaretRightIcon, CheckIcon, CloudSlashIcon, CopyIcon, EyeIcon, EyeSlashIcon, LockSimpleIcon, QuestionIcon } from "@phosphor-icons/react";
import { useRef, useState, type MouseEvent, type ReactNode, type RefObject } from "react";
import type { Resource } from "./data.ts";
import { describe } from "./errors.ts";
import { percent } from "./format.ts";
import { t } from "./i18n.ts";
import { go, href, replace, useRoute } from "./route.ts";

export { percent };

/* ------------------------------------------------------------------------ Layout */

export function Page({ children, className, narrow }: { children: ReactNode; className?: string; narrow?: boolean }) {
  return <div className={cn("mx-auto w-full px-4 py-6 md:px-8 md:py-8", narrow ? "max-w-[860px]" : "max-w-[1200px]", className)}>{children}</div>;
}

export function Header({ title, badge, text, actions }: { title: ReactNode; badge?: ReactNode; text?: ReactNode; actions?: ReactNode }) {
  return (
    <header className="en-tete mb-6 flex flex-wrap items-start justify-between gap-x-6 gap-y-4">
      <div className="min-w-0 max-w-[720px]">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          <h1 className="m-0 font-heading text-[28px] leading-9 font-semibold tracking-[-0.02em] text-balance break-words text-kumo-default">{title}</h1>
          {badge}
        </div>
        {text && <div className="mt-1.5 text-base text-pretty text-kumo-subtle">{text}</div>}
      </div>
      {actions && <div className="actions flex flex-wrap items-center gap-2 max-sm:w-full max-sm:[&>a]:flex-auto max-sm:[&>a]:whitespace-nowrap max-sm:[&>a]:justify-center max-sm:[&>button:not([data-petit])]:flex-auto max-sm:[&>button:not([data-petit])]:whitespace-nowrap max-sm:[&>button:not([data-petit])]:justify-center">{actions}</div>}
    </header>
  );
}

/** A card with a quiet title and its control above the content. */
export function Card({ title, text, control, children, className, bodyClassName, footer, id }: { title: ReactNode; text?: ReactNode; control?: ReactNode; children: ReactNode; className?: string; bodyClassName?: string; footer?: ReactNode; id?: string }) {
  return (
    <section id={id} className={cn("min-w-0 scroll-mt-6", className)}>
      <LayerCard>
        <LayerCard.Secondary className={cn("flex min-h-[56px] items-center justify-between gap-3", text ? "py-5" : "py-3")}>
          <div className="min-w-0">
            <h2 className="m-0 min-w-0 text-sm font-medium text-kumo-default">{title}</h2>
            {text && <p className="mt-0.5 mb-0 text-sm font-normal text-pretty text-kumo-subtle">{text}</p>}
          </div>
          {control && <div className="flex shrink-0 items-center gap-2">{control}</div>}
        </LayerCard.Secondary>
        <LayerCard.Primary className={cn("gap-0 p-4", bodyClassName)}>{children}</LayerCard.Primary>
        {footer && <LayerCard.Secondary className="min-h-[60px] py-4 text-sm font-normal text-kumo-subtle">{footer}</LayerCard.Secondary>}
      </LayerCard>
    </section>
  );
}

/** A list or setting line: title and explanation on the left, control on the right. */
export function Row({ title, text, icon, children, to }: { title: ReactNode; text?: ReactNode; icon?: ReactNode; children?: ReactNode; to?: string }) {
  return (
    <div className="relative flex flex-wrap items-center gap-x-4 gap-y-3 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
      {icon}
      <div className="min-w-0 flex-1 basis-52">
        <div className="text-base font-medium break-words text-kumo-default">
          {to ? <a href={href(to)} className="text-kumo-default no-underline hover:underline focus-visible:rounded focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">{title}</a> : title}
        </div>
        {text && <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{text}</div>}
      </div>
      {children && <div className="flex flex-wrap items-center gap-2">{children}</div>}
    </div>
  );
}

export function Kbd({ children }: { children: ReactNode }) {
  return <kbd className="inline-flex h-5 min-w-5 items-center justify-center rounded border border-kumo-line bg-kumo-base px-1.5 font-sans text-xs text-kumo-subtle">{children}</kbd>;
}

export function DetailList({ rows, className }: { rows: { label: ReactNode; value: ReactNode }[]; className?: string }) {
  return (
    <dl className={cn("m-0 grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-x-4 gap-y-3 text-sm", className)}>
      {rows.map((row, i) => (
        <div key={i} className="contents">
          <dt className="text-kumo-subtle">{row.label}</dt>
          <dd className="m-0 min-w-0 wrap-anywhere text-kumo-default">{row.value}</dd>
        </div>
      ))}
    </dl>
  );
}

export function Help({ children, topic }: { children: ReactNode; topic: string }) {
  return (
    <Tooltip
      content={<span className="block max-w-64 text-pretty">{children}</span>}
      render={
        <button type="button" aria-label={t(`Aide : ${topic}`, `Help: ${topic}`)} className="inline-flex size-6 shrink-0 cursor-help items-center justify-center rounded text-kumo-subtle hover:text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
          <QuestionIcon size={15} />
        </button>
      }
    />
  );
}

/* -------------------------------------------------------------------- Copying */

// "Copied" only when the copy went through; otherwise the value on screen is left selected.
function useCopy(text: string, shown: RefObject<HTMLElement | null>) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<number>(undefined);
  const copy = async (event: MouseEvent<HTMLElement>) => {
    const button = event.currentTarget;
    const done = await copyExact(text, button.parentElement ?? button);
    window.clearTimeout(timer.current);
    setCopied(done);
    button.focus({ preventScroll: true });
    if (done) timer.current = window.setTimeout(() => setCopied(false), 2500);
    else if (shown.current) getSelection()?.selectAllChildren(shown.current);
  };
  return [copied, (event: MouseEvent<HTMLElement>) => void copy(event)] as const;
}

/** A value to copy: shown whole, its button always visible. */
export function CopyValue({ value }: { value: string }) {
  const shown = useRef<HTMLSpanElement>(null);
  const [copied, copy] = useCopy(value, shown);
  return (
    <span className="inline-flex max-w-full items-center gap-1">
      <span ref={shown} className="donnee min-w-0 break-all">{value}</span>
      <Button size="xs" variant="ghost" shape="square" icon={copied ? CheckIcon : CopyIcon} aria-label={copied ? t("Copié", "Copied") : t(`Copier ${value}`, `Copy ${value}`)} onClick={copy} />
    </span>
  );
}

/** `shown` is where `text` is written on screen. */
export function CopyButton({ text, label, primary, shown }: { text: string; label: string; primary?: boolean | undefined; shown: RefObject<HTMLElement | null> }) {
  const [copied, copy] = useCopy(text, shown);
  return <Button size="sm" variant={primary ? "primary" : "secondary"} icon={copied ? CheckIcon : CopyIcon} onClick={copy}>{copied ? t("Copié", "Copied") : label}</Button>;
}

/** A command to paste into a terminal. */
export function CommandBlock({ text, label, primary }: { text: string; label?: string; primary?: boolean }) {
  const name = label ?? t("Copier la commande", "Copy the command");
  const shown = useRef<HTMLPreElement>(null);
  return (
    <div className="overflow-hidden rounded-lg bg-kumo-canvas ring ring-kumo-line">
      <pre ref={shown} tabIndex={0} aria-label={t("Commande", "Command")} className="m-0 p-4 whitespace-pre-wrap [overflow-wrap:anywhere] font-mono text-[12.5px] leading-[1.65] text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none focus-visible:ring-inset">{text}</pre>
      <div className="flex justify-end border-t border-kumo-hairline bg-kumo-base px-3 py-2.5">
        <CopyButton text={text} label={name} primary={primary} shown={shown} />
      </div>
    </div>
  );
}

export function Expandable({ title, summary, children, open: initial = false }: { title: string; summary?: ReactNode; children: ReactNode; open?: boolean }) {
  const [open, setOpen] = useState(initial);
  return (
    <Collapsible.Root open={open} onOpenChange={setOpen}>
      <div className="flex flex-wrap items-center gap-x-2">
        <Collapsible.Trigger render={<Button type="button" variant="ghost" size="sm" className="-ml-2.5"><CaretRightIcon size={12} className={cn("transition-transform duration-200", open && "rotate-90")} />{title}</Button>} />
        {summary && !open && <span className="text-sm text-kumo-subtle">{summary}</span>}
      </div>
      <Collapsible.Panel><div className="flex flex-col gap-4 pt-3 pb-1">{children}</div></Collapsible.Panel>
    </Collapsible.Root>
  );
}

/** Tabs of a detail screen, each with its own address. The first one has an empty `id`. */
export function RouteTabs({ base, tabs }: { base: string; tabs: { id: string; title: string }[] }) {
  const { path } = useRoute();
  const active = tabs.find((tab) => tab.id && (path === `${base}/${tab.id}` || path.startsWith(`${base}/${tab.id}/`)))?.id ?? "";
  return (
    <Tabs
      variant="segmented"
      className="w-fit"
      tabs={tabs.map((tab) => ({ value: tab.id || "default", label: tab.title }))}
      value={active || "default"}
      onValueChange={(value) => replace(value === "default" ? base : `${base}/${value}`)}
    />
  );
}

const installedVersion = (): string => {
  const written = document.querySelector<HTMLMetaElement>('meta[name="status-page-version"]')?.content ?? "";
  return written.startsWith("__") ? "" : written;
};

/** The tool, its version and its publisher, under every administration screen. */
export function Signature({ to }: { to?: string | undefined }) {
  const version = installedVersion();
  const name = version ? `Status Page ${version}` : "Status Page";
  const link = "rounded text-kumo-subtle hover:text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none";
  return (
    <span className="chiffres">
      {to ? <a className={cn(link, "no-underline hover:underline")} href={to}>{name}</a> : name}
      {t(" · Édité par ", " · Published by ")}
      <a className={cn(link, "underline underline-offset-2")} href="https://www.twtcloud.com" target="_blank" rel="noopener noreferrer">TWT Cloud<span className="sr-only">{t(" (nouvel onglet)", " (new tab)")}</span></a>
    </span>
  );
}

export function IconFrame({ children, size = "base", className }: { children: ReactNode; size?: "sm" | "base"; className?: string }) {
  return <span className={cn("cadre inline-flex shrink-0 items-center justify-center bg-kumo-base text-kumo-subtle ring ring-kumo-hairline", size === "sm" ? "size-7 rounded-md" : "size-9 rounded-lg", className)}>{children}</span>;
}

/* ---------------------------------------------------------------------- States */

export type Tone = "success" | "error" | "warning" | "neutral";

export function StatusBadge({ tone, busy, children }: { tone: Tone; busy?: boolean | undefined; children: ReactNode }) {
  if (busy)
    return (
      <Badge variant="outline" className="whitespace-nowrap">
        <span className="inline-flex items-center gap-1.5"><Loader size={11} aria-hidden="true" />{children}</span>
      </Badge>
    );
  return <Badge variant={tone} appearance="dot" className="whitespace-nowrap">{children}</Badge>;
}

export type MonitorStatus = "up" | "down" | "pending" | "maintenance" | "paused" | "unknown";

export const monitorStatus = (status: MonitorStatus): { label: string; tone: Tone; busy?: boolean } =>
  ({
    up: { label: t("Disponible", "Up"), tone: "success" as const },
    down: { label: t("En panne", "Down"), tone: "error" as const },
    pending: { label: t("En attente", "Pending"), tone: "warning" as const, busy: true },
    maintenance: { label: t("En maintenance", "Maintenance"), tone: "neutral" as const },
    paused: { label: t("En pause", "Paused"), tone: "neutral" as const },
    unknown: { label: t("Sans données", "No data"), tone: "warning" as const },
  })[status];

export const MonitorBadge = ({ status }: { status: MonitorStatus }) => {
  const { label, tone, busy } = monitorStatus(status);
  return <StatusBadge tone={tone} busy={busy}>{label}</StatusBadge>;
};

/** The latest checks, oldest first. Height repeats what the colour says. */
export function CheckBars({ statuses, className }: { statuses: MonitorStatus[]; className?: string }) {
  const failures = statuses.filter((status) => status === "down").length;
  const style: Record<MonitorStatus, string> = { up: "h-full bg-kumo-success/55", down: "h-full bg-kumo-danger", pending: "h-3/4 bg-kumo-warning", maintenance: "h-1/2 bg-kumo-fill", paused: "h-1/4 bg-kumo-fill", unknown: "h-1/4 bg-kumo-fill" };
  return (
    <span role="img" aria-label={t(`${statuses.length} dernières vérifications, ${failures} en échec`, `${statuses.length} latest checks, ${failures} failed`)} className={cn("inline-flex h-4 items-end gap-[2px]", className)}>
      {statuses.map((status, i) => <span key={i} className={cn("w-[3px] rounded-[1px]", style[status])} />)}
    </span>
  );
}

/* ------------------------------------------------------ Empty, loading, failure */

export function EmptyState({ icon, title, text, children }: { icon: ReactNode; title: string; text: string; children?: ReactNode }) {
  return (
    <LayerCard>
      <LayerCard.Primary className="px-6 py-12">
        <Empty icon={icon} title={title} description={text} contents={children ? <div className="flex flex-wrap justify-center gap-2">{children}</div> : undefined} className="border-0 bg-transparent p-0" />
      </LayerCard.Primary>
    </LayerCard>
  );
}

export function Loading({ rows = 5 }: { rows?: number }) {
  return (
    <LayerCard role="status" aria-label={t("Chargement", "Loading")}>
      <LayerCard.Secondary className="flex min-h-[56px] items-center"><SkeletonLine minWidth={18} maxWidth={24} /></LayerCard.Secondary>
      <LayerCard.Primary className="gap-0 p-0">
        {Array.from({ length: rows }, (_, i) => (
          <div key={i} className="flex items-center gap-4 border-t border-kumo-hairline px-4 py-4 first:border-t-0">
            <span className="size-9 shrink-0 rounded-lg bg-kumo-tint" />
            <div className="flex min-w-0 flex-1 flex-col gap-2"><SkeletonLine minWidth={25} maxWidth={45} /><SkeletonLine minWidth={12} maxWidth={22} /></div>
          </div>
        ))}
      </LayerCard.Primary>
    </LayerCard>
  );
}

/** What was read from the server: loading and failure look the same everywhere. */
export function Read<T>({ resource, what, rows, children }: { resource: Resource<T>; what: string; rows?: number; children: (data: T) => ReactNode }) {
  if (resource.data !== undefined) return children(resource.data);
  if (resource.error !== undefined)
    return (
      <EmptyState icon={<CloudSlashIcon size={40} className="text-kumo-subtle" />} title={t(`Impossible de lire ${what}`, `Cannot read ${what}`)} text={describe(resource.error)}>
        <Button variant="primary" onClick={resource.reload}>{t("Réessayer", "Try again")}</Button>
      </EmptyState>
    );
  return <Loading rows={rows ?? 5} />;
}

/** A password or secret. Kumo's own masked field has labels that cannot be translated. */
export function SecretField({ label, value, onValueChange, error, description, placeholder, autoComplete = "off", required }: { label: ReactNode; value: string; onValueChange: (value: string) => void; error?: string | undefined; description?: ReactNode; placeholder?: string; autoComplete?: string; required?: boolean }) {
  const [visible, setVisible] = useState(false);
  return (
    <InputGroup label={label} className="w-full" {...(required === false ? { required } : {})} {...(error ? { error: { message: error, match: true } } : description ? { description } : {})}>
      <InputGroup.Input type={visible ? "text" : "password"} value={value} onChange={(event) => onValueChange(event.target.value)} autoComplete={autoComplete} spellCheck={false} {...(placeholder ? { placeholder } : {})} />
      <InputGroup.Button type="button" variant="ghost" icon={visible ? EyeSlashIcon : EyeIcon} aria-label={visible ? t("Masquer la saisie", "Hide what you type") : t("Afficher la saisie", "Show what you type")} onClick={() => setVisible(!visible)} />
    </InputGroup>
  );
}

/** A screen opened by its address without the right to see it. */
export function NoAccess({ title, text }: { title: string; text?: string }) {
  return (
    <Page>
      <h1 className="sr-only">{t("Accès refusé", "Access denied")}</h1>
      <EmptyState icon={<LockSimpleIcon size={40} className="text-kumo-subtle" />} title={title} text={text ?? t("Votre rôle dans cette organisation ne le permet pas. Demandez à un propriétaire ou à un administrateur.", "Your role in this organisation does not allow it. Ask an owner or an administrator.")}>
        <LinkButton href={href("/")} variant="primary">{t("Revenir à l’accueil", "Back to home")}</LinkButton>
      </EmptyState>
    </Page>
  );
}

export function NotFound({ title, back = "/", label }: { title?: string; back?: string; label?: string }) {
  return (
    <Page>
      <h1 className="sr-only">{t("Page introuvable", "Page not found")}</h1>
      <EmptyState icon={<QuestionIcon size={40} className="text-kumo-subtle" />} title={title ?? t("Cette page n’existe pas", "This page does not exist")} text={t("L’élément a peut-être été supprimé, ou l’adresse est incomplète.", "The item may have been deleted, or the address is incomplete.")}>
        <Button variant="primary" onClick={() => go(back)}>{label ?? t("Revenir à l’accueil", "Back to home")}</Button>
      </EmptyState>
    </Page>
  );
}

/** A screen of the previous administration, for what the console does not do yet. */
export function ClassicLink({ path, children, primary }: { path: string; children: ReactNode; primary?: boolean }) {
  return <LinkButton href={path} variant={primary ? "primary" : "secondary"}>{children}</LinkButton>;
}

/* --------------------------------------------------------------------- Dialogs */

export function ConfirmDialog({ open, close, title, text, action, danger, disabled, onConfirm, children }: {
  open: boolean; close: () => void; title: string; text: ReactNode; action: string; danger?: boolean; disabled?: boolean; onConfirm: () => void; children?: ReactNode;
}) {
  return (
    <LayerDialog.Alert open={open} onOpenChange={(next) => !next && close()}>
      <LayerDialog.Content>
        <LayerDialog.Title>{title}</LayerDialog.Title>
        {children ? <LayerDialog.Description>{text}</LayerDialog.Description> : null}
        <LayerDialog.Body>{children ?? <div className="text-base text-pretty text-kumo-default">{text}</div>}</LayerDialog.Body>
        <LayerDialog.Actions dismissLabel={t("Annuler", "Cancel")}>
          <LayerDialog.Action {...(danger ? { variant: "destructive" as const } : {})} disabled={disabled ?? false} onClick={() => { close(); onConfirm(); }}>{action}</LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Alert>
  );
}

// Over HTTP on a LAN `navigator.clipboard` does not exist: the selection copy still works.
async function copyExact(text: string, host: HTMLElement): Promise<boolean> {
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
  // Inside the dialog, so that its focus trap does not take the focus back.
  host.append(buffer);
  buffer.focus({ preventScroll: true });
  buffer.select();
  let copied = false;
  try {
    copied = document.execCommand("copy");
  } catch {
    // Refused by the browser.
  }
  buffer.remove();
  return copied;
}

/**
 * Every confirmation that asks for a word or a name uses this field: the expected value is a pill
 * that copies it and returns focus to the input. The input is never filled in.
 */
export function ConfirmInput({ word, value, onChange }: { word: string; value: string; onChange: (value: string) => void }) {
  const field = useRef<HTMLInputElement>(null);
  const press = useRef({ x: 0, y: 0 });
  const timer = useRef<number>(undefined);
  const [copied, setCopied] = useState(false);

  const click = async (event: MouseEvent<HTMLButtonElement>) => {
    // A mouse drag or a double click selects the word: leave the focus where it is.
    const dragged = Math.hypot(event.clientX - press.current.x, event.clientY - press.current.y) > 4;
    if (event.detail > 1 || (event.detail === 1 && dragged)) return;
    const button = event.currentTarget;
    const done = await copyExact(word, button.parentElement ?? button);
    window.clearTimeout(timer.current);
    setCopied(done);
    if (!done) {
      button.focus({ preventScroll: true });
      getSelection()?.selectAllChildren(button);
      return;
    }
    timer.current = window.setTimeout(() => setCopied(false), 2000);
    field.current?.focus({ preventScroll: true });
  };

  return (
    <Input
      ref={field}
      label={
        <span>
          {t("Saisissez", "Type")}{" "}
          <span className="relative inline-block max-w-full">
            {/* `select-all`: Chrome often refuses to start a selection inside a button, and the label is `select-none`. */}
            <button
              type="button"
              title={t("Copier", "Copy")}
              onPointerDown={(event) => { press.current = { x: event.clientX, y: event.clientY }; }}
              onClick={(event) => void click(event)}
              className="inline-flex max-w-full cursor-pointer select-all items-center gap-1 rounded border-0 bg-kumo-tint px-1.5 py-0 text-left font-mono text-[0.9em] whitespace-pre-wrap text-kumo-default [overflow-wrap:anywhere] hover:bg-kumo-fill focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none"
            >
              {word}
              <CopyIcon aria-hidden="true" className="size-3 shrink-0 text-kumo-subtle" />
            </button>
            <span role="status" className={copied ? "pointer-events-none absolute inset-0 flex select-none items-center justify-center overflow-hidden rounded bg-kumo-tint text-sm whitespace-nowrap text-kumo-default" : "sr-only"}>
              {copied ? t("Copié", "Copied") : ""}
            </span>
          </span>{" "}
          {t("pour confirmer", "to confirm")}
        </span>
      }
      autoComplete="off"
      spellCheck={false}
      value={value}
      onChange={(event) => onChange(event.target.value)}
    />
  );
}

/** A dialog with inputs. `submit` answers `false` to stay open. */
export function FormDialog({ open, close, title, text, action, submit, children, danger, busy }: { open: boolean; close: () => void; title: string; text?: ReactNode; action?: string; submit?: () => boolean | void | Promise<boolean | void>; children: ReactNode; danger?: boolean; busy?: boolean }) {
  return (
    <LayerDialog.Root open={open} onOpenChange={(next) => !next && close()}>
      <LayerDialog.Content closeLabel={t("Fermer", "Close")}>
        <LayerDialog.Title>{title}</LayerDialog.Title>
        {text ? <LayerDialog.Description>{text}</LayerDialog.Description> : null}
        <LayerDialog.Body><div className="flex flex-col gap-5">{children}</div></LayerDialog.Body>
        {action ? (
          <LayerDialog.Actions dismissLabel={t("Annuler", "Cancel")}>
            <LayerDialog.Action {...(danger ? { variant: "destructive" as const } : {})} disabled={busy ?? false} onClick={async () => { if ((await submit?.()) !== false) close(); }}>{action}</LayerDialog.Action>
          </LayerDialog.Actions>
        ) : null}
      </LayerDialog.Content>
    </LayerDialog.Root>
  );
}

/** An error under a field, spread on a Kumo input. */
export const fieldError = (message: string | undefined | false) => (message ? { error: message, "aria-invalid": true as const } : {});

/** The Status Page mark: the three bars of `assets/admin/admin.css`. */
export function Brand({ size = 26 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 27 27" aria-hidden="true" className="shrink-0 text-kumo-default">
      <rect x="0.5" y="0.5" width="26" height="26" rx="6" fill="none" stroke="currentColor" strokeOpacity="0.45" />
      <rect x="7.5" y="10.5" width="2" height="6" rx="1" fill="currentColor" />
      <rect x="12.5" y="7" width="2" height="13" rx="1" fill="currentColor" />
      <rect x="17.5" y="9" width="2" height="9" rx="1" fill="currentColor" />
    </svg>
  );
}
