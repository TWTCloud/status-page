/** The home screen: whether all is well, then what needs someone. */
import { Badge, Button, LinkButton, cn } from "@cloudflare/kumo";
import { BroadcastIcon, BuildingsIcon, CalendarBlankIcon, CheckCircleIcon, CircleDashedIcon, HardDrivesIcon, PlusIcon, PulseIcon, WarningDiamondIcon, WarningOctagonIcon, type Icon } from "@phosphor-icons/react";
import { useState } from "react";
import { ApiError, get, post, type Paginated } from "../api.ts";
import { useCombined, useList, useResource, type Resource } from "../data.ts";
import { describe } from "../errors.ts";
import { ago, dateTime } from "../format.ts";
import { t } from "../i18n.ts";
import { href } from "../route.ts";
import { useCan, useSession } from "../session.ts";
import { announce, useAction } from "../toast.ts";
import { Card, CheckBars, EmptyState, Header, IconFrame, MonitorBadge, Page, Read, Row, StatusBadge, type Tone } from "../ui.tsx";
import { ratio } from "./chart.tsx";
import { byState, monitorType, stateSince, type MonitorItem } from "./monitors.tsx";

const REFRESH = 30_000;
const LISTED = 8;

interface Location {
  id: number;
  /** Absent, like the state, for a shared collector this role may not observe. */
  name?: string;
  state?: "available" | "waiting" | "online" | "offline" | "suspended";
  assignment_count: number;
  last_contact_at?: number | null;
}

interface StatusPage {
  id: number;
  title: string;
  slug: string;
  lifecycle: "draft" | "published";
}

interface Incident {
  id: number;
  page_id: number;
  name: string;
  status: "investigating" | "identified" | "monitoring" | "resolved";
  automatic: boolean;
  created_at: number;
  updated_at: number;
  published_at: number | null;
  resolved_at: number | null;
}

interface Occurrence {
  starts_at: number;
  ends_at: number | null;
}

interface Planned {
  maintenance: { id: number; name: string; monitor_ids: number[] };
  active: Occurrence | null;
  scheduled: Occurrence | null;
}

/** The server lists incidents page by page: the unresolved ones of each, drafts included. */
async function readIncidents(pages: StatusPage[]): Promise<Incident[]> {
  const answers = await Promise.all(pages.map((page) => get<Paginated<Incident>>(`/api/v1/incidents?page_id=${page.id}&limit=100`)));
  return answers.flatMap((answer) => answer.items).filter((incident) => incident.resolved_at === null);
}

export function Home() {
  const { organisation } = useSession();
  if (!organisation)
    return (
      <Page>
        <Header title={t("Accueil", "Home")} />
        <EmptyState icon={<BuildingsIcon size={40} className="text-kumo-subtle" />} title={t("Aucune organisation", "No organisation")} text={t("Votre compte n’appartient à aucune organisation pour le moment.", "Your account does not belong to any organisation yet.")}>
          <LinkButton href={href("/organisations")} variant="primary">{t("Voir les organisations", "View organisations")}</LinkButton>
        </EmptyState>
      </Page>
    );
  return <Overview slug={organisation.slug} />;
}

