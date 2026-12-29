/** Replacing the server, and the collectors that lag behind it, with the latest release. */
import { Banner, Button, Loader, Meter, Switch, cn } from "@cloudflare/kumo";
import { ArrowsClockwiseIcon, CheckCircleIcon, CheckIcon, WarningCircleIcon, WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { post, put } from "../api.ts";
import { useResource } from "../data.ts";
import { dateTime } from "../format.ts";
import { t } from "../i18n.ts";
import { useSession } from "../session.ts";
import { announce, useAction } from "../toast.ts";
import { Card, CommandBlock, ConfirmDialog, DetailList, Expandable, Header, Page, Read, Row, StatusBadge, type Tone } from "../ui.tsx";
import { useAsked } from "./access.tsx";
import { platformOnly } from "./platform-settings.tsx";

const API = "/api/v1/platform/updates";

type Stage = "installing" | "pulling" | "preparing" | "stopping" | "backing_up" | "recreating" | "checking_health" | "rolling_back" | "succeeded" | "rolled_back" | "failed" | "rollback_failed";
type Cause = "stop" | "backup" | "create" | "start" | "exited" | "timeout" | "health_check";
type PackageCause = "source" | "refresh" | "held" | "changed" | "install" | "health" | "interrupted";
type CheckState = "disabled" | "pending" | "failed" | "available" | "current";

interface Release {
  version: string;
  digest: string;
  notes: string;
  update_available: boolean;
}

interface Collector {
  id: number;
  name: string;
  version: string;
  updatable: boolean;
  /** Runs later code than the server: there is nothing to install on it. */
  ahead: boolean;
  request: "none" | "pending" | "failed";
  failure: Cause | null;
  /** Empty for a collector that can be asked from here, or is ahead. */
  command: string;
}

interface Status {
  installed_version: string;
  channel: "test" | "stable";
  checking_enabled: boolean;
  checking_locked: boolean;
  check: { state: CheckState; at: number | null; failure: "unavailable" | "invalid" | "source" | "held" | null };
  latest: Release | null;
  can_apply: boolean;
  /** Installed from a Debian package rather than run from the image. */
  packaged: boolean;
  docker_reason: string | null;
  manual_command: string;
  operation: { stage: Stage; reason: Cause | PackageCause | null; in_progress: boolean } | null;
  collectors: Collector[];
}

export function Updates() {
  const { me } = useSession();
  const [every, setEvery] = useState<number>();
  const resource = useResource<Status>(me.platform_admin ? API : null, every);
  const [busy, run] = useAction();
  const [checking, runCheck] = useAction();
  const confirming = useAsked<Release>();

  // Follows an operation closely and a requested collector update from further off.
  const wanted = resource.data?.operation?.in_progress ? 2000 : resource.data?.collectors.some((collector) => collector.request === "pending") ? 10000 : undefined;
  if (wanted !== every) setEvery(wanted);

  if (!me.platform_admin) return platformOnly();

  const write = async (action: () => Promise<unknown>, done?: string) => {
    await run(action, done);
    resource.reload();
  };

  const check = async () => {
    await runCheck(async () => {
      const next = await post<Status>(`${API}/check`);
      announce(next.check.state === "failed" ? `${checkState("failed").label}. ${checkFailure(next.check.failure)}` : `${checkState(next.check.state).label} · ${next.check.state === "available" ? (next.latest?.version ?? "") : next.installed_version}`);
    });
    resource.reload();
  };

  const askCollectors = (collector?: number) => void write(() => post(`${API}/collectors`, collector === undefined ? {} : { collector }), t("Mise à jour demandée", "Update requested"));

  const data = resource.data;

  return (
    <Page narrow>
      <Header
        title={t("Mises à jour", "Updates")}
        text={t("Le serveur se met à jour d’ici. Vos données sont sauvegardées avant.", "The server updates itself from here. Your data is backed up first.")}
        actions={data?.checking_enabled && !data.operation?.in_progress && <Button variant="secondary" icon={ArrowsClockwiseIcon} loading={checking} onClick={() => void check()}>{t("Vérifier maintenant", "Check now")}</Button>}
      />
      <Read resource={resource} what={t("les mises à jour", "the updates")} rows={2}>
        {(status) => (
          <div className="flex flex-col gap-6">
            <Outcome status={status} />
            {status.operation?.in_progress ? (
              <Progress status={status} stage={status.operation.stage} cause={status.operation.reason} />
            ) : (
              status.latest?.update_available && <Available status={status} release={status.latest} busy={busy} confirm={confirming.ask} />
            )}
            <Installed status={status} />
            {status.collectors.length > 0 && <Collectors status={status} busy={busy} ask={askCollectors} />}
            <Card title={t("Vérification automatique", "Automatic checks")} bodyClassName="p-5">
              <div className="flex flex-col gap-4">
                <Switch
                  label={t("Chercher une nouvelle version chaque jour", "Look for a new version every day")}
                  checked={status.checking_enabled}
                  disabled={status.checking_locked || busy}
                  onCheckedChange={(on) => void write(() => put(`${API}/settings`, { enabled: Boolean(on) }), t("Réglage enregistré", "Setting saved"))}
                />
                {status.checking_locked && <p className="m-0 text-sm text-pretty text-kumo-default">{t("La vérification est désactivée dans l’environnement de lancement.", "Update checks are disabled in the launch environment.")}</p>}
                <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Le serveur consulte les informations de version publiques, sans transmettre d’informations d’authentification ni d’identifiant d’instance. Rien ne s’installe sans votre accord.", "The server reads the public release information without sending credentials or an instance identifier. Nothing is installed without your agreement.")}</p>
                <Expandable title={t("Changer de canal", "Change channel")} summary={channelName(status.channel)}>
                  <p className="m-0 text-sm text-pretty text-kumo-subtle">{status.packaged ? t("Le canal est la ligne Suites, test ou stable, de /etc/apt/sources.list.d/twt-status.sources. Redémarrez le service après l’avoir changée.", "The channel is the Suites line, test or stable, of /etc/apt/sources.list.d/twt-status.sources. Restart the service after changing it.") : t("Recréez le conteneur avec l’étiquette :test pour le canal Test ou :stable pour le canal Stable. Conservez ses volumes et sa configuration.", "Recreate the container with the :test image tag for Test or :stable for Stable. Keep its volumes and configuration.")}</p>
                </Expandable>
              </div>
            </Card>
          </div>
        )}
      </Read>
      <ConfirmDialog
        open={confirming.open}
        close={confirming.close}
        title={t(`Mettre à jour vers ${confirming.target?.version ?? ""} ?`, `Update to ${confirming.target?.version ?? ""}?`)}
        text={data?.packaged ? t("Le serveur sauvegarde sa base SQLite, puis APT met à jour le paquet et redémarre le service. Aucun retour arrière n’est automatique : si la mise à jour échoue, cette page le dit et la sauvegarde est conservée.", "The server backs up its SQLite database, then APT updates the package and restarts the service. Nothing is rolled back automatically: if the update fails, this page says so and the backup is kept.") : t("Le serveur sauvegarde sa base SQLite, puis redémarre. Les vérifications et les pages de statut s’arrêtent quelques instants. Si la nouvelle version échoue, l’ancienne revient avec sa base.", "The server backs up its SQLite database, then restarts. Checks and status pages stop for a moment. If the new version fails, the previous one comes back with its database.")}
        action={t("Mettre à jour", "Update")}
        onConfirm={() => {
          const release = confirming.target;
          if (release) void write(() => post(`${API}/apply`, { confirm: true, digest: release.digest }));
        }}
      />
    </Page>
  );
}

/* ----------------------------------------------------------------------- Texts */

const channelName = (channel: Status["channel"]) => (channel === "stable" ? "Stable" : "Test");

const checkState = (state: CheckState): { label: string; tone: Tone } =>
  ({
    disabled: { label: t("Vérification désactivée", "Update checks disabled"), tone: "neutral" as const },
    pending: { label: t("Première vérification en attente", "Awaiting first check"), tone: "neutral" as const },
    failed: { label: t("Impossible de vérifier les mises à jour", "Unable to check for updates"), tone: "error" as const },
    available: { label: t("Mise à jour disponible", "Update available"), tone: "warning" as const },
    current: { label: t("À jour", "Up to date"), tone: "success" as const },
  })[state];

const checkFailure = (failure: Status["check"]["failure"]) => {
  switch (failure) {
    case "invalid":
      return t("Le canal de mise à jour a renvoyé des informations invalides.", "The update channel returned invalid information.");
    case "source":
      return t("La source APT de TWT Status est absente ou refusée.", "The TWT Status APT source is missing or not accepted.");
    case "held":
      return t("Le paquet est bloqué (apt-mark hold).", "The package is held back (apt-mark hold).");
    default:
      return t("Le canal de mise à jour est inaccessible.", "The update channel is unavailable.");
  }
};

const serverCause = (cause: Cause | PackageCause) =>
  ({
    source: t("Cause : la source APT de TWT Status est absente ou refusée.", "Cause: the TWT Status APT source is missing or not accepted."),
    refresh: t("Cause : APT n’a pas pu lire la source.", "Cause: APT could not read the source."),
    held: t("Cause : le paquet est bloqué (apt-mark hold).", "Cause: the package is held back (apt-mark hold)."),
    changed: t("Cause : la version disponible a changé.", "Cause: the available version has changed."),
    install: t("Cause : APT n’a pas pu installer le paquet.", "Cause: APT could not install the package."),
    health: t("Cause : la nouvelle version n’a pas réussi le contrôle de santé en 60 secondes.", "Cause: the new version did not pass its health check within 60 seconds."),
    interrupted: t("Cause : le service de mise à jour a été arrêté avant la fin.", "Cause: the update service was stopped before the end."),
    stop: t("Cause : Docker n’a pas pu arrêter le serveur actuel.", "Cause: Docker could not stop the current server."),
    backup: t("Cause : la base SQLite n’a pas pu être sauvegardée.", "Cause: the SQLite database could not be backed up."),
    create: t("Cause : Docker n’a pas pu créer le nouveau conteneur.", "Cause: Docker could not create the new container."),
    start: t("Cause : Docker n’a pas pu démarrer le nouveau conteneur.", "Cause: Docker could not start the new container."),
    exited: t("Cause : le nouveau serveur s’est arrêté avant de réussir le contrôle de santé.", "Cause: the new server stopped before passing its health check."),
    timeout: t("Cause : le nouveau serveur n’a pas réussi le contrôle de santé en 60 secondes.", "Cause: the new server did not pass its health check within 60 seconds."),
    health_check: t("Cause : le contrôle de santé du nouveau serveur n’a pas pu être exécuté.", "Cause: the health check of the new server could not be run."),
  })[cause];

/** As `serverCause`, for the causes whose wording names the server. */
const collectorCause = (cause: Cause) => {
  if (cause === "stop") return t("Cause : Docker n’a pas pu arrêter le collecteur actuel.", "Cause: Docker could not stop the current collector.");
  if (cause === "exited") return t("Cause : le nouveau collecteur s’est arrêté, le précédent a donc été restauré.", "Cause: the new collector stopped, so the previous one was restored.");
  if (cause === "health_check") return t("Cause : Docker n’a pas pu vérifier que le nouveau collecteur fonctionnait.", "Cause: Docker could not check that the new collector was running.");
  return serverCause(cause);
};

/** Why this server cannot replace itself, and what to do about it. */
const blocked = (reason: string): { why: string; action?: string } => {
  switch (reason) {
    case "recovery_needed":
      return { why: t("Terminez la restauration précédente sur l’hôte Docker avant de réessayer.", "Finish recovering the previous update on the Docker host before trying again.") };
    case "no_source":
      return { why: t("La mise à jour depuis cette page demande la source APT de TWT Status.", "Updates from this page need the TWT Status APT source."), action: t("Ajoutez-la sur le serveur, redémarrez le service, puis vérifiez à nouveau.", "Add it to the server, restart the service, then check again.") };
    case "disabled":
      return { why: t("Les mises à jour Docker ne sont pas activées au lancement du conteneur.", "Docker updates were not enabled when the container started."), action: t("Relancez le conteneur avec TWT_STATUS_DOCKER_UPDATES=1 et l’accès à Docker.", "Relaunch the container with TWT_STATUS_DOCKER_UPDATES=1 and access to Docker.") };
    case "no_socket":
      return { why: t("Le socket Docker n’est pas monté dans le conteneur.", "The Docker socket is not mounted in the container."), action: t("Relancez le conteneur avec le socket Docker monté en écriture.", "Relaunch the container with the Docker socket mounted read-write.") };
    case "socket_read_only":
      return { why: t("Le socket Docker est monté en lecture seule.", "The Docker socket is mounted read-only."), action: t("Relancez le conteneur avec le socket Docker monté en écriture.", "Relaunch the container with the Docker socket mounted read-write.") };
    case "socket_unavailable":
      return { why: t("La connexion à Docker par le socket a échoué.", "Cannot connect to Docker through the socket."), action: t("Vérifiez que Docker tourne et ajoutez au conteneur le groupe du socket.", "Check that Docker is running and add the socket’s group to the container.") };
    case "swarm":
      return { why: t("La mise à jour depuis l’interface est indisponible sur Docker Swarm.", "Updates from the interface are unavailable for Docker Swarm."), action: t("Mettez à jour le service avec Docker Swarm.", "Update the service with Docker Swarm.") };
    case "kubernetes":
      return { why: t("La mise à jour depuis l’interface est indisponible sur Kubernetes.", "Updates from the interface are unavailable for Kubernetes."), action: t("Mettez à jour le déploiement avec Kubernetes.", "Update the deployment with Kubernetes.") };
    case "not_docker":
      return { why: t("La mise à jour depuis l’interface est indisponible sur Podman.", "Updates from the interface are unavailable for Podman."), action: t("Mettez à jour le conteneur avec Podman.", "Update the container with Podman.") };
    case "container_unknown":
      return { why: t("Impossible d’identifier le conteneur TWT Status en cours d’exécution.", "Cannot identify the running TWT Status container."), action: t("Montez le socket du moteur Docker qui exécute ce conteneur.", "Mount the socket of the Docker engine running this container.") };
    case "data_not_mounted":
      return { why: t("Le répertoire de la base SQLite n’est pas sur un montage accessible en écriture.", "The SQLite database directory is not on a writable mount."), action: t("Placez les données dans un volume Docker ou un répertoire de l’hôte monté en écriture.", "Move the data to a Docker volume or a writable bind mount from the host.") };
    default:
      return { why: t("Cette configuration Docker ne permet pas la mise à jour depuis l’interface.", "This Docker configuration does not support updates from the interface."), action: t("Suivez le guide pour recréer un conteneur Docker compatible ou mettez-le à jour depuis l’hôte.", "Follow the guide to recreate a compatible Docker container or update it from the host.") };
  }
};

const guide = (packaged: boolean) =>
  packaged
    ? t("https://github.com/TWTCloud/twt-status/blob/main/docs/operations/debian.fr.md#mises-%C3%A0-jour", "https://github.com/TWTCloud/twt-status/blob/main/docs/operations/debian.en.md#updates")
    : t("https://github.com/TWTCloud/twt-status/blob/main/docs/operations/onboarding.fr.md#mises-%C3%A0-jour-docker", "https://github.com/TWTCloud/twt-status/blob/main/docs/operations/onboarding.en.md#docker-updates");

/** The version written into this console by the server that served it. */
const consoleVersion = () => {
  const written = document.querySelector<HTMLMetaElement>('meta[name="twt-status-version"]')?.content ?? "";
  return written.startsWith("__") ? "" : written;
};

/* ---------------------------------------------------------------------- Pieces */

/** What the last operation came to, and what stands in the way of the next one. */
function Outcome({ status }: { status: Status }) {
  const { operation, installed_version: installed } = status;
  const built = consoleVersion();
  const failures: Partial<Record<Stage, string>> = {
    rolled_back: t("La mise à jour a échoué. L’ancien conteneur et sa base ont été restaurés.", "The update failed. The previous container and its database were restored."),
    failed: status.packaged
      ? t("La mise à jour a échoué. Lisez journalctl -u twt-status-update sur le serveur.", "The update failed. Read journalctl -u twt-status-update on the server.")
      : t("La mise à jour a échoué. Consultez les journaux du conteneur auxiliaire sur l’hôte.", "The update failed. Check the update helper logs on the host."),
    rollback_failed: t("La restauration de l’ancien conteneur ou de sa base est incomplète. Consultez les journaux du conteneur auxiliaire sur l’hôte.", "The previous container or database could not be fully restored. Check the update helper logs on the host."),
  };
  const failure = operation && failures[operation.stage];
  return (
    <>
      {failure && <Banner variant="error" icon={<WarningCircleIcon size={18} weight="fill" />} title={failure} {...(operation?.reason ? { description: serverCause(operation.reason) } : {})} />}
      {operation?.stage === "succeeded" && <Banner variant="secondary" icon={<CheckCircleIcon size={18} weight="fill" className="text-kumo-success" />} title={t("La mise à jour est terminée.", "The update is complete.")} />}
      {status.docker_reason === "recovery_needed" && <Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title={blocked("recovery_needed").why} />}
      {built && built !== installed && (
        <Banner
          variant="alert"
          icon={<WarningIcon size={18} weight="fill" />}
          title={t(`Le serveur est passé en version ${installed}`, `The server is now on version ${installed}`)}
          description={t("Rechargez la page pour utiliser la console de cette version.", "Reload the page to use the console of that version.")}
          action={<Button variant="primary" onClick={() => window.location.reload()}>{t("Recharger", "Reload")}</Button>}
        />
      )}
    </>
  );
}

function Progress({ status, stage, cause }: { status: Status; stage: Stage; cause: Cause | PackageCause | null }) {
  const health: [Stage, string] = ["checking_health", t("Vérification de la santé du nouveau serveur", "Checking the health of the new server")];
  const steps: [Stage, string][] = status.packaged ? [
    ["preparing", t("Préparation de la mise à jour", "Preparing the update")],
    ["installing", t("Installation du paquet", "Installing the package")],
    health,
  ] : [
    ["pulling", t("Téléchargement de l’image vérifiée", "Downloading the verified image")],
    ["preparing", t("Préparation de la mise à jour", "Preparing the update")],
    ["stopping", t("Arrêt du serveur actuel", "Stopping the current server")],
    ["backing_up", t("Sauvegarde de la base SQLite", "Backing up the SQLite database")],
    ["recreating", t("Démarrage du nouveau conteneur", "Starting the new container")],
    health,
  ];
  const rank = steps.findIndex(([name]) => name === stage);
  const release = status.latest?.update_available ? status.latest.version : null;
  return (
    <Card title={release ? t(`Mise à jour vers ${release}`, `Updating to ${release}`) : t("Mise à jour en cours", "Update in progress")} bodyClassName="p-5">
      <div className="flex flex-col gap-5">
        {rank < 0 ? (
          <div role="status" className="flex flex-col gap-2 text-base">
            <span className="flex items-center gap-3 font-medium">
              <Loader size={16} aria-hidden="true" />
              {t("Restauration de l’ancien conteneur et de sa base…", "Restoring the previous container and database…")}
            </span>
            {cause && <span className="text-sm text-kumo-subtle">{serverCause(cause)}</span>}
          </div>
        ) : (
          <>
            <Meter label={t("Avancement", "Progress")} value={Math.round(((rank + 0.5) / steps.length) * 100)} customValue={t(`Étape ${rank + 1} sur ${steps.length}`, `Step ${rank + 1} of ${steps.length}`)} />
            <ol role="status" aria-live="polite" className="m-0 flex list-none flex-col gap-3 p-0">
              {steps.map(([name, label], i) => (
                <li key={name} className={cn("flex items-center gap-3 text-base", i > rank && "text-kumo-subtle")}>
                  <span className="inline-flex size-5 shrink-0 items-center justify-center">
                    {i < rank ? <CheckIcon size={16} weight="bold" className="text-kumo-success" /> : i === rank ? <Loader size={16} aria-hidden="true" /> : <span className="size-1.5 rounded-full bg-kumo-fill" />}
                  </span>
                  <span className={cn(i === rank && "font-medium")}>{label}{i === rank && "…"}</span>
                </li>
              ))}
            </ol>
          </>
        )}
        <p className="m-0 text-sm text-pretty text-kumo-subtle">{status.packaged ? t("Le serveur sera injoignable quelques instants. Cette page reprend toute seule. Aucun retour arrière n’est automatique ; la sauvegarde de la base est conservée.", "The server will be unreachable for a moment. This page carries on by itself. Nothing is rolled back automatically; the database backup is kept.") : t("Le serveur sera injoignable quelques instants. Cette page reprend toute seule. Si la nouvelle version échoue, l’ancienne revient avec sa base.", "The server will be unreachable for a moment. This page carries on by itself. If the new version fails, the previous one comes back with its database.")}</p>
      </div>
    </Card>
  );
}

function ServerCommand({ command, packaged, open }: { command: string; packaged: boolean; open?: boolean }) {
  if (!command) return null;
  const block = (
    <div className="flex flex-col gap-2">
      <p className="m-0 text-sm text-pretty text-kumo-subtle">{packaged ? t("Exécutez cette commande sur le serveur.", "Run this command on the server.") : t("Exécutez cette commande sur l’hôte Docker du serveur.", "Run this command on the server’s Docker host.")}</p>
      <CommandBlock text={command} primary={open ?? false} />
    </div>
  );
  return open ? block : <Expandable title={t("Mettre à jour depuis un terminal", "Update from a terminal")}>{block}</Expandable>;
}

/** Why the server cannot be replaced from here. */
function Blocked({ reason, packaged }: { reason: string; packaged: boolean }) {
  const { why, action } = blocked(reason);
  return (
    <Banner
      variant="alert"
      icon={<WarningIcon size={18} weight="fill" />}
      title={why}
      {...(action
        ? {
            description: (
              <>
                {action}{" "}
                <a className="underline underline-offset-2" href={guide(packaged)} target="_blank" rel="noopener noreferrer">{packaged ? t("Mises à jour APT", "APT updates") : t("Mises à jour Docker", "Docker updates")}<span className="sr-only">{t(" (nouvel onglet)", " (new tab)")}</span></a>
              </>
            ),
          }
        : {})}
    />
  );
}

function Available({ status, release, busy, confirm }: { status: Status; release: Release; busy: boolean; confirm: (release: Release) => void }) {
  return (
    <Card
      title={t(`Version ${release.version} disponible`, `Version ${release.version} available`)}
      control={status.can_apply && <Button size="sm" variant="primary" disabled={busy} onClick={() => confirm(release)}>{t("Mettre à jour", "Update")}</Button>}
      bodyClassName="p-5"
    >
      <div className="flex flex-col gap-5">
        <div>
          <h3 className="m-0 mb-2 text-base font-medium">{t("Nouveautés", "What’s new")}</h3>
          <p className="m-0 text-base whitespace-pre-wrap break-words text-kumo-default">{release.notes || t("Aucune note de version disponible.", "No release notes are available.")}</p>
        </div>
        {/* The recovery notice already stands at the top of the screen. */}
        {status.docker_reason && status.docker_reason !== "recovery_needed" && <Blocked reason={status.docker_reason} packaged={status.packaged} />}
        <ServerCommand command={status.manual_command} packaged={status.packaged} open={!status.can_apply} />
      </div>
    </Card>
  );
}

function Installed({ status }: { status: Status }) {
  const { check, latest } = status;
  const state = checkState(check.state);
  // Without a release to install, the terminal command and its reason have their place here.
  const alone = !latest?.update_available && !status.operation?.in_progress;
  return (
    <Card title={t("Version installée", "Installed version")} bodyClassName="p-5">
      <div className="flex flex-col gap-4">
        <DetailList
          rows={[
            { label: t("Serveur", "Server"), value: <span className="chiffres">{status.installed_version}</span> },
            { label: t("Canal", "Channel"), value: channelName(status.channel) },
            {
              label: t("Dernière version du canal", "Latest on this channel"),
              value: (
                <span className="flex flex-wrap items-center gap-2">
                  <span className="chiffres">{latest?.version ?? t("Inconnue", "Unknown")}</span>
                  <StatusBadge tone={state.tone}>{state.label}</StatusBadge>
                </span>
              ),
            },
            { label: t("Dernière vérification", "Last check"), value: check.at === null ? t("Jamais", "Never") : dateTime(check.at) },
            ...(status.collectors.length === 0 ? [{ label: t("Collecteurs", "Collectors"), value: t("Aucun ne signale une version différente du serveur.", "None reports a version different from the server.") }] : []),
          ]}
        />
        {check.state === "failed" && <p className="m-0 text-sm text-pretty text-kumo-danger">{checkFailure(check.failure)}</p>}
        {alone && status.docker_reason && status.docker_reason !== "recovery_needed" && <Blocked reason={status.docker_reason} packaged={status.packaged} />}
        {alone && <ServerCommand command={status.manual_command} packaged={status.packaged} />}
      </div>
    </Card>
  );
}

function Collectors({ status, busy, ask }: { status: Status; busy: boolean; ask: (collector?: number) => void }) {
  const updatable = status.collectors.filter((collector) => collector.updatable).length;
  return (
    <Card
      title={t("Collecteurs à mettre à jour", "Collectors to update")}
      text={t(
        `Ils ne sont pas dans la même version que le serveur (${status.installed_version}). Ceux installés avec l’accès aux mises à jour se mettent à jour d’ici ; pour les autres, lancez la commande sur leur hôte Docker.`,
        `They are not on the same version as the server (${status.installed_version}). Those installed with update access are updated from here; for the others, run the command on their Docker host.`,
      )}
      control={updatable > 1 && <Button size="sm" variant="primary" disabled={busy} onClick={() => ask()}>{t("Tout mettre à jour", "Update all")}</Button>}
      bodyClassName="p-0"
    >
      {status.collectors.map((collector) => {
        const pending = collector.request === "pending";
        return (
          <div key={collector.id} className="border-t border-kumo-hairline first:border-t-0">
            <Row title={collector.name} text={`version ${collector.version}`}>
              {pending && <StatusBadge tone="neutral" busy>{t("Mise à jour demandée", "Update requested")}</StatusBadge>}
              {!pending && collector.updatable && (
                <Button size="sm" variant="secondary" disabled={busy} aria-label={t(`Mettre à jour ${collector.name}`, `Update ${collector.name}`)} onClick={() => ask(collector.id)}>{t("Mettre à jour", "Update")}</Button>
              )}
            </Row>
            {collector.ahead && <p className="m-0 px-4 pb-3 text-sm text-pretty text-kumo-subtle">{t("Ce collecteur est plus récent que le serveur : il n’y a rien à installer dessus.", "This collector is newer than the server: there is nothing to install on it.")}</p>}
            {pending && <p className="m-0 px-4 pb-3 text-sm text-pretty text-kumo-subtle">{t("Le collecteur la lance à son prochain contact.", "The collector starts it at its next contact.")}</p>}
            {collector.updatable && collector.request === "failed" && (
              <div className="px-4 pb-3 text-sm text-pretty text-kumo-danger">
                <p className="m-0">{t("La mise à jour de ce collecteur a échoué.", "The update of this collector failed.")}</p>
                {collector.failure && <p className="m-0">{collectorCause(collector.failure)}</p>}
              </div>
            )}
            {collector.command && (
              <div className="px-4 pb-3">
                <Expandable title={t("Commande de mise à jour", "Update command")}>
                  <CommandBlock text={collector.command} />
                </Expandable>
              </div>
            )}
          </div>
        );
      })}
    </Card>
  );
}
