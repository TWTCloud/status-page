/** Incidents: what an organisation writes on its status pages, and the templates it starts from. */
import { Badge, Banner, Button, Checkbox, Input, InputArea, LinkButton, Radio, Select, Tabs, cn, useSidebar } from "@cloudflare/kumo";
import { ArrowSquareOutIcon, CalendarBlankIcon, CheckIcon, ClockIcon, FileTextIcon, PencilSimpleIcon, PlusIcon, WarningDiamondIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { ApiError, get, getAll, patch, post, put } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useCombined, useList } from "../data.ts";
import { fieldErrors } from "../errors.ts";
import { count, date, dateTime, duration, time } from "../format.ts";
import { t, tabsLabels } from "../i18n.ts";
import { go, href, replace, useRoute } from "../route.ts";
import { useCan } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ConfirmDialog, DetailList, EmptyState, FormDialog, Header, IconFrame, NoAccess, NotFound, Page, Read, Row, StatusBadge, fieldError, type Tone } from "../ui.tsx";
import { zonedWindow } from "./announcements.tsx";
import type { Subscriptions } from "./page-subscribers.tsx";

/* ------------------------------------------------------------------ What the API says */

type Impact = "none" | "minor" | "major" | "critical";
type IncidentStatus = "investigating" | "identified" | "monitoring" | "resolved";
type ComponentState = "operational" | "degraded_performance" | "partial_outage" | "major_outage" | "under_maintenance" | "unknown";

interface Affected {
  id: number;
  override_state: ComponentState | null;
}

interface Incident {
  id: number;
  page_id: number;
  public_id: string;
  name: string;
  impact: Impact;
  status: IncidentStatus;
  automatic: boolean;
  created_at: number;
  updated_at: number;
  published_at: number | null;
  resolved_at: number | null;
  components: Affected[];
  /** Absent once a person has acted on the incident. */
  automation?: { publish_at: number | null; hold: Hold | null };
}

type Hold = "maintenance" | "forced_state" | "no_data" | "location";

interface Update {
  id: number;
  automatic: boolean;
  status: IncidentStatus;
  body_markdown: string;
  display_at: number;
}

interface Template {
  id: number;
  name: string;
  title: string;
  impact: Impact;
  body_markdown: string;
}

interface StatusPage {
  id: number;
  lifecycle: "draft" | "published";
  slug: string;
  title: string;
  public_url: string;
}

/** A maintenance announcement whose window has not started. */
interface Upcoming {
  id: number;
  page_id: number;
  maintenance_id: number;
  name: string;
  starts_at: number;
  ends_at: number;
}

interface PageComponent {
  id: number;
  monitor_id: number;
  name: string;
  published: boolean;
}

/* ------------------------------------------------------------------------------ Words */

const impacts = (): Record<Impact, string> => ({
  none: t("Aucun impact", "No impact"),
  minor: t("Impact mineur", "Minor impact"),
  major: t("Impact majeur", "Major impact"),
  critical: t("Impact critique", "Critical impact"),
});

const statuses = (): Record<IncidentStatus, string> => ({
  investigating: t("En cours d’analyse", "Investigating"),
  identified: t("Cause identifiée", "Identified"),
  monitoring: t("Sous surveillance", "Monitoring"),
  resolved: t("Résolu", "Resolved"),
});

const componentStates = (): Record<ComponentState, string> => ({
  operational: t("Opérationnel", "Operational"),
  degraded_performance: t("Performances dégradées", "Degraded performance"),
  partial_outage: t("Panne partielle", "Partial outage"),
  major_outage: t("Panne majeure", "Major outage"),
  under_maintenance: t("En maintenance", "Under maintenance"),
  unknown: t("Données manquantes", "Unknown"),
});

const STATUS_TONES: Record<IncidentStatus, Tone> = { investigating: "error", identified: "warning", monitoring: "warning", resolved: "success" };
const STATE_TONES: Record<ComponentState, Tone> = { operational: "success", degraded_performance: "warning", partial_outage: "warning", major_outage: "error", under_maintenance: "neutral", unknown: "neutral" };
/** The states of an open incident, in the only order the server accepts. */
const OPEN: IncidentStatus[] = ["investigating", "identified", "monitoring"];

/** The server only says which field it refused: the sentence comes from here. */
function refusals(error: unknown): Record<string, string> {
  const title = t("1 à 200 octets, sans caractère de contrôle.", "1 to 200 bytes, without control characters.");
  const state = t("L’état actuel de l’incident ne permet pas cette action.", "The incident’s current state does not allow this.");
  const messages: Record<string, string> = {
    name: title,
    title,
    body_markdown: t("Écrivez un message de 16 Ko au maximum, avec du texte visible.", "Write a message of at most 16 KB, with visible text."),
    status: state,
    published_at: state,
    components: t("Vérifiez les composants choisis.", "Check the selected components."),
    impact: t("Choisissez un impact.", "Choose an impact."),
  };
  return Object.fromEntries(Object.entries(fieldErrors(error)).map(([field, message]) => [field, messages[field] ?? message]));
}

const pageName = (page: StatusPage): string => page.title || page.slug;
const componentName = (component: PageComponent): string => component.name || t(`Composant ${component.id}`, `Component ${component.id}`);

function period(incident: Incident): string {
  const start = incident.published_at ?? incident.created_at;
  const end = incident.resolved_at;
  if (end === null) return dateTime(start);
  return `${dateTime(start)}${t(" à ", " to ")}${date(start) === date(end) ? time(end) : dateTime(end)}`;
}

function IncidentBadge({ incident }: { incident: Incident }) {
  if (incident.published_at === null) return <Badge variant="outline">{t("Brouillon", "Draft")}</Badge>;
  return <StatusBadge tone={STATUS_TONES[incident.status]}>{statuses()[incident.status]}</StatusBadge>;
}

const holds = (): Record<Hold, string> => ({
  maintenance: t("Le service est en maintenance.", "The service is under maintenance."),
  forced_state: t("L’état de ce service est forcé sur la page.", "The state of this service is forced on the page."),
  no_data: t("Le dernier contrôle est trop ancien pour conclure.", "The last check is too old to tell."),
  location: t("Tous les moniteurs du même emplacement échouent : c’est peut-être son réseau, pas vos services.", "Every monitor of the same location fails: it may be its network, not your services."),
});

/* ------------------------------------------------------------------------------- List */

type Listed = "active" | "drafts" | "resolved";
type View = Listed | "scheduled";
const KEEP: Record<Listed, (incident: Incident) => boolean> = {
  active: (incident) => incident.published_at !== null && incident.resolved_at === null,
  drafts: (incident) => incident.published_at === null,
  resolved: (incident) => incident.resolved_at !== null,
};

const address = (view: View, page: string): string => `/incidents?view=${view}${page === "all" ? "" : `&page=${page}`}`;

/** The announcements have their own list, with the zone their windows are written in. */
async function loadUpcoming(): Promise<{ items: Upcoming[]; zone: string }> {
  const items: Upcoming[] = [];
  let cursor: string | null = null;
  let zone = "UTC";
  for (let asked = 0; asked < 50; asked += 1) {
    const query = new URLSearchParams({ limit: "100" });
    if (cursor) query.set("cursor", cursor);
    const answer: { items: Upcoming[]; next_cursor: string | null; time_zone: string } = await get(`/api/v1/incidents/scheduled?${query.toString()}`);
    items.push(...answer.items);
    zone = answer.time_zone;
    cursor = answer.next_cursor;
    if (!cursor) break;
  }
  return { items, zone };
}

