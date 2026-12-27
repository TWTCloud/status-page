/** Collectors, the machines that run the checks: the organisation's, or the platform's shared ones. */
import { Banner, Button, DropdownMenu, Input, LinkButton } from "@cloudflare/kumo";
import { ArrowsClockwiseIcon, DotsThreeIcon, HardDrivesIcon, PlusIcon, ProhibitIcon, TrashIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { ApiError, post, remove } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useResource } from "../data.ts";
import { fieldErrors } from "../errors.ts";
import { ago, count, number, since } from "../format.ts";
import { t } from "../i18n.ts";
import { go, href } from "../route.ts";
import { useCan, useSession } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ClassicLink, ConfirmDialog, CopyValue, DetailList, EmptyState, fieldError, Header, IconFrame, MonitorBadge, NoAccess, NotFound, Page, Read, StatusBadge, type MonitorStatus, type Tone } from "../ui.tsx";

type CollectorState = "available" | "waiting" | "online" | "offline" | "suspended";

/** An organisation is told nothing of how a shared collector is doing: no name, state nor contact. */
interface Collector {
  id: number;
  kind: "local" | "shared" | "private";
  name?: string;
  region?: string | null;
  state?: CollectorState;
  assignment_count: number;
  last_contact_at?: number | null;
  binary_version?: string | null;
  queue?: { pending: number } | null;
}

interface CollectorWithAssignments extends Collector {
  assignments?: { id: number; name: string; active: boolean; last_status: Exclude<MonitorStatus, "paused" | "unknown"> | null }[];
  paired?: boolean;
}

const addresses = (shared: boolean, slug: string | undefined) => ({
  api: shared ? "/api/v1/platform/collectors" : "/api/v1/collectors",
  base: shared ? "/platform/collectors" : "/collectors",
  // The pairing command and the recent events only exist in the previous administration.
  classic: shared ? "/platform/collectors" : `/app/o/${slug ?? ""}/collectors`,
});

const titleOf = (collector: Collector) => collector.name ?? collector.region ?? t("Collecteur local", "Local collector");

const kindOf = (collector: Collector) =>
  ({
    local: t("Intégré au serveur", "Built into the server"),
    private: t("Installé par votre organisation", "Installed by your organisation"),
    shared: t("Partagé par la plateforme", "Shared by the platform"),
  })[collector.kind];

function CollectorBadge({ state }: { state: CollectorState }) {
  const states: Record<CollectorState, { label: string; tone: Tone; busy?: boolean }> = {
    available: { label: t("Disponible", "Available"), tone: "success" },
    online: { label: t("En ligne", "Online"), tone: "success" },
    offline: { label: t("Hors ligne", "Offline"), tone: "error" },
    waiting: { label: t("En attente d’appairage", "Waiting for pairing"), tone: "warning", busy: true },
    suspended: { label: t("Suspendu", "Suspended"), tone: "neutral" },
  };
  const { label, tone, busy } = states[state];
  return <StatusBadge tone={tone} busy={busy}>{label}</StatusBadge>;
}

const monitorCount = (value: number) => (value === 0 ? t("Aucun moniteur", "No monitor") : count(value, t("moniteur", "monitor"), t("moniteurs", "monitors")));

const platformOnly = () => (
  <NoAccess title={t("Réservé aux administrateurs de la plateforme", "For platform administrators only")} text={t("Demandez à un administrateur de la plateforme.", "Ask a platform administrator.")} />
);

/* ------------------------------------------------------------------------- List */

