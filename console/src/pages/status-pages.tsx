/** Status pages: the list, creation, and one page with its components, appearance and settings. */
import { Badge, Banner, Button, Checkbox, DropdownMenu, Input, InputArea, LinkButton, Radio, Select, Switch } from "@cloudflare/kumo";
import {
  ArrowDownIcon, ArrowSquareOutIcon, ArrowUpIcon, BroadcastIcon, CheckCircleIcon, DotsThreeIcon, EyeIcon, EyeSlashIcon, FolderPlusIcon, HandIcon, ImageIcon, PencilSimpleIcon, PlusIcon, TrashIcon, WarningIcon, XIcon,
} from "@phosphor-icons/react";
import { useRef, useState, type FormEvent } from "react";
import { ApiError, get, getAll, post, put, remove, type Paginated } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useCombined, useResource, type Resource } from "../data.ts";
import { fieldErrors } from "../errors.ts";
import { count, date, dateTime } from "../format.ts";
import { locale, t, type Locale } from "../i18n.ts";
import { go, href, useRoute } from "../route.ts";
import { useCan } from "../session.ts";
import { useAction } from "../toast.ts";
import {
  Card, ConfirmDialog, ConfirmInput, DetailList, EmptyState, Expandable, FormDialog, Header, IconFrame, NoAccess, NotFound, Page, Read, Row, RouteTabs, StatusBadge, fieldError, type Tone,
} from "../ui.tsx";
import { DEFAULT_DELAY, type Mode } from "./automation-rules.ts";
import { OutageChoice, PageAutomation } from "./page-automation.tsx";
import { PageDomains } from "./page-domains.tsx";
import { PageSubscribers } from "./page-subscribers.tsx";
import { settingsOf } from "./page-settings.ts";

type Visibility = "public" | "unlisted";
type BarStyle = "solid" | "rounded" | "markers";
type PageLayout = "legend" | "list" | "cards";
type PageTheme = "auto" | "light" | "dark";
type ComponentStatus = "operational" | "degraded_performance" | "partial_outage" | "major_outage" | "under_maintenance" | "unknown";
type IncidentStatus = "investigating" | "identified" | "monitoring" | "resolved";

interface FooterLink {
  label: string;
  url: string;
}

/** Everything the update route accepts: it replaces the whole page. */
interface PageFields {
  slug: string;
  title: string;
  description: string;
  visibility: Visibility;
  locale: Locale;
  logo_url: string | null;
  favicon_url: string | null;
  accent_color: string | null;
  footer_links: FooterLink[];
  bar_style: BarStyle;
  layout: PageLayout;
  theme: PageTheme;
  powered_by: boolean;
  github_link: boolean;
}

export interface StatusPage extends PageFields {
  id: number;
  public_id: string;
  lifecycle: "draft" | "published";
  revision: number;
  updated_at: number;
  /** Where visitors open the page: the server knows which origin serves it. */
  public_url: string;
}

interface PageGroup {
  id: number;
  name: string;
  description: string;
  position: number;
}

interface SupplierSelection {
  url: string;
  component_id: string;
}

interface SupplierPreview {
  url: string;
  name: string;
  read_at: number;
  components: { id: string; name: string }[];
}

interface ComponentFields {
  monitor_id?: number | null;
  supplier?: SupplierSelection;
  group_id: number | null;
  name: string;
  description: string;
  position: number;
  published: boolean;
  latency_threshold_ms: number | null;
  public_response_times: boolean;
}

interface PageComponent extends ComponentFields {
  id: number;
  operator_override: ComponentStatus | null;
}

interface MonitorSource {
  id: number;
  name: string;
  kind: string;
}

interface Content {
  components: PageComponent[];
  groups: PageGroup[];
  monitors: MonitorSource[];
  /** The private note of each forced component, by component. */
  reasons: Record<string, string>;
}

interface LatestIncident {
  id: number;
  name: string;
  status: IncidentStatus;
  created_at: number;
  published_at: number | null;
}

/* ------------------------------------------------------------------------ Words */

const pageName = (page: StatusPage): string => page.title.trim() || page.slug;
const shownAddress = (url: string): string => url.replace(/^https?:\/\//, "");
/** The address a slug being typed would have, on the origin that serves the pages. */
const addressFor = (slug: string, known: string | undefined): string => `${new URL(known ?? window.location.origin).host}/p/${slug || "…"}/`;

const languages = () => ({ fr: t("Français", "French"), en: t("Anglais", "English") });
const layouts = () => ({ legend: t("Légende sous les bâtons", "Legend below the bars"), list: t("Liste", "List"), cards: t("Cartes", "Cards") });
const barStyles = () => ({ solid: t("Pleins", "Solid"), rounded: t("Arrondis", "Rounded"), markers: t("Avec repères aux jours d’incident", "With markers on incident days") });
const themes = () => ({ auto: t("Automatique, avec bouton pour le visiteur", "Automatic, with a switch for visitors"), light: t("Toujours clair", "Always light"), dark: t("Toujours sombre", "Always dark") });
const visibilityLabel = (visibility: Visibility): string => (visibility === "public" ? t("Publique", "Public") : t("Non répertoriée", "Unlisted"));

const componentStatuses = (): Record<ComponentStatus, { label: string; tone: Tone }> => ({
  operational: { label: t("Opérationnel", "Operational"), tone: "success" },
  degraded_performance: { label: t("Performances dégradées", "Degraded performance"), tone: "warning" },
  partial_outage: { label: t("Panne partielle", "Partial outage"), tone: "warning" },
  major_outage: { label: t("Panne majeure", "Major outage"), tone: "error" },
  under_maintenance: { label: t("En maintenance", "Under maintenance"), tone: "neutral" },
  unknown: { label: t("Données manquantes", "Missing data"), tone: "neutral" },
});

const incidentStatus = (status: IncidentStatus): string =>
  ({
    investigating: t("En cours d’analyse", "Investigating"),
    identified: t("Cause identifiée", "Identified"),
    monitoring: t("Sous surveillance", "Monitoring"),
    resolved: t("Résolu", "Resolved"),
  })[status];

const PageBadge = ({ published }: { published: boolean }) =>
  published ? <StatusBadge tone="success">{t("Publiée", "Published")}</StatusBadge> : <Badge variant="outline">{t("Brouillon", "Draft")}</Badge>;

/* ------------------------------------------------------------------- Validation */

const SLUG = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/;

const slugMessage = () =>
  t("Des lettres minuscules, des chiffres et des tirets, avec une lettre ou un chiffre au début et à la fin.", "Lowercase letters, digits and hyphens, starting and ending with a letter or a digit.");

const takenMessage = () => t("Une page publiée utilise déjà cette adresse. Choisissez-en une autre.", "A published page already uses this address. Choose another.");

const slugify = (title: string): string =>
  title.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "").replace(/[^a-z0-9]+/g, "-").replace(/^-+/, "").slice(0, 63).replace(/-+$/, "");