export function Incidents() {
  const manage = useCan("manage_incidents");
  const managePages = useCan("manage_pages");
  const { params } = useRoute();
  // The API lists one status page at a time: the lists are merged here.
  const list = useCombined(
    "incidents",
    async () => {
      const pages = await getAll<StatusPage>("/api/v1/pages");
      const [upcoming, lists] = await Promise.all([loadUpcoming(), Promise.all(pages.map((page) => getAll<Incident>(`/api/v1/incidents?page_id=${page.id}`)))]);
      return { pages, incidents: lists.flat(), upcoming };
    },
    60_000,
  );

  const all = list.data?.incidents ?? [];
  const asked = params.get("view");
  const view: View =
    asked === "active" || asked === "drafts" || asked === "resolved" || asked === "scheduled" ? asked : all.some(KEEP.active) || !all.some(KEEP.drafts) ? "active" : "drafts";
  const pageFilter = params.get("page") ?? "all";
  const titles: Record<View, string> = { active: t("En cours", "Ongoing"), drafts: t("Brouillons", "Drafts"), resolved: t("Résolus", "Resolved"), scheduled: t("Programmées", "Scheduled") };
  const empty: Record<Listed, string> = {
    active: t("Aucun incident en cours sur vos pages.", "No ongoing incident on your pages."),
    drafts: t("Aucun brouillon.", "No drafts."),
    resolved: t("Aucun incident résolu.", "No resolved incident."),
  };

  return (
    <Page>
      <Header
        title="Incidents"
        text={t("Ce que vous écrivez sur une page de statut quand quelque chose ne fonctionne pas.", "What you write on a status page when something does not work.")}
        actions={
          <>
            <LinkButton href={href("/incidents/templates")} variant="secondary" icon={FileTextIcon}>{t("Gabarits", "Templates")}</LinkButton>
            {manage && (list.data?.pages.length ?? 0) > 0 && (
              <LinkButton href={href(`/incidents/new${pageFilter === "all" ? "" : `?page=${pageFilter}`}`)} variant="primary" icon={PlusIcon}>
                <span className="whitespace-nowrap">{t("Déclarer un incident", "Report an incident")}</span>
              </LinkButton>
            )}
          </>
        }
      />
      <Read resource={list} what={t("les incidents", "the incidents")} rows={4}>
        {({ pages, incidents, upcoming }) => {
          if (pages.length === 0)
            return (
              <EmptyState icon={<WarningDiamondIcon size={40} className="text-kumo-subtle" />} title={t("Il faut d’abord une page de statut", "You need a status page first")} text={t("Un incident se publie sur une page de statut, et cette organisation n’en a pas encore.", "An incident is published on a status page, and this organisation has none yet.")}>
                {managePages && <LinkButton href={href("/pages/new")} variant="primary">{t("Créer une page", "Create a page")}</LinkButton>}
              </EmptyState>
            );
          const onPage = (item: { page_id: number }) => pageFilter === "all" || String(item.page_id) === pageFilter;
          const when = (incident: Incident) => (view === "resolved" ? incident.resolved_at ?? incident.created_at : incident.created_at);
          const shown = view === "scheduled" ? [] : incidents
            .filter((incident) => KEEP[view](incident) && onPage(incident))
            .sort((a, b) => when(b) - when(a) || b.id - a.id);
          return (
            <>
              <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
                <Tabs
                  className="w-fit"
                  labels={tabsLabels()}
                  value={view}
                  onValueChange={(value) => replace(address(value as View, pageFilter))}
                  tabs={(Object.keys(titles) as View[]).map((key) => {
                    const total = key === "scheduled" ? upcoming.items.length : incidents.filter(KEEP[key]).length;
                    return { value: key, label: key === "resolved" || total === 0 ? titles[key] : <>{titles[key]} <span className="chiffres ml-1 text-kumo-subtle">{total}</span></> };
                  })}
                />
                {pages.length > 1 && (
                  <Select
                    aria-label={t("Page de statut", "Status page")}
                    value={pageFilter}
                    onValueChange={(value) => replace(address(view, String(value)))}
                    items={{ all: t("Toutes les pages", "All pages"), ...Object.fromEntries(pages.map((page) => [String(page.id), pageName(page)])) }}
                  />
                )}
              </div>
              {view === "scheduled" ? (
                <Scheduled items={upcoming.items.filter(onPage)} zone={upcoming.zone} pages={pages} />
              ) : (
                <Card title={shown.length === 0 ? t("Aucun incident", "No incident") : count(shown.length, "incident", "incidents")} bodyClassName="p-0">
                  {shown.length === 0 ? (
                    <p className="m-0 px-4 py-6 text-base text-kumo-subtle">{empty[view]}</p>
                  ) : (
                    <ul className="m-0 list-none p-0">
                      {shown.map((incident) => {
                        const page = pages.find((item) => item.id === incident.page_id);
                        return (
                          <li key={incident.id} className="relative flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-4 first:border-t-0 hover:bg-kumo-tint">
                            <IconFrame><WarningDiamondIcon size={18} /></IconFrame>
                            <div className="min-w-0 flex-1 basis-60">
                              <a href={href(`/incidents/${incident.id}`)} className="text-base font-medium break-words text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{incident.name}</a>
                              <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">
                                {page ? `${pageName(page)}, ` : ""}{period(incident)}
                                {incident.automatic && incident.published_at === null && t(", préparé par TWT Status", ", prepared by TWT Status")}
                              </div>
                            </div>
                            <span className="flex items-center gap-2">
                              <span className="text-sm text-kumo-subtle max-sm:hidden">{impacts()[incident.impact]}</span>
                              <IncidentBadge incident={incident} />
                            </span>
                          </li>
                        );
                      })}
                    </ul>
                  )}
                </Card>
              )}
            </>
          );
        }}
      </Read>
    </Page>
  );
}

function Scheduled({ items, zone, pages }: { items: Upcoming[]; zone: string; pages: StatusPage[] }) {
  return (
    <Card title={items.length === 0 ? t("Aucune annonce", "No announcement") : count(items.length, t("annonce programmée", "scheduled announcement"), t("annonces programmées", "scheduled announcements"))} bodyClassName="p-0">
      {items.length === 0 ? (
        <p className="m-0 px-4 py-6 text-base text-kumo-subtle">{t("Aucune annonce de maintenance n’est programmée.", "No maintenance announcement is scheduled.")}</p>
      ) : (
        items.map((item) => {
          const page = pages.find((candidate) => candidate.id === item.page_id);
          return (
            <Row
              key={item.id}
              icon={<IconFrame><CalendarBlankIcon size={18} /></IconFrame>}
              title={item.name}
              to={`/maintenances/${item.maintenance_id}/announcements?announcement=${item.id}`}
              text={`${page ? `${pageName(page)}, ` : ""}${zonedWindow(item.starts_at, item.ends_at, zone)} (${zone})`}
            />
          );
        })
      )}
    </Card>
  );
}

/* --------------------------------------------------------------------- Components */

const FOLLOW = "follow";
/** The affected components, and the state each one shows during the incident. */
type Choice = Record<number, ComponentState | typeof FOLLOW>;

const toAffected = (choice: Choice): Affected[] =>
  Object.entries(choice).map(([id, state]) => ({ id: Number(id), override_state: state === FOLLOW ? null : state }));

