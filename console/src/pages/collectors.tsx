/** Collectors, the machines that run the checks: the organisation's, or the platform's shared ones. */
import { Banner, Button, DropdownMenu, Input, LayerCard, LinkButton, Loader } from "@cloudflare/kumo";
import { ArrowsClockwiseIcon, CheckCircleIcon, DotsThreeIcon, HardDrivesIcon, PlusIcon, ProhibitIcon, TrashIcon, WarningIcon } from "@phosphor-icons/react";
import { useEffect, useState, type FormEvent } from "react";
import { flushSync } from "react-dom";
import { ApiError, post, remove, request } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useResource } from "../data.ts";
import { fieldErrors } from "../errors.ts";
import { ago, count, dateTime, number, since } from "../format.ts";
import { t } from "../i18n.ts";
import { go, href } from "../route.ts";
import { useCan, useSession } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, CommandBlock, ConfirmDialog, CopyValue, DetailList, EmptyState, Expandable, fieldError, Header, IconFrame, MonitorBadge, NoAccess, NotFound, Page, Read, StatusBadge, type MonitorStatus, type Tone } from "../ui.tsx";
import { isTypeId, monitorType } from "./monitor-types.ts";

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

interface AssignedMonitor {
  id: number;
  name: string;
  kind: string;
  active: boolean;
  last_beat_at: number | null;
  last_status: Exclude<MonitorStatus, "paused" | "unknown"> | null;
}

interface CollectorWithAssignments extends Collector {
  assignments?: AssignedMonitor[];
  paired?: boolean;
  /** A code was issued and no collector has used it yet. */
  pairing_pending?: boolean;
}

interface CollectorEvent {
  name: string;
  occurred_at: number;
  event: "collector_offline" | "collector_replay";
  count?: number;
}

interface Locations {
  locations: Collector[];
  events: CollectorEvent[];
  /** Why the server cannot issue a pairing code, when it cannot. */
  pairing_blocker: string | null;
}

/** Shown once: it lives in the state of the screen that asked for it and nowhere else. */
interface PairingCode {
  id: number;
  installation: string;
  code: string;
  server_url: string;
  command: string;
  updates_command: string;
  /** On a server installed from a Debian package. */
  package_command: string | null;
  port_command: string;
}

interface PairingStatus {
  state: CollectorState | "invalid";
  last_contact_at: number | null;
  binary_version: string | null;
}

const addresses = (shared: boolean) => ({
  api: shared ? "/api/v1/platform/collectors" : "/api/v1/collectors",
  base: shared ? "/platform/collectors" : "/collectors",
});

/** The refusals that come from the server's own address, not from what was asked. */
const ADDRESS_REFUSALS = ["collector_https_required", "collector_remote_origin_required"];

const containerName = (id: number) => `twt-status-collector-${id}`;

/** A new key per click: the server never hands one code out twice. `randomUUID` would need HTTPS. */
const issuePairing = (path: string, body: unknown = {}) =>
  request<PairingCode>("POST", path, body, {
    headers: { "Idempotency-Key": Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, "0")).join("") },
  });

function usePairing() {
  const [pairing, setPairing] = useState<PairingCode | null>(null);
  // Listens to the browser, outside React: a page it keeps for "back" must not keep the code.
  useEffect(() => {
    const forget = () => flushSync(() => setPairing(null));
    window.addEventListener("pagehide", forget);
    return () => window.removeEventListener("pagehide", forget);
  }, []);
  return [pairing, setPairing] as const;
}

const titleOf = (collector: Collector) => collector.name ?? collector.region ?? t("Collecteur local", "Local collector");

const kindOf = (collector: Collector) =>
  ({
    local: t("Intégré au serveur", "Built into the server"),
    private: t("Installé par votre organisation", "Installed by your organisation"),
    shared: t("Partagé par la plateforme", "Shared by the platform"),
  })[collector.kind];

const KIND_ORDER: Record<Collector["kind"], number> = { local: 0, shared: 1, private: 2 };

const eventText = (event: CollectorEvent) =>
  event.event === "collector_offline"
    ? t("Ne donne plus de nouvelles", "Stopped reporting")
    : t(`Résultats différés reçus : ${number(event.count ?? 0)}`, `Delayed results received: ${number(event.count ?? 0)}`);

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