export function Collectors({ shared = false }: { shared?: boolean }) {
  const { me, organisation } = useSession();
  const manage = useCan("manage_organisation");
  const issue = useCan("issue_tokens");
  const allowed = !shared || me.platform_admin;
  const { api, base, classic } = addresses(shared, organisation?.slug);
  const resource = useResource<{ locations: Collector[] }>(allowed ? api : null, 15000);

  if (!allowed) return platformOnly();
  const canAdd = shared || (manage && issue);
  const add = t("Ajouter un collecteur", "Add a collector");
  return (
    <Page>
      <Header
        title={shared ? t("Collecteurs partagés", "Shared collectors") : t("Collecteurs", "Collectors")}
        text={shared
          ? t("Installés par vous, proposés à toutes les organisations de ce serveur.", "Installed by you, offered to every organisation on this server.")
          : t("Les machines qui font les vérifications. Installez-en une dans un réseau privé pour surveiller ce qui s’y trouve.", "The machines that run the checks. Install one in a private network to watch what is inside it.")}
        actions={canAdd && <LinkButton href={href(`${base}/new`)} variant="primary" icon={PlusIcon}>{add}</LinkButton>}
      />
      <Read resource={resource} what={t("les collecteurs", "the collectors")} rows={4}>
        {({ locations }) =>
          locations.length === 0 ? (
            <EmptyState
              icon={<HardDrivesIcon size={40} className="text-kumo-subtle" />}
              title={t("Aucun collecteur partagé", "No shared collector")}
              text={t("Chaque organisation utilise le collecteur du serveur et les siens. Un collecteur partagé leur offre un autre point de vérification.", "Each organisation uses the server’s collector and its own. A shared collector gives them another place to check from.")}
            >
              {canAdd && <LinkButton href={href(`${base}/new`)} variant="primary">{add}</LinkButton>}
            </EmptyState>
          ) : (
            <div className="flex flex-col gap-6">
              <Card title={count(locations.length, t("collecteur", "collector"), t("collecteurs", "collectors"))} bodyClassName="p-0">
                <ul className="m-0 list-none p-0">
                  {locations.map((collector) => (
                    <li key={collector.id} className={`relative flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-4 first:border-t-0 ${collector.kind === "local" ? "" : "hover:bg-kumo-tint"}`}>
                      <IconFrame><HardDrivesIcon size={18} /></IconFrame>
                      <div className="min-w-0 flex-1 basis-52">
                        {/* The built-in collector has no record of its own to open. */}
                        {collector.kind === "local"
                          ? <span className="text-base font-medium text-kumo-default">{titleOf(collector)}</span>
                          : <a href={href(`${base}/${collector.id}`)} className="text-base font-medium text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{titleOf(collector)}</a>}
                        <div className="mt-0.5 text-sm text-kumo-subtle">{kindOf(collector)}</div>
                      </div>
                      <span className="w-32 text-sm text-kumo-subtle max-md:hidden">{monitorCount(collector.assignment_count)}</span>
                      <span className="flex w-44 flex-col items-end gap-0.5 max-sm:w-full max-sm:items-start">
                        {collector.state && <CollectorBadge state={collector.state} />}
                        {collector.last_contact_at != null && <span className="text-sm text-kumo-subtle">{t(`Contact ${ago(collector.last_contact_at)}`, `Last contact ${ago(collector.last_contact_at)}`)}</span>}
                      </span>
                    </li>
                  ))}
                </ul>
              </Card>
              <Card title={t("Événements récents", "Recent events")}>
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <p className="m-0 min-w-0 flex-1 basis-60 text-base text-pretty text-kumo-subtle">{t("Les coupures et les reprises se lisent dans l’ancienne administration.", "Outages and reconnections are listed in the previous administration.")}</p>
                  <ClassicLink path={classic}>{t("Voir les événements", "View events")}</ClassicLink>
                </div>
              </Card>
            </div>
          )
        }
      </Read>
    </Page>
  );
}

/* ------------------------------------------------------------------------- New */

export function NewCollector({ shared = false }: { shared?: boolean }) {
  const { me, organisation } = useSession();
  const manage = useCan("manage_organisation");
  const issue = useCan("issue_tokens");
  const { api, base } = addresses(shared, organisation?.slug);
  const [name, setName] = useState("");
  const [region, setRegion] = useState("");
  const [tried, setTried] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [busy, run] = useAction();

  if (shared && !me.platform_admin) return platformOnly();
  if (!shared && !(manage && issue)) return <NoAccess title={t("Vous ne pouvez pas ajouter de collecteur", "You cannot add a collector")} />;

  const nameError = tried && !name.trim() ? t("Donnez un nom : le lieu ou la machine.", "Give it a name: the place or the machine.")
    : errors["name"] ? t("Un collecteur porte déjà ce nom.", "A collector already has this name.") : undefined;
  const regionError = tried && !region.trim() ? t("Indiquez la région montrée aux organisations.", "Enter the region shown to organisations.") : errors["region"];

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setErrors({});
    if (!name.trim() || (shared && !region.trim())) return;
    let created: number | undefined;
    await run(
      async () => { created = (await post<Collector>(api, { name: name.trim(), ...(shared ? { region: region.trim() } : {}) })).id; },
      t("Collecteur ajouté", "Collector added"),
      (error) => setErrors(fieldErrors(error)),
    );
    if (created !== undefined) go(`${base}/${created}`);
  };

  return (
    <Page narrow>
      <Header
        title={shared ? t("Ajouter un collecteur partagé", "Add a shared collector") : t("Ajouter un collecteur", "Add a collector")}
        text={t("Il vous faut une machine avec Docker, allumée en permanence, qui peut sortir sur Internet. Aucun port à ouvrir.", "You need a machine with Docker, always on, able to reach the Internet. No port to open.")}
      />
      <form noValidate onSubmit={submit} className="flex flex-col gap-6">
        <Card title={t("Collecteur", "Collector")} bodyClassName="p-5">
          <div className="flex flex-col gap-5">
            <Input
              label={t("Nom", "Name")}
              placeholder={t("Agence de Lyon", "Lyon office")}
              maxLength={120}
              value={name}
              onChange={(event) => { setName(event.target.value); setErrors({}); }}
              {...(nameError ? fieldError(nameError) : { description: t("Le lieu ou la machine, pour le reconnaître dans la liste.", "The place or the machine, to recognise it in the list.") })}
            />
            {shared && (
              <Input
                label={t("Région", "Region")}
                placeholder={t("Europe de l’Ouest", "Western Europe")}
                maxLength={120}
                value={region}
                onChange={(event) => { setRegion(event.target.value); setErrors({}); }}
                {...(regionError ? fieldError(regionError) : { description: t("Montrée aux organisations.", "Shown to organisations.") })}
              />
            )}
          </div>
        </Card>
        <div className="flex justify-end gap-2">
          <LinkButton href={href(base)} variant="secondary">{t("Annuler", "Cancel")}</LinkButton>
          <Button type="submit" variant="primary" disabled={busy}>{t("Ajouter le collecteur", "Add the collector")}</Button>
        </div>
      </form>
    </Page>
  );
}

