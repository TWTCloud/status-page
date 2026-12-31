/** Monitors: the list with its filters and groups, and one monitor's detail. */
import { Badge, Button, DropdownMenu, InputGroup, LayerCard, LinkButton, Loader, Select, Table, Toolbar, cn } from "@cloudflare/kumo";
import {
  ArrowSquareOutIcon, BracketsCurlyIcon, BroadcastIcon, BrowserIcon, CalendarIcon, CaretRightIcon, CheckCircleIcon, CopySimpleIcon, CubeIcon, DatabaseIcon, DotsThreeIcon, EnvelopeSimpleIcon, EyeIcon, FolderIcon, FunnelSimpleIcon, GameControllerIcon, GlobeHemisphereWestIcon, GlobeSimpleIcon, HardDrivesIcon, KeyIcon, LightningIcon, MagnifyingGlassIcon, NetworkIcon, PauseIcon, PencilSimpleIcon, PhoneIcon, PlayIcon, PlugIcon, PlugsConnectedIcon, PlusIcon, PulseIcon, QueueIcon, TagIcon, TextAaIcon, TrashIcon, TreeStructureIcon, WarningOctagonIcon, WaveformIcon, XIcon, type Icon,
} from "@phosphor-icons/react";
import { Fragment, useRef, useState, type MouseEvent } from "react";
import { ApiError, get, getAll, post, remove, type Paginated } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useCombined, useList, useResource } from "../data.ts";
import { describe } from "../errors.ts";
import { date, dateTime, dayMonth, duration, since, timeSeconds } from "../format.ts";
import { locale, t } from "../i18n.ts";
import { go, href, useRoute } from "../route.ts";
import { useCan, useSession } from "../session.ts";
import { announce, toasts, useAction } from "../toast.ts";
import {
  Card, CheckBars, ConfirmDialog, CopyValue, DetailList, EmptyState, Expandable, Header, IconFrame, Loading, MonitorBadge, NotFound, Page, Read, RouteTabs, monitorStatus, type MonitorStatus,
} from "../ui.tsx";
import { causeText, type Cause } from "./cause.ts";
import { Measures, ResponseChart, historyName, latency, periodName, ratio, type Bucket, type Period, type ShortHistory, type Summary } from "./chart.tsx";
import { DomainSettings } from "./domain-settings.tsx";
import { locationReason } from "./monitor-spec.ts";

const REFRESH = 15_000;
const PAGE_SIZE = 50;
/** The server takes at most this many ids in one bulk request. */
const BATCH = 100;
/** A filter that filters nothing: a tag cannot hold a line break, so none can be mistaken for it. */
const ANY = "\n";
const MOBILE_FILTER = "max-md:h-auto max-md:min-h-9 max-md:w-full max-md:py-1 max-md:text-left max-md:[&>svg]:shrink-0 max-md:[&_.truncate]:wrap-anywhere max-md:[&_.truncate]:whitespace-normal";

export interface MonitorItem {
  id: number;
  name: string;
  kind: string;
  status: MonitorStatus;
  parent: number | null;
  /** `null` for the built-in collector. */
  collector: string | null;
  tags: string[];
  uptime_24h: number | null;
  recent: MonitorStatus[];
  changed_at: number | null;
  target: string;
}

interface MonitorPage {
  items: MonitorItem[];
  total: number;
  next_cursor: string | null;
  /** Totals by state over the whole organisation. */
  counts: Record<MonitorStatus, number>;
}

interface Beat {
  time: number;
  status: MonitorStatus;
  ping_ms: number | null;
  important: boolean;
  /** Set for a failed check, when the reader manages the monitors. */
  cause: Cause | null;
}

interface Detail {
  id: number;
  name: string;
  description: string | null;
  active: boolean;
  location_id: number;
  kind: { type: string; spec?: { manual_expiry?: string | null } };
  interval: number;
  parent: number | null;
  notifications: number[];
  tags: string[];
  children: number[];
  unavailable_reason: string | null;
  status: MonitorStatus;
  changed_at: number | null;
  target: string;
  collector: string | null;
  certificate: { subject: string; issuer: string; not_after: number } | null;
  domain?: {
    checked_at: number;
    expires_on: string | null;
    source: "rdap" | "manual" | null;
    registry_read: boolean;
    statuses: string[];
  } | null;
  important_events: Beat[];
}

interface Report {
  period: Period;
  available_periods: Period[];
  short_history: ShortHistory | null;
  uptime: Partial<Record<Period, number | null>>;
  summaries: Summary[];
  buckets: Bucket[];
}

interface Probe {
  up: boolean;
  code: "ok" | "timeout" | "maintenance" | "target_not_allowed" | "target_busy" | "failed";
  ping_ms: number | null;
}

/* ------------------------------------------------------------------ Shared words */

export function monitorType(kind: string): { name: string; icon: Icon } {
  const types: Record<string, [string, Icon]> = {
    http: [t("Site ou API (HTTP)", "Website or API (HTTP)"), BrowserIcon],
    keyword: [t("Mot-clé dans une page", "Keyword in a page"), TextAaIcon],
    "json-query": [t("Valeur dans un JSON (JSONPath)", "Value in JSON (JSONPath)"), BracketsCurlyIcon],
    dns: [t("Nom de domaine (DNS)", "Domain name (DNS)"), GlobeSimpleIcon],
    domain: [t("Échéance d’un domaine", "Domain expiry"), CalendarIcon],
    port: [t("Port TCP", "TCP port"), PlugIcon],
    ping: [t("Machine (ping ICMP)", "Machine (ICMP ping)"), WaveformIcon],
    "websocket-upgrade": ["WebSocket", PlugsConnectedIcon],
    push: [t("Signal reçu (Push)", "Received signal (Push)"), BroadcastIcon],
    group: [t("Groupe de moniteurs", "Monitor group"), FolderIcon],
    postgres: ["PostgreSQL", DatabaseIcon],
    mysql: [t("MySQL ou MariaDB", "MySQL or MariaDB"), DatabaseIcon],
    sqlserver: ["SQL Server", DatabaseIcon],
    mongodb: ["MongoDB", DatabaseIcon],
    redis: ["Redis", DatabaseIcon],
    smtp: [t("Serveur d’e-mails (SMTP)", "Mail server (SMTP)"), EnvelopeSimpleIcon],
    "grpc-keyword": [t("gRPC avec mot-clé", "gRPC with keyword"), TreeStructureIcon],
    mqtt: ["MQTT", QueueIcon],
    rabbitmq: ["RabbitMQ", QueueIcon],
    "kafka-producer": [t("Kafka (producteur)", "Kafka (producer)"), QueueIcon],
    snmp: ["SNMP", HardDrivesIcon],
    radius: ["RADIUS", KeyIcon],
    "sip-options": [t("Téléphonie (SIP OPTIONS)", "Telephony (SIP OPTIONS)"), PhoneIcon],
    docker: [t("Conteneur Docker", "Docker container"), CubeIcon],
    "game-server": [t("Serveur de jeu", "Game server"), GameControllerIcon],
    "tailscale-ping": [t("Machine Tailscale", "Tailscale machine"), NetworkIcon],
    globalping: ["Globalping", GlobeHemisphereWestIcon],
  };
  const [name, icon] = types[kind] ?? [kind, PulseIcon];
  return { name, icon };
}


