/** Every organisation of the server: what it uses and may use, open sign-up and what monitors may contact. */
import { Banner, Button, Input, InputArea, LinkButton, Switch, cn } from "@cloudflare/kumo";
import { BuildingsIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent, type ReactNode } from "react";
import { ApiError, get, put } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useCombined, useList, useResource } from "../data.ts";
import { count, number } from "../format.ts";
import { t } from "../i18n.ts";
import { LIMITS, limitProblem, quotaProblems, reached, readNetworks, readQuota, typedQuota, usedOf, type Limit, type Quota, type TypedQuota } from "../limits.ts";
import { href, useRoute } from "../route.ts";
import { useSession } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ConfirmDialog, EmptyState, fieldError, Header, NotFound, Page, Read, RouteTabs, StatusBadge } from "../ui.tsx";
import { refusedFields } from "./access.tsx";
import { platformOnly } from "./platform-settings.tsx";

const API = "/api/v1/platform/organisations";
const SIGN_UP = "/api/v1/platform/sign-up";
const TARGETS = "/api/v1/platform/target-policy";
const BASE = "/platform/organisations";

interface PlatformOrganisation {
  id: number;
  slug: string;
  name: string;
  suspended: boolean;
  quota: Quota;
  usage: { monitors: number; pages: number; collectors: number; fastest_interval_s: number | null; emails_today: number };
}

interface SignUp {
  open: boolean;
  quota: Quota;
}

interface TargetPolicy {
  enabled: boolean;
  denied_networks: string[];
}

export function PlatformOrganisations() {
  const { me } = useSession();
  const { segments } = useRoute();
  const tab = segments[2];
  const tabs = [
    { id: "", title: t("Utilisation", "Usage") },
    { id: "sign-up", title: t("Inscription", "Sign-up") },
    { id: "targets", title: t("Cibles autorisées", "Allowed targets") },
  ];
  useCrumb(tabs.find(({ id }) => id && id === tab)?.title);
  if (!me.platform_admin) return platformOnly();
  return (
    <Page narrow>
      <Header title="Organisations" text={t("Ce que chaque organisation utilise, et ce qu’elle peut utiliser. Aucune limite ne s’applique tant que vous n’en fixez pas.", "What each organisation uses, and what it may use. No limit applies until you set one.")} />
      <div className="mb-5">
        <RouteTabs base={BASE} tabs={tabs} />
      </div>
      {tab === "sign-up" ? <SignUpTab /> : tab === "targets" ? <TargetsTab /> : <UsageTab />}
    </Page>
  );
}

/* ----------------------------------------------------------------------- Usage */

const usageOf = ({ quota, usage }: PlatformOrganisation): { label: string; used: number; limit: number | null }[] => [
  { label: t("Moniteurs", "Monitors"), used: usage.monitors, limit: quota.max_monitors },
  { label: t("Pages", "Pages"), used: usage.pages, limit: quota.max_pages },
  { label: t("Collecteurs privés", "Private collectors"), used: usage.collectors, limit: quota.max_collectors },
  { label: t("E-mails du jour", "Emails today"), used: usage.emails_today, limit: quota.max_emails_per_day },
];

const COLUMNS = "md:grid md:grid-cols-[minmax(0,2fr)_repeat(4,minmax(0,1fr))] md:items-center md:gap-x-4";