/** The same rule as the server: http or https, a host, no credentials. */
function validLink(url: string): boolean {
  if (!/^https?:\/\//.test(url) || /[\s\\]/.test(url)) return false;
  try {
    const parsed = new URL(url);
    return parsed.host !== "" && !parsed.username && !parsed.password;
  } catch {
    return false;
  }
}

function pageErrors(error: unknown): Record<string, string> {
  const errors = fieldErrors(error);
  if (error instanceof ApiError) {
    const slug = error.fields.find(({ field }) => field === "slug");
    if (slug) errors["slug"] = slug.code === "taken" ? takenMessage() : slugMessage();
  }
  return errors;
}

function publicationRefusal(error: unknown): string | undefined {
  if (!(error instanceof ApiError)) return undefined;
  const refused = error.fields[0];
  if (!refused) return undefined;
  if (refused.field === "title") return t("Donnez un titre à la page avant de la publier.", "Give the page a title before publishing it.");
  if (refused.field === "slug") return t("Une autre page publiée utilise déjà cette adresse. Changez-la dans les réglages.", "Another published page already uses this address. Change it in the settings.");
  if (refused.field === "component.name" || refused.field === "group.name")
    return t("Nommez chaque composant affiché et son groupe avant de publier.", "Name every shown component and its group before publishing.");
  return undefined;
}

/** The update replaces the whole page: read it again and change only what this form holds. */
async function savePage(id: number, changes: Partial<PageFields>): Promise<void> {
  const { id: _id, public_id: _publicId, lifecycle: _lifecycle, revision: _revision, updated_at: _updatedAt, public_url: _publicUrl, ...current } = await get<StatusPage>(`/api/v1/pages/${id}`);
  await put(`/api/v1/pages/${id}`, { ...current, ...changes });
}

/* ------------------------------------------------------------------------- List */

/** The newest published incident of a page; `undefined` when it cannot be read. */
const latestIncident = (page: number): Promise<LatestIncident | null | undefined> =>
  get<Paginated<LatestIncident>>(`/api/v1/incidents?page_id=${page}&limit=100`).then(
    (answer) => answer.items.filter((incident) => incident.published_at !== null).sort((a, b) => b.created_at - a.created_at)[0] ?? null,
    () => undefined,
  );

export function StatusPages() {
  const canManage = useCan("manage_pages");
  const pages = useCombined("status-pages", async () => {
    const list = await get<StatusPage[]>("/api/v1/pages");
    return Promise.all(list.map(async (page) => ({ page, incident: await latestIncident(page.id) })));
  });
  return (
    <Page>
      <Header
        title={t("Pages de statut", "Status pages")}
        text={t("Ce que vos utilisateurs consultent pour savoir si vos services fonctionnent.", "What your users read to know whether your services work.")}
        actions={canManage && (pages.data?.length ?? 0) > 0 ? <LinkButton href={href("/pages/new")} variant="primary" icon={PlusIcon}>{t("Créer une page", "Create a page")}</LinkButton> : undefined}
      />
      <Read resource={pages} what={t("les pages de statut", "the status pages")} rows={3}>
        {(rows) =>
          rows.length === 0 ? (
            <EmptyState icon={<BroadcastIcon size={40} className="text-kumo-subtle" />} title={t("Aucune page de statut", "No status page")} text={t("Créez une page, choisissez les moniteurs à montrer, puis publiez-la. Elle reste invisible jusque-là.", "Create a page, choose the monitors to show, then publish it. It stays invisible until then.")}>
              {canManage && <LinkButton href={href("/pages/new")} variant="primary">{t("Créer une page", "Create a page")}</LinkButton>}
            </EmptyState>
          ) : (
            <Card title={count(rows.length, "page", "pages")} bodyClassName="p-0">
              <ul className="m-0 list-none p-0">
                {rows.map(({ page, incident }) => (
                  <li key={page.id} className="relative flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-4 first:border-t-0 hover:bg-kumo-tint">
                    <IconFrame><BroadcastIcon size={18} /></IconFrame>
                    <div className="min-w-0 flex-1 basis-60">
                      <a href={href(`/pages/${page.id}`)} className="text-base font-medium break-words text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{pageName(page)}</a>
                      <div className="mt-0.5 text-sm break-words text-kumo-subtle">
                        {page.lifecycle === "published" ? <span className="donnee">{shownAddress(page.public_url)}</span> : t("Adresse disponible à la publication", "Address available once published")}
                      </div>
                    </div>
                    <div className="w-64 min-w-0 text-sm text-kumo-subtle max-lg:hidden">
                      {incident === null && t("Aucun incident publié", "No published incident")}
                      {incident && (
                        <>
                          {t("Dernier incident : ", "Latest incident: ")}
                          <a className="relative text-kumo-link" href={href(`/incidents/${incident.id}`)}>{incident.name}</a>
                          <span className="block">{incidentStatus(incident.status)}, {date(incident.created_at)}</span>
                        </>
                      )}
                    </div>
                    <span className="flex items-center gap-2">
                      {page.visibility === "unlisted" && <Badge variant="outline">{t("Non répertoriée", "Unlisted")}</Badge>}
                      <PageBadge published={page.lifecycle === "published"} />
                    </span>
                  </li>
                ))}
              </ul>
            </Card>
          )
        }
      </Read>
    </Page>
  );
}

/* --------------------------------------------------------------------- Creation */

export function NewStatusPage() {
  const canManage = useCan("manage_pages");
  const [busy, run] = useAction();
  const [title, setTitle] = useState("");
  const [slug, setSlug] = useState<string | null>(null);
  const [visibility, setVisibility] = useState<Visibility>("public");
  const [language, setLanguage] = useState<Locale>(locale());
  const [description, setDescription] = useState("");
  const [outage, setOutage] = useState<Mode>("delayed");
  const [tried, setTried] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});
  // Any page tells on which origin pages are served.
  const existing = useResource<StatusPage[]>(canManage ? "/api/v1/pages" : null);
  if (!canManage) return <NoAccess title={t("Vous ne pouvez pas créer de page", "You cannot create a page")} />;
  const address = slug ?? slugify(title);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setErrors({});
    if (!title.trim() || !SLUG.test(address)) return;
    let created: number | undefined;
    await run(
      async () => {
        created = (await post<StatusPage>("/api/v1/pages", { slug: address, title: title.trim(), description, visibility, locale: language })).id;
        await put(`/api/v1/pages/${created}/automation`, { outage: { mode: outage, delay_seconds: DEFAULT_DELAY }, slowdown: { mode: "manual" } });
      },
      t("Brouillon créé", "Draft created"),
      (error) => setErrors(pageErrors(error)),
    );
    // A refusal after the creation leaves a page to open, not one to create again.
    if (created !== undefined) go(`/pages/${created}`);
  };

  return (
    <Page narrow>
      <Header title={t("Créer une page de statut", "Create a status page")} text={t("Elle commence en brouillon : personne ne la voit avant sa publication.", "It starts as a draft: nobody sees it before you publish it.")} />
      <form noValidate onSubmit={(event) => void submit(event)} className="flex flex-col gap-6">
        <Card title="Page" bodyClassName="p-5">
          <div className="flex flex-col gap-5">
            <Input label={t("Titre", "Title")} placeholder={t("Exemple Services", "Example Services")} value={title} onChange={(event) => setTitle(event.target.value)} description={t("Affiché en haut de la page.", "Shown at the top of the page.")} {...fieldError(tried && !title.trim() ? t("Donnez un titre à la page.", "Give the page a title.") : errors["title"])} />
            <Input
              label={t("Adresse", "Address")}
              className="font-mono"
              value={address}
              onChange={(event) => setSlug(event.target.value.toLowerCase())}
              description={<>{t("La page sera sur ", "The page will be at ")}<span className="donnee">{addressFor(address, existing.data?.[0]?.public_url)}</span></>}
              {...fieldError(errors["slug"] ?? (tried && title.trim() && !SLUG.test(address) ? slugMessage() : undefined))}
            />
            <Radio.Group legend={t("Qui peut la trouver une fois publiée ?", "Who can find it once published?")} value={visibility} onValueChange={(value) => setVisibility(String(value) as Visibility)}>
              <Radio.Item value="public" label={t("Tout le monde", "Everyone")} />
              <Radio.Item value="unlisted" label={t("Seulement ceux qui ont l’adresse (non répertoriée)", "Only those who have the address (unlisted)")} />
            </Radio.Group>
            <OutageChoice mode={outage} onChange={setOutage} />
            <Expandable title={t("Langue et description", "Language and description")}>
              <Select label={t("Langue de la page", "Page language")} className="w-full sm:w-64" value={language} onValueChange={(value) => setLanguage(String(value) as Locale)} items={languages()} />
              <InputArea label="Description" rows={2} value={description} onChange={(event) => setDescription(event.target.value)} description={t("Utilisée par les moteurs de recherche et les aperçus de lien.", "Used by search engines and link previews.")} />
            </Expandable>
          </div>
        </Card>
        <div className="flex justify-end gap-2">
          <LinkButton href={href("/pages")} variant="secondary">{t("Annuler", "Cancel")}</LinkButton>
          <Button type="submit" variant="primary" disabled={busy}>{t("Créer le brouillon", "Create the draft")}</Button>
        </div>
      </form>
    </Page>
  );
}

/* ----------------------------------------------------------------------- Detail */

const loadContent = async (page: number): Promise<Content> => {
  const [components, groups, monitors, reasons] = await Promise.all([
    get<PageComponent[]>(`/api/v1/pages/${page}/components`),
    get<PageGroup[]>(`/api/v1/pages/${page}/groups`),
    getAll<MonitorSource>("/api/v1/monitors"),
    get<Record<string, string>>(`/api/v1/pages/${page}/components/override-reasons`),
  ]);
  return { components, groups, monitors: monitors.filter((monitor) => monitor.kind !== "domain"), reasons };
};

export function StatusPageDetail({ id }: { id: number }) {
  const page = useResource<StatusPage>(`/api/v1/pages/${id}`);
  const content = useCombined(`twt-status-content-${id}`, () => loadContent(id));
  useCrumb(page.data ? pageName(page.data) : undefined);
  if (page.error instanceof ApiError && page.error.status === 404)
    return <NotFound title={t("Cette page de statut n’existe pas", "This status page does not exist")} back="/pages" label={t("Voir les pages", "See the pages")} />;
  return (
    <Page>
      <Read resource={page} what={t("cette page", "this page")} rows={4}>
        {(data) => <PageView page={data} content={content} reload={page.reload} />}
      </Read>
    </Page>
  );
}