/** Components removed from the page since are left out: the server would refuse them. */
const toChoice = (affected: Affected[], components: PageComponent[]): Choice =>
  Object.fromEntries(affected.filter((item) => components.some((component) => component.id === item.id)).map((item) => [item.id, item.override_state ?? FOLLOW]));

function ComponentPicker({ page, components, choice, onChange, error }: { page: StatusPage; components: PageComponent[]; choice: Choice; onChange: (choice: Choice) => void; error?: string | undefined }) {
  if (components.length === 0) return <p className="m-0 text-sm text-kumo-subtle">{t(`La page « ${pageName(page)} » n’a encore aucun composant.`, `The page “${pageName(page)}” has no component yet.`)}</p>;
  return (
    <fieldset className="m-0 min-w-0 border-0 p-0">
      <legend className="mb-1 p-0 text-base font-medium text-kumo-default">{t("Composants touchés", "Affected components")}</legend>
      <p className="mt-0 mb-2 text-sm text-pretty text-kumo-subtle">{t("L’état choisi remplace celui du moniteur jusqu’à la résolution.", "The chosen state replaces the monitor’s until the incident is resolved.")}</p>
      <ul className="m-0 list-none divide-y divide-kumo-hairline rounded-lg p-0 ring ring-kumo-line">
        {components.map((component) => {
          const checked = component.id in choice;
          const name = componentName(component);
          return (
            <li key={component.id} className="flex min-h-13 flex-wrap items-center justify-between gap-x-3 gap-y-2 px-3.5 py-2">
              <Checkbox
                label={component.published ? name : t(`${name} (masqué sur la page)`, `${name} (hidden on the page)`)}
                checked={checked}
                onCheckedChange={(value) => {
                  const next = { ...choice };
                  if (value) next[component.id] = FOLLOW;
                  else delete next[component.id];
                  onChange(next);
                }}
              />
              {checked && (
                <Select
                  aria-label={t(`État de ${name} pendant l’incident`, `State of ${name} during the incident`)}
                  size="sm"
                  value={choice[component.id] ?? FOLLOW}
                  onValueChange={(value) => onChange({ ...choice, [component.id]: String(value) as ComponentState })}
                  items={{ [FOLLOW]: t("D’après le moniteur", "From the monitor"), ...componentStates() }}
                />
              )}
            </li>
          );
        })}
      </ul>
      {error && <p className="mt-2 mb-0 text-sm text-kumo-danger">{error}</p>}
    </fieldset>
  );
}

/* ----------------------------------------------------------------------- Creation */

interface Setup {
  pages: StatusPage[];
  templates: Template[];
  components: Record<number, PageComponent[]>;
}

export function NewIncident() {
  const manage = useCan("manage_incidents");
  const managePages = useCan("manage_pages");
  const setup = useCombined<Setup>(manage ? "incident-new" : null, async () => {
    const [pages, templates] = await Promise.all([getAll<StatusPage>("/api/v1/pages"), getAll<Template>("/api/v1/incident-templates")]);
    const components = await Promise.all(pages.map(async (page) => [page.id, await getAll<PageComponent>(`/api/v1/pages/${page.id}/components`)] as const));
    return { pages, templates, components: Object.fromEntries(components) };
  });
  if (!manage) return <NoAccess title={t("Vous ne pouvez pas déclarer d’incident", "You cannot report an incident")} />;
  return (
    <Page>
      <Header title={t("Déclarer un incident", "Report an incident")} text={t("Dites ce qui ne fonctionne pas et ce que vous faites. Vous pourrez donner des nouvelles ensuite.", "Say what does not work and what you are doing. You can post news afterwards.")} />
      <Read resource={setup} what={t("les pages de statut", "the status pages")}>
        {(data) =>
          data.pages.length === 0 ? (
            <EmptyState icon={<WarningDiamondIcon size={40} className="text-kumo-subtle" />} title={t("Il faut d’abord une page de statut", "You need a status page first")} text={t("Un incident se publie sur une page de statut.", "An incident is published on a status page.")}>
              {managePages && <LinkButton href={href("/pages/new")} variant="primary">{t("Créer une page", "Create a page")}</LinkButton>}
            </EmptyState>
          ) : (
            <NewIncidentForm {...data} />
          )
        }
      </Read>
    </Page>
  );
}