function Overview({ slug }: { slug: string }) {
  const { me } = useSession();
  const manageMonitors = useCan("manage_monitors");
  const firstRun = useResource<{ items: FirstStep[] }>(manageMonitors && me.platform_admin ? "/api/v1/getting-started" : null, REFRESH);
  const [hidden, setHidden] = useState(false);
  const [hiding, run] = useAction();
  const declare = useCan("manage_incidents");
  const monitors = useList<MonitorItem>("/api/v1/monitors", REFRESH);
  const collectors = useResource<{ locations: Location[] }>("/api/v1/collectors", REFRESH);
  const pages = useList<StatusPage>("/api/v1/pages", 60_000);
  const incidents = useCombined(
    pages.data ? `incidents:${slug}:${pages.data.map((page) => page.id).join(",")}` : null,
    () => readIncidents(pages.data ?? []),
    REFRESH,
  );
  const maintenances = useList<Planned>("/api/v1/maintenances/calendar", REFRESH);

  const plain = (monitors.data ?? []).filter((monitor) => monitor.kind !== "group");
  const services = plain.filter((monitor) => monitor.kind !== "domain");
  const inState = (status: MonitorItem["status"]) => services.filter((monitor) => monitor.status === status);
  const down = inState("down");
  const silent = inState("unknown");
  const pending = inState("pending");
  const paused = plain.filter((monitor) => monitor.status === "paused").length;
  const active = plain.length - paused;
  const firstSteps = hidden ? [] : (firstRun.data?.items ?? []);

  const hideFirstSteps = () =>
    void run(async () => {
      await post("/api/v1/getting-started/dismiss");
      setHidden(true);
      announce(t("Premiers pas masqués", "Getting started hidden"), t("Ces réglages restent accessibles par le menu.", "These settings stay available from the menu."));
    });

  const headline = (): string => {
    if (!monitors.data) return t("Accueil", "Home");
    if (plain.length === 0) return t("Rien n’est surveillé pour le moment", "Nothing is watched yet");
    if (down.length === 1) return t(`« ${down[0]?.name} » est en panne`, `“${down[0]?.name}” is down`);
    if (down.length > 1) return t(`${down.length} moniteurs sont en panne`, `${down.length} monitors are down`);
    if (silent.length === 1) return t("1 moniteur est sans données", "1 monitor has no data");
    if (silent.length > 1) return t(`${silent.length} moniteurs sont sans données`, `${silent.length} monitors have no data`);
    if (pending.length === 1) return t("1 moniteur est en attente", "1 monitor is pending");
    if (pending.length > 1) return t(`${pending.length} moniteurs sont en attente`, `${pending.length} monitors are pending`);
    if (active === 0) return t("Tous les moniteurs sont en pause", "Every monitor is paused");
    if (services.every((monitor) => monitor.status === "paused")) return t("Suivi des échéances de domaine", "Domain expiry monitoring");
    if (inState("maintenance").length > 0) return t("Aucune panne en cours", "Nothing is down");
    if (services.length !== plain.length) return t("Tous les services répondent", "Every service answers");
    return t("Tous les moniteurs répondent", "Every monitor answers");
  };
  const summary = (): string | undefined => {
    if (!monitors.data) return undefined;
    if (plain.length === 0)
      return t("TWT Status vérifie qu’un site, une machine ou un service répond, et vous prévient sinon.", "TWT Status checks that a website, a machine or a service answers, and tells you when it does not.");
    const running = active === 1 ? t("1 moniteur actif", "1 active monitor") : t(`${active} moniteurs actifs`, `${active} active monitors`);
    return t(`${running}, ${paused} en pause.`, `${running}, ${paused} paused.`);
  };

  return (
    <Page>
      <Header
        title={headline()}
        text={summary()}
        actions={plain.length > 0 && (
          <>
            {declare && <LinkButton href={href("/incidents/new")} variant="secondary">{t("Déclarer un incident", "Report an incident")}</LinkButton>}
            {manageMonitors && <LinkButton href={href("/monitors/new")} variant="primary" icon={PlusIcon}>{t("Ajouter un moniteur", "Add a monitor")}</LinkButton>}
          </>
        )}
      />
      <Read resource={monitors} what={t("l’état de vos moniteurs", "the state of your monitors")}>
        {() => (
          <div className="flex flex-col gap-6">
            <Attention down={down} collectors={collectors} pages={pages} incidents={incidents} maintenances={maintenances} />
            {firstSteps.length > 0 && <GettingStarted steps={firstSteps} hide={hideFirstSteps} busy={hiding} />}
            {plain.length === 0 ? (
              // The first steps already say where to start.
              firstSteps.length > 0 ? null : <EmptyState
                icon={<PulseIcon size={40} className="text-kumo-subtle" />}
                title={t("Aucun moniteur", "No monitors")}
                text={manageMonitors
                  ? t("Commencez par l’adresse de votre site.", "Start with your website’s address.")
                  : t("Personne n’a encore ajouté de moniteur dans cette organisation.", "Nobody has added a monitor in this organisation yet.")}
              >
                {manageMonitors && <LinkButton href={href("/monitors/new")} variant="primary">{t("Ajouter un moniteur", "Add a monitor")}</LinkButton>}
              </EmptyState>
            ) : (
              <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
                <MonitorList monitors={plain} />
                <div className="flex min-w-0 flex-col gap-6">
                  {pages.data && <Pages pages={pages.data} incidents={incidents.data ?? []} />}
                  <Week planned={maintenances.data ?? []} />
                </div>
              </div>
            )}
          </div>
        )}
      </Read>
    </Page>
  );
}