const RANK: Record<MonitorStatus, number> = { down: 0, unknown: 1, pending: 2, maintenance: 3, up: 4, paused: 5 };
export const byState = (a: { status: MonitorStatus }, b: { status: MonitorStatus }): number => RANK[a.status] - RANK[b.status];

/** How long the monitor has been in its state. The server dates neither a pause nor a silence. */
export const stateSince = (monitor: { status: MonitorStatus; changed_at: number | null }): string =>
  monitor.changed_at !== null && monitor.status !== "paused" && monitor.status !== "unknown" ? since(monitor.changed_at) : "";

const collectorName = (collector: string | null): string => collector ?? t("Collecteur local", "Local collector");

/** The value on screen, kept while the next one is read, so that nothing blinks. */
function useKept<T>(value: T | undefined): T | undefined {
  const [kept, setKept] = useState(value);
  if (value !== undefined && value !== kept) setKept(value);
  return value ?? kept;
}

/* ------------------------------------------------------------------------ Reading */

function listQuery(search: string, state: string, kind: string, tag: string): string {
  const query = new URLSearchParams();
  if (search) query.set("search", search);
  if (state !== ANY) query.set("status", state);
  if (kind !== ANY) query.set("kind", kind);
  if (tag !== ANY) query.set("tag", tag);
  return query.toString();
}

async function readMonitors(query: string, pages: number): Promise<{ items: MonitorItem[]; more: boolean; counts: MonitorPage["counts"] | undefined }> {
  const items: MonitorItem[] = [];
  let cursor: string | null = null;
  let counts: MonitorPage["counts"] | undefined;
  for (let page = 0; page < pages; page += 1) {
    const params = new URLSearchParams(query);
    params.set("limit", String(PAGE_SIZE));
    if (cursor) params.set("cursor", cursor);
    const answer: MonitorPage = await get<MonitorPage>(`/api/v1/monitors?${params.toString()}`);
    items.push(...answer.items);
    counts = answer.counts;
    cursor = answer.next_cursor;
    if (!cursor) break;
  }
  return { items, more: Boolean(cursor), counts };
}

const COUNTED: MonitorStatus[] = ["down", "unknown", "pending", "up", "maintenance", "paused"];

interface Placement {
  id: number;
  title: string;
  /** Visitors see it there: the page is published and so is the component. */
  shown: boolean;
}

/** The status pages that carry a monitor. */
async function readPlacements(monitor: number): Promise<Placement[]> {
  const pages = await getAll<{ id: number; title: string; slug: string; lifecycle: "draft" | "published" }>("/api/v1/pages");
  const placed = await Promise.all(
    pages.map(async (page) => {
      const components = await get<{ monitor_id: number; published: boolean }[]>(`/api/v1/pages/${page.id}/components`);
      const own = components.filter((component) => component.monitor_id === monitor);
      return own.length ? [{ id: page.id, title: page.title || page.slug, shown: page.lifecycle === "published" && own.some((component) => component.published) }] : [];
    }),
  );
  return placed.flat();
}

/* ------------------------------------------------------------------------ Actions */

async function testNow(id: number, name: string): Promise<void> {
  try {
    const probe = await post<Probe>(`/api/v1/monitors/${id}/test`);
    if (probe.up) {
      announce(t(`${name} répond`, `${name} answers`), probe.ping_ms === null ? undefined : t(`En ${latency(probe.ping_ms)}.`, `In ${latency(probe.ping_ms)}.`));
      return;
    }
    const reason = {
      ok: "",
      failed: t("Échec du contrôle.", "The check failed."),
      timeout: t("Délai du contrôle dépassé.", "The check timed out."),
      target_not_allowed: t("Cette cible n’est pas autorisée sur cette plateforme.", "This platform does not allow this target."),
      target_busy: t("Cet hôte a déjà reçu tous les contrôles permis pour cette minute. Réessayez dans une minute.", "This host already received every check allowed for this minute. Try again in a minute."),
      maintenance: t("Contrôle ignoré pendant la maintenance.", "Check skipped during maintenance."),
    }[probe.code];
    toasts.add({ title: t(`${name} ne répond pas`, `${name} does not answer`), description: reason, variant: "error" });
  } catch (error) {
    if (!(error instanceof ApiError) || error.code !== "location_probe_unavailable") throw error;
    toasts.add({ title: t("Ce collecteur ne prend pas en charge le moniteur enregistré.", "This collector does not support the saved monitor."), variant: "error" });
  }
}

const toggleActive = (id: number, active: boolean) => post(`/api/v1/monitors/${id}/${active ? "resume" : "pause"}`);

const toggledWords = (name: string, active: boolean) => (active ? t(`${name} reprend`, `${name} resumes`) : t(`${name} est en pause`, `${name} is paused`));

interface Doomed {
  id: number;
  name: string;
  kind: string;
  /** Monitors the group holds. */
  members: number;
}

/** Mounted only while asking, so that what it names is read at that moment. */
function DeleteMonitor({ monitor, close, confirm }: { monitor: Doomed; close: () => void; confirm: () => void }) {
  const placements = useCombined(`placements:${monitor.id}`, () => readPlacements(monitor.id));
  const pages = placements.data ?? [];
  const names = new Intl.ListFormat(locale(), { type: "conjunction" }).format(pages.map((page) => t(`« ${page.title} »`, `“${page.title}”`)));
  return (
    <ConfirmDialog
      open
      close={close}
      danger
      title={t(`Supprimer « ${monitor.name} » ?`, `Delete “${monitor.name}”?`)}
      action={t("Supprimer le moniteur", "Delete the monitor")}
      disabled={placements.loading}
      onConfirm={confirm}
      text={
        <>
          {t("Son historique de mesures est effacé, sans retour possible.", "Its measurement history is erased, with no way back.")}
          {pages.length === 1 && t(` Il disparaît aussi de la page de statut ${names}.`, ` It also leaves the status page ${names}.`)}
          {pages.length > 1 && t(` Il disparaît aussi des pages de statut ${names}.`, ` It also leaves the status pages ${names}.`)}
          {placements.error !== undefined && t(" Il disparaît aussi des pages de statut qui l’affichent.", " It also leaves the status pages that show it.")}
          {monitor.members === 1 && t(" Le moniteur du groupe est conservé.", " The monitor in the group is kept.")}
          {monitor.members > 1 && t(` Les ${monitor.members} moniteurs du groupe sont conservés.`, ` The ${monitor.members} monitors in the group are kept.`)}
          {monitor.kind === "push" && t(" Les jetons d’API limités à ce moniteur sont supprimés.", " API tokens limited to this monitor are deleted.")}
        </>
      }
    />
  );
}

/* -------------------------------------------------------------------------- List */

interface Line {
  monitor: MonitorItem;
  depth: number;
  members: number;
}

/** Groups first hold their members; with a filter, every result is shown flat. */
function arrange(items: MonitorItem[], flat: boolean, collapsed: number[]): Line[] {
  const sorted = [...items].sort(byState);
  if (flat) return sorted.map((monitor) => ({ monitor, depth: 0, members: 0 }));
  const loaded = new Set(items.map((monitor) => monitor.id));
  const lines: Line[] = [];
  const walk = (monitor: MonitorItem, depth: number) => {
    const members = sorted.filter((other) => other.parent === monitor.id);
    lines.push({ monitor, depth, members: members.length });
    if (!collapsed.includes(monitor.id)) members.forEach((member) => walk(member, depth + 1));
  };
  sorted.filter((monitor) => monitor.parent === null || !loaded.has(monitor.parent)).forEach((monitor) => walk(monitor, 0));
  return lines;
}