function NewIncidentForm({ pages, templates, components }: Setup) {
  const { params } = useRoute();
  const [busy, run] = useAction();
  const monitor = Number(params.get("monitor"));
  const initialPage =
    pages.find((page) => String(page.id) === params.get("page")) ??
    pages.find((page) => components[page.id]?.some((component) => component.monitor_id === monitor)) ??
    pages.find((page) => page.lifecycle === "published") ??
    pages[0];
  const initialTemplate = templates.find((template) => String(template.id) === params.get("template"));
  const aimed = components[initialPage?.id ?? 0]?.find((component) => component.monitor_id === monitor);

  const [pageId, setPageId] = useState(String(initialPage?.id ?? ""));
  const [templateId, setTemplateId] = useState(initialTemplate ? String(initialTemplate.id) : "none");
  const [title, setTitle] = useState(initialTemplate?.title ?? "");
  const [impact, setImpact] = useState<Impact>(initialTemplate?.impact ?? "minor");
  const [message, setMessage] = useState(initialTemplate?.body_markdown ?? "");
  const [choice, setChoice] = useState<Choice>(aimed ? { [aimed.id]: FOLLOW } : {});
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});

  const page = pages.find((item) => String(item.id) === pageId) ?? (pages[0] as StatusPage);
  const available = components[page.id] ?? [];
  const affected = available.filter((component) => component.id in choice);
  const hidden = affected.find((component) => !component.published);
  const blocker =
    page.lifecycle !== "published"
      ? t(`La page « ${pageName(page)} » n’est pas publiée. Enregistrez un brouillon, puis publiez d’abord la page.`, `The page “${pageName(page)}” is not published. Save a draft, then publish the page first.`)
      : hidden
        ? t(`« ${componentName(hidden)} » est masqué sur la page. Affichez-le ou retirez-le de l’incident.`, `“${componentName(hidden)}” is hidden on the page. Show it or remove it from the incident.`)
        : undefined;

  const applyTemplate = (id: string) => {
    setTemplateId(id);
    const template = templates.find((item) => String(item.id) === id);
    if (!template) return;
    setTitle(template.title);
    setImpact(template.impact);
    setMessage(template.body_markdown);
  };

  const save = async (publish: boolean) => {
    setTried(true);
    if (!title.trim() || !message.trim() || (publish && blocker)) return;
    setRefused({});
    const created: Incident[] = [];
    await run(
      async () => {
        created.push(
          await post<Incident>("/api/v1/incidents", {
            page_id: page.id,
            template_id: templateId === "none" ? null : Number(templateId),
            name: title.trim(),
            impact,
            body_markdown: message.trim(),
            components: toAffected(choice),
          }),
        );
      },
      publish ? undefined : t("Brouillon enregistré", "Draft saved"),
      (error) => setRefused(refusals(error)),
    );
    const draft = created[0];
    if (!draft) return;
    // A refused publication leaves the draft: its screen says so and offers to publish again.
    if (publish) await run(() => post(`/api/v1/incidents/${draft.id}/publish`), t("Incident publié", "Incident published"));
    go(`/incidents/${draft.id}`);
  };

  return (
    <form noValidate onSubmit={(event: FormEvent) => { event.preventDefault(); void save(true); }} className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_392px]">
      <div className="flex min-w-0 flex-col gap-6">
        <Card title="Incident" bodyClassName="p-5">
          <div className="flex flex-col gap-5">
            <div className="grid items-start gap-5 sm:grid-cols-2">
              <Select
                label={t("Page de statut", "Status page")}
                className="w-full"
                value={pageId}
                onValueChange={(value) => { setPageId(String(value)); setChoice({}); }}
                items={Object.fromEntries(pages.map((item) => [String(item.id), item.lifecycle === "published" ? pageName(item) : t(`${pageName(item)} (brouillon)`, `${pageName(item)} (draft)`)]))}
              />
              {templates.length > 0 && (
                <Select
                  label={t("Partir d’un gabarit", "Start from a template")}
                  className="w-full"
                  value={templateId}
                  onValueChange={(value) => applyTemplate(String(value))}
                  items={{ none: t("Aucun", "None"), ...Object.fromEntries(templates.map((template) => [String(template.id), template.name])) }}
                />
              )}
            </div>
            <Input label={t("Titre", "Title")} placeholder={t("Connexion impossible", "Cannot sign in")} value={title} onChange={(event) => setTitle(event.target.value)} {...fieldError(tried && !title.trim() ? t("Donnez un titre : vos visiteurs le liront en premier.", "Give it a title: your visitors read it first.") : refused.name)} />
            <InputArea
              label={t("Premier message", "First message")}
              rows={4}
              placeholder={t("Nous cherchons la cause et donnerons des nouvelles dans 30 minutes.", "We are looking for the cause and will post news within 30 minutes.")}
              value={message}
              onChange={(event) => setMessage(event.target.value)}
              {...(tried && !message.trim()
                ? fieldError(t("Écrivez une phrase sur ce qui se passe.", "Write a sentence about what is happening."))
                : refused.body_markdown
                  ? fieldError(refused.body_markdown)
                  : { description: t("Publié en texte simple, sans mise en forme.", "Published as plain text, without formatting.") })}
            />
            <Select label="Impact" className="w-full sm:w-80" value={impact} onValueChange={(value) => setImpact(String(value) as Impact)} items={impacts()} />
            <ComponentPicker page={page} components={available} choice={choice} onChange={setChoice} error={refused.components} />
          </div>
        </Card>
        {blocker && <Banner variant="alert" size="sm" icon={<WarningIcon size={16} weight="fill" />} description={blocker} />}
        <div className="flex flex-wrap justify-end gap-2 max-sm:[&>*]:flex-1 max-sm:[&>*]:justify-center">
          <LinkButton href={href("/incidents")} variant="ghost" className="max-sm:hidden">{t("Annuler", "Cancel")}</LinkButton>
          <Button type="button" variant={blocker ? "primary" : "secondary"} disabled={busy} onClick={() => void save(false)}>{t("Enregistrer un brouillon", "Save a draft")}</Button>
          <Button type="submit" variant={blocker ? "secondary" : "primary"} disabled={busy || blocker !== undefined}>{t("Publier maintenant", "Publish now")}</Button>
        </div>
      </div>
      <div className="min-w-0 lg:sticky lg:top-6">
        <Card title={t("Aperçu", "Preview")} bodyClassName="p-5">
          <p className="m-0 text-base font-medium break-words text-kumo-default">{title.trim() || t("Titre de l’incident", "Incident title")}</p>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <StatusBadge tone={STATUS_TONES.investigating}>{statuses().investigating}</StatusBadge>
            <span className="text-sm text-kumo-subtle">{impacts()[impact]}</span>
          </div>
          <div className="mt-3">
            <IncidentMessagePreview message={message} placeholder={t("Votre premier message.", "Your first message.")} />
          </div>
          {affected.length > 0 && <p className="m-0 mt-3 text-sm text-kumo-subtle">{affected.map(componentName).join(", ")}</p>}
        </Card>
      </div>
    </form>
  );
}