/* ----------------------------------------------------------------------- Detail */

export function CollectorDetail({ id, shared = false }: { id: number; shared?: boolean }) {
  const { me, organisation } = useSession();
  const manageOrganisation = useCan("manage_organisation");
  const issue = useCan("issue_tokens");
  const revoke = useCan("revoke_tokens");
  const addMonitor = useCan("manage_monitors");
  const allowed = !shared || me.platform_admin;
  const { api, base, classic } = addresses(shared, organisation?.slug);
  const resource = useResource<CollectorWithAssignments>(allowed ? `${api}/${id}` : null, 15000);
  const [dialog, setDialog] = useState<"revoke" | "delete" | null>(null);
  const [, run] = useAction();
  const found = resource.data;
  useCrumb(found ? titleOf(found) : undefined);

  if (!allowed) return platformOnly();
  if (resource.error instanceof ApiError && resource.error.status === 404)
    return <NotFound title={t("Ce collecteur n’existe pas", "This collector does not exist")} back={base} label={t("Voir les collecteurs", "View collectors")} />;

  return (
    <Page>
      <Read resource={resource} what={t("ce collecteur", "this collector")} rows={3}>
        {(collector) => {
          const name = titleOf(collector);
          const own = shared ? collector.kind === "shared" : collector.kind === "private";
          const manage = own && (shared || manageOrganisation);
          const canPair = own && (shared || issue);
          const canRevoke = own && (shared || revoke) && collector.paired === true;
          const pairing = `${classic}/${collector.id}`;
          const assigned = collector.assignments ?? [];
          const used = collector.assignment_count;
          const container = `status-page-collector-${collector.id}`;
          return (
            <>
              <Header
                title={name}
                badge={collector.state && <CollectorBadge state={collector.state} />}
                text={`${kindOf(collector)}.`}
                actions={
                  <>
                    {canPair && collector.state === "waiting" && <ClassicLink path={pairing} primary>{t("Obtenir la commande", "Get the command")}</ClassicLink>}
                    {(manage || canRevoke) && (
                      <DropdownMenu>
                        <DropdownMenu.Trigger render={<Button data-petit variant="secondary" shape="square" aria-label={t(`Autres actions pour ${name}`, `More actions for ${name}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                        <DropdownMenu.Content align="end" className="min-w-60">
                          {canPair && collector.state !== "waiting" && <DropdownMenu.LinkItem href={pairing} icon={ArrowsClockwiseIcon}>{t("Le relier de nouveau…", "Pair it again…")}</DropdownMenu.LinkItem>}
                          {canRevoke && <DropdownMenu.Item icon={ProhibitIcon} onClick={() => setDialog("revoke")}>{t("Couper sa liaison…", "Cut its link…")}</DropdownMenu.Item>}
                          {manage && (
                            <>
                              <DropdownMenu.Separator />
                              <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setDialog("delete")}>{t("Supprimer…", "Delete…")}</DropdownMenu.Item>
                            </>
                          )}
                        </DropdownMenu.Content>
                      </DropdownMenu>
                    )}
                  </>
                }
              />
              <div className="flex flex-col gap-6">
                {collector.state === "offline" && collector.last_contact_at != null && (
                  <Banner
                    variant="error"
                    icon={<WarningIcon size={18} weight="fill" />}
                    title={t(`Aucune nouvelle ${since(collector.last_contact_at)}`, `No news ${since(collector.last_contact_at)}`)}
                    description={
                      <>
                        {t("Vérifiez que la machine est allumée et qu’elle sort sur Internet, puis relancez le collecteur :", "Check that the machine is on and can reach the Internet, then restart the collector:")}{" "}
                        <CopyValue value={`docker restart ${container}`} />{" "}
                        {t("Il enverra les résultats gardés pendant la coupure.", "It will send the results it kept during the outage.")}
                      </>
                    }
                  />
                )}
                {collector.state === "suspended" && (
                  <Banner
                    variant="alert"
                    icon={<WarningIcon size={18} weight="fill" />}
                    title={t("Sa liaison a été coupée", "Its link was cut")}
                    description={t("Il ne reçoit plus de vérifications. Reliez-le de nouveau pour le remettre en service.", "It no longer receives checks. Pair it again to put it back to work.")}
                    {...(canPair ? { action: <LinkButton href={pairing} size="sm" variant="primary">{t("Obtenir une commande", "Get a command")}</LinkButton> } : {})}
                  />
                )}
                <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_330px]">
                  <Card
                    title={t("Moniteurs vérifiés depuis ici", "Monitors checked from here")}
                    bodyClassName="p-0"
                    control={addMonitor && !shared && collector.state !== "waiting" && <LinkButton href={href("/monitors/new")} size="sm" variant="secondary" icon={PlusIcon}>{t("Ajouter", "Add")}</LinkButton>}
                  >
                    {shared ? (
                      <p className="m-0 px-4 py-5 text-base text-pretty text-kumo-subtle">{t("Les organisations choisissent ce collecteur dans les réglages de leurs moniteurs.", "Organisations choose this collector in their monitors’ settings.")} {monitorCount(used)}.</p>
                    ) : collector.assignments === undefined || assigned.length === 0 ? (
                      <p className="m-0 px-4 py-5 text-base text-kumo-subtle">{used === 0 ? t("Aucun moniteur pour le moment.", "No monitor yet.") : `${monitorCount(used)}.`}</p>
                    ) : (
                      <ul className="m-0 list-none p-0">
                        {assigned.map((monitor) => (
                          <li key={monitor.id} className="relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
                            <a href={href(`/monitors/${monitor.id}`)} className="min-w-0 flex-1 truncate text-base text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{monitor.name}</a>
                            <MonitorBadge status={monitor.active ? (monitor.last_status ?? "unknown") : "paused"} />
                          </li>
                        ))}
                      </ul>
                    )}
                  </Card>
                  <Card title={t("Détails", "Details")}>
                    <DetailList
                      rows={[
                        ...(collector.region ? [{ label: t("Région", "Region"), value: collector.region }] : []),
                        ...(collector.state
                          ? [
                              { label: t("Dernier contact", "Last contact"), value: collector.last_contact_at == null ? t("Jamais", "Never") : ago(collector.last_contact_at) },
                              { label: t("Version", "Version"), value: collector.binary_version ? <span className="chiffres">{collector.binary_version}</span> : <span className="text-kumo-subtle">{t("Inconnue", "Unknown")}</span> },
                              {
                                label: t("Résultats en attente", "Results waiting"),
                                value: collector.state === "offline" ? t("Inconnu tant qu’il est hors ligne", "Unknown while it is offline") : collector.queue ? number(collector.queue.pending) : "–",
                              },
                            ]
                          : []),
                      ]}
                    />
                  </Card>
                </div>
              </div>
              <ConfirmDialog
                open={dialog === "revoke"}
                close={() => setDialog(null)}
                danger
                title={t(`Couper la liaison de « ${name} » ?`, `Cut the link of “${name}”?`)}
                action={t("Couper la liaison", "Cut the link")}
                text={used > 1
                  ? t(`Ses ${used} moniteurs ne seront plus vérifiés jusqu’à ce que vous le reliiez de nouveau.`, `Its ${used} monitors will not be checked until you pair it again.`)
                  : used === 1
                    ? t("Son moniteur ne sera plus vérifié jusqu’à ce que vous le reliiez de nouveau.", "Its monitor will not be checked until you pair it again.")
                    : t("Il ne pourra plus rien envoyer au serveur jusqu’à ce que vous le reliiez de nouveau.", "It cannot send anything to the server until you pair it again.")}
                onConfirm={async () => {
                  await run(() => post(`${api}/${collector.id}/revoke`), t("Liaison coupée", "Link cut"));
                  resource.reload();
                }}
              />
              <ConfirmDialog
                open={dialog === "delete"}
                close={() => setDialog(null)}
                danger
                disabled={used > 0}
                title={t(`Supprimer « ${name} » ?`, `Delete “${name}”?`)}
                action={t("Supprimer le collecteur", "Delete the collector")}
                text={used === 1
                  ? t(
                      `Impossible pour le moment : ${assigned[0] ? `le moniteur « ${assigned[0].name} »` : "un moniteur"} l’utilise. Changez d’abord « Vérifier depuis » dans ses réglages.`,
                      `Not possible yet: ${assigned[0] ? `the monitor “${assigned[0].name}”` : "a monitor"} uses it. Change “Check from” in its settings first.`,
                    )
                  : used > 1
                    ? t(`Impossible pour le moment : ${used} moniteurs l’utilisent. Changez d’abord « Vérifier depuis » dans leurs réglages.`, `Not possible yet: ${used} monitors use it. Change “Check from” in their settings first.`)
                    : <>{t("Pensez aussi à retirer le conteneur sur sa machine :", "Remember to remove the container on its machine too:")} <CopyValue value={`docker rm -f ${container}`} /></>}
                onConfirm={async () => {
                  if (await run(() => remove(`${api}/${collector.id}`), t("Collecteur supprimé", "Collector deleted"))) go(base);
                }}
              />
            </>
          );
        }}
      </Read>
    </Page>
  );
}