interface RowActions {
  toggle: (monitor: MonitorItem) => void;
  test: (monitor: MonitorItem) => void;
  remove: (monitor: MonitorItem) => void;
}

export function Monitors() {
  const { organisation } = useSession();
  const manage = useCan("manage_monitors");
  const operate = useCan("operate_monitors");
  const [text, setText] = useState("");
  const [search, setSearch] = useState("");
  const [state, setState] = useState(ANY);
  const [kind, setKind] = useState(ANY);
  const [tag, setTag] = useState(ANY);
  const [pages, setPages] = useState(1);
  const [chosen, setChosen] = useState<number[]>([]);
  const [collapsed, setCollapsed] = useState<number[]>([]);
  const [deleting, setDeleting] = useState<Doomed | null>(null);
  const typing = useRef<number>(undefined);
  const [busy, run] = useAction();

  const slug = organisation?.slug ?? "";
  const query = listQuery(search, state, kind, tag);
  const listing = useCombined(`monitors:${slug}:${query}`, () => readMonitors(query, pages), REFRESH);
  // Every monitor, read once: the server lists tags and types nowhere else.
  const everything = useList<MonitorItem>("/api/v1/monitors");
  const kept = useKept(listing.data);
  const filtered = query !== "" || text.trim() !== "";

  const reload = () => {
    listing.reload();
    everything.reload();
  };
  const restart = () => {
    setPages(1);
    setChosen([]);
  };
  const filter = (set: (value: string) => void) => (value: unknown) => {
    set(String(value));
    restart();
  };
  const type = (value: string) => {
    setText(value);
    window.clearTimeout(typing.current);
    typing.current = window.setTimeout(() => {
      setSearch(value.trim());
      restart();
    }, 250);
  };
  const showAll = () => {
    window.clearTimeout(typing.current);
    setText("");
    setSearch("");
    setState(ANY);
    setKind(ANY);
    setTag(ANY);
    restart();
  };

  const tags = [...new Set((everything.data ?? []).flatMap((monitor) => monitor.tags))].sort();
  const kinds = [...new Set((everything.data ?? []).map((monitor) => monitor.kind))];
  const items = listing.error !== undefined ? [] : (kept?.items ?? []);
  const selection = items.filter((monitor) => chosen.includes(monitor.id));
  const flip = (id: number) => setChosen((current) => (current.includes(id) ? current.filter((other) => other !== id) : [...current, id]));
  const fold = (id: number) => setCollapsed((current) => (current.includes(id) ? current.filter((other) => other !== id) : [...current, id]));

  const setActive = async (active: boolean) => {
    const ids = selection.map((monitor) => monitor.id);
    const done = active ? t("Moniteurs repris", "Monitors resumed") : t("Moniteurs en pause", "Monitors paused");
    const ok = await run(async () => {
      for (let start = 0; start < ids.length; start += BATCH) await post(`/api/v1/monitors/bulk/${active ? "resume" : "pause"}`, { ids: ids.slice(start, start + BATCH) });
    }, done);
    if (ok) setChosen([]);
    reload();
  };
  const actions: RowActions = {
    toggle: (monitor) => {
      const active = monitor.status === "paused";
      void run(() => toggleActive(monitor.id, active), toggledWords(monitor.name, active)).then(reload);
    },
    test: (monitor) => {
      announce(t(`Test de ${monitor.name}`, `Testing ${monitor.name}`), t("Réponse attendue dans quelques secondes.", "An answer is due in a few seconds."));
      void run(() => testNow(monitor.id, monitor.name));
    },
    remove: (monitor) => setDeleting({ id: monitor.id, name: monitor.name, kind: monitor.kind, members: (everything.data ?? []).filter((other) => other.parent === monitor.id).length }),
  };
  const confirmDelete = (doomed: Doomed) => void run(() => remove(`/api/v1/monitors/${doomed.id}`), t("Moniteur supprimé", "Monitor deleted")).then(reload);

  return (
    <Page>
      <Header
        title={t("Moniteurs", "Monitors")}
        text={t("Un moniteur contrôle un site, un serveur ou un service à intervalles réguliers.", "A monitor checks a website, a server or a service at regular intervals.")}
        actions={manage && (everything.data?.length ?? 0) > 0 && <LinkButton href={href("/monitors/new")} variant="primary" icon={PlusIcon}>{t("Ajouter un moniteur", "Add a monitor")}</LinkButton>}
      />
      <Read resource={{ ...listing, data: listing.error !== undefined ? undefined : kept }} what={t("les moniteurs", "the monitors")}>
        {(data) => {
          // Only a fresh answer can say there is nothing: a kept one may be that of another filter.
          if (data.items.length === 0 && !filtered && listing.data !== undefined)
            return (
              <EmptyState
                icon={<PulseIcon size={40} className="text-kumo-subtle" />}
                title={t("Aucun moniteur", "No monitors")}
                text={manage
                  ? t("Commencez par l’adresse de votre site : TWT Status la vérifie chaque minute et vous prévient si elle ne répond plus.", "Start with your website’s address: TWT Status checks it every minute and tells you when it stops answering.")
                  : t("Personne n’a encore ajouté de moniteur dans cette organisation.", "Nobody has added a monitor in this organisation yet.")}
              >
                {manage && <LinkButton href={href("/monitors/new")} variant="primary">{t("Ajouter un moniteur", "Add a monitor")}</LinkButton>}
              </EmptyState>
            );
          const lines = arrange(data.items, filtered, collapsed);
          const all = data.items.every((monitor) => chosen.includes(monitor.id));
          return (
            <>
              <Toolbar className="mb-4 w-full max-md:grid max-md:grid-cols-2">
                <Toolbar.InputGroup aria-label={t("Rechercher un moniteur", "Search for a monitor")} className="min-w-0 flex-1">
                  <InputGroup.Addon><MagnifyingGlassIcon /></InputGroup.Addon>
                  <InputGroup.Input placeholder={t("Nom du moniteur", "Monitor name")} value={text} maxLength={200} onChange={(event) => type(event.target.value)} />
                </Toolbar.InputGroup>
                <Select aria-label={t("Filtrer par état", "Filter by state")} value={state} onValueChange={filter(setState)} render={<Toolbar.Button icon={FunnelSimpleIcon} className={MOBILE_FILTER} />}
                  items={{ [ANY]: t("Tous les états", "All states"), ...Object.fromEntries(COUNTED.map((status) => [status, monitorStatus(status).label])) }} />
                <Select aria-label={t("Filtrer par type", "Filter by type")} value={kind} onValueChange={filter(setKind)} render={<Toolbar.Button icon={PulseIcon} className={cn(MOBILE_FILTER, "max-md:border-t max-md:border-t-kumo-line max-md:border-l-0!")} />}
                  items={{ [ANY]: t("Tous les types", "All types"), ...Object.fromEntries(kinds.map((code) => [code, monitorType(code).name])) }} />
                <Select aria-label={t("Filtrer par étiquette", "Filter by tag")} value={tag} onValueChange={filter(setTag)} render={<Toolbar.Button icon={TagIcon} className={cn(MOBILE_FILTER, "max-md:border-t max-md:border-t-kumo-line")} />}
                  items={{ [ANY]: t("Toutes les étiquettes", "All tags"), ...Object.fromEntries(tags.map((name) => [name, name])) }} />
              </Toolbar>
              <LayerCard>
                <LayerCard.Secondary className="flex min-h-[56px] flex-wrap items-center justify-between gap-x-4 gap-y-2 py-3 font-normal">
                  {selection.length > 0 ? (
                    <>
                      <span className="flex items-center gap-2 text-sm text-kumo-default">
                        <Button variant="ghost" size="xs" shape="square" icon={XIcon} aria-label={t("Annuler la sélection", "Clear the selection")} onClick={() => setChosen([])} />
                        {selection.length === 1 ? t("1 moniteur sélectionné", "1 monitor selected") : t(`${selection.length} moniteurs sélectionnés`, `${selection.length} monitors selected`)}
                      </span>
                      <span className="flex gap-2">
                        <Button size="sm" variant="secondary" icon={PauseIcon} disabled={busy} onClick={() => void setActive(false)}>{t("Mettre en pause", "Pause")}</Button>
                        <Button size="sm" variant="secondary" icon={PlayIcon} disabled={busy} onClick={() => void setActive(true)}>{t("Reprendre", "Resume")}</Button>
                      </span>
                    </>
                  ) : (
                    <span className="chiffres text-sm text-kumo-subtle">
                      {COUNTED.map((status) => ({ status, total: kept?.counts?.[status] ?? 0 })).filter((count) => count.total > 0).map((count, i) => (
                        <Fragment key={count.status}>
                          {i > 0 && ", "}
                          <button type="button" aria-pressed={state === count.status} onClick={() => filter(setState)(state === count.status ? ANY : count.status)} className={cn("cursor-pointer rounded hover:text-kumo-default hover:underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none", state === count.status && "font-medium text-kumo-default underline")}>
                            {count.total} {monitorStatus(count.status).label.toLowerCase()}{count.status === "up" && count.total > 1 ? t("s", "") : ""}
                          </button>
                        </Fragment>
                      ))}
                    </span>
                  )}
                </LayerCard.Secondary>
                <LayerCard.Primary className="@container overflow-hidden p-0">
                  {lines.length === 0 && listing.loading ? (
                    <div className="flex justify-center py-14"><Loader /></div>
                  ) : lines.length === 0 ? (
                    <div className="flex flex-col items-center gap-3 px-6 py-14 text-center">
                      <p className="m-0 text-base text-kumo-subtle">{t("Aucun moniteur ne correspond à cette recherche.", "No monitor matches this search.")}</p>
                      <Button size="sm" onClick={showAll}>{t("Tout afficher", "Show all")}</Button>
                    </div>
                  ) : (
                    <>
                      <div className="@max-[820px]:hidden">
                        <Table className="tableau">
                          <Table.Header variant="compact">
                            <Table.Row>
                              {operate && <Table.CheckHead aria-label={t("Tout sélectionner", "Select all")} checked={all} indeterminate={selection.length > 0 && !all} onCheckedChange={(next) => setChosen(next ? data.items.map((monitor) => monitor.id) : [])} />}
                              <Table.Head>{t("Moniteur", "Monitor")}</Table.Head>
                              <Table.Head>{t("État", "State")}</Table.Head>
                              <Table.Head>{t("12 dernières vérifications", "12 latest checks")}</Table.Head>
                              <Table.Head>{t("Sur 24 h", "Over 24 h")}</Table.Head>
                              <Table.Head className="@max-[980px]:hidden">{t("Vérifié depuis", "Checked from")}</Table.Head>
                              <Table.Head><span className="sr-only">Actions</span></Table.Head>
                            </Table.Row>
                          </Table.Header>
                          <Table.Body>
                            {lines.map((line) => (
                              <MonitorRow
                                key={line.monitor.id}
                                line={line}
                                actions={actions}
                                choice={operate ? { chosen: chosen.includes(line.monitor.id), flip: () => flip(line.monitor.id) } : undefined}
                                fold={line.members > 0 ? { open: !collapsed.includes(line.monitor.id), flip: () => fold(line.monitor.id) } : undefined}
                              />
                            ))}
                          </Table.Body>
                        </Table>
                      </div>
                      <ul className="m-0 list-none p-0 @min-[820px]:hidden">
                        {lines.map((line) => <MobileRow key={line.monitor.id} line={line} actions={actions} />)}
                      </ul>
                    </>
                  )}
                </LayerCard.Primary>
                {data.more && (
                  <LayerCard.Secondary className="py-3">
                    <Button size="sm" variant="ghost" onClick={() => { setPages(pages + 1); listing.reload(); }}>{t("Afficher plus de moniteurs", "Show more monitors")}</Button>
                  </LayerCard.Secondary>
                )}
              </LayerCard>
            </>
          );
        }}
      </Read>
      {deleting && <DeleteMonitor monitor={deleting} close={() => setDeleting(null)} confirm={() => confirmDelete(deleting)} />}
    </Page>
  );
}