function AddressBanner() {
  const { me } = useSession();
  const needed = t("Le collecteur doit savoir où joindre ce serveur depuis sa machine, en HTTPS.", "The collector needs an HTTPS address at which its machine can reach this server.");
  return (
    <Banner
      variant="alert"
      icon={<WarningIcon size={18} weight="fill" />}
      title={t("Le serveur n’a pas encore d’adresse publique", "The server has no public address yet")}
      description={me.platform_admin ? needed : `${needed} ${t("Demandez à un administrateur de la plateforme de régler cette adresse.", "Ask a platform administrator to set this address.")}`}
      {...(me.platform_admin ? { action: <LinkButton href={href("/platform/settings")} variant="primary">{t("Régler l’adresse", "Set the address")}</LinkButton> } : {})}
    />
  );
}

/* ------------------------------------------------------------------------- List */

export function Collectors({ shared = false }: { shared?: boolean }) {
  const { me } = useSession();
  const manage = useCan("manage_organisation");
  const issue = useCan("issue_tokens");
  const allowed = !shared || me.platform_admin;
  const { api, base } = addresses(shared);
  const resource = useResource<Locations>(allowed ? api : null, 15000);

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
        {({ locations, events }) => (
          <div className="flex flex-col gap-6">
            {locations.length === 0 ? (
              <EmptyState
                icon={<HardDrivesIcon size={40} className="text-kumo-subtle" />}
                title={t("Aucun collecteur partagé", "No shared collector")}
                text={t("Chaque organisation utilise le collecteur du serveur et les siens. Un collecteur partagé leur offre un autre point de vérification.", "Each organisation uses the server’s collector and its own. A shared collector gives them another place to check from.")}
              >
                {canAdd && <LinkButton href={href(`${base}/new`)} variant="primary">{add}</LinkButton>}
              </EmptyState>
            ) : (
              <Card title={count(locations.length, t("collecteur", "collector"), t("collecteurs", "collectors"))} bodyClassName="p-0">
                <ul className="m-0 list-none p-0">
                  {locations.toSorted((a, b) => KIND_ORDER[a.kind] - KIND_ORDER[b.kind]).map((collector) => (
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
            )}
            {events.length > 0 && (
              <Card title={t("Événements récents", "Recent events")} bodyClassName="p-0">
                <ul className="m-0 list-none p-0">
                  {events.map((event, i) => (
                    <li key={i} className="flex flex-wrap items-baseline gap-x-4 gap-y-0.5 border-t border-kumo-hairline px-4 py-3 first:border-t-0">
                      <span className="text-base font-medium wrap-anywhere">{event.name}</span>
                      <span className="min-w-0 flex-1 basis-60 text-base text-kumo-subtle">{eventText(event)}</span>
                      <span className="chiffres text-sm text-kumo-subtle">{dateTime(event.occurred_at)}</span>
                    </li>
                  ))}
                </ul>
              </Card>
            )}
          </div>
        )}
      </Read>
    </Page>
  );
}

/* ---------------------------------------------------------------------- Pairing */

/** The one-time command, then the wait for the collector's first contact. */
function Pairing({ api, shared, name, pairing, busy, again, leave }: {
  api: string; shared: boolean; name: string; pairing: PairingCode; busy: boolean; again: () => void; leave: () => void;
}) {
  const addMonitor = useCan("manage_monitors");
  const [every, setEvery] = useState<number | undefined>(2000);
  const status = useResource<PairingStatus>(`${api}/${pairing.id}/pairing-status?installation=${pairing.installation}`, every);
  const state = status.data?.state;
  // Nothing more can happen to this code: stop asking.
  if (every !== undefined && (state === "online" || state === "invalid")) setEvery(undefined);
  const container = containerName(pairing.id);

  if (state === "online") {
    const contact = status.data?.last_contact_at;
    const version = status.data?.binary_version;
    return (
      <Page narrow>
        <Header title={t(`« ${name} » est relié`, `“${name}” is paired`)} text={t("Il peut maintenant faire des vérifications depuis son réseau.", "It can now run checks from its network.")} />
        <LayerCard>
          <LayerCard.Primary className="flex-row flex-wrap items-center gap-4 p-5">
            <CheckCircleIcon size={28} weight="fill" className="shrink-0 text-kumo-success" />
            <div role="status" className="min-w-0 flex-1 basis-60 text-base">
              {contact != null ? t(`Premier contact ${ago(contact)}`, `First contact ${ago(contact)}`) : t("Premier contact reçu", "First contact received")}
              {version ? `, version ${version}.` : "."}
            </div>
            <div className="flex flex-wrap gap-2">
              <Button variant="secondary" onClick={leave}>{t("Voir sa fiche", "View its page")}</Button>
              {!shared && addMonitor && <LinkButton href={href(`/monitors/new?location_id=${pairing.id}`)} variant="primary">{t("Ajouter un moniteur", "Add a monitor")}</LinkButton>}
            </div>
          </LayerCard.Primary>
        </LayerCard>
      </Page>
    );
  }

  return (
    <Page narrow>
      <Header title={t(`Relier « ${name} »`, `Pair “${name}”`)} text={t("Collez cette commande dans un terminal de l’autre machine. Rien d’autre à régler.", "Paste this command into a terminal on the other machine. Nothing else to set up.")} />
      <div className="flex flex-col gap-6">
        {state === "invalid" ? (
          <Banner
            variant="error"
            icon={<WarningIcon size={18} weight="fill" />}
            title={t("Ce code n’est plus valable", "This code is no longer valid")}
            description={t("Obtenez une nouvelle commande.", "Get a new command.")}
            action={<Button size="sm" variant="primary" disabled={busy} onClick={again}>{t("Obtenir une nouvelle commande", "Get a new command")}</Button>}
          />
        ) : (
          <>
            <CommandBlock text={pairing.command} primary />
            <div role="status" className="flex items-center gap-3.5 rounded-lg bg-kumo-base px-4 py-3.5 ring ring-kumo-line">
              <Loader size={20} aria-hidden="true" />
              <div className="min-w-0">
                <div className="text-base font-medium">{t("En attente du collecteur…", "Waiting for the collector…")}</div>
                <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{t("Cette page se met à jour toute seule. La commande n’est affichée qu’une fois ; son code vaut une heure et ne sert qu’une fois.", "This page updates by itself. The command is shown only once; its code lasts one hour and works once.")}</div>
              </div>
            </div>
            <Card title={t("Besoin d’autre chose ?", "Need something else?")} bodyClassName="px-4 py-3">
              <div className="flex flex-col gap-1.5">
                {pairing.package_command && (
                  <Expandable title={t("Installer le paquet Debian", "Install the Debian package")}>
                    <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Sur une machine Debian 13 qui a la source APT de TWT Status, exécutez plutôt cette commande.", "On a Debian 13 machine that has the TWT Status APT source, run this command instead.")}</p>
                    <CommandBlock text={pairing.package_command} />
                  </Expandable>
                )}
                <Expandable title={t("Autoriser les mises à jour depuis le serveur", "Allow updates from the server")}>
                  <p className="m-0 text-sm text-pretty text-kumo-warning">{t("Exécutez plutôt cette commande. Elle donne au collecteur l’accès à Docker sur sa machine, pour que Plateforme → Mises à jour puisse remplacer son conteneur. Qui prend le contrôle de ce collecteur contrôle alors toute la machine.", "Run this command instead. It gives the collector access to Docker on its machine, so that Platform → Updates can replace its container. Whoever takes control of this collector then controls the whole machine.")}</p>
                  <CommandBlock text={pairing.updates_command} />
                </Expandable>
                <Expandable title={t("Rien ne se passe", "Nothing happens")}>
                  <ul className="m-0 flex flex-col gap-2 pl-5 text-base text-pretty">
                    <li>{t("Regardez ce que dit le collecteur :", "Look at what the collector says:")} <CopyValue value={`docker logs ${container}`} /></li>
                    <li>{t("L’autre machine doit pouvoir ouvrir", "The other machine must be able to open")} <span className="donnee break-all">{pairing.server_url}</span>.</li>
                    <li>{t("Le certificat de cette adresse doit être reconnu. Un certificat créé par le serveur lui-même est refusé ; une autorité privée se déclare avec TWT_STATUS_AGENT_CA_FILE.", "The certificate of this address must be trusted. A certificate the server made for itself is refused; declare a private authority with TWT_STATUS_AGENT_CA_FILE.")}</li>
                  </ul>
                </Expandable>
                <Expandable title={t("Passer par l’assistant de l’autre machine", "Use the other machine’s setup assistant")}>
                  <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Sur l’autre machine, choisissez le rôle « Collecteur » et saisissez cette adresse et ce code.", "On the other machine, choose the collector role and enter this address and code.")}</p>
                  <DetailList
                    rows={[
                      { label: t("Adresse du serveur", "Server address"), value: <CopyValue value={pairing.server_url} /> },
                      { label: t("Code d’appairage", "Pairing code"), value: <CopyValue value={pairing.code} /> },
                    ]}
                  />
                </Expandable>
                <Expandable title={t("Un conteneur du même nom existe déjà", "A container with this name already exists")}>
                  <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Arrêtez-le et supprimez-le en conservant son volume, puis relancez la commande.", "Stop and remove it, keeping its volume, then run the command again.")}</p>
                  <CommandBlock text={`docker stop ${container}\ndocker rm ${container}`} />
                </Expandable>
                <Expandable title={t("Ouvrir sa page d’état locale", "Open its local status page")}>
                  <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Le collecteur contacte le serveur en HTTPS sortant. Pour trouver le port de sa page d’état HTTPS locale, lancez cette commande sur sa machine.", "The collector connects over outbound HTTPS. To find the port of its local HTTPS status page, run this command on its machine.")}</p>
                  <CommandBlock text={pairing.port_command} />
                </Expandable>
              </div>
            </Card>
          </>
        )}
        <div className="flex justify-end"><Button variant="secondary" onClick={leave}>{t("Continuer plus tard", "Continue later")}</Button></div>
      </div>
    </Page>
  );
}

/* ------------------------------------------------------------------------- New */

export function NewCollector({ shared = false }: { shared?: boolean }) {
  const { me } = useSession();
  const manage = useCan("manage_organisation");
  const issue = useCan("issue_tokens");
  const allowed = shared ? me.platform_admin : manage && issue;
  const { api, base } = addresses(shared);
  const list = useResource<Locations>(allowed ? api : null);
  const [name, setName] = useState("");
  const [region, setRegion] = useState("");
  const [tried, setTried] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [pairing, setPairing] = usePairing();
  const [busy, run] = useAction();

  if (shared && !me.platform_admin) return platformOnly();
  if (!allowed) return <NoAccess title={t("Vous ne pouvez pas ajouter de collecteur", "You cannot add a collector")} />;
  if (pairing)
    return (
      <Pairing
        key={pairing.installation}
        api={api}
        shared={shared}
        name={name.trim()}
        pairing={pairing}
        busy={busy}
        again={() => void run(async () => setPairing(await issuePairing(`${api}/${pairing.id}/pairing-code`)))}
        leave={() => go(`${base}/${pairing.id}`)}
      />
    );

  const nameError = tried && !name.trim() ? t("Donnez un nom : le lieu ou la machine.", "Give it a name: the place or the machine.")
    : errors["name"] ? t("Un collecteur porte déjà ce nom.", "A collector already has this name.") : undefined;
  const regionError = tried && !region.trim() ? t("Indiquez la région montrée aux organisations.", "Enter the region shown to organisations.") : errors["region"];

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setErrors({});
    if (!name.trim() || (shared && !region.trim())) return;
    await run(
      async () => setPairing(await issuePairing(`${api}/pairing-code`, { name: name.trim(), ...(shared ? { region: region.trim() } : {}) })),
      t("Collecteur ajouté", "Collector added"),
      (error) => setErrors(fieldErrors(error)),
    );
  };

  return (
    <Page narrow>
      <Header
        title={shared ? t("Ajouter un collecteur partagé", "Add a shared collector") : t("Ajouter un collecteur", "Add a collector")}
        text={t("Il vous faut une machine avec Docker, allumée en permanence, qui peut sortir sur Internet. Aucun port à ouvrir.", "You need a machine with Docker, always on, able to reach the Internet. No port to open.")}
      />
      <Read resource={list} what={t("les collecteurs", "the collectors")} rows={2}>
        {({ pairing_blocker }) =>
          pairing_blocker ? (
            <AddressBanner />
          ) : (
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
                <Button type="submit" variant="primary" disabled={busy}>{t("Obtenir la commande", "Get the command")}</Button>
              </div>
            </form>
          )
        }
      </Read>
    </Page>
  );
}

/* ----------------------------------------------------------------------- Detail */

export function CollectorDetail({ id, shared = false }: { id: number; shared?: boolean }) {
  const { me } = useSession();
  const manageOrganisation = useCan("manage_organisation");
  const issue = useCan("issue_tokens");
  const revoke = useCan("revoke_tokens");
  const addMonitor = useCan("manage_monitors");
  const allowed = !shared || me.platform_admin;
  const { api, base } = addresses(shared);
  const resource = useResource<CollectorWithAssignments>(allowed ? `${api}/${id}` : null, 15000);
  const [dialog, setDialog] = useState<"pair" | "revoke" | "delete" | null>(null);
  const [pairing, setPairing] = usePairing();
  const [refusedAddress, setRefusedAddress] = useState(false);
  const [busy, run] = useAction();
  const found = resource.data;
  useCrumb(found ? titleOf(found) : undefined);

  const pair = () =>
    run(
      async () => setPairing(await issuePairing(`${api}/${id}/pairing-code`)),
      undefined,
      (error) => setRefusedAddress(error instanceof ApiError && ADDRESS_REFUSALS.includes(error.code)),
    );

  if (!allowed) return platformOnly();
  if (resource.error instanceof ApiError && resource.error.status === 404)
    return <NotFound title={t("Ce collecteur n’existe pas", "This collector does not exist")} back={base} label={t("Voir les collecteurs", "View collectors")} />;
  if (pairing)
    return (
      <Pairing
        key={pairing.installation}
        api={api}
        shared={shared}
        name={found ? titleOf(found) : ""}
        pairing={pairing}
        busy={busy}
        again={() => void pair()}
        leave={() => { setPairing(null); resource.reload(); }}
      />
    );

  return (
    <Page>
      <Read resource={resource} what={t("ce collecteur", "this collector")} rows={3}>
        {(collector) => {
          const name = titleOf(collector);
          const own = shared ? collector.kind === "shared" : collector.kind === "private";
          const manage = own && (shared || manageOrganisation);
          const canPair = own && (shared || issue);
          const canPairAgain = canPair && collector.state !== "waiting";
          const canRevoke = own && (shared || revoke) && (collector.paired === true || collector.pairing_pending === true);
          const linkCut = collector.paired === false && collector.last_contact_at != null;
          const assigned = collector.assignments ?? [];
          const used = collector.assignment_count;
          const container = containerName(collector.id);
          const getCommand = <Button size="sm" variant="primary" disabled={busy} onClick={() => void pair()}>{t("Obtenir une commande", "Get a command")}</Button>;
          return (
            <>
              <Header
                title={name}
                badge={collector.state && <CollectorBadge state={collector.state} />}
                text={`${kindOf(collector)}.`}
                actions={
                  <>
                    {canPair && collector.state === "waiting" && (
                      <Button variant="primary" disabled={busy} onClick={() => void pair()}>
                        {collector.pairing_pending ? t("Obtenir une nouvelle commande", "Get a new command") : t("Obtenir la commande", "Get the command")}
                      </Button>
                    )}
                    {(manage || canRevoke || canPairAgain) && (
                      <DropdownMenu>
                        <DropdownMenu.Trigger render={<Button data-petit variant="secondary" shape="square" aria-label={t(`Autres actions pour ${name}`, `More actions for ${name}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                        <DropdownMenu.Content align="end" className="min-w-60">
                          {canPairAgain && <DropdownMenu.Item icon={ArrowsClockwiseIcon} onClick={() => setDialog("pair")}>{t("Le relier de nouveau…", "Pair it again…")}</DropdownMenu.Item>}
                          {canRevoke && <DropdownMenu.Item icon={ProhibitIcon} onClick={() => setDialog("revoke")}>{collector.paired ? t("Couper sa liaison…", "Cut its link…") : t("Invalider le code d’appairage…", "Cancel the pairing code…")}</DropdownMenu.Item>}
                          {manage && (
                            <>
                              {(canPairAgain || canRevoke) && <DropdownMenu.Separator />}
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
                {refusedAddress && <AddressBanner />}
                {linkCut && (
                  <Banner
                    variant="alert"
                    icon={<WarningIcon size={18} weight="fill" />}
                    title={t("Sa liaison a été coupée", "Its link was cut")}
                    description={t("Il ne reçoit plus de vérifications. Reliez-le de nouveau pour le remettre en service.", "It no longer receives checks. Pair it again to put it back to work.")}
                    {...(canPair ? { action: getCommand } : {})}
                  />
                )}
                {!linkCut && collector.state === "offline" && collector.last_contact_at != null && (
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
                    title={t("Ce collecteur est suspendu", "This collector is suspended")}
                    description={t("Il ne reçoit plus de vérifications.", "It no longer receives checks.")}
                  />
                )}
                <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_330px]">
                  <Card
                    title={t("Moniteurs vérifiés depuis ici", "Monitors checked from here")}
                    bodyClassName="p-0"
                    control={addMonitor && !shared && collector.state !== "waiting" && <LinkButton href={href(`/monitors/new?location_id=${collector.id}`)} size="sm" variant="secondary" icon={PlusIcon}>{t("Ajouter", "Add")}</LinkButton>}
                  >
                    {assigned.length === 0 ? (
                      <p className="m-0 px-4 py-5 text-base text-pretty text-kumo-subtle">
                        {shared
                          ? `${t("Les organisations choisissent ce collecteur dans les réglages de leurs moniteurs.", "Organisations choose this collector in their monitors’ settings.")} ${monitorCount(used)}.`
                          : used === 0 ? t("Aucun moniteur pour le moment.", "No monitor yet.") : `${monitorCount(used)}.`}
                      </p>
                    ) : (
                      <ul className="m-0 list-none p-0">
                        {assigned.map((monitor) => {
                          // A result counts only while the collector that sent it still answers.
                          const status: MonitorStatus = !monitor.active ? "paused" : collector.state === "online" ? (monitor.last_status ?? "unknown") : "unknown";
                          return (
                            <li key={monitor.id} className={`relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 ${shared ? "" : "hover:bg-kumo-tint"}`}>
                              <div className="min-w-0 flex-1">
                                {/* A shared collector checks for organisations whose screens are not the platform's. */}
                                {shared
                                  ? <span className="block truncate text-base text-kumo-default">{monitor.name}</span>
                                  : <a href={href(`/monitors/${monitor.id}`)} className="block truncate text-base text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{monitor.name}</a>}
                                <div className="mt-0.5 text-sm text-kumo-subtle">
                                  {isTypeId(monitor.kind) ? monitorType(monitor.kind).name : monitor.kind}
                                  {" · "}
                                  {monitor.last_beat_at == null ? t("Jamais vérifié", "Never checked") : t(`Vérifié ${ago(monitor.last_beat_at)}`, `Checked ${ago(monitor.last_beat_at)}`)}
                                </div>
                              </div>
                              <MonitorBadge status={status} />
                            </li>
                          );
                        })}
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
                                value: collector.queue
                                  ? `${number(collector.queue.pending)}${collector.state === "online" ? "" : t(" (dernière valeur signalée)", " (last reported value)")}`
                                  : t("Pas encore de mesure", "No measurements yet"),
                              },
                            ]
                          : []),
                      ]}
                    />
                  </Card>
                </div>
              </div>
              <ConfirmDialog
                open={dialog === "pair"}
                close={() => setDialog(null)}
                title={t(`Relier « ${name} » de nouveau ?`, `Pair “${name}” again?`)}
                action={t("Obtenir la commande", "Get the command")}
                text={collector.paired
                  ? t("Vous obtenez une nouvelle commande, pour changer de machine par exemple. La liaison actuelle reste valable tant que la commande n’a pas servi. Pour relier de nouveau le même volume, coupez d’abord la liaison.", "You get a new command, to move to another machine for instance. The current link stays valid until the command is used. To pair the same volume again, cut the link first.")
                  : t("Vous obtenez une nouvelle commande. La précédente, si elle n’a pas servi, ne sera plus valable.", "You get a new command. The previous one, if unused, will no longer work.")}
                onConfirm={() => void pair()}
              />
              <ConfirmDialog
                open={dialog === "revoke"}
                close={() => setDialog(null)}
                danger
                title={collector.paired ? t(`Couper la liaison de « ${name} » ?`, `Cut the link of “${name}”?`) : t(`Invalider le code d’appairage de « ${name} » ?`, `Cancel the pairing code of “${name}”?`)}
                action={collector.paired ? t("Couper la liaison", "Cut the link") : t("Invalider le code", "Cancel the code")}
                text={!collector.paired
                  ? t("La commande déjà obtenue ne pourra plus servir.", "The command already issued will no longer work.")
                  : used > 1
                    ? t(`Ses ${used} moniteurs ne seront plus vérifiés jusqu’à ce que vous le reliiez de nouveau.`, `Its ${used} monitors will not be checked until you pair it again.`)
                    : used === 1
                      ? t("Son moniteur ne sera plus vérifié jusqu’à ce que vous le reliiez de nouveau.", "Its monitor will not be checked until you pair it again.")
                      : t("Il ne pourra plus rien envoyer au serveur jusqu’à ce que vous le reliiez de nouveau.", "It cannot send anything to the server until you pair it again.")}
                onConfirm={async () => {
                  await run(() => post(`${api}/${collector.id}/revoke`), collector.paired ? t("Liaison coupée", "Link cut") : t("Code invalidé", "Code cancelled"));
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