/* ------------------------------------------------------------------- First steps */

/** Which steps apply and which are done is the server's answer. */
interface FirstStep {
  key: string;
  done: boolean;
}

const stepTexts = (): { key: string; title: string; text: string; to: string }[] => [
  { key: "monitor", title: t("Créer un premier moniteur", "Create a first monitor"), text: t("Un site, une machine ou un service à vérifier.", "A website, a machine or a service to check."), to: href("/monitors/new") },
  { key: "smtp", title: t("Configurer l’envoi d’e-mails", "Set up email"), text: t("Pour les alertes, les invitations et les mots de passe oubliés.", "For alerts, invitations and forgotten passwords."), to: href("/platform/settings/email") },
  { key: "page", title: t("Publier une page de statut", "Publish a status page"), text: t("Ce que vos utilisateurs consultent pendant une panne.", "What your users read during an outage."), to: href("/pages") },
  { key: "collector", title: t("Installer un collecteur sur une autre machine", "Install a collector on another machine"), text: t("Pour surveiller un réseau privé ou un autre site.", "To watch a private network or another site."), to: href("/collectors/new") },
  { key: "telegram", title: t("Ajouter Telegram", "Add Telegram"), text: t("Pour recevoir les alertes sur téléphone.", "To get alerts on your phone."), to: href("/notifications/new") },
  { key: "oidc", title: t("Connecter un fournisseur OpenID Connect", "Connect an OpenID Connect provider"), text: t("Pour se connecter avec le compte de l’entreprise.", "To sign in with the company account."), to: href("/platform/settings/sign-in") },
];

/** Shown to whoever set the server up, until all is done or they hide it. */
function GettingStarted({ steps, hide, busy }: { steps: FirstStep[]; hide: () => void; busy: boolean }) {
  const rows = stepTexts().flatMap((row) => {
    const step = steps.find((candidate) => candidate.key === row.key);
    return step ? [{ ...row, done: step.done }] : [];
  });
  const done = rows.filter((row) => row.done).length;
  const next = rows.find((row) => !row.done)?.key;
  return (
    <Card
      title={t("Premiers pas", "Getting started")}
      text={done === 0 ? t("Commencez par le premier. Les autres peuvent attendre.", "Start with the first. The others can wait.") : t(`${done} sur ${rows.length} terminé(s). Le reste est facultatif.`, `${done} of ${rows.length} done. The rest is optional.`)}
      control={<Button size="sm" variant="ghost" loading={busy} onClick={hide}>{t("Masquer", "Hide")}</Button>}
      bodyClassName="p-0"
    >
      {rows.map((row) => (
        <Row
          key={row.key}
          icon={row.done ? <CheckCircleIcon size={20} weight="fill" className="shrink-0 text-kumo-success" /> : <CircleDashedIcon size={20} className="shrink-0 text-kumo-subtle" />}
          title={row.title}
          text={row.text}
        >
          {row.done ? (
            <span className="text-sm text-kumo-subtle">{t("Terminé", "Done")}</span>
          ) : (
            <LinkButton href={row.to} size="sm" variant={row.key === next ? "primary" : "secondary"} aria-label={t(`Commencer : ${row.title}`, `Start: ${row.title}`)}>{t("Commencer", "Start")}</LinkButton>
          )}
        </Row>
      ))}
    </Card>
  );
}