function IncidentMessagePreview({ message, placeholder }: { message: string; placeholder?: string }) {
  const [busy, run] = useAction();
  const [preview, setPreview] = useState<{ source: string; text: string }>();
  const source = message.trim();
  const visible = preview?.source === source ? preview.text : !source ? placeholder : undefined;
  const refresh = () => run(async () => {
    const result = await post<{ preview: string }>("/api/v1/incidents/preview", { body_markdown: source });
    setPreview({ source, text: result.preview });
  });

  if (!source && !placeholder) return null;
  return (
    <div className="flex flex-col items-start gap-2">
      {source && (
        <Button type="button" size="sm" variant="secondary" loading={busy} onClick={() => void refresh()}>
          {t("Prévisualiser le message", "Preview message")}
        </Button>
      )}
      <div aria-live="polite">
        {visible && <p className="m-0 text-base break-words whitespace-pre-line text-kumo-default">{visible}</p>}
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------- Detail */

interface Detail {
  incident: Incident;
  updates: Update[];
  page: StatusPage;
  components: PageComponent[];
  /** The incident the page published by itself at the same moment as this draft. */
  common: Incident | undefined;
  report: ReportDetails | null;
  /** Visitors who would receive the report by email. None when the page does not offer it. */
  subscribers: number;
}

/** The server groups the services that fail within this time of each other. */
const COMMON_FAILURE = 300;

interface ReportFields {
  what_happened: string;
  impact: string;
  cause: string;
  follow_up: string;
}

interface ReportDetails {
  report: (ReportFields & { published_at: number | null }) | null;
  duration_seconds: number | null;
}

const reportPath = (id: number) => `/api/v1/incidents/${id}/report`;

export function IncidentDetail({ id }: { id: number }) {
  const detail = useCombined<Detail>(
    Number.isInteger(id) ? `incident:${id}` : null,
    async () => {
      const incident = await get<Incident>(`/api/v1/incidents/${id}`);
      const automaticDraft = incident.automatic && incident.published_at === null && !incident.automation;
      const [updates, page, components, others, report, subscriptions] = await Promise.all([
        getAll<Update>(`/api/v1/incidents/${id}/updates`),
        get<StatusPage>(`/api/v1/pages/${incident.page_id}`),
        getAll<PageComponent>(`/api/v1/pages/${incident.page_id}/components`),
        automaticDraft ? getAll<Incident>(`/api/v1/incidents?page_id=${incident.page_id}`) : [],
        incident.published_at === null ? null : get<ReportDetails>(reportPath(id)),
        incident.status === "resolved" ? get<Subscriptions>(`/api/v1/pages/${incident.page_id}/subscriptions`) : null,
      ]);
      const common = others.find((other) => other.automatic && KEEP.active(other) && Math.abs(other.created_at - incident.created_at) <= COMMON_FAILURE);
      const subscribers = subscriptions?.email && subscriptions.email_available ? subscriptions.email_subscribers : 0;
      return { incident, updates, page, components, common, report, subscribers };
    },
    60_000,
  );
  useCrumb(detail.data?.incident.name);

  if (!Number.isInteger(id) || (detail.error instanceof ApiError && detail.error.status === 404))
    return <NotFound title={t("Cet incident n’existe pas", "This incident does not exist")} back="/incidents" label={t("Voir les incidents", "See the incidents")} />;
  return (
    <Page>
      <Read resource={detail} what={t("cet incident", "this incident")} rows={3}>
        {(data) => <IncidentSheet data={data} reload={detail.reload} />}
      </Read>
    </Page>
  );
}

function IncidentSheet({ data, reload }: { data: Detail; reload: () => void }) {
  const { incident, updates, page, components, common, report, subscribers } = data;
  const manage = useCan("manage_incidents");
  const [busy, run] = useAction();
  const [dialog, setDialog] = useState<"publish" | "resolve" | "edit" | null>(null);
  // A new number at each opening starts the dialog's fields again.
  const [opening, setOpening] = useState(0);
  const open = (next: "resolve" | "edit") => {
    setOpening(opening + 1);
    setDialog(next);
  };

  const published = incident.published_at !== null;
  const resolved = incident.status === "resolved";
  const affected = incident.components.flatMap((item) => {
    const component = components.find((candidate) => candidate.id === item.id);
    return component ? [{ ...item, component }] : [];
  });
  const hidden = affected.find((item) => !item.component.published);
  const pageLink = (label: string) => <a className="text-kumo-link" href={href(`/pages/${page.id}`)}>{label}</a>;
  const blocker =
    page.lifecycle !== "published" ? (
      <>{t(`La page « ${pageName(page)} » n’est pas publiée.`, `The page “${pageName(page)}” is not published.`)} {pageLink(t("Publier la page", "Publish the page"))}</>
    ) : hidden ? (
      <>{t(`« ${componentName(hidden.component)} » est masqué sur la page.`, `“${componentName(hidden.component)}” is hidden on the page.`)} {pageLink(t("Voir les composants", "See the components"))}</>
    ) : null;

  const takeOver = () => void run(() => post(`/api/v1/incidents/${incident.id}/take-over`), t("Messages automatiques arrêtés", "Automatic messages stopped")).then(reload);
  const join = (target: Incident) =>
    void run(
      () => patch(`/api/v1/incidents/${target.id}`, { components: [...target.components, ...incident.components.filter((item) => !target.components.some((known) => known.id === item.id))] }),
      t("Service ajouté à l’incident", "Service added to the incident"),
    ).then((added) => added && go(`/incidents/${target.id}`));

  return (
    <>
      <Header
        title={incident.name}
        badge={<IncidentBadge incident={incident} />}
        text={<>{impacts()[incident.impact]}{t(", sur la page ", ", on the page ")}{pageLink(pageName(page))}</>}
        actions={
          <>
            {published && page.lifecycle === "published" && (
              <LinkButton href={`${page.public_url}incidents/${incident.public_id}`} target="_blank" rel="noopener noreferrer" variant="secondary" icon={ArrowSquareOutIcon}>{t("Voir la page", "View the page")}</LinkButton>
            )}
            {manage && published && !resolved && <Button variant="secondary" icon={CheckIcon} onClick={() => open("resolve")}>{t("Résoudre", "Resolve")}</Button>}
            {manage && !published && <Button variant="primary" disabled={busy || blocker !== null} onClick={() => setDialog("publish")}>{t("Publier", "Publish")}</Button>}
          </>
        }
      />
      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_330px]">
        <div className="flex min-w-0 flex-col gap-6">
          {incident.automation && !blocker && <AutomationBanner automation={incident.automation} published={published} stop={manage ? takeOver : undefined} busy={busy} />}
          {common && manage && (
            <Banner
              variant="secondary"
              icon={<WarningDiamondIcon size={18} />}
              title={t(`La page a publié « ${common.name} » au même moment`, `The page published “${common.name}” at the same time`)}
              description={t("Si la cause est la même, ajoutez-y ce service. Vous écrirez ensuite vous-même la suite de cet incident.", "If the cause is the same, add this service to it. You then write the rest of that incident yourself.")}
              action={<Button size="sm" variant="secondary" disabled={busy} onClick={() => join(common)}>{t("Ajouter à cet incident", "Add to that incident")}</Button>}
            />
          )}
          {!published && (blocker || !incident.automation) && (
            <Banner
              variant={blocker ? "alert" : "secondary"}
              icon={<WarningIcon size={18} />}
              title={incident.automatic ? t("TWT Status a préparé ce brouillon après la panne d’un moniteur", "TWT Status prepared this draft after a monitor failed") : t("Vos visiteurs ne voient pas ce brouillon", "Your visitors do not see this draft")}
              description={blocker ?? (incident.automatic ? t("Relisez le message, puis publiez-le. Il reste privé jusque-là.", "Read the message again, then publish it. It stays private until then.") : t("Relisez-le, puis publiez-le.", "Read it again, then publish it."))}
            />
          )}
          {manage && published && !resolved && <NewsForm incident={incident} done={reload} />}
          <Card title={t("Chronologie", "Timeline")} bodyClassName="p-5">
            <ol className="m-0 flex list-none flex-col p-0">
              {updates.map((update, index) => (
                <li key={update.id} className="relative flex gap-3.5 pb-6 last:pb-0">
                  {index < updates.length - 1 && <span aria-hidden="true" className="absolute top-4 bottom-0 left-[4px] w-px bg-kumo-line" />}
                  <span aria-hidden="true" className={cn("mt-1.5 size-2.25 shrink-0 rounded-full", index === 0 ? "bg-kumo-contrast" : "bg-kumo-fill")} />
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-baseline justify-between gap-x-4">
                      <span className="flex flex-wrap items-center gap-2 text-base font-medium text-kumo-default">
                        {statuses()[update.status]}
                        {update.automatic && <Badge variant="outline">{t("Automatique", "Automatic")}</Badge>}
                      </span>
                      <span className="chiffres text-sm text-kumo-subtle">{dateTime(update.display_at)}</span>
                    </div>
                    <p className="m-0 mt-1 text-base text-pretty break-words whitespace-pre-line text-kumo-default">{update.body_markdown}</p>
                  </div>
                </li>
              ))}
            </ol>
          </Card>
          {report && (report.report || (manage && resolved)) && (
            <IncidentReportCard
              key={incident.resolved_at ?? "active"}
              incident={incident}
              details={report}
              services={affected.filter(({ component }) => component.published).map(({ component }) => componentName(component))}
              editable={manage && resolved}
              pagePublished={page.lifecycle === "published"}
              subscribers={subscribers}
              reload={reload}
            />
          )}
        </div>
        <div className="flex min-w-0 flex-col gap-6">
          <Card title={t("Détails", "Details")} control={manage && !resolved && <Button size="sm" variant="ghost" icon={PencilSimpleIcon} onClick={() => open("edit")}>{t("Modifier", "Edit")}</Button>}>
            <DetailList
              rows={[
                incident.published_at === null
                  ? { label: t("Créé", "Created"), value: dateTime(incident.created_at) }
                  : { label: t("Publié", "Published"), value: dateTime(incident.published_at) },
                ...(incident.resolved_at === null ? [] : [{ label: t("Fin", "End"), value: dateTime(incident.resolved_at) }]),
                { label: "Impact", value: impacts()[incident.impact] },
              ]}
            />
          </Card>
          <Card title={t("Composants touchés", "Affected components")} bodyClassName="p-0">
            {affected.length === 0 ? (
              <p className="m-0 px-4 py-4 text-sm text-kumo-subtle">{t("Aucun.", "None.")}</p>
            ) : (
              <ul className="m-0 list-none p-0">
                {affected.map((item) => (
                  <li key={item.id} className="flex flex-wrap items-center justify-between gap-2 border-t border-kumo-hairline px-4 py-3 text-base first:border-t-0">
                    {componentName(item.component)}
                    {item.override_state && !resolved ? (
                      <StatusBadge tone={STATE_TONES[item.override_state]}>{componentStates()[item.override_state]}</StatusBadge>
                    ) : (
                      <span className="text-sm text-kumo-subtle">{resolved ? t("Rétabli", "Restored") : t("D’après le moniteur", "From the monitor")}</span>
                    )}
                  </li>
                ))}
              </ul>
            )}
          </Card>
        </div>
      </div>
      <ConfirmDialog
        open={dialog === "publish"}
        close={() => setDialog(null)}
        title={t(`Publier « ${incident.name} » ?`, `Publish “${incident.name}”?`)}
        action={t("Publier", "Publish")}
        text={t(`Le premier message sera visible sur la page « ${pageName(page)} » et dans ses flux RSS et Atom.`, `The first message will show on the page “${pageName(page)}” and in its RSS and Atom feeds.`)}
        onConfirm={() => void run(() => post(`/api/v1/incidents/${incident.id}/publish`), t("Incident publié", "Incident published")).then(reload)}
      />
      <ResolveDialog key={`resolve-${opening}`} incident={incident} open={dialog === "resolve"} close={() => setDialog(null)} done={reload} />
      <EditDialog key={`edit-${opening}`} data={data} open={dialog === "edit"} close={() => setDialog(null)} done={reload} />
    </>
  );
}

function AutomationBanner({ automation: { publish_at, hold }, published, stop, busy }: { automation: NonNullable<Incident["automation"]>; published: boolean; stop: (() => void) | undefined; busy: boolean }) {
  const when = publish_at === null ? "" : date(publish_at) === date(Date.now() / 1000) ? t(`à ${time(publish_at)}`, `at ${time(publish_at)}`) : t(`le ${dateTime(publish_at)}`, `on ${dateTime(publish_at)}`);
  const [title, description, action] = published
    ? [
      t("TWT Status suit cet incident", "TWT Status follows this incident"),
      t("Il annoncera le retour à la normale, puis clora l’incident si la situation reste stable. Il s’arrête dès que vous écrivez ou modifiez quelque chose.", "It will announce the recovery, then close the incident if the situation stays stable. It stops as soon as you write or change something."),
      t("Arrêter le suivi", "Stop following"),
    ]
    : publish_at === null
      ? [
        t("Le service répond de nouveau", "The service answers again"),
        t("Ce message ne sera pas publié. Il reste ici en brouillon.", "This message will not be published. It stays here as a draft."),
        undefined,
      ]
      : [
        hold ? t("La publication automatique attend", "The automatic publication is on hold") : t(`Ce message sera publié ${when}`, `This message will be published ${when}`),
        hold ? holds()[hold] : t("Publiez-le maintenant, ou modifiez-le : vous gardez alors la main et rien ne part sans vous.", "Publish it now, or edit it: you then stay in charge and nothing goes out without you."),
        t("Ne pas publier automatiquement", "Do not publish automatically"),
      ];
  return (
    <Banner
      variant="secondary"
      icon={<ClockIcon size={18} />}
      title={title}
      description={description}
      {...(action && stop ? { action: <Button size="sm" variant="secondary" disabled={busy} onClick={stop}>{action}</Button> } : {})}
    />
  );
}

type ReportDialog =
  | { kind: "edit"; fields: ReportFields; updatePublished: boolean }
  | { kind: "publish"; notify: boolean }
  | { kind: "withdraw" };

function IncidentReportCard({ incident, details: { report, duration_seconds }, services, editable, pagePublished, subscribers, reload }: {
  incident: Incident; details: ReportDetails; services: string[]; editable: boolean; pagePublished: boolean; subscribers: number; reload: () => void;
}) {
  const [dialog, setDialog] = useState<ReportDialog | null>(null);
  const [refused, setRefused] = useState<Record<string, string>>({});
  const [busy, run] = useAction();
  const path = reportPath(incident.id);
  const published = report?.published_at != null;
  const editing = dialog?.kind === "edit" ? dialog : null;
  const publishing = dialog?.kind === "publish" ? dialog : null;
  const withdrawing = dialog?.kind === "withdraw";
  const title = t("Compte rendu", "Incident report");
  const fields = [
    ["what_happened", t("Que s’est-il passé ?", "What happened?")],
    ["impact", "Impact"],
    ["cause", t("Cause", "Cause")],
    ["follow_up", t("Qu’est-ce qui change ?", "What will change?")],
  ] as const;
  const close = () => setDialog(null);
  const edit = (errors: Record<string, string> = {}) => {
    setRefused(errors);
    setDialog({ kind: "edit", updatePublished: published, fields: {
      what_happened: report?.what_happened ?? "",
      impact: report?.impact ?? "",
      cause: report?.cause ?? "",
      follow_up: report?.follow_up ?? "",
    } });
  };
  const changePublication = async () => {
    const saved = await run(
      () => (withdrawing ? post(`${path}/withdraw`) : post(`${path}/publish`, { notify_subscribers: publishing?.notify ?? false })),
      withdrawing ? t("Compte rendu retiré", "Report withdrawn") : t("Compte rendu publié", "Report published"),
      (error) => {
        const failures = fieldErrors(error);
        if (fields.some(([key]) => failures[key])) edit(failures);
        else reload();
      },
    );
    if (saved) reload();
  };

  return (
    <>
      <Card title={title} control={report && <Badge variant="outline">{published ? t("Publié", "Published") : t("Brouillon", "Draft")}</Badge>}>
        <div className="flex flex-col gap-5">
          <DetailList rows={[
            { label: t("Début", "Start"), value: dateTime(incident.created_at) },
            ...(incident.resolved_at === null ? [] : [{ label: t("Fin", "End"), value: dateTime(incident.resolved_at) }]),
            ...(duration_seconds === null ? [] : [{ label: t("Durée", "Duration"), value: duration(duration_seconds) }]),
            { label: t("Services touchés", "Affected services"), value: services.join(", ") || t("Aucun", "None") },
          ]} />
          {report && fields.map(([key, label]) => report[key] && (
            <div key={key} className="min-w-0">
              <h3 className="m-0 text-sm font-medium text-kumo-default">{label}</h3>
              <p className="m-0 mt-1 text-sm wrap-anywhere whitespace-pre-wrap text-kumo-default">{report[key]}</p>
            </div>
          ))}
          {editable && (
            <div className="flex flex-wrap gap-2">
              <Button variant={report ? "secondary" : "primary"} disabled={busy} onClick={() => edit()}>
                {report ? t("Modifier", "Edit") : t("Rédiger le compte rendu", "Write the report")}
              </Button>
              {report && (published || pagePublished) && (
                <Button variant={published ? "secondary" : "primary"} disabled={busy} onClick={() => setDialog(published ? { kind: "withdraw" } : { kind: "publish", notify: false })}>
                  {published ? t("Retirer…", "Withdraw…") : t("Publier…", "Publish…")}
                </Button>
              )}
            </div>
          )}
          {editable && report && !published && !pagePublished && <p className="m-0 text-sm text-kumo-subtle">{t("Publiez la page de statut avant le compte rendu.", "Publish the status page before the report.")}</p>}
        </div>
      </Card>
      <FormDialog
        open={editing !== null && editable}
        close={close}
        busy={busy}
        title={title}
        text={editing?.updatePublished ? undefined : t("Pour publier, indiquez les faits, l’impact et les changements.", "To publish, describe what happened, the impact and what will change.")}
        action={editing?.updatePublished ? t("Publier les modifications", "Publish changes") : t("Enregistrer le brouillon", "Save draft")}
        submit={async () => {
          if (!editing) return false;
          setRefused({});
          const saved = await run(
            () => put(path, { ...editing.fields, update_published: editing.updatePublished }),
            editing.updatePublished ? t("Compte rendu mis à jour", "Report updated") : t("Brouillon enregistré", "Draft saved"),
            (error) => {
              const failures = fieldErrors(error);
              setRefused(failures);
              if (failures.published_at || failures.status) reload();
            },
          );
          if (saved) reload();
          return saved;
        }}
      >
        {(refused.published_at || refused.status) && <p role="alert" className="m-0 text-sm text-kumo-danger">{t("L’incident ou le compte rendu a changé. Fermez puis rouvrez le compte rendu.", "The incident or report changed. Close and reopen the report.")}</p>}
        {editing && fields.map(([key, label]) => (
          <InputArea
            key={key}
            label={label}
            rows={3}
            value={editing.fields[key]}
            onChange={(event) => setDialog({ ...editing, fields: { ...editing.fields, [key]: event.target.value } })}
            {...(refused[key] ? fieldError(refused[key]) : key === "cause" ? { description: t("Vous pouvez laisser ce champ vide.", "You can leave this blank.") } : {})}
          />
        ))}
      </FormDialog>
      <ConfirmDialog
        open={editable && (publishing !== null || withdrawing)}
        close={close}
        title={withdrawing ? t("Retirer le compte rendu ?", "Withdraw the report?") : t("Publier le compte rendu ?", "Publish the report?")}
        text={withdrawing
          ? t("Le compte rendu redevient un brouillon.", "The report goes back to draft.")
          : t("Le compte rendu sera visible sous l’incident et dans les flux RSS et Atom.", "The report will appear below the incident and in the RSS and Atom feeds.")}
        action={withdrawing ? t("Retirer", "Withdraw") : t("Publier", "Publish")}
        danger={withdrawing}
        onConfirm={() => void changePublication()}
      >
        {publishing && subscribers > 0 ? (
          <Checkbox
            label={t("Envoyer aussi le compte rendu par e-mail aux abonnés concernés", "Also email the report to the subscribers concerned")}
            checked={publishing.notify}
            onCheckedChange={(notify) => setDialog({ kind: "publish", notify })}
          />
        ) : null}
      </ConfirmDialog>
    </>
  );
}

function NewsForm({ incident, done }: { incident: Incident; done: () => void }) {
  const { isMobile } = useSidebar();
  const [busy, run] = useAction();
  const [picked, setPicked] = useState<IncidentStatus>(incident.status);
  const [message, setMessage] = useState("");
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});
  // The status only moves forward: earlier ones are not offered.
  const allowed = OPEN.slice(OPEN.indexOf(incident.status));
  const status = allowed.includes(picked) ? picked : incident.status;
  const choices = Object.fromEntries(allowed.map((value) => [value, statuses()[value]]));
  const question = t("Où en êtes-vous ?", "Where are you?");

  const send = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    if (!message.trim()) return;
    setRefused({});
    const sent = await run(
      () => post(`/api/v1/incidents/${incident.id}/updates`, { status, body_markdown: message.trim() }),
      t("Mise à jour publiée", "Update published"),
      (error) => setRefused(refusals(error)),
    );
    if (sent) {
      setMessage("");
      setTried(false);
      done();
    }
  };

  return (
    <Card title={t("Donner des nouvelles", "Post news")} bodyClassName="p-5">
      <form noValidate onSubmit={send} className="flex flex-col gap-5">
        {isMobile ? (
          <Select label={question} className="w-full" value={status} onValueChange={(value) => setPicked(String(value) as IncidentStatus)} items={choices} />
        ) : (
          <Radio.Group legend={question} orientation="horizontal" value={status} onValueChange={(value) => setPicked(String(value) as IncidentStatus)}>
            {allowed.map((value) => <Radio.Item key={value} value={value} label={statuses()[value]} />)}
          </Radio.Group>
        )}
        {refused.status && <p className="m-0 text-sm text-kumo-danger">{refused.status}</p>}
        <InputArea
          label="Message"
          rows={3}
          value={message}
          onChange={(event) => setMessage(event.target.value)}
          {...(tried && !message.trim()
            ? fieldError(t("Écrivez une phrase avant de publier.", "Write a sentence before publishing."))
            : refused.body_markdown
              ? fieldError(refused.body_markdown)
              : { description: t("Visible tout de suite sur la page de statut, en texte simple.", "Shows on the status page at once, as plain text.") })}
        />
        <IncidentMessagePreview message={message} />
        <div className="flex justify-end"><Button type="submit" variant="primary" disabled={busy}>{t("Publier la mise à jour", "Publish the update")}</Button></div>
      </form>
    </Card>
  );
}

