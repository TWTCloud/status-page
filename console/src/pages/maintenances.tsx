/** Maintenance: the week in the organisation's time zone, the rules, and the editor of one rule. */
import { Badge, Button, Checkbox, DropdownMenu, Input, InputArea, LinkButton, Select, Switch, cn } from "@cloudflare/kumo";
import { CaretLeftIcon, CaretRightIcon, DotsThreeIcon, MegaphoneIcon, PencilSimpleIcon, PlayIcon, PlusIcon, StopIcon, TrashIcon, WrenchIcon } from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { ApiError, get, getAll, post, put, remove } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useCombined, useList } from "../data.ts";
import { locale, t } from "../i18n.ts";
import { go, href, useRoute } from "../route.ts";
import { useCan } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ConfirmDialog, EmptyState, Expandable, FormDialog, Header, NoAccess, NotFound, Page, Read, Row, StatusBadge, fieldError } from "../ui.tsx";
import { Announcements } from "./announcements.tsx";

/* ------------------------------------------------------------------ What the API says */

type Schedule =
  | { kind: "manual" }
  | { kind: "single"; starts: string; duration_minutes: number }
  | { kind: "interval"; starts: string; every_days: number; duration_minutes: number }
  | { kind: "weekdays"; days: number[]; time: string; duration_minutes: number }
  | { kind: "monthdays"; days: number[]; time: string; duration_minutes: number }
  | { kind: "cron"; expression: string; duration_minutes: number };
type Kind = Schedule["kind"];

interface Maintenance {
  id: number;
  name: string;
  description: string | null;
  enabled: boolean;
  started_at: number | null;
  ended_at: number | null;
  monitor_ids: number[];
  schedule: Schedule;
}

interface Occurrence {
  starts_at: number;
  ends_at: number | null;
}

interface DayMarks {
  active: boolean;
  scheduled: boolean;
}

interface CalendarAnswer {
  week: string;
  time_zone: string;
  days: (DayMarks & { date: string })[];
  items: { maintenance: Maintenance; active: Occurrence | null; scheduled: Occurrence | null }[];
  next_cursor: string | null;
}

interface Entry {
  rule: Maintenance;
  active: Occurrence | null;
  scheduled: Occurrence | null;
  days: DayMarks[];
}

interface Week {
  monday: string;
  zone: string;
  dates: string[];
  entries: Entry[];
}

interface Monitor {
  id: number;
  name: string;
  kind: string;
}

const MAX_RULES = 200;

/**
 * Every rule with its occurrences in one week. The calendar marks the days for the rules of one
 * answer taken together, so it is asked one rule at a time to know which day belongs to which.
 */
async function loadWeek(week: string | null, limit = MAX_RULES): Promise<Week> {
  const entries: Entry[] = [];
  let monday = week;
  let zone = "UTC";
  let dates: string[] = [];
  let cursor: string | null = null;
  for (let asked = 0; asked < limit; asked += 1) {
    const query = new URLSearchParams({ limit: "1" });
    if (monday) query.set("week", monday);
    if (cursor) query.set("cursor", cursor);
    const answer: CalendarAnswer = await get<CalendarAnswer>(`/api/v1/maintenances/calendar?${query.toString()}`);
    monday = answer.week;
    zone = answer.time_zone;
    dates = answer.days.map((day) => day.date);
    entries.push(...answer.items.map((item) => ({ rule: item.maintenance, active: item.active, scheduled: item.scheduled, days: answer.days })));
    cursor = answer.next_cursor;
    if (!cursor) break;
  }
  return { monday: monday ?? "", zone, dates, entries };
}

/* ------------------------------------------------------------------- Dates and words */

const tag = () => (locale() === "fr" ? "fr-FR" : "en-GB");
const pad = (value: number) => String(value).padStart(2, "0");

const inZone = (seconds: number, zone: string, options: Intl.DateTimeFormatOptions, language = tag()) =>
  new Intl.DateTimeFormat(language, { timeZone: zone, ...options }).format(new Date(seconds * 1000));
const clockIn = (seconds: number, zone: string) => inZone(seconds, zone, { hour: "2-digit", minute: "2-digit" });
/** `2026-12-24`: the Swedish format is the ISO one. */
const dayIn = (seconds: number, zone: string) => inZone(seconds, zone, { dateStyle: "short" }, "sv-SE");
/** `2026-12-24T14:05`, comparable with the civil times of a schedule. */
const localNow = (zone: string) => inZone(Date.now() / 1000, zone, { dateStyle: "short", timeStyle: "short" }, "sv-SE").replace(" ", "T");