/* --------------------------------------------------------------------- To handle */

interface Todo {
  key: string;
  icon: Icon;
  severe?: boolean;
  title: string;
  text: string;
  to: string;
  action: string;
}

/** A read that failed for a reason other than the role: it must not pass for "nothing to report". */
const failed = (resource: Resource<unknown>): boolean =>
  resource.data === undefined && resource.error !== undefined && !(resource.error instanceof ApiError && [403, 404].includes(resource.error.status));

/** Only what calls for a decision. With nothing to do, the block does not exist. */
function Attention({ down, collectors, pages, incidents, maintenances }: {
  down: MonitorItem[];
  collectors: Resource<{ locations: Location[] }>;
  pages: Resource<StatusPage[]>;
  incidents: Resource<Incident[]>;
  maintenances: Resource<Planned[]>;
}) {
  const declare = useCan("manage_incidents");
  const todos: Todo[] = [];

  for (const monitor of down) {
    const lasting = stateSince(monitor);
    todos.push({
      key: `monitor-${monitor.id}`, icon: WarningOctagonIcon, severe: true,
      title: t(`${monitor.name} : en panne`, `${monitor.name}: down`) + (lasting ? ` ${lasting}` : ""),
      text: monitor.target || t("Le moniteur ne répond plus.", "The monitor stopped answering."),
      to: `/monitors/${monitor.id}`, action: t("Voir le moniteur", "View the monitor"),
    });
  }
  for (const collector of collectors.data?.locations ?? []) {
    if (collector.state !== "offline") continue;
    const name = collector.name ?? "";
    const contact = collector.last_contact_at ? t(`Dernier contact ${ago(collector.last_contact_at)}. `, `Last contact ${ago(collector.last_contact_at)}. `) : "";
    const touched = collector.assignment_count;
    todos.push({
      key: `collector-${collector.id}`, icon: HardDrivesIcon, severe: true,
      title: t(`Collecteur « ${name} » hors ligne`, `Collector “${name}” offline`),
      text: contact + (touched === 1 ? t("1 moniteur n’est plus vérifié.", "1 monitor is no longer checked.") : t(`${touched} moniteurs ne sont plus vérifiés.`, `${touched} monitors are no longer checked.`)),
      to: `/collectors/${collector.id}`, action: t("Voir le collecteur", "View the collector"),
    });
  }
  for (const incident of incidents.data ?? []) {
    const published = incident.published_at;
    todos.push({
      key: `incident-${incident.id}`, icon: WarningDiamondIcon,
      title: incident.name,
      text: published !== null
        ? t(`Publié ${ago(published)}. Dernière mise à jour ${ago(incident.updated_at)}.`, `Published ${ago(published)}. Last update ${ago(incident.updated_at)}.`)
        : incident.automatic
          ? t("Brouillon préparé par TWT Status. Vos visiteurs ne le voient pas encore.", "Draft prepared by TWT Status. Your visitors do not see it yet.")
          : t(`Brouillon commencé ${ago(incident.created_at)}. Vos visiteurs ne le voient pas.`, `Draft started ${ago(incident.created_at)}. Your visitors do not see it.`),
      to: `/incidents/${incident.id}`,
      action: !declare ? t("Lire", "Read") : published !== null ? t("Donner des nouvelles", "Post an update") : t("Relire et publier", "Review and publish"),
    });
  }
  for (const { maintenance, active } of maintenances.data ?? []) {
    if (!active) continue;
    const touched = maintenance.monitor_ids.length;
    const until = active.ends_at === null ? t("Sans fin prévue.", "No planned end.") : t(`Jusqu’au ${dateTime(active.ends_at)}.`, `Until ${dateTime(active.ends_at)}.`);
    todos.push({
      key: `maintenance-${maintenance.id}`, icon: CalendarBlankIcon,
      title: t(`Maintenance en cours : ${maintenance.name}`, `Maintenance in progress: ${maintenance.name}`),
      text: `${touched === 1 ? t("1 moniteur visé.", "1 monitor covered.") : t(`${touched} moniteurs visés.`, `${touched} monitors covered.`)} ${until}`,
      to: `/maintenances/${maintenance.id}`, action: t("Voir la maintenance", "View the maintenance"),
    });
  }

  const unread = [
    { resource: collectors as Resource<unknown>, title: t("Impossible de lire les collecteurs", "Cannot read the collectors") },
    { resource: (failed(pages) ? pages : incidents) as Resource<unknown>, title: t("Impossible de lire les incidents", "Cannot read the incidents") },
    { resource: maintenances as Resource<unknown>, title: t("Impossible de lire les maintenances", "Cannot read the maintenances") },
  ].filter((entry) => failed(entry.resource));

  if (todos.length === 0 && unread.length === 0) return null;
  return (
    <Card title={t("À traiter", "To handle")} bodyClassName="p-0">
      {todos.map((todo) => (
        <div key={todo.key} className="flex flex-wrap items-center gap-x-3.5 gap-y-3 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
          <todo.icon size={20} weight={todo.severe ? "fill" : "regular"} className={cn("shrink-0", todo.severe ? "text-kumo-danger" : "text-kumo-subtle")} />
          <div className="min-w-0 flex-1 basis-56">
            <div className="text-base font-medium break-words text-kumo-default">{todo.title}</div>
            <div className="mt-0.5 text-sm text-pretty break-words text-kumo-subtle">{todo.text}</div>
          </div>
          <div className="max-sm:pl-8.5"><LinkButton href={href(todo.to)} size="sm" variant="secondary">{todo.action}</LinkButton></div>
        </div>
      ))}
      {unread.map((entry) => (
        <div key={entry.title} className="flex flex-wrap items-center gap-x-3.5 gap-y-3 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
          <div className="min-w-0 flex-1 basis-56">
            <div className="text-base font-medium text-kumo-default">{entry.title}</div>
            <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{describe(entry.resource.error)}</div>
          </div>
          <Button size="sm" variant="secondary" onClick={entry.resource.reload}>{t("Réessayer", "Try again")}</Button>
        </div>
      ))}
    </Card>
  );
}