function UsageTab() {
  const organisations = useList<PlatformOrganisation>(API);
  return (
    <Read resource={organisations} what={t("les organisations", "the organisations")} rows={4}>
      {(all) => {
        const [first] = all;
        if (!first) return <EmptyState icon={<BuildingsIcon size={40} className="text-kumo-subtle" />} title={t("Aucune organisation", "No organisation")} text={t("Elles apparaîtront ici dès leur création.", "They will show up here once created.")} />;
        return (
          <Card title={count(all.length, "organisation", "organisations")} bodyClassName="p-0">
            {/* Each value carries its own label for a screen reader and on a phone. */}
            <div aria-hidden="true" className={cn("hidden border-b border-kumo-hairline px-4 py-2.5 text-[13px] font-medium text-kumo-subtle", COLUMNS)}>
              <span>Organisation</span>
              {usageOf(first).map(({ label }) => <span key={label}>{label}</span>)}
            </div>
            <ul className="m-0 list-none p-0">
              {all.map((organisation) => (
                <li key={organisation.id} className={cn("relative border-t border-kumo-hairline px-4 py-3.5 first:border-t-0 hover:bg-kumo-tint", COLUMNS)}>
                  <div className="flex min-w-0 flex-wrap items-center gap-x-2.5 gap-y-1">
                    <a href={href(`${BASE}/${organisation.id}`)} className="min-w-0 text-base font-medium wrap-anywhere text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{organisation.name}</a>
                    {organisation.suspended && <SuspendedBadge />}
                  </div>
                  <dl className="m-0 max-md:mt-2 max-md:flex max-md:flex-col max-md:gap-1 md:contents">
                    {usageOf(organisation).map(({ label, used, limit }) => (
                      <div key={label} className="flex justify-between gap-4 text-sm md:block">
                        <dt className="text-kumo-subtle md:sr-only">{label}</dt>
                        <dd className={cn("chiffres m-0", reached(used, limit) ? "font-medium text-kumo-warning" : "text-kumo-default")}>{usedOf(used, limit)}</dd>
                      </div>
                    ))}
                  </dl>
                </li>
              ))}
            </ul>
          </Card>
        );
      }}
    </Read>
  );
}

const SuspendedBadge = () => <StatusBadge tone="neutral">{t("Suspendue", "Suspended")}</StatusBadge>;

/* ---------------------------------------------------------------------- Limits */

const limitName = (limit: Limit): string =>
  ({
    max_monitors: t("Moniteurs", "Monitors"),
    max_pages: t("Pages de statut", "Status pages"),
    max_collectors: t("Collecteurs privés", "Private collectors"),
    min_interval_s: t("Fréquence la plus courte, en secondes", "Shortest interval, in seconds"),
    max_emails_per_day: t("E-mails par jour", "Emails a day"),
  })[limit];

function usedNow(limit: Limit, usage: PlatformOrganisation["usage"]): string {
  if (limit === "min_interval_s")
    return usage.fastest_interval_s === null ? t("Aucun moniteur.", "No monitor.") : t(`Au plus court actuellement : ${number(usage.fastest_interval_s)} s.`, `Shortest now: ${number(usage.fastest_interval_s)} s.`);
  if (limit === "max_emails_per_day") return t(`Envoyés aujourd’hui : ${number(usage.emails_today)}.`, `Sent today: ${number(usage.emails_today)}.`);
  const used = { max_monitors: usage.monitors, max_pages: usage.pages, max_collectors: usage.collectors }[limit];
  return t(`Actuellement : ${number(used)}.`, `Now: ${number(used)}.`);
}

function QuotaFields({ typed, change, problems, usage, every = false }: { typed: TypedQuota; change: (typed: TypedQuota) => void; problems: Partial<Record<Limit, string>>; usage?: PlatformOrganisation["usage"]; every?: boolean }) {
  return (
    <div className="grid items-start gap-5 sm:grid-cols-2 [&_input]:w-full [&_input]:min-w-0">
      {LIMITS.map((limit) => (
        <Input
          key={limit}
          label={limitName(limit)}
          inputMode="numeric"
          autoComplete="off"
          placeholder={every ? "" : t("Sans limite", "No limit")}
          value={typed[limit]}
          onChange={(event) => change({ ...typed, [limit]: event.target.value })}
          {...(problems[limit] ? fieldError(problems[limit]) : usage ? { description: usedNow(limit, usage) } : {})}
        />
      ))}
    </div>
  );
}