function ResolveDialog({ incident, open, close, done }: { incident: Incident; open: boolean; close: () => void; done: () => void }) {
  const [busy, run] = useAction();
  const [message, setMessage] = useState("");
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});
  const forced = incident.components.some((item) => item.override_state);
  return (
    <FormDialog
      open={open}
      close={close}
      busy={busy}
      title={t(`Résoudre « ${incident.name} »`, `Resolve “${incident.name}”`)}
      text={forced ? t("Un dernier message est publié, et les composants suivent de nouveau leur moniteur.", "A last message is published, and the components follow their monitor again.") : t("Un dernier message est publié.", "A last message is published.")}
      action={t("Publier la résolution", "Publish the resolution")}
      submit={async () => {
        setTried(true);
        if (!message.trim()) return false;
        const sent = await run(
          () => post(`/api/v1/incidents/${incident.id}/resolve`, { body_markdown: message.trim() }),
          t("Incident résolu", "Incident resolved"),
          (error) => setRefused(refusals(error)),
        );
        if (sent) done();
        return sent;
      }}
    >
      <InputArea label="Message" rows={3} placeholder={t("Le service fonctionne de nouveau.", "The service works again.")} value={message} onChange={(event) => setMessage(event.target.value)} {...fieldError(tried && !message.trim() ? t("Dites en une phrase que c’est terminé.", "Say in one sentence that it is over.") : refused.body_markdown ?? refused.status)} />
    </FormDialog>
  );
}