/* ------------------------------------------------------------------------- Lists */

const rowLink = "text-base text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset";

function MonitorList({ monitors }: { monitors: MonitorItem[] }) {
  const sorted = [...monitors].sort((a, b) => byState(a, b) || (a.uptime_24h ?? 2) - (b.uptime_24h ?? 2));
  const rest = sorted.length - LISTED;
  return (
    <Card
      title={t("Moniteurs", "Monitors")}
      control={<LinkButton href={href("/monitors")} size="sm" variant="ghost">{t("Tout voir", "View all")}</LinkButton>}
      bodyClassName="p-0"
      footer={rest <= 0 ? undefined : rest === 1 ? t("1 autre moniteur", "1 more monitor") : t(`${rest} autres moniteurs`, `${rest} more monitors`)}
    >
      <ul className="m-0 list-none p-0">
        {sorted.slice(0, LISTED).map((monitor) => {
          const TypeIcon = monitorType(monitor.kind).icon;
          return (
            <li key={monitor.id} className="relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
              <IconFrame size="sm"><TypeIcon size={15} /></IconFrame>
              <a href={href(`/monitors/${monitor.id}`)} className={cn("min-w-0 flex-1 truncate", rowLink)}>{monitor.name}</a>
              {monitor.kind !== "domain" && <CheckBars statuses={monitor.recent} className="max-sm:hidden" />}
              <span className="chiffres w-16 text-right text-sm text-kumo-subtle max-sm:hidden">{ratio(monitor.uptime_24h)}</span>
              <span className="flex w-[124px] justify-end">
                {monitor.kind === "domain" && monitor.status !== "paused"
                  ? <Badge variant="outline">{t("Échéance", "Expiry")}</Badge>
                  : <MonitorBadge status={monitor.status} />}
              </span>
            </li>
          );
        })}
      </ul>
    </Card>
  );
}