/** The limits as typed, with what is wrong once a save was tried. */
function useQuota(initial: Quota) {
  const [typed, setTyped] = useState(() => typedQuota(initial));
  const [problems, setProblems] = useState<Partial<Record<Limit, string>>>({});
  return {
    typed,
    problems,
    change: (next: TypedQuota) => {
      setTyped(next);
      setProblems({});
    },
    /** The limits to send, or nothing when one of them is wrong. */
    read: (every = false): Quota | undefined => {
      const found = quotaProblems(typed, every);
      setProblems(found);
      return Object.keys(found).length === 0 ? readQuota(typed) : undefined;
    },
    refuse: (error: unknown) => {
      const refused = refusedFields(error);
      setProblems(Object.fromEntries(LIMITS.filter((limit) => refused[limit]).map((limit) => [limit, limitProblem(limit, refused[limit] as string)])));
    },
  };
}

const Save = ({ busy }: { busy: boolean }) => (
  <div className="flex justify-end"><Button type="submit" variant="primary" loading={busy}>{t("Enregistrer", "Save")}</Button></div>
);

export function PlatformOrganisationDetail({ id }: { id: number }) {
  const { me } = useSession();
  const resource = useResource<PlatformOrganisation>(me.platform_admin ? `${API}/${id}` : null);
  if (!me.platform_admin) return platformOnly();
  if (resource.error instanceof ApiError && resource.error.status === 404)
    return <NotFound title={t("Cette organisation n’existe pas", "This organisation does not exist")} back={BASE} label={t("Voir les organisations", "View organisations")} />;
  return (
    <Page narrow>
      <Read resource={resource} what={t("l’organisation", "the organisation")} rows={3}>
        {(organisation) => <Detail organisation={organisation} reload={resource.reload} />}
      </Read>
    </Page>
  );
}

function Detail({ organisation, reload }: { organisation: PlatformOrganisation; reload: () => void }) {
  const session = useSession();
  const { id, name, suspended, usage } = organisation;
  const quota = useQuota(organisation.quota);
  const [asking, setAsking] = useState(false);
  const [busy, run] = useAction();
  useCrumb(name);

  const save = async (event: FormEvent) => {
    event.preventDefault();
    const limits = quota.read();
    if (limits && (await run(() => put(`${API}/${id}/quota`, limits), t("Limites enregistrées", "Limits saved"), quota.refuse))) reload();
  };

  const suspend = async (next: boolean) => {
    if (!(await run(() => put(`${API}/${id}/status`, { suspended: next }), next ? t("Organisation suspendue", "Organisation suspended") : t("Organisation réactivée", "Organisation resumed")))) return;
    reload();
    // The administrator may be a member: the menu lists only the organisations that can be opened.
    await session.reload();
  };

  return (
    <>
      <Header title={name} {...(suspended ? { badge: <SuspendedBadge /> } : {})} text={<span className="donnee">{organisation.slug}</span>} />
      <div className="flex flex-col gap-6">
        {suspended && (
          <Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title={t("Cette organisation est suspendue", "This organisation is suspended")} description={t("Ses contrôles sont arrêtés, ses pages sont hors ligne et ses membres ne peuvent plus l’ouvrir.", "Its checks are stopped, its pages are offline and its members cannot open it.")} />
        )}
        <form noValidate onSubmit={(event) => void save(event)} className="flex flex-col gap-6">
          <Card title={t("Limites", "Limits")} text={t("Laissez un champ vide pour ne fixer aucune limite.", "Leave a field empty for no limit.")} bodyClassName="p-5">
            <QuotaFields typed={quota.typed} change={quota.change} problems={quota.problems} usage={usage} />
            <p className="mt-5 mb-0 text-sm text-pretty text-kumo-subtle">{t("Baisser une limite ne supprime rien : l’organisation garde ce qu’elle a et ne peut plus rien ajouter. La fréquence la plus courte s’applique à la prochaine modification de chaque moniteur.", "Lowering a limit deletes nothing: the organisation keeps what it has and cannot add more. The shortest interval applies at the next change of each monitor.")}</p>
          </Card>
          <Save busy={busy} />
        </form>
        <Card title="Suspension" bodyClassName="flex-row flex-wrap items-center justify-between gap-4 p-5">
          <p className="m-0 min-w-0 flex-1 basis-72 text-base text-pretty text-kumo-subtle">
            {suspended ? t("Rien n’a été supprimé. La réactiver relance ses contrôles et remet ses pages en ligne.", "Nothing was deleted. Resuming it restarts its checks and puts its pages back online.") : t("Les contrôles s’arrêtent, les pages passent hors ligne et les membres perdent l’accès. Rien n’est supprimé.", "Checks stop, pages go offline and members lose access. Nothing is deleted.")}
          </p>
          {suspended
            ? <Button variant="secondary" disabled={busy} onClick={() => void suspend(false)}>{t("Réactiver", "Resume")}</Button>
            : <Button variant="secondary-destructive" disabled={busy} onClick={() => setAsking(true)}>{t("Suspendre…", "Suspend…")}</Button>}
        </Card>
      </div>
      <ConfirmDialog
        open={asking}
        close={() => setAsking(false)}
        danger
        title={t(`Suspendre « ${name} » ?`, `Suspend “${name}”?`)}
        text={t("Ses contrôles s’arrêtent, ses pages de statut répondent « introuvable » et ses membres ne peuvent plus l’ouvrir. Vous pourrez la réactiver ici.", "Its checks stop, its status pages answer “not found” and its members can no longer open it. You can resume it here.")}
        action={t("Suspendre l’organisation", "Suspend the organisation")}
        onConfirm={() => void suspend(true)}
      />
    </>
  );
}