function MonitorRow({ line, choice, fold, actions }: {
  line: Line;
  choice: { chosen: boolean; flip: () => void } | undefined;
  fold: { open: boolean; flip: () => void } | undefined;
  actions: RowActions;
}) {
  const { monitor, depth } = line;
  const domain = monitor.kind === "domain";
  const TypeIcon = monitorType(monitor.kind).icon;
  const open = (event: MouseEvent) => {
    if (!(event.target as HTMLElement).closest("a,button,input,label,[role=checkbox],[role=menu]")) go(`/monitors/${monitor.id}`);
  };
  return (
    <Table.Row variant={choice?.chosen ? "selected" : "default"} className="cursor-pointer" onClick={open}>
      {choice && <Table.CheckCell aria-label={t(`Sélectionner ${monitor.name}`, `Select ${monitor.name}`)} checked={choice.chosen} onCheckedChange={choice.flip} />}
      <Table.Cell>
        <span className="flex items-center gap-3" style={{ paddingLeft: depth * 32 }}>
          <IconFrame><TypeIcon size={18} /></IconFrame>
          <span className="min-w-0">
            <span className="flex items-center gap-1">
              <a href={href(`/monitors/${monitor.id}`)} className="rounded font-medium whitespace-nowrap text-kumo-default no-underline hover:underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">{monitor.name}</a>
              {fold && <Button variant="ghost" size="xs" shape="square" aria-label={fold.open ? t(`Replier ${monitor.name}`, `Collapse ${monitor.name}`) : t(`Déplier ${monitor.name}`, `Expand ${monitor.name}`)} aria-expanded={fold.open} onClick={fold.flip}><CaretRightIcon size={12} className={cn("transition-transform duration-200", fold.open && "rotate-90")} /></Button>}
            </span>
            <span className="donnee block max-w-72 truncate text-sm text-kumo-subtle" title={monitor.target}>{monitor.target}</span>
          </span>
        </span>
      </Table.Cell>
      <Table.Cell>
        {domain && monitor.status !== "paused" ? <span className="text-sm text-kumo-subtle">{monitorType(monitor.kind).name}</span> : <MonitorBadge status={monitor.status} />}
        <span className="mt-1 block text-sm whitespace-nowrap text-kumo-subtle">{stateSince(monitor)}</span>
      </Table.Cell>
      <Table.Cell>{domain ? t("Aucune", "None") : <CheckBars statuses={monitor.recent} />}</Table.Cell>
      <Table.Cell><span className="chiffres whitespace-nowrap text-kumo-default">{ratio(monitor.uptime_24h)}</span></Table.Cell>
      <Table.Cell className="@max-[980px]:hidden"><span className="whitespace-nowrap text-kumo-subtle">{domain || monitor.kind === "group" ? t("Aucun", "None") : collectorName(monitor.collector)}</span></Table.Cell>
      <Table.Cell><span className="flex justify-end"><MonitorMenu monitor={monitor} actions={actions} /></span></Table.Cell>
    </Table.Row>
  );
}