function EditDialog({ data: { incident, page, components }, open, close, done }: { data: Detail; open: boolean; close: () => void; done: () => void }) {
  const [busy, run] = useAction();
  const [title, setTitle] = useState(incident.name);
  const [impact, setImpact] = useState<Impact>(incident.impact);
  const [choice, setChoice] = useState<Choice>(() => toChoice(incident.components, components));
  const [refused, setRefused] = useState<Record<string, string>>({});
  return (
    <FormDialog
      open={open}
      close={close}
      busy={busy}
      title={t("Modifier l’incident", "Edit the incident")}
      action={t("Enregistrer", "Save")}
      submit={async () => {
        if (!title.trim()) return false;
        setRefused({});
        const saved = await run(
          () => patch(`/api/v1/incidents/${incident.id}`, { name: title.trim(), impact, components: toAffected(choice) }),
          t("Incident enregistré", "Incident saved"),
          (error) => setRefused(refusals(error)),
        );
        if (saved) done();
        return saved;
      }}
    >
      <Input label={t("Titre", "Title")} value={title} onChange={(event) => setTitle(event.target.value)} {...fieldError(!title.trim() ? t("Donnez un titre.", "Give it a title.") : refused.name)} />
      <Select label="Impact" className="w-full" value={impact} onValueChange={(value) => setImpact(String(value) as Impact)} items={impacts()} />
      <ComponentPicker page={page} components={components} choice={choice} onChange={setChoice} error={refused.components ?? refused.status} />
    </FormDialog>
  );
}