function PageView({ page, content, reload }: { page: StatusPage; content: Resource<Content>; reload: () => void }) {
  const canManage = useCan("manage_pages");
  const { segments } = useRoute();
  const tab = segments[2] ?? "";
  const [dialog, setDialog] = useState<"publish" | "unpublish" | "delete" | null>(null);
  const [typed, setTyped] = useState("");
  const [refusal, setRefusal] = useState<string>();
  const [busy, run] = useAction();
  const published = page.lifecycle === "published";
  const name = pageName(page);
  const address = shownAddress(page.public_url);
  const shown = content.data?.components.filter((component) => component.published).length;
  const close = () => setDialog(null);

  const publish = async () => {
    setRefusal(undefined);
    if (await run(() => post(`/api/v1/pages/${page.id}/publish`), t("Page publiée", "Page published"), (error) => setRefusal(publicationRefusal(error)))) reload();
  };
  const unpublish = async () => {
    setRefusal(undefined);
    if (await run(() => post(`/api/v1/pages/${page.id}/unpublish`), t("Page dépubliée", "Page unpublished"))) reload();
  };
  const erase = async () => {
    if (await run(() => remove(`/api/v1/pages/${page.id}`), t("Page supprimée", "Page deleted"))) go("/pages");
  };

  return (
    <>
      <Header
        title={name}
        badge={<PageBadge published={published} />}
        text={
          published ? (
            <>
              <a className="donnee text-kumo-subtle" href={page.public_url} target="_blank" rel="noopener noreferrer">{address}</a>
              {page.visibility === "unlisted" && t(", non répertoriée", ", unlisted")}
            </>
          ) : (
            t("Personne ne la voit encore.", "Nobody sees it yet.")
          )
        }
        actions={
          <>
            <LinkButton href={href(`/incidents?page=${page.id}`)} variant="ghost">Incidents</LinkButton>
            {published && <LinkButton href={page.public_url} target="_blank" rel="noopener noreferrer" variant="secondary" icon={ArrowSquareOutIcon}>{t("Voir la page", "View the page")}</LinkButton>}
            {canManage && !published && <Button variant="primary" disabled={busy} onClick={() => setDialog("publish")}>{t("Publier", "Publish")}</Button>}
            {canManage && (
              <DropdownMenu>
                <DropdownMenu.Trigger render={<Button data-petit variant="secondary" shape="square" aria-label={t(`Autres actions pour ${name}`, `More actions for ${name}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                <DropdownMenu.Content align="end" className="min-w-52">
                  {published && (
                    <>
                      <DropdownMenu.Item icon={EyeSlashIcon} onClick={() => setDialog("unpublish")}>{t("Dépublier…", "Unpublish…")}</DropdownMenu.Item>
                      <DropdownMenu.Separator />
                    </>
                  )}
                  <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setDialog("delete")}>{t("Supprimer…", "Delete…")}</DropdownMenu.Item>
                </DropdownMenu.Content>
              </DropdownMenu>
            )}
          </>
        }
      />
      {refusal && !published && <div className="mb-6"><Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title={t("La page n’est pas publiée", "The page is not published")} description={refusal} /></div>}
      <div className="mb-6">
        <RouteTabs base={`/pages/${page.id}`} tabs={[{ id: "", title: t("Composants", "Components") }, { id: "appearance", title: t("Apparence", "Appearance") }, { id: "settings", title: t("Réglages", "Settings") }]} />
      </div>
      {tab === "appearance" ? (
        canManage ? <Appearance key={page.id} page={page} reload={reload} /> : <AppearanceDetails page={page} />
      ) : tab === "settings" ? (
        <div className="flex flex-col gap-6">
          {canManage ? <Settings key={page.id} page={page} reload={reload} /> : <SettingsDetails page={page} />}
          <PageAutomation pageId={page.id} />
          <PageSubscribers pageId={page.id} />
          <PageDomains pageId={page.id} published={published} />
        </div>
      ) : (
        <Read resource={content} what={t("les composants", "the components")} rows={4}>
          {(data) => <Components page={page} data={data} reload={content.reload} />}
        </Read>
      )}

      <ConfirmDialog
        open={dialog === "publish"}
        close={close}
        title={t(`Publier « ${name} » ?`, `Publish “${name}”?`)}
        action={t("Publier", "Publish")}
        onConfirm={() => void publish()}
        text={
          shown === 0 ? (
            <>{t("Cette page n’affiche encore aucun composant : elle sera en ligne sans aucun service, à l’adresse ", "This page shows no component yet: it will be online without any service, at ")}<span className="donnee">{address}</span></>
          ) : (
            <>
              {page.visibility === "public" ? t("Tout le monde pourra voir ", "Everyone will be able to see ") : t("Toute personne qui a l’adresse pourra voir ", "Anyone with the address will be able to see ")}
              {shown === undefined ? t("la page", "the page") : count(shown, t("composant", "component"), t("composants", "components"))}
              {t(" sur ", " at ")}
              <span className="donnee">{address}</span>
            </>
          )
        }
      />
      <ConfirmDialog
        open={dialog === "unpublish"}
        close={close}
        title={t(`Dépublier « ${name} » ?`, `Unpublish “${name}”?`)}
        action={t("Dépublier", "Unpublish")}
        onConfirm={() => void unpublish()}
        text={<>{t("Vos visiteurs ne pourront plus ouvrir ", "Your visitors will no longer be able to open ")}<span className="donnee">{address}</span>{t(" ni son fichier JSON. Le contenu est conservé en brouillon.", " or its JSON file. The content is kept as a draft.")}</>}
      />
      <ConfirmDialog
        open={dialog === "delete"}
        close={() => { close(); setTyped(""); }}
        danger
        title={t(`Supprimer « ${name} » ?`, `Delete “${name}”?`)}
        action={t("Supprimer la page", "Delete the page")}
        disabled={busy || typed.trim() !== name}
        onConfirm={() => void erase()}
        text={t("La page, ses groupes, ses composants, ses incidents et ses annonces de maintenance sont effacés, sans retour possible. Les moniteurs restent.", "The page, its groups, components, incidents and maintenance announcements are erased for good. The monitors stay.")}
      >
        <ConfirmInput word={name} value={typed} onChange={setTyped} />
      </ConfirmDialog>
    </>
  );
}

/* ------------------------------------------------------------------- Components */

type Editing =
  | { kind: "component"; component?: PageComponent }
  | { kind: "override"; component: PageComponent }
  | { kind: "group"; group?: PageGroup }
  | { kind: "visibility"; component: PageComponent }
  | { kind: "remove"; component: PageComponent }
  | { kind: "remove-group"; group: PageGroup };

const NO_GROUP = "none";
const SUPPLIER = "supplier";

const fieldsOf = ({ monitor_id, supplier, group_id, name, description, position, published, latency_threshold_ms }: PageComponent): Omit<ComponentFields, "public_response_times"> => ({
  ...(supplier ? { supplier } : monitor_id == null ? {} : { monitor_id }),
  group_id, name, description, position, published, latency_threshold_ms,
});

/** The reorder routes take the whole order: the two items trade places in it. */
const swapped = (items: { id: number }[], a: number, b: number): number[] => items.map(({ id }) => (id === a ? b : id === b ? a : id));

const nextPosition = (items: { position: number }[]): number => items.reduce((next, item) => Math.max(next, item.position + 1), 0);

const confirmPublication = (published: boolean): string =>
  published
    ? t("Confirmez que ce composant doit apparaître lorsque la page est publique.", "Confirm that this component is to appear when the page is public.")
    : t("Confirmez que ce composant doit être masqué sur la page publique.", "Confirm that this component is to be hidden from the public page.");

function Components({ page, data, reload }: { page: StatusPage; data: Content; reload: () => void }) {
  const canManage = useCan("manage_pages");
  const [editing, setEditing] = useState<Editing | null>(null);
  const [busy, run] = useAction();
  const base = `/api/v1/pages/${page.id}`;
  const close = () => setEditing(null);
  const monitors = new Map(data.monitors.map((monitor) => [monitor.id, monitor.name]));
  const monitorName = (component: PageComponent) => component.monitor_id == null ? undefined : monitors.get(component.monitor_id);
  const nameOf = (component: PageComponent) => component.name.trim() || monitorName(component) || t("Composant sans nom", "Unnamed component");
  const groupName = (group: PageGroup) => group.name.trim() || t("Groupe sans nom", "Unnamed group");

  // Read again after a refusal too: the list on screen may be the stale one.
  const write = async (action: () => Promise<unknown>, done?: string) => {
    await run(action, done);
    reload();
  };
  const orderComponents = (a: PageComponent, b: PageComponent | undefined) =>
    b && (() => void write(() => put(`${base}/components/reorder`, { ids: swapped(data.components, a.id, b.id) })));
  const orderGroups = (a: PageGroup, b: PageGroup | undefined) =>
    b && (() => void write(() => put(`${base}/groups/reorder`, { ids: swapped(data.groups, a.id, b.id) })));

  const blocks: { group: PageGroup | null; items: PageComponent[] }[] = [
    { group: null, items: data.components.filter((component) => component.group_id === null) },
    ...data.groups.map((group) => ({ group, items: data.components.filter((component) => component.group_id === group.id) })),
  ].filter((block) => block.group !== null || block.items.length > 0);

  return (
    <div className="flex flex-col gap-6">
      {canManage && (
        <div className="flex flex-wrap items-center gap-2">
          <Button variant={data.components.length === 0 ? "primary" : "secondary"} icon={PlusIcon} onClick={() => setEditing({ kind: "component" })}>{t("Ajouter un composant", "Add a component")}</Button>
          <Button variant="secondary" icon={FolderPlusIcon} onClick={() => setEditing({ kind: "group" })}>{t("Créer un groupe", "Create a group")}</Button>
        </div>
      )}
      {blocks.length === 0 ? (
        <EmptyState icon={<BroadcastIcon size={40} className="text-kumo-subtle" />} title={t("Cette page est vide", "This page is empty")} text={t("Ajoutez un composant pour montrer l’état d’un moniteur ou d’un service de votre fournisseur.", "Add a component to show the status of a monitor or a supplier’s service.")} />
      ) : (
        blocks.map(({ group, items }) => (
          <Card
            key={group?.id ?? "none"}
            title={group ? groupName(group) : t("Sans groupe", "Ungrouped")}
            text={group?.description || undefined}
            bodyClassName="p-0"
            control={
              group && canManage ? (
                <>
                  <Order name={t(`le groupe ${groupName(group)}`, `group ${groupName(group)}`)} disabled={busy} up={orderGroups(group, data.groups[data.groups.indexOf(group) - 1])} down={orderGroups(group, data.groups[data.groups.indexOf(group) + 1])} />
                  <DropdownMenu>
                    <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={t(`Actions pour le groupe ${groupName(group)}`, `Actions for group ${groupName(group)}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                    <DropdownMenu.Content align="end" className="min-w-48">
                      <DropdownMenu.Item icon={PencilSimpleIcon} onClick={() => setEditing({ kind: "group", group })}>{t("Modifier…", "Edit…")}</DropdownMenu.Item>
                      <DropdownMenu.Separator />
                      <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setEditing({ kind: "remove-group", group })}>{t("Supprimer le groupe…", "Delete the group…")}</DropdownMenu.Item>
                    </DropdownMenu.Content>
                  </DropdownMenu>
                </>
              ) : undefined
            }
          >
            {items.length === 0 ? (
              <p className="m-0 px-4 py-5 text-sm text-kumo-subtle">{t("Groupe vide : il n’apparaît pas sur la page.", "Empty group: it does not appear on the page.")}</p>
            ) : (
              <ul className="m-0 list-none p-0">
                {items.map((component, index) => {
                  const label = nameOf(component);
                  const forced = component.operator_override ? componentStatuses()[component.operator_override] : null;
                  const source = monitorName(component);
                  return (
                    <li key={component.id} className="flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-kumo-hairline px-4 py-3 first:border-t-0">
                      <div className="min-w-0 flex-1 basis-44">
                        <div className="flex flex-wrap items-center gap-2 text-base font-medium wrap-anywhere text-kumo-default">
                          {label}
                          {!component.published && <Badge variant="outline">{t("Masqué", "Hidden")}</Badge>}
                          {forced && <Badge variant="outline">{t("État forcé", "Forced state")}</Badge>}
                        </div>
                        {component.supplier ? (
                          <div className="mt-0.5 text-sm wrap-anywhere text-kumo-subtle">{t("Fournisseur", "Supplier")} · {shownAddress(component.supplier.url)}</div>
                        ) : (
                          <div className="mt-0.5 truncate text-sm text-kumo-subtle">
                            {t("Moniteur : ", "Monitor: ")}
                            {source ? <a className="text-kumo-subtle hover:text-kumo-default" href={href(`/monitors/${component.monitor_id}`)}>{source}</a> : t("introuvable", "not found")}
                          </div>
                        )}
                        {forced && data.reasons[component.id] && (
                          <div className="mt-0.5 text-sm break-words text-kumo-subtle">{t("Motif : ", "Reason: ")}{data.reasons[component.id]}</div>
                        )}
                      </div>
                      <span className="max-sm:order-last max-sm:basis-full">
                        {forced ? <StatusBadge tone={forced.tone}>{forced.label}</StatusBadge> : <Badge variant="outline">{t("Automatique", "Automatic")}</Badge>}
                      </span>
                      {canManage && (
                        <span className="flex items-center">
                          <Order name={label} disabled={busy} up={orderComponents(component, items[index - 1])} down={orderComponents(component, items[index + 1])} />
                          <DropdownMenu>
                            <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={t(`Actions pour ${label}`, `Actions for ${label}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                            <DropdownMenu.Content align="end" className="min-w-52">
                              <DropdownMenu.Item icon={PencilSimpleIcon} onClick={() => setEditing({ kind: "component", component })}>{t("Modifier…", "Edit…")}</DropdownMenu.Item>
                              <DropdownMenu.Item icon={HandIcon} onClick={() => setEditing({ kind: "override", component })}>{forced ? t("Changer l’état forcé…", "Change the forced state…") : t("Forcer un état…", "Force a state…")}</DropdownMenu.Item>
                              <DropdownMenu.Item icon={component.published ? EyeSlashIcon : EyeIcon} onClick={() => setEditing({ kind: "visibility", component })}>{component.published ? t("Masquer…", "Hide…") : t("Afficher…", "Show…")}</DropdownMenu.Item>
                              <DropdownMenu.Separator />
                              <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setEditing({ kind: "remove", component })}>{t("Retirer de la page…", "Remove from the page…")}</DropdownMenu.Item>
                            </DropdownMenu.Content>
                          </DropdownMenu>
                        </span>
                      )}
                    </li>
                  );
                })}
              </ul>
            )}
          </Card>
        ))
      )}

      {editing?.kind === "component" && <ComponentDialog page={page} data={data} component={editing.component} close={close} reload={reload} />}
      {editing?.kind === "override" && <OverrideDialog page={page} component={editing.component} name={nameOf(editing.component)} reason={data.reasons[editing.component.id] ?? ""} close={close} reload={reload} />}
      {editing?.kind === "group" && <GroupDialog page={page} groups={data.groups} group={editing.group} close={close} reload={reload} />}
      {editing?.kind === "visibility" && (
        <ConfirmDialog
          open
          close={close}
          title={editing.component.published ? t(`Masquer « ${nameOf(editing.component)} » ?`, `Hide “${nameOf(editing.component)}”?`) : t(`Afficher « ${nameOf(editing.component)} » ?`, `Show “${nameOf(editing.component)}”?`)}
          text={confirmPublication(!editing.component.published)}
          action={editing.component.published ? t("Confirmer le retrait", "Confirm hiding") : t("Confirmer la publication", "Confirm publication")}
          onConfirm={() => {
            const { component } = editing;
            void write(
              // A published component needs a name: an unnamed one takes its monitor's.
              () => put(`${base}/components/${component.id}`, { ...fieldsOf(component), name: component.name || monitorName(component) || "", published: !component.published }),
              component.published ? t("Composant masqué", "Component hidden") : t("Composant affiché", "Component shown"),
            );
          }}
        />
      )}
      {editing?.kind === "remove" && (
        <ConfirmDialog
          open
          close={close}
          danger
          title={t(`Retirer « ${nameOf(editing.component)} » de la page ?`, `Remove “${nameOf(editing.component)}” from the page?`)}
          text={`${page.lifecycle === "published" ? t("Vos visiteurs ne le verront plus. ", "Your visitors will no longer see it. ") : ""}${t("Le moniteur continue de fonctionner.", "The monitor keeps running.")}`}
          action={t("Retirer", "Remove")}
          onConfirm={() => {
            const { component } = editing;
            void write(() => remove(`${base}/components/${component.id}`), t("Composant retiré", "Component removed"));
          }}
        />
      )}
      {editing?.kind === "remove-group" && (
        <ConfirmDialog
          open
          close={close}
          danger
          title={t(`Supprimer le groupe « ${groupName(editing.group)} » ?`, `Delete the group “${groupName(editing.group)}”?`)}
          text={t("Ses composants restent sur la page, dans « Sans groupe ».", "Its components stay on the page, under “Ungrouped”.")}
          action={t("Supprimer le groupe", "Delete the group")}
          onConfirm={() => {
            const { group } = editing;
            void write(() => remove(`${base}/groups/${group.id}`), t("Groupe supprimé", "Group deleted"));
          }}
        />
      )}
    </div>
  );
}

function Order({ name, up, down, disabled }: { name: string; up: (() => void) | undefined; down: (() => void) | undefined; disabled: boolean }) {
  return (
    <span className="flex">
      <Button variant="ghost" size="sm" shape="square" icon={ArrowUpIcon} aria-label={t(`Monter ${name}`, `Move ${name} up`)} disabled={disabled || !up} onClick={up} />
      <Button variant="ghost" size="sm" shape="square" icon={ArrowDownIcon} aria-label={t(`Descendre ${name}`, `Move ${name} down`)} disabled={disabled || !down} onClick={down} />
    </span>
  );
}

function componentErrors(error: unknown): Record<string, string> {
  const errors = fieldErrors(error);
  if (!(error instanceof ApiError)) return errors;
  const address = error.fields.find(({ field }) => field === "supplier.url");
  if (address) errors[address.field] = address.code === "unavailable"
    ? t("Impossible de lire la page du fournisseur.", "The supplier page could not be read.")
    : t("Saisissez l’adresse HTTPS de la page du fournisseur.", "Enter the HTTPS address of the supplier page.");
  if (errors["supplier.component_id"]) errors["supplier.component_id"] = t("Le service est introuvable. Relisez la page et choisissez un service.", "The service could not be found. Read the page again and choose a service.");
  return errors;
}

function ComponentDialog({ page, data, component, close, reload }: { page: StatusPage; data: Content; component: PageComponent | undefined; close: () => void; reload: () => void }) {
  const [busy, run] = useAction();
  const [sourceId, setSourceId] = useState(component?.supplier ? SUPPLIER : String(component?.monitor_id ?? ""));
  const [supplierUrl, setSupplierUrl] = useState(component?.supplier?.url ?? "");
  const [supplierService, setSupplierService] = useState(component?.supplier?.component_id ?? "");
  const [preview, setPreview] = useState<SupplierPreview>();
  const [name, setName] = useState(component?.name ?? "");
  const [group, setGroup] = useState(component?.group_id ? String(component.group_id) : NO_GROUP);
  const [published, setPublished] = useState(component?.published ?? true);
  const [publicResponseTimes, setPublicResponseTimes] = useState(component?.public_response_times ?? false);
  const [description, setDescription] = useState(component?.description ?? "");
  const [latency, setLatency] = useState(component?.latency_threshold_ms ? String(component.latency_threshold_ms) : "");
  const [tried, setTried] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});

  const isSupplier = sourceId === SUPPLIER;
  const source = data.monitors.find((candidate) => String(candidate.id) === sourceId);
  const storedSupplier = component?.supplier?.url === supplierUrl ? component?.supplier : undefined;
  const supplierServices = preview?.components ?? [];
  const selectedService = supplierServices.find(({ id }) => id === supplierService);
  const supplier = supplierService && (selectedService || supplierService === storedSupplier?.component_id)
    ? { url: supplierUrl, component_id: supplierService }
    : undefined;
  const defaultName = isSupplier ? selectedService?.name : source?.name;
  const canChart = source !== undefined && source.kind !== "group";
  const latencyWrong = !isSupplier && latency !== "" && !(/^[1-9]\d*$/.test(latency) && Number(latency) <= 4294967295);
  const changesVisibility = published !== (component?.published ?? false);
  const used = new Set(data.components.filter((other) => other.id !== component?.id).map((other) => other.monitor_id));
  const choices = data.monitors.map((candidate) => ({
    value: String(candidate.id),
    label: `${candidate.name}${candidate.kind === "group" ? t(" · groupe de moniteurs", " · monitor group") : ""}${used.has(candidate.id) ? t(" · déjà sur la page", " · already on the page") : ""}`,
  }));
  choices.push({ value: SUPPLIER, label: t("Page d’un fournisseur", "Supplier status page") });
  const supplierChoices = supplierServices.map(({ id, name }) => ({ value: id, label: name }));
  if (storedSupplier && !supplierChoices.some(({ value }) => value === storedSupplier.component_id)) {
    supplierChoices.unshift({ value: storedSupplier.component_id, label: preview ? t("Service actuel introuvable", "Current service not found") : t("Service actuellement suivi", "Current service") });
  }

  const readSupplier = async () => {
    if (busy) return;
    setErrors({});
    await run(async () => {
      const result = await post<SupplierPreview>(`/api/v1/pages/${page.id}/supplier-preview`, { url: supplierUrl });
      setSupplierUrl(result.url);
      setPreview(result);
    }, undefined, (error) => {
      setPreview(undefined);
      setErrors(componentErrors(error));
    });
  };

  const submit = async () => {
    setTried(true);
    setErrors({});
    const selection = isSupplier ? supplier && { supplier } : source && { monitor_id: source.id };
    if (!selection || latencyWrong) return false;
    if (changesVisibility && !confirming) {
      setConfirming(true);
      return false;
    }
    const fields: ComponentFields = {
      ...selection,
      group_id: group === NO_GROUP ? null : Number(group),
      name: name.trim() || defaultName || "",
      description,
      position: component?.position ?? nextPosition(data.components),
      published,
      latency_threshold_ms: !isSupplier && latency ? Number(latency) : null,
      public_response_times: canChart && publicResponseTimes,
    };
    const base = `/api/v1/pages/${page.id}/components`;
    const done = await run(
      () => (component ? put(`${base}/${component.id}`, fields) : post(base, fields)),
      component ? t("Composant enregistré", "Component saved") : t("Composant ajouté", "Component added"),
      (error) => setErrors(componentErrors(error)),
    );
    if (done) reload();
    return done;
  };

  const action = confirming && changesVisibility
    ? published ? t("Confirmer la publication", "Confirm publication") : t("Confirmer le retrait", "Confirm hiding")
    : component ? t("Enregistrer", "Save") : t("Ajouter", "Add");
  const sourceError = errors["monitor_id"] ?? (tried && !isSupplier && !source ? t("Choisissez la source de l’état.", "Choose a source for the status.") : undefined);
  const supplierUrlError = errors["supplier.url"] ?? (tried && !supplierUrl.trim() ? t("Saisissez l’adresse de la page du fournisseur.", "Enter the address of the supplier page.") : undefined);
  const supplierServiceError = errors["supplier.component_id"] ?? (tried && !supplier ? t("Choisissez le service à suivre.", "Choose the service to follow.") : undefined);

  return (
    <FormDialog open close={close} title={component ? t(`Modifier « ${component.name || defaultName || ""} »`, `Edit “${component.name || defaultName || ""}”`) : t("Ajouter un composant", "Add a component")} action={action} busy={busy} submit={submit}>
      <Select
        label={t("Source de l’état", "Status source")}
        className="w-full"
        placeholder={t("Choisir une source", "Choose a source")}
        value={sourceId || null}
        disabled={busy}
        onValueChange={(value) => {
          const selected = String(value ?? "");
          if (selected !== sourceId) setPublicResponseTimes(false);
          setSourceId(selected);
          setConfirming(false);
          setTried(false);
          setErrors({});
        }}
        items={choices}
        error={sourceError}
      />
      {!isSupplier && data.monitors.length === 0 && (
        <p className="m-0 text-sm text-kumo-subtle"><a className="text-kumo-link" href={href("/monitors/new")}>{t("Créer un moniteur", "Create a monitor")}</a></p>
      )}
      {isSupplier && (
        <>
          <div className="flex min-w-0 flex-col gap-2">
            <Input
              label={t("Adresse de la page du fournisseur", "Supplier status page address")}
              type="url"
              placeholder="https://status.example.com"
              autoComplete="off"
              spellCheck={false}
              readOnly={busy}
              value={supplierUrl}
              onChange={(event) => {
                setSupplierUrl(event.target.value);
                setSupplierService("");
                setPreview(undefined);
                setErrors({});
                setConfirming(false);
              }}
              {...fieldError(supplierUrlError)}
            />
            <Button type="button" variant="secondary" className="self-start" disabled={!supplierUrl.trim()} aria-disabled={busy} onClick={() => void readSupplier()}>{t("Lire la page", "Read page")}</Button>
            <div className="w-full text-sm wrap-anywhere text-kumo-subtle empty:sr-only" role="status">
              {preview && <>{preview.name} · {t("Lu le", "Read on")} <time dateTime={new Date(preview.read_at * 1000).toISOString()}>{dateTime(preview.read_at)}</time></>}
            </div>
          </div>
          {supplierChoices.length > 0 ? (
            <Select
              label={t("Service du fournisseur", "Supplier service")}
              className="w-full"
              placeholder={t("Choisir un service", "Choose a service")}
              value={supplier ? supplierService : null}
              disabled={busy}
              onValueChange={(value) => {
                setSupplierService(String(value ?? ""));
                setConfirming(false);
              }}
              items={supplierChoices}
              error={supplierServiceError}
            >
              {supplierChoices.map(({ value, label }) => <Select.Option key={value} value={value}><span className="wrap-anywhere">{label}</span></Select.Option>)}
            </Select>
          ) : !supplierUrlError && (preview || tried) && (
            <p className="m-0 text-sm text-kumo-subtle" role="status">{preview ? t("Aucun service trouvé sur cette page.", "No services found on this page.") : t("Lisez la page pour choisir un service.", "Read the page to choose a service.")}</p>
          )}
        </>
      )}
      <Input label={t("Nom affiché", "Shown name")} placeholder={defaultName ?? t("Paiement", "Payments")} value={name} onChange={(event) => setName(event.target.value)} description={t("Le nom que vos visiteurs connaissent.", "The name your visitors know.")} {...fieldError(errors["component.name"] && t("1 à 200 octets.", "1 to 200 bytes."))} />
      {data.groups.length > 0 && (
        <Select
          label={t("Groupe", "Group")}
          className="w-full"
          value={group}
          onValueChange={(value) => setGroup(String(value))}
          items={[{ value: NO_GROUP, label: t("Sans groupe", "Ungrouped") }, ...data.groups.map((entry) => ({ value: String(entry.id), label: entry.name || t("Groupe sans nom", "Unnamed group") }))]}
          {...(errors["group.name"] ? { error: t("Nommez le groupe avant d’y publier un composant.", "Name the group before publishing a component in it.") } : {})}
        />
      )}
      <Checkbox
        label={page.lifecycle === "published" ? t("Afficher tout de suite sur la page publique", "Show on the public page right away") : t("Afficher sur la page une fois publiée", "Show on the page once published")}
        checked={published}
        onCheckedChange={(value) => { setPublished(Boolean(value)); setConfirming(false); }}
      />
      {canChart && (
        <div className="flex flex-col gap-1">
          <Checkbox
            label={t("Publier les temps de réponse", "Publish response times")}
            checked={publicResponseTimes}
            onCheckedChange={(value) => setPublicResponseTimes(Boolean(value))}
            variant={errors["public_response_times"] ? "error" : "default"}
            aria-describedby={errors["public_response_times"] ? "response-times-warning response-times-error" : "response-times-warning"}
          />
          <p id="response-times-warning" className="m-0 text-sm text-kumo-subtle">{t("Les temps de réponse peuvent révéler comment votre système est conçu.", "Response times can reveal how your system is built.")}</p>
          {errors["public_response_times"] && <p id="response-times-error" className="m-0 text-sm text-kumo-danger">{errors["public_response_times"]}</p>}
        </div>
      )}
      <Expandable title={isSupplier ? "Description" : t("Description et lenteur", "Description and slowness")} open={Boolean(component?.description || component?.latency_threshold_ms)}>
        <Input label="Description" value={description} onChange={(event) => setDescription(event.target.value)} description={t("Une phrase, visible sur la page publique.", "One sentence, visible on the public page.")} />
        {!isSupplier && <Input
          label={t("Performances dégradées au-delà de (ms)", "Degraded performance above (ms)")}
          inputMode="numeric"
          placeholder="800"
          value={latency}
          onChange={(event) => setLatency(event.target.value)}
          {...(latencyWrong || errors["latency_threshold_ms"]
            ? fieldError(t("Un nombre entier de millisecondes, supérieur à zéro.", "A whole number of milliseconds, above zero."))
            : { description: t("Laissez vide pour ne pas tenir compte du temps de réponse.", "Leave empty to ignore the response time.") })}
        />}
      </Expandable>
      {confirming && changesVisibility && <Banner variant="alert" size="sm" icon={<WarningIcon size={16} weight="fill" />} description={confirmPublication(published)} />}
    </FormDialog>
  );
}

const AUTOMATIC = "auto";

function OverrideDialog({ page, component, name, reason, close, reload }: { page: StatusPage; component: PageComponent; name: string; reason: string; close: () => void; reload: () => void }) {
  const [busy, run] = useAction();
  const current: string = component.operator_override ?? AUTOMATIC;
  const [status, setStatus] = useState(current);
  const [note, setNote] = useState(reason);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const statuses = componentStatuses();

  const submit = async () => {
    setErrors({});
    // Each write replaces the note: it goes with the state, and leaves with it.
    const kept = status === AUTOMATIC ? "" : note.trim();
    if (status === current && kept === reason) return true;
    const done = await run(
      () => put(`/api/v1/pages/${page.id}/components/overrides`, { overrides: [{ component_id: component.id, status: status === AUTOMATIC ? null : status, ...(kept ? { reason: kept } : {}) }] }),
      status === AUTOMATIC ? t("Forçage retiré", "Forced state removed") : t("État forcé enregistré", "Forced state saved"),
      (error) => setErrors(fieldErrors(error)),
    );
    if (done) reload();
    return done;
  };

  return (
    <FormDialog
      open
      close={close}
      title={t(`État de « ${name} »`, `State of “${name}”`)}
      text={t("L’état choisi reste affiché jusqu’à votre retour au mode automatique. Un incident publié peut encore déterminer l’état.", "The chosen state stays on the page until you return to automatic. A published incident can still set the state.")}
      action={t("Appliquer", "Apply")}
      busy={busy}
      submit={submit}
    >
      <Radio.Group legend={t("État affiché", "Shown state")} value={status} onValueChange={(value) => setStatus(String(value))}>
        <Radio.Item value={AUTOMATIC} label={component.supplier ? t("Automatique, d’après le fournisseur", "Automatic, from the supplier") : t("Automatique, d’après le moniteur", "Automatic, from the monitor")} />
        {(Object.keys(statuses) as ComponentStatus[]).map((value) => <Radio.Item key={value} value={value} label={statuses[value].label} />)}
      </Radio.Group>
      {status !== AUTOMATIC && (
        <Input label={t("Motif", "Reason")} required={false} maxLength={240} value={note} onChange={(event) => setNote(event.target.value)} description={t("Pour votre équipe. Il n’est pas montré aux visiteurs.", "For your team. Visitors do not see it.")} {...fieldError(errors["reason"])} />
      )}
    </FormDialog>
  );
}

function GroupDialog({ page, groups, group, close, reload }: { page: StatusPage; groups: PageGroup[]; group: PageGroup | undefined; close: () => void; reload: () => void }) {
  const [busy, run] = useAction();
  const [name, setName] = useState(group?.name ?? "");
  const [description, setDescription] = useState(group?.description ?? "");
  const [tried, setTried] = useState(false);

  const submit = async () => {
    setTried(true);
    if (!name.trim()) return false;
    const base = `/api/v1/pages/${page.id}/groups`;
    const fields = { name: name.trim(), description, position: group?.position ?? nextPosition(groups) };
    const done = await run(() => (group ? put(`${base}/${group.id}`, fields) : post(base, fields)), group ? t("Groupe enregistré", "Group saved") : t("Groupe créé", "Group created"));
    if (done) reload();
    return done;
  };

  return (
    <FormDialog
      open
      close={close}
      title={group ? t(`Modifier « ${group.name} »`, `Edit “${group.name}”`) : t("Créer un groupe", "Create a group")}
      text={t("Un groupe rassemble des composants sous un titre que l’on peut replier.", "A group gathers components under a heading that can be folded.")}
      action={group ? t("Enregistrer", "Save") : t("Créer", "Create")}
      busy={busy}
      submit={submit}
    >
      <Input label={t("Nom du groupe", "Group name")} value={name} onChange={(event) => setName(event.target.value)} {...fieldError(tried && !name.trim() && t("Donnez un nom au groupe.", "Give the group a name."))} />
      <Input label="Description" required={false} value={description} onChange={(event) => setDescription(event.target.value)} />
    </FormDialog>
  );
}

/* ------------------------------------------------------------------- Appearance */

interface AppearanceFields {
  accent: string;
  links: FooterLink[];
  bar_style: BarStyle;
  layout: PageLayout;
  theme: PageTheme;
}

const appearanceOf = (page: StatusPage): AppearanceFields => ({
  accent: page.accent_color ?? "",
  links: page.footer_links.map(({ label, url }) => ({ label, url })),
  bar_style: page.bar_style,
  layout: page.layout,
  theme: page.theme,
});

/** Where the links of the public page keep the accent as it is: the same rule as `web/public-status/src/accent.ts`. */
function readableAccent(color: string): { light: boolean; dark: boolean } {
  const luminance = (value: string) => {
    const [r = 0, g = 0, b = 0] = (value.slice(1).match(/../g) ?? []).map((pair) => {
      const channel = parseInt(pair, 16) / 255;
      return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const accent = luminance(color);
  const readable = (background: string) => {
    const base = luminance(background);
    return (Math.max(base, accent) + 0.05) / (Math.min(base, accent) + 0.05) >= 4.5;
  };
  return { light: readable("#f0f0f0"), dark: readable("#2a2a2a") };
}

function Readability({ color }: { color: string }) {
  const { light, dark } = readableAccent(color);
  return (
    <span className="flex gap-1.5">
      <CheckCircleIcon size={16} className="mt-0.5 shrink-0" />
      {light && dark
        ? t("Lisible en thème clair et en thème sombre.", "Readable in the light and dark themes.")
        : light
          ? t("Les boutons gardent cette couleur. En thème sombre, les liens prennent une teinte plus claire pour rester lisibles.", "Buttons keep this colour. In the dark theme, links take a lighter shade to stay readable.")
          : dark
            ? t("Les boutons gardent cette couleur. En thème clair, les liens prennent une teinte plus foncée pour rester lisibles.", "Buttons keep this colour. In the light theme, links take a darker shade to stay readable.")
            : t("Les boutons gardent cette couleur. Les liens prennent une teinte plus foncée en thème clair et plus claire en thème sombre, pour rester lisibles.", "Buttons keep this colour. Links take a darker shade in the light theme and a lighter one in the dark theme, to stay readable.")}
    </span>
  );
}

const linkProblem = (link: FooterLink): string | undefined => {
  if (!link.label.trim() && !link.url.trim()) return undefined;
  if (!link.label.trim()) return t("Donnez un nom à ce lien.", "Give this link a name.");
  if (!validLink(link.url.trim())) return t("L’adresse commence par https:// ou http://, sans identifiants.", "The address starts with https:// or http://, without credentials.");
  return undefined;
};

function Appearance({ page, reload }: { page: StatusPage; reload: () => void }) {
  const [busy, run] = useAction();
  const [form, setForm] = useState(() => appearanceOf(page));
  const [tried, setTried] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const changed = JSON.stringify(form) !== JSON.stringify(appearanceOf(page));
  const valid = form.accent === "" || /^#[a-f0-9]{6}$/i.test(form.accent);
  const update = (changes: Partial<AppearanceFields>) => setForm({ ...form, ...changes });
  const updateLink = (index: number, changes: Partial<FooterLink>) => update({ links: form.links.map((link, i) => (i === index ? { ...link, ...changes } : link)) });

  const save = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setErrors({});
    if (!valid || form.links.some(linkProblem)) return;
    const links = form.links.filter((link) => link.label.trim() || link.url.trim()).map((link) => ({ label: link.label.trim(), url: link.url.trim() }));
    const done = await run(
      () => savePage(page.id, { accent_color: form.accent || null, footer_links: links, bar_style: form.bar_style, layout: form.layout, theme: form.theme }),
      t("Apparence enregistrée", "Appearance saved"),
      (error) => setErrors(fieldErrors(error)),
    );
    if (!done) return;
    setForm({ ...form, links });
    setTried(false);
    reload();
  };

  return (
    <div className="flex max-w-[760px] flex-col gap-6">
      <form noValidate onSubmit={(event) => void save(event)} className="flex flex-col gap-6">
        <Card title={t("Affichage", "Display")} bodyClassName="p-5">
          <div className="flex flex-col gap-4">
            <Select label={t("Mise en page", "Layout")} className="w-full" value={form.layout} onValueChange={(value) => update({ layout: String(value) as PageLayout })} items={layouts()} />
            <Select label={t("Bâtons de disponibilité", "Availability bars")} className="w-full" value={form.bar_style} onValueChange={(value) => update({ bar_style: String(value) as BarStyle })} items={barStyles()} />
            <Select label={t("Thème", "Theme")} className="w-full" value={form.theme} onValueChange={(value) => update({ theme: String(value) as PageTheme })} items={themes()} />
          </div>
        </Card>
        <Card title={t("Couleur d’accent", "Accent colour")} bodyClassName="p-5">
          <div className="flex items-end gap-3">
            <label className="relative size-9 shrink-0 cursor-pointer overflow-hidden rounded-lg ring ring-kumo-line focus-within:ring-2 focus-within:ring-kumo-brand">
              <span className="sr-only">{t("Choisir la couleur", "Pick the colour")}</span>
              <input type="color" value={valid && form.accent ? form.accent.toLowerCase() : "#1c1c1c"} onChange={(event) => update({ accent: event.target.value })} className="absolute -inset-2 size-14 cursor-pointer border-0 p-0" />
            </label>
            <div className="min-w-0 flex-1">
              <Input label={t("Code de la couleur", "Colour code")} className="font-mono" placeholder="#28664d" value={form.accent} onChange={(event) => update({ accent: event.target.value.trim() })} aria-invalid={!valid || Boolean(errors["accent_color"]) || undefined} />
            </div>
            {form.accent && <Button type="button" variant="ghost" onClick={() => update({ accent: "" })}>{t("Rétablir", "Reset")}</Button>}
          </div>
          <div className="mt-3 text-sm text-pretty text-kumo-subtle" role="status">
            {!valid || errors["accent_color"] ? (
              <span className="text-kumo-danger">{t("Écrivez un code comme #28664d.", "Write a code like #28664d.")}</span>
            ) : form.accent === "" ? (
              t("Aucune : la page est en noir et blanc. Une couleur sert aux boutons et aux liens.", "None: the page is black and white. A colour is used for buttons and links.")
            ) : (
              <Readability color={form.accent} />
            )}
          </div>
        </Card>
        <Card
          title={t("Liens de bas de page", "Footer links")}
          bodyClassName={form.links.length ? "p-5" : "p-4"}
          control={<Button type="button" size="sm" variant="secondary" icon={PlusIcon} onClick={() => update({ links: [...form.links, { label: "", url: "" }] })}>{t("Ajouter", "Add")}</Button>}
        >
          {errors["footer_links"] && <p role="alert" className="mt-0 mb-3 text-sm text-kumo-danger">{t("Donnez à chaque lien un nom et une adresse HTTP ou HTTPS sans identifiants.", "Give every link a name and an HTTP or HTTPS address without credentials.")}</p>}
          {form.links.length === 0 ? (
            <p className="m-0 text-sm text-kumo-subtle">{t("Aucun lien. Ajoutez par exemple votre site ou une page de contact.", "No link. Add your website or a contact page, for example.")}</p>
          ) : (
            <ul className="m-0 flex list-none flex-col gap-4 p-0">
              {form.links.map((link, index) => (
                <li key={index} className="flex items-start gap-2">
                  <div className="flex min-w-0 flex-1 flex-col gap-2">
                    <Input aria-label={t(`Nom du lien ${index + 1}`, `Name of link ${index + 1}`)} placeholder="Contact" value={link.label} onChange={(event) => updateLink(index, { label: event.target.value })} />
                    <Input aria-label={t(`Adresse du lien ${index + 1}`, `Address of link ${index + 1}`)} placeholder="https://www.example.com/contact" className="font-mono" value={link.url} onChange={(event) => updateLink(index, { url: event.target.value })} {...fieldError(tried ? linkProblem(link) : undefined)} />
                  </div>
                  <Button type="button" variant="ghost" shape="square" icon={XIcon} aria-label={t(`Retirer le lien ${link.label || index + 1}`, `Remove link ${link.label || index + 1}`)} onClick={() => update({ links: form.links.filter((_, i) => i !== index) })} />
                </li>
              ))}
            </ul>
          )}
        </Card>
        <div className="flex flex-wrap items-center justify-end gap-2">
          {changed && <Button type="button" variant="secondary" onClick={() => { setTried(false); setErrors({}); setForm(appearanceOf(page)); }}>{t("Annuler", "Cancel")}</Button>}
          <Button type="submit" variant="primary" disabled={!changed || busy}>{t("Enregistrer", "Save")}</Button>
        </div>
      </form>
      <Images pageId={page.id} reload={reload} />
    </div>
  );
}

type ImageKind = "logo" | "favicon";

/** The same limits as the server, so that a file too large is not sent at all. */
const IMAGE_KIB: Record<ImageKind, number> = { logo: 512, favicon: 128 };

const imageProblem = (code: string, kind: ImageKind): string =>
  code === "too_large"
    ? t(`Ce fichier dépasse ${IMAGE_KIB[kind]} Kio.`, `This file is larger than ${IMAGE_KIB[kind]} KiB.`)
    : code === "image_dimensions"
      ? t("Cette image dépasse 2048 × 2048 pixels.", "This image is larger than 2048 × 2048 pixels.")
      : t("Choisissez une image PNG, JPEG ou WebP.", "Choose a PNG, JPEG or WebP image.");

function Images({ pageId, reload }: { pageId: number; reload: () => void }) {
  const images = useResource<Record<ImageKind, string | null>>(`/api/v1/pages/${pageId}/branding`);
  const changed = () => {
    images.reload();
    // An uploaded image replaces the address the page may have held.
    reload();
  };
  return (
    <Card title="Images" bodyClassName="p-0">
      <Read resource={images} what={t("les images", "the images")} rows={2}>
        {(data) => (
          <>
            <ImageRow pageId={pageId} kind="logo" src={data.logo} title="Logo" help={t("PNG, JPEG ou WebP, 512 Kio et 2048 × 2048 px au plus.", "PNG, JPEG or WebP, 512 KiB and 2048 × 2048 px at most.")} done={changed} />
            <ImageRow pageId={pageId} kind="favicon" src={data.favicon} title={t("Icône d’onglet", "Tab icon")} help={t("PNG, JPEG ou WebP, 128 Kio au plus.", "PNG, JPEG or WebP, 128 KiB at most.")} done={changed} />
          </>
        )}
      </Read>
    </Card>
  );
}

function ImageRow({ pageId, kind, src, title, help, done }: { pageId: number; kind: ImageKind; src: string | null; title: string; help: string; done: () => void }) {
  const [busy, run] = useAction();
  const [problem, setProblem] = useState<string>();
  const input = useRef<HTMLInputElement>(null);
  const path = `/api/v1/pages/${pageId}/branding/${kind}`;

  const send = async (file: File) => {
    setProblem(undefined);
    if (file.size > IMAGE_KIB[kind] * 1024) {
      setProblem(imageProblem("too_large", kind));
      return;
    }
    const refused = (error: unknown) => {
      const code = error instanceof ApiError ? error.fields[0]?.code : undefined;
      if (code) setProblem(imageProblem(code, kind));
    };
    if (await run(() => put(path, file), t("Image enregistrée", "Image saved"), refused)) done();
  };
  const erase = async () => {
    setProblem(undefined);
    if (await run(() => remove(path), t("Image retirée", "Image removed"))) done();
  };

  return (
    <Row
      title={title}
      text={<>{help}{problem && <span role="alert" className="mt-1 block text-kumo-danger">{problem}</span>}</>}
      icon={
        <span className="flex size-11 shrink-0 items-center justify-center overflow-hidden rounded-lg bg-kumo-canvas ring ring-kumo-line">
          {src ? <img src={src} alt="" className="max-h-full max-w-full" /> : <ImageIcon size={20} className="text-kumo-subtle" />}
        </span>
      }
    >
      <input
        ref={input}
        type="file"
        accept="image/png,image/jpeg,image/webp"
        className="sr-only"
        tabIndex={-1}
        aria-hidden="true"
        onChange={(event) => {
          const file = event.target.files?.[0];
          // The same file can be chosen again after a refusal.
          event.target.value = "";
          if (file) void send(file);
        }}
      />
      <Button size="sm" variant="secondary" disabled={busy} aria-label={src ? t(`Remplacer : ${title}`, `Replace: ${title}`) : t(`Choisir un fichier : ${title}`, `Choose a file: ${title}`)} onClick={() => input.current?.click()}>
        {src ? t("Remplacer", "Replace") : t("Choisir un fichier", "Choose a file")}
      </Button>
      {src && <Button size="sm" variant="ghost" disabled={busy} aria-label={t(`Retirer : ${title}`, `Remove: ${title}`)} onClick={() => void erase()}>{t("Retirer", "Remove")}</Button>}
    </Row>
  );
}

function AppearanceDetails({ page }: { page: StatusPage }) {
  return (
    <Card title={t("Apparence", "Appearance")} bodyClassName="p-5" className="max-w-[760px]">
      <DetailList
        rows={[
          { label: t("Mise en page", "Layout"), value: layouts()[page.layout] },
          { label: t("Bâtons de disponibilité", "Availability bars"), value: barStyles()[page.bar_style] },
          { label: t("Thème", "Theme"), value: themes()[page.theme] },
          { label: t("Couleur d’accent", "Accent colour"), value: page.accent_color ?? t("Noir et blanc", "Black and white") },
          {
            label: t("Liens de bas de page", "Footer links"),
            value: page.footer_links.length === 0 ? t("Aucun", "None") : (
              <ul className="m-0 list-none p-0">
                {page.footer_links.map((link, index) => <li key={index}><a className="text-kumo-link" href={link.url} target="_blank" rel="noopener noreferrer">{link.label}</a></li>)}
              </ul>
            ),
          },
        ]}
      />
    </Card>
  );
}

/* --------------------------------------------------------------------- Settings */

function Settings({ page, reload }: { page: StatusPage; reload: () => void }) {
  const [busy, run] = useAction();
  const [form, setForm] = useState(() => settingsOf(page));
  const [tried, setTried] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const changed = JSON.stringify(form) !== JSON.stringify(settingsOf(page));
  const update = (changes: Partial<typeof form>) => setForm({ ...form, ...changes });

  const save = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setErrors({});
    if (!form.title.trim() || !SLUG.test(form.slug)) return;
    const next = { ...form, title: form.title.trim() };
    const done = await run(() => savePage(page.id, next), t("Réglages enregistrés", "Settings saved"), (error) => setErrors(pageErrors(error)));
    if (!done) return;
    setForm(next);
    setTried(false);
    reload();
  };

  return (
    <form noValidate className="flex max-w-[760px] flex-col gap-6" onSubmit={(event) => void save(event)}>
      <Card title="Page" bodyClassName="p-5">
        <div className="flex flex-col gap-5">
          <Input label={t("Titre", "Title")} value={form.title} onChange={(event) => update({ title: event.target.value })} {...fieldError(tried && !form.title.trim() ? t("Donnez un titre à la page.", "Give the page a title.") : errors["title"])} />
          <Input
            label={t("Adresse", "Address")}
            className="font-mono"
            value={form.slug}
            onChange={(event) => update({ slug: event.target.value.toLowerCase() })}
            description={<span className="donnee">{addressFor(form.slug, page.public_url)}</span>}
            {...fieldError(errors["slug"] ?? (tried && !SLUG.test(form.slug) ? slugMessage() : undefined))}
          />
          {page.lifecycle === "published" && form.slug !== page.slug && <Banner variant="alert" size="sm" icon={<WarningIcon size={16} weight="fill" />} description={t("L’ancienne adresse ne fonctionnera plus. Ce changement efface les abonnements aux notifications du navigateur. Les visiteurs devront se réabonner.", "The old address will stop working. This change deletes browser notification subscriptions. Visitors will need to subscribe again.")} />}
          <InputArea label="Description" rows={2} required={false} value={form.description} onChange={(event) => update({ description: event.target.value })} />
          <Select label={t("Langue", "Language")} className="w-full sm:w-64" value={form.locale} onValueChange={(value) => update({ locale: String(value) as Locale })} items={languages()} />
          <Radio.Group legend={t("Qui peut la trouver une fois publiée ?", "Who can find it once published?")} value={form.visibility} onValueChange={(value) => update({ visibility: String(value) as Visibility })}>
            <Radio.Item value="public" label={t("Tout le monde", "Everyone")} />
            <Radio.Item value="unlisted" label={t("Seulement ceux qui ont l’adresse (non répertoriée)", "Only those who have the address (unlisted)")} />
          </Radio.Group>
          <Switch label={t("Afficher la mention TWT Cloud", "Show the TWT Cloud mention")} checked={form.powered_by} onCheckedChange={(value) => update({ powered_by: Boolean(value) })} />
          <Switch label={t("Afficher le bouton GitHub", "Show the GitHub button")} checked={form.github_link} onCheckedChange={(value) => update({ github_link: Boolean(value) })} />
        </div>
      </Card>
      <div className="flex justify-end"><Button type="submit" variant="primary" disabled={!changed || busy}>{t("Enregistrer", "Save")}</Button></div>
    </form>
  );
}

function SettingsDetails({ page }: { page: StatusPage }) {
  return (
    <Card title={t("Réglages de la page", "Page settings")} bodyClassName="p-5" className="max-w-[760px]">
      <DetailList
        rows={[
          {
            label: t("Adresse publique", "Public address"),
            value: page.lifecycle === "published"
              ? <a className="text-kumo-link" href={page.public_url} target="_blank" rel="noopener noreferrer">{shownAddress(page.public_url)}</a>
              : <>{shownAddress(page.public_url)} · {t("disponible à la publication", "available once published")}</>,
          },
          { label: t("Titre", "Title"), value: page.title || t("Absent", "Missing") },
          { label: t("Visibilité", "Visibility"), value: visibilityLabel(page.visibility) },
          { label: t("Langue", "Language"), value: languages()[page.locale] },
          { label: "Description", value: page.description || t("Aucune", "None") },
          { label: t("Mention TWT Cloud", "TWT Cloud mention"), value: page.powered_by ? t("Affichée", "Shown") : t("Masquée", "Hidden") },
          { label: t("Bouton GitHub", "GitHub button"), value: page.github_link ? t("Affiché", "Shown") : t("Masqué", "Hidden") },
        ]}
      />
    </Card>
  );
}