function MobileRow({ line, actions }: { line: Line; actions: RowActions }) {
  const { monitor, depth } = line;
  const TypeIcon = monitorType(monitor.kind).icon;
  return (
    <li className={cn("relative flex items-start gap-3 border-t border-kumo-hairline py-3.5 pr-2 pl-4 first:border-t-0", depth > 0 && "pl-10")}>
      <IconFrame><TypeIcon size={18} /></IconFrame>
      <div className="min-w-0 flex-1">
        <a href={href(`/monitors/${monitor.id}`)} className="block font-medium break-words text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-inset focus-visible:after:ring-kumo-brand">{monitor.name}</a>
        <div className="mt-0.5 truncate text-sm text-kumo-subtle">{monitor.target}</div>
        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1.5">
          {monitor.kind === "domain" && monitor.status !== "paused"
            ? <span className="text-sm text-kumo-subtle">{monitorType(monitor.kind).name}</span>
            : <MonitorBadge status={monitor.status} />}
          <span className="text-sm text-kumo-subtle">{stateSince(monitor)}</span>
        </div>
      </div>
      <div className="relative z-1"><MonitorMenu monitor={monitor} actions={actions} /></div>
    </li>
  );
}

function MonitorMenu({ monitor, actions }: { monitor: MonitorItem; actions: RowActions }) {
  const manage = useCan("manage_monitors");
  const operate = useCan("operate_monitors");
  const testable = monitor.collector === null && monitor.kind !== "push" && monitor.kind !== "group" && monitor.kind !== "domain";
  const paused = monitor.status === "paused";
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger render={<Button data-petit variant="ghost" size="sm" shape="square" aria-label={t(`Autres actions pour ${monitor.name}`, `More actions for ${monitor.name}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
      <DropdownMenu.Content align="end" className="min-w-56">
        <DropdownMenu.LinkItem href={href(`/monitors/${monitor.id}`)} icon={EyeIcon}>{t("Voir la fiche", "View details")}</DropdownMenu.LinkItem>
        {manage && testable && <DropdownMenu.Item icon={LightningIcon} onClick={() => actions.test(monitor)}>{t("Tester maintenant", "Test now")}</DropdownMenu.Item>}
        {operate && <DropdownMenu.Item icon={paused ? PlayIcon : PauseIcon} onClick={() => actions.toggle(monitor)}>{paused ? t("Reprendre", "Resume") : t("Mettre en pause", "Pause")}</DropdownMenu.Item>}
        {manage && (
          <>
            <DropdownMenu.Separator />
            <DropdownMenu.LinkItem href={href(`/monitors/${monitor.id}/edit`)} icon={PencilSimpleIcon}>{t("Modifier", "Edit")}</DropdownMenu.LinkItem>
            <DropdownMenu.LinkItem href={href(`/monitors/${monitor.id}/clone`)} icon={CopySimpleIcon}>{t("Dupliquer", "Duplicate")}</DropdownMenu.LinkItem>
            <DropdownMenu.Separator />
            <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => actions.remove(monitor)}>{t("Supprimer…", "Delete…")}</DropdownMenu.Item>
          </>
        )}
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

/* ------------------------------------------------------------------------ Detail */

export function MonitorDetail({ id }: { id: number }) {
  const { segments } = useRoute();
  const valid = Number.isSafeInteger(id) && id > 0;
  const detail = useResource<Detail>(valid ? `/api/v1/monitors/${id}` : null, REFRESH);
  useCrumb(detail.data?.name);
  if (!valid || (detail.error instanceof ApiError && detail.error.status === 404))
    return <NotFound title={t("Ce moniteur n’existe pas", "This monitor does not exist")} back="/monitors" label={t("Voir les moniteurs", "View monitors")} />;
  return (
    <Page>
      <Read resource={detail} what={t("ce moniteur", "this monitor")} rows={3}>
        {(monitor) => <Sheet monitor={monitor} tab={segments[2] ?? ""} reload={detail.reload} />}
      </Read>
    </Page>
  );
}

function Sheet({ monitor, tab, reload }: { monitor: Detail; tab: string; reload: () => void }) {
  const manage = useCan("manage_monitors");
  const operate = useCan("operate_monitors");
  const [busy, run] = useAction();
  const [testing, runTest] = useAction();
  const [deleting, setDeleting] = useState(false);
  const kind = monitor.kind.type;
  const domain = kind === "domain";
  const testable = monitor.collector === null && monitor.unavailable_reason === null && kind !== "push" && kind !== "group" && !domain;
  const web = /^https?:/i.test(monitor.target);
  const toggle = () => void run(() => toggleActive(monitor.id, !monitor.active), toggledWords(monitor.name, !monitor.active)).then(reload);
  const confirmDelete = async () => {
    if (await run(() => remove(`/api/v1/monitors/${monitor.id}`), t("Moniteur supprimé", "Monitor deleted"))) go("/monitors");
  };
  return (
    <>
      <Header
        title={monitor.name}
        badge={(!domain || !monitor.active) && <MonitorBadge status={monitor.status} />}
        text={
          <>
            <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span>{monitorType(kind).name}</span>
              {monitor.target && (
                <>
                  <span aria-hidden="true">·</span>
                  {web
                    ? <a href={monitor.target} target="_blank" rel="noopener noreferrer" className="donnee inline-flex items-center gap-1 whitespace-normal! break-all text-kumo-subtle hover:text-kumo-default">{monitor.target}<ArrowSquareOutIcon size={13} className="shrink-0" /></a>
                    : <span className="donnee whitespace-normal! break-all">{monitor.target}</span>}
                </>
              )}
              {stateSince(monitor) && <><span aria-hidden="true">·</span><span>{stateSince(monitor)}</span></>}
            </span>
            {monitor.description && <span className="mt-1 block">{monitor.description}</span>}
          </>
        }
        actions={
          <>
            {manage && testable && <Button variant="secondary" icon={LightningIcon} loading={testing} onClick={() => void runTest(() => testNow(monitor.id, monitor.name))}>{t("Tester maintenant", "Test now")}</Button>}
            {operate && <Button variant="secondary" icon={monitor.active ? PauseIcon : PlayIcon} disabled={busy} onClick={toggle}>{monitor.active ? t("Mettre en pause", "Pause") : t("Reprendre", "Resume")}</Button>}
            {manage && <LinkButton href={href(`/monitors/${monitor.id}/edit`)} variant="secondary" icon={PencilSimpleIcon}>{t("Modifier", "Edit")}</LinkButton>}
            {manage && (
              <DropdownMenu>
                <DropdownMenu.Trigger render={<Button data-petit variant="secondary" shape="square" aria-label={t(`Autres actions pour ${monitor.name}`, `More actions for ${monitor.name}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                <DropdownMenu.Content align="end" className="min-w-56">
                  <DropdownMenu.LinkItem href={href(`/monitors/${monitor.id}/clone`)} icon={CopySimpleIcon}>{t("Dupliquer", "Duplicate")}</DropdownMenu.LinkItem>
                  <DropdownMenu.Separator />
                  <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setDeleting(true)}>{t("Supprimer…", "Delete…")}</DropdownMenu.Item>
                </DropdownMenu.Content>
              </DropdownMenu>
            )}
          </>
        }
      />
      {domain ? (
        <div className="flex flex-col gap-4">
          <DomainOverview monitor={monitor} />
          <DomainSettings key={monitor.id} id={monitor.id} />
        </div>
      ) : (
        <>
          <div className="mb-6">
            <RouteTabs base={`/monitors/${monitor.id}`} tabs={[{ id: "", title: t("Aperçu", "Overview") }, { id: "verifications", title: t("Vérifications", "Checks") }]} />
          </div>
          {tab === "verifications" ? <Checks monitor={monitor} /> : <Overview monitor={monitor} />}
        </>
      )}
      {deleting && <DeleteMonitor monitor={{ id: monitor.id, name: monitor.name, kind, members: monitor.children.length }} close={() => setDeleting(false)} confirm={() => void confirmDelete()} />}
    </>
  );
}