/* --------------------------------------------------------------------- Sign-up */

function SignUpTab() {
  const resource = useCombined("platform-sign-up", async () => {
    const [signUp, targets] = await Promise.all([get<SignUp>(SIGN_UP), get<TargetPolicy>(TARGETS)]);
    return { signUp, guarded: targets.enabled };
  });
  return (
    <Read resource={resource} what={t("les réglages d’inscription", "the sign-up settings")} rows={2}>
      {({ signUp, guarded }) => <SignUpForm signUp={signUp} guarded={guarded} />}
    </Read>
  );
}

function SignUpForm({ signUp, guarded }: { signUp: SignUp; guarded: boolean }) {
  const [open, setOpen] = useState(signUp.open);
  const quota = useQuota(signUp.quota);
  const [busy, run] = useAction();

  const save = async (event: FormEvent) => {
    event.preventDefault();
    const limits = quota.read(open);
    if (limits) await run(() => put(SIGN_UP, { open, quota: limits }), t("Réglages d’inscription enregistrés", "Sign-up settings saved"), quota.refuse);
  };

  return (
    <form noValidate onSubmit={(event) => void save(event)} className="flex flex-col gap-6">
      {!guarded && (
        <Banner
          variant="alert"
          icon={<WarningIcon size={18} weight="fill" />}
          title={t("Protégez d’abord les cibles", "Protect the targets first")}
          description={t("Sans la protection « Cibles autorisées », le moniteur ou le webhook d’un inconnu peut atteindre des adresses privées depuis ce serveur et depuis les collecteurs partagés.", "Without the “Allowed targets” protection, the monitor or webhook of a stranger can reach private addresses from this server and from the shared collectors.")}
          action={<LinkButton href={href(`${BASE}/targets`)} variant="primary">{t("Régler les cibles", "Set the targets")}</LinkButton>}
        />
      )}
      <Card title={t("Inscription libre", "Open sign-up")} bodyClassName="p-5">
        <div className="flex flex-col gap-3">
          <Switch label={t("Tout le monde peut s’inscrire", "Anyone may sign up")} checked={open} onCheckedChange={(on) => { setOpen(Boolean(on)); quota.change(quota.typed); }} />
          <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Toute personne qui a une adresse e-mail peut créer un compte et une organisation. Il faut un relais d’e-mails et la connexion par mot de passe.", "Anyone with an email address can create an account and one organisation. It needs a mail relay and password sign-in.")}</p>
        </div>
      </Card>
      <Card title={t("Limites des organisations créées ainsi", "Limits of the organisations created this way")} text={t("Toutes sont nécessaires pour ouvrir l’inscription. Les organisations existantes ne changent pas.", "All are needed to open sign-up. Existing organisations do not change.")} bodyClassName="p-5">
        <QuotaFields typed={quota.typed} change={quota.change} problems={quota.problems} every={open} />
      </Card>
      <Save busy={busy} />
    </form>
  );
}