/** A civil date is formatted at noon UTC, so that no zone moves it. */
const noon = (day: string) => new Date(`${day}T12:00:00Z`);
const dayText = (day: string, options: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat(tag(), { timeZone: "UTC", ...options }).format(noon(day));
const addDays = (day: string, days: number) => new Date(noon(day).getTime() + days * 86_400_000).toISOString().slice(0, 10);

const lasting = (minutes: number): string =>
  minutes % 1440 === 0 ? `${minutes / 1440} ${t("j", "d")}` : minutes % 60 === 0 ? `${minutes / 60} h` : `${minutes} min`;

function later(clock: string, minutes: number): string {
  const [hour = 0, minute = 0] = clock.split(":").map(Number);
  const total = (hour * 60 + minute + minutes) % 1440;
  return `${pad(Math.floor(total / 60))}:${pad(total % 60)}`;
}

/** The short form of a day of the week view. */
const span = (start: string, minutes: number) => (minutes < 1440 ? `${start}${t(" à ", " to ")}${later(start, minutes)}` : `${start}, ${lasting(minutes)}`);

/** The same in a sentence. */
function hours(start: string, minutes: number): string {
  const from = start.slice(0, 5);
  if (minutes >= 1440) return t(`à partir de ${from}, pendant ${lasting(minutes)}`, `from ${from}, for ${lasting(minutes)}`);
  return t(`de ${from} à ${later(from, minutes)}`, `from ${from} to ${later(from, minutes)}`);
}

const weekdays = (): string[] => [
  t("Lundi", "Monday"),
  t("Mardi", "Tuesday"),
  t("Mercredi", "Wednesday"),
  t("Jeudi", "Thursday"),
  t("Vendredi", "Friday"),
  t("Samedi", "Saturday"),
  t("Dimanche", "Sunday"),
];

const strategies = (): Record<Kind, string> => ({
  single: t("Une seule fois", "One time"),
  interval: t("Tous les N jours", "Every N days"),
  weekdays: t("Certains jours de la semaine", "Some days of the week"),
  monthdays: t("Certains jours du mois", "Some days of the month"),
  cron: t("Expression cron", "Cron expression"),
  manual: t("À la main", "By hand"),
});

function summary({ schedule }: Maintenance): string {
  if (schedule.kind === "manual") return t("Démarrée et terminée à la main", "Started and ended by hand");
  const minutes = schedule.duration_minutes;
  const fullDay = (day: string) => dayText(day, { weekday: "long", day: "numeric", month: "long", year: "numeric" });
  switch (schedule.kind) {
    case "cron":
      return t(`Selon l’expression ${schedule.expression}, pendant ${lasting(minutes)}`, `On the expression ${schedule.expression}, for ${lasting(minutes)}`);
    case "single": {
      const day = fullDay(schedule.starts.slice(0, 10));
      return `${day.charAt(0).toUpperCase()}${day.slice(1)}, ${hours(schedule.starts.slice(11), minutes)}`;
    }
    case "interval": {
      const day = fullDay(schedule.starts.slice(0, 10));
      const time = hours(schedule.starts.slice(11), minutes);
      return t(`Tous les ${schedule.every_days} jours à partir du ${day}, ${time}`, `Every ${schedule.every_days} days from ${day}, ${time}`);
    }
    case "weekdays": {
      const names = schedule.days.map((day) => weekdays()[day - 1] ?? "");
      const time = hours(schedule.time, minutes);
      return t(`Le ${names.join(", le ").toLowerCase()}, ${time}`, `Every ${names.join(", ")}, ${time}`);
    }
    case "monthdays": {
      const days = schedule.days.join(", ");
      const time = hours(schedule.time, minutes);
      return t(`Le ${days} du mois, ${time}`, `Day ${days} of the month, ${time}`);
    }
  }
}

/** The server names an immediate maintenance in English. */
const ruleName = (rule: Maintenance): string =>
  rule.schedule.kind === "single" && rule.started_at !== null && rule.name === "Immediate maintenance"
    ? t("Maintenance immédiate", "Immediate maintenance")
    : rule.name;

const monitorLabel = (monitor: Monitor): string => (monitor.kind === "group" ? `${monitor.name} (${t("groupe", "group")})` : monitor.name);

const targetNames = (rule: Maintenance, monitors: Monitor[]): string =>
  monitors.filter((monitor) => rule.monitor_ids.includes(monitor.id)).map((monitor) => monitor.name).join(", ") || t("Aucun moniteur", "No monitor");

/* ----------------------------------------------------------------------------- State */

type RuleState = "running" | "planned" | "ready" | "over" | "disabled";
const ORDER: Record<RuleState, number> = { running: 0, planned: 1, ready: 2, over: 3, disabled: 4 };

const runningByHand = (rule: Maintenance) => rule.schedule.kind === "manual" && rule.started_at !== null && rule.ended_at === null;

/** `entry` must come from the current week: the calendar only reports what runs now there. */
function stateOf({ rule, active, scheduled }: Entry, zone: string): RuleState {
  const { schedule } = rule;
  if (!rule.enabled) return "disabled";
  if (active || runningByHand(rule)) return "running";
  if (schedule.kind === "manual") return "ready";
  if (schedule.kind === "single" && !scheduled) {
    const end = new Date(Date.parse(`${schedule.starts}Z`) + schedule.duration_minutes * 60_000).toISOString().slice(0, 16);
    if (end <= localNow(zone)) return "over";
  }
  return "planned";
}

function RuleBadge({ state }: { state: RuleState }) {
  if (state === "disabled") return <Badge variant="outline">{t("Désactivée", "Disabled")}</Badge>;
  if (state === "running") return <StatusBadge tone="warning">{t("En cours", "In progress")}</StatusBadge>;
  return <StatusBadge tone="neutral">{state === "ready" ? t("Prête", "Ready") : state === "over" ? t("Terminée", "Over") : t("Prévue", "Scheduled")}</StatusBadge>;
}

/* -------------------------------------------------------------------------- Calendar */

/** What a day of the week view says about a rule. */
function cellHours(entry: Entry, day: string, zone: string): string {
  const { schedule } = entry.rule;
  if (schedule.kind === "manual") return t("Jusqu’à l’arrêt", "Until ended");
  if (schedule.kind === "weekdays" || schedule.kind === "monthdays") return span(schedule.time.slice(0, 5), schedule.duration_minutes);
  const occurrences = [entry.active, entry.scheduled].filter((occurrence): occurrence is Occurrence => occurrence !== null);
  // A cron expression may start at several times of day: only the day of a named occurrence is sure.
  const occurrence = schedule.kind === "cron" ? occurrences.find((item) => dayIn(item.starts_at, zone) === day) : occurrences[occurrences.length - 1];
  return occurrence ? span(clockIn(occurrence.starts_at, zone), schedule.duration_minutes) : "";
}

function WeekCard({ week, offset, onOffset }: { week: Week; offset: number; onOffset: (offset: number) => void }) {
  const today = localNow(week.zone).slice(0, 10);
  const marked = (entry: Entry, index: number) => Boolean(entry.days[index]?.active || entry.days[index]?.scheduled);
  const monday = dayText(week.monday, { day: "numeric", month: "long" });
  return (
    <Card
      title={offset === 0 ? t("Cette semaine", "This week") : t(`Semaine du ${monday}`, `Week of ${monday}`)}
      bodyClassName="p-0"
      control={
        <>
          {offset !== 0 && <Button size="sm" variant="ghost" onClick={() => onOffset(0)}>{t("Cette semaine", "This week")}</Button>}
          <span className="flex gap-1">
            <Button size="sm" variant="secondary" shape="square" icon={CaretLeftIcon} aria-label={t("Semaine précédente", "Previous week")} onClick={() => onOffset(offset - 1)} />
            <Button size="sm" variant="secondary" shape="square" icon={CaretRightIcon} aria-label={t("Semaine suivante", "Next week")} onClick={() => onOffset(offset + 1)} />
          </span>
        </>
      }
      footer={t(`Heures du fuseau ${week.zone}, celui de l’organisation. Les fenêtres terminées ne sont plus affichées.`, `Times in ${week.zone}, the organisation’s zone. Finished windows are no longer shown.`)}
    >
      <ol className="m-0 grid list-none p-0 md:grid-cols-7">
        {week.dates.map((day, index) => {
          const entries = week.entries.filter((entry) => marked(entry, index));
          const isToday = day === today;
          return (
            <li key={day} className={cn("min-w-0 border-kumo-hairline p-3 max-md:border-t max-md:first:border-t-0 md:min-h-40 md:border-l md:first:border-l-0", entries.length === 0 && !isToday && "max-md:hidden")} aria-current={isToday ? "date" : undefined}>
              <div className={cn("text-sm", isToday ? "font-medium text-kumo-default" : "text-kumo-subtle")}>
                {weekdays()[index]}
                <span className="chiffres block max-md:ml-1.5 max-md:inline">{dayText(day, { day: "numeric", month: "long" })}{isToday && t(", aujourd’hui", ", today")}</span>
              </div>
              <div className="mt-2.5 flex flex-col gap-2">
                {entries.map((entry) => (
                  <a key={entry.rule.id} href={href(`/maintenances/${entry.rule.id}`)} className="block rounded-md bg-kumo-canvas px-2.5 py-2 text-sm text-kumo-default no-underline ring ring-kumo-line hover:bg-kumo-tint focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
                    <span className="chiffres block text-kumo-subtle">
                      {entry.days[index]?.active && `${t("En cours", "In progress")} · `}
                      {cellHours(entry, day, week.zone)}
                    </span>
                    <span className="block font-medium break-words">{ruleName(entry.rule)}</span>
                  </a>
                ))}
                {entries.length === 0 && isToday && <span className="text-sm text-kumo-subtle md:hidden">{t("Rien de prévu.", "Nothing planned.")}</span>}
              </div>
            </li>
          );
        })}
      </ol>
      {!week.entries.some((entry) => week.dates.some((_, index) => marked(entry, index))) && (
        <p className="m-0 border-t border-kumo-hairline px-4 py-4 text-sm text-kumo-subtle">{t("Aucune maintenance prévue cette semaine.", "No maintenance planned this week.")}</p>
      )}
    </Card>
  );
}

/* ------------------------------------------------------------------------------ List */

export function Maintenances() {
  const manage = useCan("manage_maintenance");
  const manageMonitors = useCan("manage_monitors");
  const announce = useCan("manage_incidents");
  const [, run] = useAction();
  const [offset, setOffset] = useState(0);
  const [immediate, setImmediate] = useState(false);
  // A new number at each opening starts the dialog's fields again.
  const [opening, setOpening] = useState(0);
  const [removal, setRemoval] = useState<Maintenance | null>(null);
  const [removing, setRemoving] = useState(false);

  const current = useCombined("maintenances", () => loadWeek(null));
  const monday = current.data?.monday;
  const other = useCombined(offset !== 0 && monday ? `maintenances:${offset}` : null, () => loadWeek(addDays(monday as string, offset * 7)));
  const monitors = useList<Monitor>("/api/v1/monitors");
  const reload = () => {
    current.reload();
    other.reload();
  };

  const toggle = async (rule: Maintenance, action: "start" | "end") => {
    await run(
      () => post(`/api/v1/maintenances/${rule.id}/${action}`),
      action === "start" ? t("Maintenance démarrée", "Maintenance started") : t("Maintenance terminée", "Maintenance ended"),
    );
    reload();
  };

  return (
    <Page>
      <Header
        title="Maintenances"
        text={t("Pendant une intervention prévue, les moniteurs choisis passent en maintenance : aucune alerte ne part.", "During planned work, the chosen monitors go into maintenance: no alert is sent.")}
        actions={
          manage && (monitors.data?.length ?? 0) > 0 && (
            <>
              <Button variant="secondary" icon={PlayIcon} onClick={() => { setOpening(opening + 1); setImmediate(true); }}>{t("Commencer maintenant", "Start now")}</Button>
              <LinkButton href={href("/maintenances/new")} variant="primary" icon={PlusIcon}>{t("Planifier", "Schedule")}</LinkButton>
            </>
          )
        }
      />
      <Read resource={current} what={t("les maintenances", "the maintenance rules")} rows={4}>
        {(thisWeek) => (
          <Read resource={monitors} what={t("les moniteurs", "the monitors")}>
            {(targets) => {
              if (targets.length === 0 && thisWeek.entries.length === 0)
                return (
                  <EmptyState icon={<WrenchIcon size={40} className="text-kumo-subtle" />} title={t("Rien à mettre en maintenance", "Nothing to put in maintenance")} text={t("Une maintenance porte sur des moniteurs. Ajoutez-en un d’abord.", "Maintenance applies to monitors. Add one first.")}>
                    {manageMonitors && <LinkButton href={href("/monitors/new")} variant="primary">{t("Ajouter un moniteur", "Add a monitor")}</LinkButton>}
                  </EmptyState>
                );
              const rules = thisWeek.entries
                .map((entry) => ({ rule: entry.rule, state: stateOf(entry, thisWeek.zone) }))
                .sort((a, b) => ORDER[a.state] - ORDER[b.state]);
              return (
                <div className="flex flex-col gap-6">
                  <Read resource={offset === 0 ? current : other} what={t("cette semaine", "this week")} rows={3}>
                    {(week) => <WeekCard week={week} offset={offset} onOffset={setOffset} />}
                  </Read>
                  {rules.length > 0 && (
                    <Card title={t("Toutes les maintenances", "All maintenance rules")} bodyClassName="p-0">
                      {rules.map(({ rule, state }) => {
                        const name = ruleName(rule);
                        const byHand = rule.schedule.kind === "manual";
                        return (
                          <Row key={rule.id} title={name} to={`/maintenances/${rule.id}`} text={`${summary(rule)}. ${targetNames(rule, targets)}.`}>
                            <RuleBadge state={state} />
                            {manage && byHand && rule.enabled &&
                              (runningByHand(rule) ? (
                                <Button size="sm" variant="secondary" icon={StopIcon} aria-label={t(`Terminer ${name}`, `End ${name}`)} onClick={() => void toggle(rule, "end")}>{t("Terminer", "End")}</Button>
                              ) : (
                                <Button size="sm" variant="secondary" icon={PlayIcon} aria-label={t(`Démarrer ${name}`, `Start ${name}`)} onClick={() => void toggle(rule, "start")}>{t("Démarrer", "Start")}</Button>
                              ))}
                            {(manage || !byHand) && (
                              <DropdownMenu>
                                <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={t(`Actions pour ${name}`, `Actions for ${name}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                                <DropdownMenu.Content align="end" className="min-w-56">
                                  {manage && <DropdownMenu.LinkItem href={href(`/maintenances/${rule.id}`)} icon={PencilSimpleIcon}>{t("Modifier", "Edit")}</DropdownMenu.LinkItem>}
                                  {!byHand && <DropdownMenu.LinkItem href={href(`/maintenances/${rule.id}/announcements`)} icon={MegaphoneIcon}>{announce ? t("Annoncer sur une page", "Announce on a page") : t("Voir les annonces", "View announcements")}</DropdownMenu.LinkItem>}
                                  {manage && (
                                    <>
                                      <DropdownMenu.Separator />
                                      <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => { setRemoval(rule); setRemoving(true); }}>{t("Supprimer…", "Delete…")}</DropdownMenu.Item>
                                    </>
                                  )}
                                </DropdownMenu.Content>
                              </DropdownMenu>
                            )}
                          </Row>
                        );
                      })}
                    </Card>
                  )}
                </div>
              );
            }}
          </Read>
        )}
      </Read>
      <ImmediateDialog key={opening} monitors={monitors.data ?? []} open={immediate} close={() => setImmediate(false)} done={reload} />
      {removal && <RemoveDialog rule={removal} open={removing} close={() => setRemoving(false)} done={reload} />}
    </Page>
  );
}

function RemoveDialog({ rule, open, close, done }: { rule: Maintenance; open: boolean; close: () => void; done: () => void }) {
  const [, run] = useAction();
  const name = ruleName(rule);
  return (
    <ConfirmDialog
      open={open}
      close={close}
      danger
      title={t(`Supprimer « ${name} » ?`, `Delete “${name}”?`)}
      action={t("Supprimer la maintenance", "Delete maintenance")}
      text={t("Les alertes ne seront plus suspendues aux heures prévues. Cette action est définitive.", "Alerts will no longer be suspended at the planned times. This cannot be undone.")}
      onConfirm={() => void run(() => remove(`/api/v1/maintenances/${rule.id}`), t("Maintenance supprimée", "Maintenance deleted")).then((deleted) => deleted && done())}
    />
  );
}

function ImmediateDialog({ monitors, open, close, done }: { monitors: Monitor[]; open: boolean; close: () => void; done: () => void }) {
  const [busy, run] = useAction();
  const [target, setTarget] = useState(String(monitors[0]?.id ?? ""));
  const [minutes, setMinutes] = useState("60");
  const [tried, setTried] = useState(false);
  const length = Number(minutes);
  const valid = Number.isInteger(length) && length >= 1 && length <= 1440;
  return (
    <FormDialog
      open={open}
      close={close}
      busy={busy}
      title={t("Commencer une maintenance", "Start maintenance")}
      text={t("Les alertes de ce moniteur ou de ce groupe s’arrêtent tout de suite, puis reprennent toutes seules.", "Alerts for this monitor or group stop at once, then resume on their own.")}
      action={t("Commencer", "Start")}
      submit={async () => {
        setTried(true);
        if (!valid || !target) return false;
        const started = await run(
          () => post("/api/v1/maintenances/now", { monitor_id: Number(target), duration_minutes: length }),
          t("Maintenance commencée", "Maintenance started"),
        );
        if (started) done();
        return started;
      }}
    >
      <Select label={t("Moniteur ou groupe", "Monitor or group")} className="w-full" value={target} onValueChange={(value) => setTarget(String(value))} items={Object.fromEntries(monitors.map((monitor) => [String(monitor.id), monitorLabel(monitor)]))} />
      <Input label={t("Durée, en minutes", "Duration, in minutes")} inputMode="numeric" value={minutes} onChange={(event) => setMinutes(event.target.value)} {...fieldError(tried && !valid && t("Entre 1 et 1 440 minutes (24 heures).", "Between 1 and 1,440 minutes (24 hours)."))} />
    </FormDialog>
  );
}

/* --------------------------------------------------------------------------- One rule */

export function MaintenanceForm({ id }: { id?: number }) {
  const { segments } = useRoute();
  if (id !== undefined && segments[2] === "announcements") return <Announcements ruleId={id} />;
  return <MaintenanceRule {...(id === undefined ? {} : { id })} />;
}

function MaintenanceRule({ id }: { id?: number }) {
  const manage = useCan("manage_maintenance");
  // The current week says whether the rule runs, and in which time zone its times are written.
  const resource = useCombined(`maintenance:${id ?? "new"}`, async () => {
    const [week, monitors] = await Promise.all([loadWeek(null, id === undefined ? 1 : MAX_RULES), getAll<Monitor>("/api/v1/monitors")]);
    return { week, monitors };
  });
  const entry = id === undefined ? undefined : resource.data?.week.entries.find((item) => item.rule.id === id);
  useCrumb(entry ? ruleName(entry.rule) : undefined);

  if (id === undefined && !manage) return <NoAccess title={t("Vous ne pouvez pas planifier de maintenance", "You cannot schedule maintenance")} />;
  if (id !== undefined && resource.data && !entry)
    return <NotFound title={t("Cette maintenance n’existe pas", "This maintenance does not exist")} back="/maintenances" label={t("Voir les maintenances", "See maintenance")} />;
  return (
    <Page narrow>
      <Read resource={resource} what={t("cette maintenance", "this maintenance")} rows={3}>
        {({ week, monitors }) => <RuleSheet entry={entry} zone={week.zone} monitors={monitors} />}
      </Read>
    </Page>
  );
}

function RuleSheet({ entry, zone, monitors }: { entry: Entry | undefined; zone: string; monitors: Monitor[] }) {
  const manage = useCan("manage_maintenance");
  const announce = useCan("manage_incidents");
  const [removing, setRemoving] = useState(false);
  const rule = entry?.rule;
  return (
    <>
      <Header
        title={rule ? ruleName(rule) : t("Planifier une maintenance", "Schedule maintenance")}
        badge={entry && <RuleBadge state={stateOf(entry, zone)} />}
        text={rule ? `${summary(rule)}.` : t("Aucune alerte ne partira pendant l’intervention.", "No alert is sent during the work.")}
        actions={
          rule && (
            <>
              {rule.schedule.kind !== "manual" && <LinkButton href={href(`/maintenances/${rule.id}/announcements`)} variant="secondary" icon={MegaphoneIcon}>{announce ? t("Annoncer", "Announce") : t("Voir les annonces", "View announcements")}</LinkButton>}
              {manage && <Button variant="secondary-destructive" onClick={() => setRemoving(true)}>{t("Supprimer…", "Delete…")}</Button>}
            </>
          )
        }
      />
      {manage ? (
        monitors.length === 0 && !rule ? (
          <EmptyState icon={<WrenchIcon size={40} className="text-kumo-subtle" />} title={t("Rien à mettre en maintenance", "Nothing to put in maintenance")} text={t("Une maintenance porte sur des moniteurs. Ajoutez-en un d’abord.", "Maintenance applies to monitors. Add one first.")}>
            <LinkButton href={href("/monitors")} variant="primary">{t("Voir les moniteurs", "See the monitors")}</LinkButton>
          </EmptyState>
        ) : (
          <RuleEditor key={rule?.id ?? "new"} rule={rule} zone={zone} monitors={monitors} />
        )
      ) : (
        rule && (
          <div className="flex flex-col gap-6">
            <Card title={t("Moniteurs concernés", "Monitors concerned")}><p className="m-0 text-base">{targetNames(rule, monitors)}</p></Card>
            {rule.description && <Card title="Description"><p className="m-0 text-base whitespace-pre-line">{rule.description}</p></Card>}
          </div>
        )
      )}
      {rule && <RemoveDialog rule={rule} open={removing} close={() => setRemoving(false)} done={() => go("/maintenances")} />}
    </>
  );
}

type Field = "name" | "targets" | "description" | "day" | "time" | "every" | "days" | "monthdays" | "cron" | "duration";

/** The field a refused rule is about. */
function refusedField(error: unknown, kind: Kind): Field | null {
  if (!(error instanceof ApiError)) return null;
  if (error.code === "invalid_days") return kind === "monthdays" ? "monthdays" : "days";
  const fields: Record<string, Field> = {
    invalid_name: "name",
    invalid_targets: "targets",
    validation_failed: "targets",
    invalid_description: "description",
    invalid_start: "day",
    invalid_time: "time",
    invalid_interval: "every",
    invalid_cron: "cron",
    invalid_duration: "duration",
  };
  return fields[error.code] ?? null;
}

const whole = (value: number, min: number, max: number) => Number.isInteger(value) && value >= min && value <= max;

function RuleEditor({ rule, zone, monitors }: { rule: Maintenance | undefined; zone: string; monitors: Monitor[] }) {
  const [busy, run] = useAction();
  const schedule = rule?.schedule;
  // Stored civil times are kept as written, seconds included: an unchanged start keeps a running window.
  const starts = schedule?.kind === "single" || schedule?.kind === "interval" ? schedule.starts : `${addDays(localNow(zone).slice(0, 10), 1)}T22:00`;
  const [name, setName] = useState(rule?.name ?? "");
  const [targets, setTargets] = useState<string[]>(rule?.monitor_ids.map(String) ?? []);
  const [kind, setKind] = useState<Kind>(schedule?.kind ?? "single");
  const [day, setDay] = useState(starts.slice(0, 10));
  const [at, setAt] = useState(schedule?.kind === "weekdays" || schedule?.kind === "monthdays" ? schedule.time : starts.slice(11));
  const [every, setEvery] = useState(String(schedule?.kind === "interval" ? schedule.every_days : 7));
  const [days, setDays] = useState<string[]>(schedule?.kind === "weekdays" ? schedule.days.map(String) : ["7"]);
  const [monthdays, setMonthdays] = useState(schedule?.kind === "monthdays" ? schedule.days.join(", ") : "1");
  const [expression, setExpression] = useState(schedule?.kind === "cron" ? schedule.expression : "");
  const [minutes, setMinutes] = useState(String(schedule && schedule.kind !== "manual" ? schedule.duration_minutes : 60));
  const [description, setDescription] = useState(rule?.description ?? "");
  const [enabled, setEnabled] = useState(rule?.enabled ?? true);
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Field | null>(null);

  const length = Number(minutes);
  const monthList = monthdays.split(",").map((value) => Number(value.trim()));
  const dated = kind === "single" || kind === "interval";
  const timed = kind !== "manual" && kind !== "cron";

  const checks: Record<Field, [boolean, string]> = {
    name: [!name.trim() || [...name.trim()].length > 120, t("Donnez un nom de 1 à 120 caractères.", "Enter a name of 1 to 120 characters.")],
    targets: [targets.length === 0 || targets.length > 50, t("Choisissez de 1 à 50 moniteurs.", "Choose 1 to 50 monitors.")],
    description: [[...description].length > 4000, t("4 000 caractères au plus.", "At most 4,000 characters.")],
    day: [dated && !day, t("Choisissez une date.", "Choose a date.")],
    time: [timed && !at, t("Choisissez une heure de début.", "Choose a start time.")],
    every: [kind === "interval" && !whole(Number(every), 1, 4_294_967_295), t("Un nombre de jours, au moins 1.", "A number of days, at least 1.")],
    days: [kind === "weekdays" && days.length === 0, t("Choisissez au moins un jour.", "Choose at least one day.")],
    monthdays: [
      kind === "monthdays" && !(monthList.every((value) => whole(value, 1, 31)) && new Set(monthList).size === monthList.length),
      t("Des numéros de jour distincts, séparés par des virgules. Exemple : 1, 15", "Distinct day numbers separated by commas. Example: 1, 15"),
    ],
    cron: [kind === "cron" && expression.trim().split(/\s+/).length !== 5, t("Cinq champs séparés par des espaces. Exemple : 0 23 * * 5", "Five fields separated by spaces. Example: 0 23 * * 5")],
    duration: [kind !== "manual" && !whole(length, 1, 10_080), t("Entre 1 et 10 080 minutes (7 jours).", "Between 1 and 10,080 minutes (7 days).")],
  };
  const problem = (field: Field): string | undefined => (refused === field || (tried && checks[field][0]) ? checks[field][1] : undefined);
  const group = (field: Field) => {
    const message = problem(field);
    return message ? { error: message } : {};
  };

  const built = (): Schedule => {
    switch (kind) {
      case "manual":
        return { kind };
      case "single":
        return { kind, starts: `${day}T${at}`, duration_minutes: length };
      case "interval":
        return { kind, starts: `${day}T${at}`, every_days: Number(every), duration_minutes: length };
      case "weekdays":
        return { kind, days: days.map(Number).sort((a, b) => a - b), time: at, duration_minutes: length };
      case "monthdays":
        return { kind, days: [...monthList].sort((a, b) => a - b), time: at, duration_minutes: length };
      case "cron":
        return { kind, expression: expression.trim(), duration_minutes: length };
    }
  };

  const save = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setRefused(null);
    if (Object.values(checks).some(([wrong]) => wrong)) return;
    const draft = { name: name.trim(), description: description.trim() || null, enabled, monitor_ids: targets.map(Number), schedule: built() };
    const saved = await run(
      () => (rule ? put(`/api/v1/maintenances/${rule.id}`, draft) : post("/api/v1/maintenances", draft)),
      rule ? t("Maintenance enregistrée", "Maintenance saved") : t("Maintenance planifiée", "Maintenance scheduled"),
      (error) => setRefused(refusedField(error, kind)),
    );
    if (saved) go("/maintenances");
  };

  const ending =
    timed && at && whole(length, 1, 10_080)
      ? { description: length < 1440 ? t(`Fin à ${later(at, length)}.`, `Ends at ${later(at, length)}.`) : t(`Dure ${lasting(length)}.`, `Lasts ${lasting(length)}.`) }
      : {};

  return (
    <form noValidate onSubmit={save} className="flex flex-col gap-6">
      <Card title={t("Quoi", "What")} bodyClassName="p-5">
        <div className="flex flex-col gap-5">
          <Input label={t("Nom", "Name")} placeholder={t("Mise à jour du serveur", "Server update")} value={name} onChange={(event) => setName(event.target.value)} {...fieldError(problem("name"))} />
          <Checkbox.Group legend={t("Moniteurs concernés", "Monitors concerned")} value={targets} allValues={monitors.map((monitor) => String(monitor.id))} onValueChange={setTargets} {...group("targets")}>
            <div className="grid max-h-64 gap-x-6 gap-y-2.5 overflow-y-auto rounded-lg p-3.5 ring ring-kumo-line sm:grid-cols-2">
              {monitors.map((monitor) => <Checkbox.Item key={monitor.id} value={String(monitor.id)} label={monitorLabel(monitor)} />)}
            </div>
          </Checkbox.Group>
        </div>
      </Card>
      <Card title={t("Quand", "When")} text={t(`Heures du fuseau ${zone}, celui de l’organisation.`, `Times in ${zone}, the organisation’s zone.`)} bodyClassName="p-5">
        <div className="flex flex-col gap-5">
          <Select label={t("Répétition", "Recurrence")} className="w-full sm:w-80" value={kind} onValueChange={(value) => { setKind(String(value) as Kind); setRefused(null); }} items={strategies()} />
          {kind === "manual" ? (
            <p className="m-0 text-sm text-kumo-subtle">{t("Vous la démarrez et la terminez depuis la liste des maintenances.", "You start and end it from the list of maintenance rules.")}</p>
          ) : (
            <>
              {kind === "weekdays" && (
                <Checkbox.Group legend={t("Jours", "Days")} value={days} allValues={weekdays().map((_, index) => String(index + 1))} onValueChange={setDays} {...group("days")}>
                  <div className="flex flex-wrap gap-x-5 gap-y-2.5">
                    {weekdays().map((label, index) => <Checkbox.Item key={label} value={String(index + 1)} label={label} />)}
                  </div>
                </Checkbox.Group>
              )}
              {kind === "cron" && (
                <Input label={t("Expression cron", "Cron expression")} className="font-mono" placeholder="0 23 * * 5" value={expression} onChange={(event) => setExpression(event.target.value)} {...(problem("cron") ? fieldError(problem("cron")) : { description: t("Minute, heure, jour du mois, mois, jour de la semaine.", "Minute, hour, day of month, month, day of week.") })} />
              )}
              {kind === "monthdays" && (
                <Input label={t("Jours du mois", "Days of the month")} className="w-full sm:w-80" value={monthdays} onChange={(event) => setMonthdays(event.target.value)} {...(problem("monthdays") ? fieldError(problem("monthdays")) : { description: t("Séparés par des virgules.", "Separated by commas.") })} />
              )}
              <div className="grid items-start gap-5 sm:grid-cols-3">
                {dated && <Input type="date" label={kind === "interval" ? t("Première date", "First date") : "Date"} value={day} onChange={(event) => setDay(event.target.value)} {...fieldError(problem("day"))} />}
                {kind === "interval" && <Input label={t("Tous les (jours)", "Every (days)")} inputMode="numeric" value={every} onChange={(event) => setEvery(event.target.value)} {...fieldError(problem("every"))} />}
                {timed && <Input type="time" label={t("Heure de début", "Start time")} value={at} onChange={(event) => setAt(event.target.value)} {...fieldError(problem("time"))} />}
                <Input label={t("Durée, en minutes", "Duration, in minutes")} inputMode="numeric" value={minutes} onChange={(event) => setMinutes(event.target.value)} {...(problem("duration") ? fieldError(problem("duration")) : ending)} />
              </div>
            </>
          )}
        </div>
      </Card>
      <Card title={t("Réglages supplémentaires", "Additional settings")} bodyClassName="px-5 py-3">
        <Expandable title={t("Description et activation", "Description and activation")} open={Boolean(rule && (rule.description || !rule.enabled))}>
          <InputArea label="Description" rows={2} value={description} onChange={(event) => setDescription(event.target.value)} {...(problem("description") ? fieldError(problem("description")) : { description: t("Visible seulement dans l’administration.", "Only visible in the administration.") })} />
          <Switch label={t("Maintenance active", "Maintenance enabled")} checked={enabled} onCheckedChange={setEnabled} />
        </Expandable>
      </Card>
      <div className="flex justify-end gap-2">
        <LinkButton href={href("/maintenances")} variant="secondary">{t("Annuler", "Cancel")}</LinkButton>
        <Button type="submit" variant="primary" disabled={busy}>{rule ? t("Enregistrer", "Save") : t("Planifier", "Schedule")}</Button>
      </div>
    </form>
  );
}