const every = (seconds: number): string =>
  seconds >= 7200 && seconds % 3600 === 0 ? `${seconds / 3600} h` : seconds >= 120 && seconds % 60 === 0 ? `${seconds / 60} min` : `${seconds} s`;

function DomainOverview({ monitor }: { monitor: Detail }) {
  const domain = monitor.domain;
  const expires = domain ? domain.expires_on : monitor.kind.spec?.manual_expiry;
  const manual = domain ? domain.source === "manual" : Boolean(expires);
  const labels: Record<string, string> = {
    "on-hold": t("Suspendu", "On hold"),
    redemption: t("Délai de récupération", "Redemption period"),
    "pending-delete": t("Suppression en attente", "Pending deletion"),
  };
  const statuses = domain?.statuses.flatMap((status) => labels[status] ? [labels[status]] : []) ?? [];
  const formatted = expires && new Intl.DateTimeFormat(locale() === "fr" ? "fr-FR" : "en-GB", { dateStyle: "long", timeZone: "UTC" }).format(new Date(expires));
  const channels = useList<{ id: number; name: string }>(monitor.notifications.length ? "/api/v1/notifications" : null);
  const told = monitor.notifications.flatMap((id) => {
    const channel = channels.data?.find((item) => item.id === id);
    return channel ? [channel.name] : [];
  });

  return (
    <Card title={t("Échéance", "Expiry")}>
      <DetailList rows={[
        {
          label: t("Date d’échéance", "Expiry date"),
          value: formatted ? (
            <>
              <time dateTime={expires}>{formatted}</time>
              <span className="block text-kumo-subtle">{manual ? t("Saisie à la main", "Entered manually") : t("Lue dans le registre", "Read from the registry")}</span>
            </>
          ) : t("Inconnue", "Unknown"),
        },
        {
          label: t("État au registre", "Registry status"),
          value: statuses.length
            ? <Badge variant="warning" className="whitespace-normal">{statuses.join(" · ")}</Badge>
            : domain?.registry_read ? t("Aucune alerte", "No alert") : t("Inconnu", "Unknown"),
        },
        {
          label: t("Dernière vérification", "Last check"),
          value: domain
            ? <time dateTime={new Date(domain.checked_at * 1000).toISOString()}>{dateTime(domain.checked_at)}</time>
            : monitor.active ? t("Lecture en attente", "Read pending") : t("Aucune", "None"),
        },
        {
          label: t("Canaux d’alerte", "Alert channels"),
          value: monitor.notifications.length === 0 ? t("Aucun", "None") : told.length ? told.join(", ") : monitor.notifications.length,
        },
      ]} />
    </Card>
  );
}