/* --------------------------------------------------------------------- Targets */

function TargetsTab() {
  const resource = useResource<TargetPolicy>(TARGETS);
  return (
    <Read resource={resource} what={t("les cibles autorisées", "the allowed targets")} rows={2}>
      {(policy) => <TargetsForm policy={policy} />}
    </Read>
  );
}

const Point = ({ children }: { children: ReactNode }) => <li className="text-pretty">{children}</li>;

function TargetsForm({ policy }: { policy: TargetPolicy }) {
  const [enabled, setEnabled] = useState(policy.enabled);
  const [networks, setNetworks] = useState(policy.denied_networks.join("\n"));
  const [refused, setRefused] = useState(false);
  const [busy, run] = useAction();

  const save = async (event: FormEvent) => {
    event.preventDefault();
    setRefused(false);
    let saved: TargetPolicy | undefined;
    await run(
      async () => {
        saved = await put<TargetPolicy>(TARGETS, { enabled, denied_networks: readNetworks(networks) });
      },
      t("Cibles autorisées enregistrées", "Allowed targets saved"),
      (error) => setRefused("denied_networks" in refusedFields(error)),
    );
    // The server writes each network in its shortest form.
    if (saved) setNetworks(saved.denied_networks.join("\n"));
  };

  return (
    <form noValidate onSubmit={(event) => void save(event)} className="flex flex-col gap-6">
      <Card title={t("Ce que les moniteurs et les canaux peuvent contacter", "What monitors and channels may contact")} text={t("Depuis ce serveur et les collecteurs partagés, pour toutes les organisations. Les collecteurs privés ne sont pas concernés.", "From this server and the shared collectors, for every organisation. Private collectors are not concerned.")} bodyClassName="p-5">
        <div className="flex flex-col gap-5">
          <Switch label={t("Refuser les adresses privées, locales et réservées", "Refuse private, local and reserved addresses")} checked={enabled} onCheckedChange={(on) => setEnabled(Boolean(on))} />
          <InputArea
            label={t("Autres réseaux à refuser", "Other networks to refuse")}
            required={false}
            rows={3}
            className="font-mono"
            placeholder="198.51.100.0/24"
            spellCheck={false}
            value={networks}
            onChange={(event) => { setNetworks(event.target.value); setRefused(false); }}
            {...(refused
              ? fieldError(t("Au plus 64 adresses ou réseaux, un par ligne, par exemple 198.51.100.0/24.", "At most 64 addresses or networks, one a line, for example 198.51.100.0/24."))
              : { description: enabled ? t("Une adresse ou un réseau par ligne, par exemple les adresses publiques de cette plateforme.", "One address or network a line, for example the public addresses of this platform.") : t("Sans effet tant que la protection est éteinte.", "No effect while the protection is off.") })}
          />
        </div>
      </Card>
      <Card title={t("Quand la protection est active", "While the protection is on")} bodyClassName="p-5">
        <ul className="m-0 flex list-disc flex-col gap-2 pl-5 text-base marker:text-kumo-subtle">
          <Point>{t("Mettez d’abord à jour les collecteurs partagés, car une version antérieure ne reçoit plus de moniteur.", "Update the shared collectors first: an earlier version no longer receives any monitor.")}</Point>
          <Point>{t("Les moniteurs Kafka, Tailscale, HTTP par proxy, Docker par socket local et DNS à plus de 4 serveurs échouent, sauf sur un collecteur privé.", "Kafka, Tailscale, HTTP through a proxy, Docker through the local socket and DNS with more than 4 servers fail, except on a private collector.")}</Point>
          <Point>{t("Un même hôte reçoit au plus 12 contrôles par minute de tout le serveur. Les suivants attendent leur tour.", "One host receives at most 12 checks a minute from the whole server. The next ones wait for their turn.")}</Point>
          <Point>{t("Un moniteur HTTP suit au plus 10 redirections.", "An HTTP monitor follows at most 10 redirects.")}</Point>
        </ul>
      </Card>
      <Save busy={busy} />
    </form>
  );
}