const incidentState = (status: Incident["status"]): { label: string; tone: Tone } =>
  ({
    investigating: { label: t("En cours d’analyse", "Investigating"), tone: "error" as const },
    identified: { label: t("Cause identifiée", "Identified"), tone: "warning" as const },
    monitoring: { label: t("Sous surveillance", "Monitoring"), tone: "warning" as const },
    resolved: { label: t("Résolu", "Resolved"), tone: "success" as const },
  })[status];

function Pages({ pages, incidents }: { pages: StatusPage[]; incidents: Incident[] }) {
  const manage = useCan("manage_pages");
  return (
    <Card title={t("Pages de statut", "Status pages")} control={<LinkButton href={href("/pages")} size="sm" variant="ghost">{t("Tout voir", "View all")}</LinkButton>} bodyClassName="p-0">
      {pages.length === 0 ? (
        <p className="m-0 px-4 py-5 text-sm text-kumo-subtle">
          {t("Aucune page.", "No page.")} {manage && <a className="text-kumo-link" href={href("/pages/new")}>{t("Créer une page", "Create a page")}</a>}
        </p>
      ) : (
        <ul className="m-0 list-none p-0">
          {pages.map((page) => {
            const shown = incidents.filter((incident) => incident.page_id === page.id && incident.published_at !== null);
            const published = page.lifecycle === "published";
            const state = shown[0] ? incidentState(shown[0].status) : undefined;
            return (
              <li key={page.id} className="relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
                <IconFrame size="sm"><BroadcastIcon size={15} /></IconFrame>
                <span className="min-w-0 flex-1">
                  <a href={href(`/pages/${page.id}`)} className={cn("block truncate", rowLink)}>{page.title || page.slug}</a>
                  <span className="block truncate text-sm text-kumo-subtle">
                    {!published ? t("Pas encore visible", "Not visible yet")
                      : shown.length === 0 ? t("Aucun incident affiché", "No incident shown")
                        : shown.length === 1 ? t("1 incident affiché", "1 incident shown")
                          : t(`${shown.length} incidents affichés`, `${shown.length} incidents shown`)}
                  </span>
                </span>
                {published && state ? <StatusBadge tone={state.tone}>{state.label}</StatusBadge>
                  : published ? <StatusBadge tone="success">{t("Publiée", "Published")}</StatusBadge>
                    : <Badge variant="outline">{t("Brouillon", "Draft")}</Badge>}
              </li>
            );
          })}
        </ul>
      )}
    </Card>
  );
}

/** The maintenances running or still to come this week. */
function Week({ planned }: { planned: Planned[] }) {
  const entries = planned
    .filter((entry) => entry.active || entry.scheduled)
    .sort((a, b) => (a.active ?? a.scheduled)!.starts_at - (b.active ?? b.scheduled)!.starts_at);
  if (entries.length === 0) return null;
  const when = ({ active, scheduled }: Planned): string => {
    if (active) return active.ends_at === null ? t("En cours, sans fin prévue", "In progress, no planned end") : t(`En cours jusqu’au ${dateTime(active.ends_at)}`, `In progress until ${dateTime(active.ends_at)}`);
    return scheduled ? t(`Prévue le ${dateTime(scheduled.starts_at)}`, `Planned for ${dateTime(scheduled.starts_at)}`) : "";
  };
  return (
    <Card title={t("Maintenances de la semaine", "This week’s maintenances")} control={<LinkButton href={href("/maintenances")} size="sm" variant="ghost">{t("Calendrier", "Calendar")}</LinkButton>} bodyClassName="p-0">
      <ul className="m-0 list-none p-0">
        {entries.map((entry) => (
          <li key={entry.maintenance.id} className="relative border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
            <a href={href(`/maintenances/${entry.maintenance.id}`)} className={cn("block truncate", rowLink)}>{entry.maintenance.name}</a>
            <span className="block text-sm text-kumo-subtle">{when(entry)}</span>
          </li>
        ))}
      </ul>
    </Card>
  );
}