function Overview({ monitor }: { monitor: Detail }) {
  const issueTokens = useCan("issue_tokens");
  const manage = useCan("manage_monitors");
  const [period, setPeriod] = useState<Period>("24h");
  const stats = useResource<Report>(`/api/v1/monitors/${monitor.id}/stats?period=${period}&chart=true`, 60_000);
  const report = useKept(stats.data);
  const beats = useResource<Paginated<Beat>>(`/api/v1/monitors/${monitor.id}/heartbeats?limit=40`, REFRESH);
  const placements = useCombined(`placements:${monitor.id}`, () => readPlacements(monitor.id));
  const channels = useList<{ id: number; name: string }>(monitor.notifications.length ? "/api/v1/notifications" : null);
  const parent = useResource<Detail>(monitor.parent === null ? null : `/api/v1/monitors/${monitor.parent}`);
  const kind = monitor.kind.type;
  const push = kind === "push";
  const group = kind === "group";
  const latest = [...(beats.data?.items ?? [])].reverse().map((beat) => beat.status);
  const selected = report?.summaries.find((summary) => summary.period === report.period);
  const periods = report?.available_periods ?? [];
  const historyTitle = report?.short_history ? historyName(report.short_history) : undefined;
  const uptimePeriods = (["24h", "30d", "1y"] as const).filter((code) => periods.includes(code));
  const timed = report !== undefined && (!push || report.buckets.some((bucket) => (bucket.ping_max ?? 0) > 0));
  const told = monitor.notifications.map((id) => channels.data?.find((channel) => channel.id === id)?.name).filter(Boolean);
  const address = `${window.location.origin}/api/v1/monitors/${monitor.id}/heartbeats`;
  const subtle = (words: string) => <span className="text-kumo-subtle">{words}</span>;

  const availability = (
    <Card
      title={push || group ? t("Disponibilité", "Uptime") : t("Temps de réponse", "Response time")}
      control={historyTitle ? <span className="text-sm text-kumo-subtle">{historyTitle}</span> : report && periods.length > 0 && (
        <Select aria-label={t("Période", "Period")} size="sm" value={periods.includes(period) ? period : report.period} onValueChange={(value) => setPeriod(String(value) as Period)} items={Object.fromEntries(periods.map((code) => [code, periodName(code)]))} />
      )}
    >
      {report === undefined ? (
        stats.error !== undefined ? (
          <div className="flex flex-col items-start gap-3">
            <p className="m-0 text-base text-kumo-subtle">{describe(stats.error)}</p>
            <Button size="sm" onClick={stats.reload}>{t("Réessayer", "Try again")}</Button>
          </div>
        ) : <div className="flex justify-center py-10"><Loader /></div>
      ) : (
        <div className="flex flex-col gap-4">
          <p className="m-0 text-base text-kumo-subtle">
            {selected?.uptime === null || selected === undefined ? t("Aucune mesure sur cette période.", "Nothing was measured over this period.") : (
              <>{t("Disponible ", "Up ")}<span className="chiffres font-medium text-kumo-default">{ratio(selected.uptime)}</span>{historyTitle ? t(" du temps", " of the time") : t(` du temps sur ${periodName(report.period).toLowerCase()}`, ` of the time over ${periodName(report.period).toLowerCase()}`)}</>
            )}
          </p>
          {timed && !group && <ResponseChart buckets={report.buckets} period={report.period} average={selected?.average ?? null} peak={selected?.peak ?? null} />}
          {latest.length > 0 && (
            <div className="flex flex-col gap-1.5">
              <span className="text-sm text-kumo-subtle">{latest.length === 1 ? t("Dernière vérification", "Latest check") : t(`${latest.length} dernières vérifications`, `${latest.length} latest checks`)}</span>
              <CheckBars statuses={latest} className="h-8 w-full justify-between overflow-hidden [&>span]:w-full" />
            </div>
          )}
          {!group && (
            <Expandable title={t("Voir les mesures", "View the figures")}>
              <Measures summaries={report.summaries.filter((summary) => periods.includes(summary.period))} buckets={report.buckets} period={report.period} shortHistory={report.short_history} />
            </Expandable>
          )}
        </div>
      )}
    </Card>
  );

  return (
    <div className="flex flex-col gap-6">
      <Situation monitor={monitor} cause={beats.data?.items[0]?.cause ?? null} pages={placements.data ?? []} />
      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_330px]">
        <div className="flex min-w-0 flex-col gap-6">
          {group && <Members monitor={monitor} />}
          {availability}
          <Events events={monitor.important_events} />
        </div>
        <div className="flex min-w-0 flex-col gap-6">
          <Card title={t("Détails", "Details")}>
            <DetailList
              rows={[
                ...(group ? [] : [
                  { label: t("Vérifié depuis", "Checked from"), value: monitor.collector === null ? collectorName(null) : <a className="text-kumo-link" href={href(`/collectors/${monitor.location_id}`)}>{monitor.collector}</a> },
                  { label: push ? t("Signal attendu", "Signal expected") : t("Fréquence", "Frequency"), value: t(`Toutes les ${every(monitor.interval)}`, `Every ${every(monitor.interval)}`) },
                ]),
                ...(manage && monitor.collector !== null ? [{ label: t("Test immédiat", "Test now"), value: subtle(t("Seulement sur le collecteur local", "Only on the local collector")) }] : []),
                {
                  label: t("Prévient", "Notifies"),
                  value: monitor.notifications.length === 0 ? subtle(t("Personne", "Nobody"))
                    : told.length ? told.join(", ")
                      : monitor.notifications.length === 1 ? t("1 canal", "1 channel") : t(`${monitor.notifications.length} canaux`, `${monitor.notifications.length} channels`),
                },
                {
                  label: t("Affiché sur", "Shown on"),
                  value: placements.data === undefined ? t("Indisponible", "Unavailable")
                    : placements.data.length === 0 ? subtle(t("Aucune page", "No page"))
                      : placements.data.map((page, i) => <Fragment key={page.id}>{i > 0 && ", "}<a className="text-kumo-link" href={href(`/pages/${page.id}`)}>{page.title}</a></Fragment>),
                },
                ...(monitor.parent === null ? [] : [{ label: t("Groupe", "Group"), value: <a className="text-kumo-link" href={href(`/monitors/${monitor.parent}`)}>{parent.data?.name ?? "…"}</a> }]),
                ...(monitor.tags.length ? [{ label: t("Étiquettes", "Tags"), value: <span className="flex flex-wrap gap-1.5">{monitor.tags.map((name) => <Badge key={name} variant="outline">{name}</Badge>)}</span> }] : []),
              ]}
            />
          </Card>
          {report && (
            <Card title={t("Disponibilité", "Uptime")}>
              <DetailList rows={historyTitle ? [{ label: historyTitle, value: <span className="chiffres">{ratio(selected?.uptime)}</span> }] : uptimePeriods.map((code) => ({ label: periodName(code), value: <span className="chiffres">{ratio(report.uptime[code])}</span> }))} />
            </Card>
          )}
          <Certificate monitor={monitor} />
          {push && (
            <Card title={t("Envoyer le signal", "Send the signal")}>
              <p className="m-0 mb-3 text-sm text-pretty text-kumo-subtle">
                {t("À la fin de son travail, votre script envoie ", "When it is done, your script sends ")}
                <code className="donnee">{'{"status":"up"}'}</code>
                {t(" à cette adresse, avec un jeton d’API de portée « Push ».", " to this address, with an API token of scope “Push”.")}
              </p>
              <CopyValue value={address} />
              {issueTokens && <div className="mt-4"><LinkButton href={href("/tokens")} size="sm" variant="secondary">{t("Créer un jeton", "Create a token")}</LinkButton></div>}
            </Card>
          )}
        </div>
      </div>
    </div>
  );
}

/** What is wrong, in one line, above the figures. Nothing when all is well. */
function Situation({ monitor, cause, pages }: { monitor: Detail; cause: Cause | null; pages: Placement[] }) {
  const declare = useCan("manage_incidents");
  const reason = monitor.unavailable_reason;
  if (reason === null && monitor.status !== "down") return null;
  const shown = pages.find((page) => page.shown);
  return (
    <div className="flex flex-wrap items-center gap-x-3.5 gap-y-3 rounded-lg bg-kumo-base px-4 py-3.5 ring ring-kumo-danger/45">
      <WarningOctagonIcon size={20} weight="fill" className="shrink-0 text-kumo-danger" />
      <div className="min-w-0 flex-1 basis-60">
        <div className="text-base font-medium break-words text-kumo-default">{reason !== null ? locationReason(reason) : cause ? causeText(cause) : t("Aucune réponse", "No answer")}</div>
        <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">
          {reason !== null ? t("L’état réel n’est pas connu.", "The real state is unknown.")
            : monitor.notifications.length ? t("TWT Status continue de vérifier et vous préviendra au retour.", "TWT Status keeps checking and will tell you when it is back.")
              : t("TWT Status continue de vérifier. Aucun canal n’est prévenu.", "TWT Status keeps checking. No channel is notified.")}
          {reason === null && shown && t(` La page « ${shown.title} » montre la panne.`, ` The page “${shown.title}” shows the outage.`)}
        </div>
      </div>
      {reason !== null
        ? monitor.collector !== null && <LinkButton href={href(`/collectors/${monitor.location_id}`)} size="sm" variant="secondary">{t("Voir le collecteur", "View the collector")}</LinkButton>
        : declare && <LinkButton href={href(`/incidents/new?monitor=${monitor.id}`)} size="sm" variant="secondary">{t("Déclarer un incident", "Report an incident")}</LinkButton>}
    </div>
  );
}