/* ---------------------------------------------------------------------- Templates */

export function Templates() {
  const manage = useCan("manage_incidents");
  const templates = useList<Template>("/api/v1/incident-templates");
  const create = <LinkButton href={href("/incidents/templates/new")} variant="primary" icon={PlusIcon}>{t("Créer un gabarit", "Create a template")}</LinkButton>;
  return (
    <Page narrow>
      <Header title={t("Gabarits d’incident", "Incident templates")} text={t("Un titre, un impact et un premier message tout prêts, pour écrire vite pendant une panne.", "A title, an impact and a first message ready to use, to write fast during an outage.")} actions={manage && create} />
      <Read resource={templates} what={t("les gabarits", "the templates")} rows={3}>
        {(items) =>
          items.length === 0 ? (
            <EmptyState icon={<FileTextIcon size={40} className="text-kumo-subtle" />} title={t("Aucun gabarit", "No template")} text={t("Préparez par exemple « Service inaccessible » : il remplira le titre, l’impact et le premier message.", "Prepare for instance “Service unreachable”: it fills in the title, the impact and the first message.")}>
              {manage && create}
            </EmptyState>
          ) : (
            <Card title={count(items.length, t("gabarit", "template"), t("gabarits", "templates"))} bodyClassName="p-0">
              {items.map((template) => (
                <Row
                  key={template.id}
                  to={`/incidents/templates/${template.id}`}
                  title={<span className="inline-flex flex-wrap items-center gap-2">{template.name}<Badge variant="outline">{impacts()[template.impact]}</Badge></span>}
                  text={<span className="line-clamp-2">{template.body_markdown}</span>}
                >
                  {manage && (
                    <>
                      <LinkButton size="sm" variant="ghost" href={href(`/incidents/templates/${template.id}`)} aria-label={t(`Modifier le gabarit ${template.name}`, `Edit the template ${template.name}`)}>{t("Modifier", "Edit")}</LinkButton>
                      <LinkButton size="sm" variant="secondary" href={href(`/incidents/new?template=${template.id}`)} aria-label={t(`Utiliser le gabarit ${template.name}`, `Use the template ${template.name}`)}>{t("Utiliser", "Use")}</LinkButton>
                    </>
                  )}
                </Row>
              ))}
            </Card>
          )
        }
      </Read>
    </Page>
  );
}

export function TemplateForm({ id }: { id?: number }) {
  const manage = useCan("manage_incidents");
  // There is no route for one template: it is picked from the list.
  const templates = useList<Template>(id === undefined ? null : "/api/v1/incident-templates");
  const template = templates.data?.find((item) => item.id === id);
  useCrumb(id === undefined ? t("Nouveau gabarit", "New template") : template?.name);

  if (id === undefined) {
    if (!manage) return <NoAccess title={t("Vous ne pouvez pas créer de gabarit", "You cannot create a template")} />;
    return (
      <Page narrow>
        <Header title={t("Créer un gabarit", "Create a template")} />
        <TemplateEditor />
      </Page>
    );
  }
  if (templates.data && !template)
    return <NotFound title={t("Ce gabarit n’existe pas", "This template does not exist")} back="/incidents/templates" label={t("Voir les gabarits", "See the templates")} />;
  return (
    <Page narrow>
      <Read resource={templates} what={t("ce gabarit", "this template")} rows={3}>
        {() =>
          template && (
            <>
              <Header title={template.name} />
              {manage ? (
                <TemplateEditor key={template.id} template={template} />
              ) : (
                <Card title={t("Gabarit", "Template")}>
                  <DetailList
                    rows={[
                      { label: t("Titre proposé", "Suggested title"), value: template.title },
                      { label: t("Impact proposé", "Suggested impact"), value: impacts()[template.impact] },
                      { label: t("Premier message", "First message"), value: <span className="whitespace-pre-line">{template.body_markdown}</span> },
                    ]}
                  />
                </Card>
              )}
            </>
          )
        }
      </Read>
    </Page>
  );
}

function TemplateEditor({ template }: { template?: Template }) {
  const [busy, run] = useAction();
  const [name, setName] = useState(template?.name ?? "");
  const [title, setTitle] = useState(template?.title ?? "");
  const [impact, setImpact] = useState<Impact>(template?.impact ?? "minor");
  const [message, setMessage] = useState(template?.body_markdown ?? "");
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});

  const save = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    if (!name.trim() || !title.trim() || !message.trim()) return;
    setRefused({});
    const fields = { name: name.trim(), title: title.trim(), impact, body_markdown: message.trim() };
    const saved = await run(
      () => (template ? put(`/api/v1/incident-templates/${template.id}`, fields) : post("/api/v1/incident-templates", fields)),
      t("Gabarit enregistré", "Template saved"),
      (error) => setRefused(refusals(error)),
    );
    if (saved) go("/incidents/templates");
  };

  return (
    <form noValidate onSubmit={save} className="flex flex-col gap-6">
      <Card title={t("Gabarit", "Template")} bodyClassName="p-5">
        <div className="flex flex-col gap-5">
          <Input
            label={t("Nom du gabarit", "Template name")}
            placeholder={t("Service inaccessible", "Service unreachable")}
            value={name}
            onChange={(event) => setName(event.target.value)}
            {...(tried && !name.trim()
              ? fieldError(t("Donnez un nom au gabarit.", "Give the template a name."))
              : refused.name
                ? fieldError(refused.name)
                : { description: t("Pour le retrouver. Vos visiteurs ne le voient pas.", "To find it again. Your visitors do not see it.") })}
          />
          <Input label={t("Titre proposé", "Suggested title")} value={title} onChange={(event) => setTitle(event.target.value)} {...fieldError(tried && !title.trim() ? t("Proposez un titre.", "Suggest a title.") : refused.title)} />
          <Select label={t("Impact proposé", "Suggested impact")} className="w-full sm:w-80" value={impact} onValueChange={(value) => setImpact(String(value) as Impact)} items={impacts()} />
          <InputArea
            label={t("Premier message", "First message")}
            rows={4}
            value={message}
            onChange={(event) => setMessage(event.target.value)}
            {...(tried && !message.trim()
              ? fieldError(t("Proposez un message.", "Suggest a message."))
              : refused.body_markdown
                ? fieldError(refused.body_markdown)
                : { description: t("Publié en texte simple, sans mise en forme.", "Published as plain text, without formatting.") })}
          />
          <IncidentMessagePreview message={message} />
        </div>
      </Card>
      <div className="flex flex-wrap justify-end gap-2">
        <LinkButton href={href("/incidents/templates")} variant="secondary">{t("Annuler", "Cancel")}</LinkButton>
        {template && <LinkButton href={href(`/incidents/new?template=${template.id}`)} variant="secondary">{t("Utiliser", "Use")}</LinkButton>}
        <Button type="submit" variant="primary" disabled={busy}>{t("Enregistrer", "Save")}</Button>
      </div>
    </form>
  );
}