function Certificate({ monitor }: { monitor: Detail }) {
  const certificate = monitor.certificate;
  if (!certificate && !/^https:/i.test(monitor.target)) return null;
  const now = Date.now() / 1000;
  const days = certificate ? Math.floor((certificate.not_after - now) / 86_400) : 0;
  return (
    <Card title={t("Certificat TLS", "TLS certificate")}>
      {!certificate ? (
        <p className="m-0 text-sm text-kumo-subtle">{t("Aucun certificat observé.", "No certificate observed.")}</p>
      ) : (
        <DetailList
          rows={[
            {
              label: t("Expire", "Expires"),
              value: (
                <>
                  <span className={cn(days <= 21 && "font-medium text-kumo-warning")}>
                    {certificate.not_after <= now ? t("Expiré", "Expired") : days < 1 ? t("aujourd’hui", "today") : days === 1 ? t("dans 1 jour", "in 1 day") : t(`dans ${days} jours`, `in ${days} days`)}
                  </span>
                  <span className="block text-kumo-subtle">{date(certificate.not_after)}</span>
                </>
              ),
            },
            { label: t("Titulaire", "Subject"), value: <span className="donnee whitespace-normal! break-all">{certificate.subject}</span> },
            { label: t("Émetteur", "Issuer"), value: certificate.issuer },
          ]}
        />
      )}
    </Card>
  );
}

/** The changes of state, newest first. */
function Events({ events }: { events: Beat[] }) {
  const words = (event: Beat, before: Beat | undefined): string => {
    if (event.status === "up")
      return before?.status === "down"
        ? t(`Répond de nouveau, après ${duration(event.time - before.time)}`, `Answers again, after ${duration(event.time - before.time)}`)
        : t("Répond", "Answers");
    if (event.status === "down") return t("Ne répond plus", "Stopped answering");
    return monitorStatus(event.status).label;
  };
  return (
    <Card title={t("Pannes et rétablissements", "Outages and recoveries")} bodyClassName="p-0">
      {events.length === 0 ? (
        <p className="m-0 flex items-center gap-2 px-4 py-5 text-base text-kumo-subtle"><CheckCircleIcon size={18} />{t("Aucune panne enregistrée.", "No outage recorded.")}</p>
      ) : (
        <ul className="m-0 list-none p-0">
          {events.map((event, i) => (
            <li key={`${event.time}-${i}`} className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-kumo-hairline px-4 py-3 first:border-t-0">
              <span className="w-32"><MonitorBadge status={event.status} /></span>
              <span className="min-w-0 flex-1 basis-52 text-base text-kumo-default">
                {words(event, events[i + 1])}
                {event.cause && <span className="block text-sm text-pretty break-words text-kumo-subtle">{causeText(event.cause)}</span>}
              </span>
              <span className="chiffres text-sm text-kumo-subtle">{dateTime(event.time)}</span>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

function Members({ monitor }: { monitor: Detail }) {
  const manage = useCan("manage_monitors");
  const all = useList<MonitorItem>("/api/v1/monitors", REFRESH);
  if (all.data === undefined && all.error === undefined) return <Loading rows={3} />;
  const members = (all.data ?? []).filter((other) => other.parent === monitor.id).sort(byState);
  return (
    <Card
      title={t("Moniteurs du groupe", "Monitors in the group")}
      text={t("Le groupe est en panne dès que l’un d’eux l’est.", "The group is down as soon as one of them is.")}
      bodyClassName="p-0"
      footer={manage ? <a className="text-kumo-link" href={href(`/monitors/${monitor.id}/edit`)}>{t("Choisir les moniteurs du groupe", "Choose the monitors in the group")}</a> : undefined}
    >
      {all.error !== undefined && all.data === undefined ? (
        <div className="flex flex-col items-start gap-3 px-4 py-5">
          <p className="m-0 text-base text-kumo-subtle">{describe(all.error)}</p>
          <Button size="sm" onClick={all.reload}>{t("Réessayer", "Try again")}</Button>
        </div>
      ) : members.length === 0 ? (
        <p className="m-0 px-4 py-5 text-base text-kumo-subtle">{t("Ce groupe est vide.", "This group is empty.")}</p>
      ) : (
        <ul className="m-0 list-none p-0">
          {members.map((member) => {
            const TypeIcon = monitorType(member.kind).icon;
            return (
              <li key={member.id} className="relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
                <IconFrame size="sm"><TypeIcon size={15} /></IconFrame>
                <a href={href(`/monitors/${member.id}`)} className="min-w-0 flex-1 truncate text-base text-kumo-default no-underline after:absolute after:inset-0">{member.name}</a>
                <CheckBars statuses={member.recent} className="max-sm:hidden" />
                <MonitorBadge status={member.status} />
              </li>
            );
          })}
        </ul>
      )}
    </Card>
  );
}

async function readBeats(monitor: number, pages: number): Promise<{ items: Beat[]; more: boolean }> {
  const items: Beat[] = [];
  let cursor: string | number | null | undefined;
  for (let page = 0; page < pages; page += 1) {
    const params = new URLSearchParams({ limit: String(PAGE_SIZE) });
    if (cursor != null) params.set("cursor", String(cursor));
    const answer: Paginated<Beat> = await get<Paginated<Beat>>(`/api/v1/monitors/${monitor}/heartbeats?${params.toString()}`);
    items.push(...answer.items);
    cursor = answer.next_cursor;
    if (cursor == null) break;
  }
  return { items, more: cursor != null };
}

function Checks({ monitor }: { monitor: Detail }) {
  const [pages, setPages] = useState(1);
  const [shown, setShown] = useState("all");
  const beats = useCombined(`beats:${monitor.id}`, () => readBeats(monitor.id, pages), REFRESH);
  const push = monitor.kind.type === "push";
  return (
    <Read resource={beats} what={t("les vérifications", "the checks")}>
      {(data) => {
        const visible = shown === "all" ? data.items : data.items.filter((beat) => beat.status !== "up");
        return (
          <Card
            title={t("Dernières vérifications", "Latest checks")}
            control={<Select aria-label={t("Résultats à montrer", "Results to show")} size="sm" value={shown} onValueChange={(value) => setShown(String(value))} items={{ all: t("Toutes", "All"), failures: t("Échecs seulement", "Failures only") }} />}
            bodyClassName="p-0"
            footer={data.more ? <Button size="sm" variant="ghost" className="-ml-2.5" onClick={() => { setPages(pages + 1); beats.reload(); }}>{t("Afficher les précédentes", "Show older ones")}</Button> : undefined}
          >
            {visible.length === 0 ? (
              <p className="m-0 px-4 py-5 text-base text-kumo-subtle">
                {data.items.length === 0 ? t("Aucune vérification enregistrée.", "No check recorded.") : t(`Aucun échec parmi les ${data.items.length} dernières vérifications.`, `No failure among the ${data.items.length} latest checks.`)}
              </p>
            ) : (
              <ul className="m-0 list-none p-0">
                {visible.map((beat, i) => (
                  <li key={`${beat.time}-${i}`} className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-kumo-hairline px-4 py-2.5 first:border-t-0">
                    <span className="chiffres w-32 text-sm whitespace-nowrap text-kumo-subtle">{dayMonth(beat.time)} {timeSeconds(beat.time)}</span>
                    <MonitorBadge status={beat.status} />
                    {beat.cause && <span className="min-w-0 flex-1 text-sm text-pretty break-words text-kumo-subtle max-sm:order-last max-sm:basis-full">{causeText(beat.cause)}</span>}
                    <span className="chiffres ml-auto text-sm text-kumo-subtle">{latency(push && !beat.ping_ms ? null : beat.ping_ms)}</span>
                  </li>
                ))}
              </ul>
            )}
          </Card>
        );
      }}
    </Read>
  );
}
