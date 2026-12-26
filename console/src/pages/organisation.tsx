/** The organisation's settings and audit log, the list of organisations, and one's own account. */
import { Badge, Button, Collapsible, Combobox, Input, LinkButton, Select, cn } from "@cloudflare/kumo";
import { BuildingsIcon, CaretRightIcon, ClockCounterClockwiseIcon, PlusIcon } from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { get, getAll, patch, post, remove, type Paginated } from "../api.ts";
import { useCombined, useResource } from "../data.ts";
import { accountTimeZone, count, dateTime } from "../format.ts";
import { t } from "../i18n.ts";
import { go, href } from "../route.ts";
import { organisationRoleNames, rememberOrganisation, roleName, useCan, useSession } from "../session.ts";
import { announce, useAction } from "../toast.ts";
import { Card, ClassicLink, CommandBlock, ConfirmDialog, CopyValue, DetailList, EmptyState, Expandable, fieldError, FormDialog, Header, NoAccess, Page, Read, SecretField } from "../ui.tsx";
import { onField, permissionName, refusedFields } from "./access.tsx";

/* ------------------------------------------------------------------ Shared fields */

function TimeZoneField({ label, help, value, onChange }: { label: string; help?: string; value: string; onChange: (zone: string) => void }) {
  const known = [...new Set(["Europe/Paris", ...Intl.supportedValuesOf("timeZone"), "UTC"])];
  // A zone saved under an older name stays selectable.
  const zones = known.includes(value) ? known : [value, ...known];
  return (
    <Combobox items={zones} value={value} onValueChange={(zone) => zone && onChange(String(zone))} label={label} {...(help ? { description: help } : {})}>
      <Combobox.TriggerValue className="w-full" />
      <Combobox.Content>
        <Combobox.Input placeholder={t("Chercher une ville", "Search for a city")} aria-label={t("Chercher un fuseau horaire", "Search for a time zone")} />
        <Combobox.Empty>{t("Aucun fuseau de ce nom.", "No time zone by that name.")}</Combobox.Empty>
        <Combobox.List>{(zone: string) => <Combobox.Item key={zone} value={zone}>{zone}</Combobox.Item>}</Combobox.List>
      </Combobox.Content>
    </Combobox>
  );
}

/** The server's rule for the identifier in addresses. */
const validSlug = (slug: string) => slug.length <= 64 && /^[a-z0-9]([a-z0-9-]*[a-z0-9])?$/.test(slug);
const slugOf = (name: string) =>
  name.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "").replace(/[^a-z0-9]+/g, "-").replace(/^-+/, "").slice(0, 64).replace(/-+$/, "");
const slugRule = () => t("Des lettres minuscules, des chiffres et des tirets.", "Lower-case letters, digits and hyphens.");
const slugTaken = () => t("Cet identifiant est déjà pris.", "This identifier is already taken.");

/* ----------------------------------------------------------------------- Settings */

interface OrganisationSettings {
  slug: string;
  name: string;
  time_zone: string;
  audit_retention_days: number;
  /** `null` when no channel is ticked by default, and when several are. */
  default_channel_id: number | null;
}

interface Channel {
  id: number;
  name: string;
  default: boolean;
}

export function Settings() {
  const manage = useCan("manage_organisation");
  const data = useCombined(manage ? "settings" : null, async () => {
    const [settings, channels] = await Promise.all([get<OrganisationSettings>("/api/v1/organisation"), getAll<Channel>("/api/v1/notifications")]);
    return { settings, channels };
  });

  if (!manage) return <NoAccess title={t("Vous ne modifiez pas les réglages de l’organisation", "You do not change the organisation’s settings")} />;

  return (
    <Page narrow>
      <Read resource={data} what={t("les réglages", "the settings")} rows={4}>
        {({ settings, channels }) => <SettingsForm settings={settings} channels={channels} />}
      </Read>
    </Page>
  );
}

function SettingsForm({ settings, channels }: { settings: OrganisationSettings; channels: Channel[] }) {
  const { reload } = useSession();
  const canDelete = useCan("delete_organisation");
  const defaults = channels.filter((channel) => channel.default).length;
  const initialChannel = settings.default_channel_id !== null ? String(settings.default_channel_id) : defaults > 1 ? "keep" : "none";
  const [saved, setSaved] = useState({ name: settings.name, slug: settings.slug, channel: initialChannel });
  const [name, setName] = useState(settings.name);
  const [slug, setSlug] = useState(settings.slug);
  const [zone, setZone] = useState(settings.time_zone);
  const [channel, setChannel] = useState(initialChannel);
  const [days, setDays] = useState(String(settings.audit_retention_days));
  const [refused, setRefused] = useState<Record<string, string>>({});
  const [deleting, setDeleting] = useState(false);
  const [typed, setTyped] = useState("");
  const [busy, run] = useAction();

  const nameProblem = !name.trim() ? t("Donnez un nom.", "Give it a name.") : refused["name"] ? t("Valeur refusée.", "Value refused.") : undefined;
  const slugProblem = refused["slug"] === "slug_in_use" ? slugTaken() : !validSlug(slug) || refused["slug"] ? slugRule() : undefined;
  const daysProblem = !/^[1-9]\d*$/.test(days) || refused["audit_retention_days"] ? t("Un nombre entier de jours, 1 au moins.", "A whole number of days, at least 1.") : undefined;

  const save = async (event: FormEvent) => {
    event.preventDefault();
    setRefused({});
    if (!name.trim() || !validSlug(slug) || !/^[1-9]\d*$/.test(days)) return;
    const done = await run(
      () => onField(() => patch("/api/v1/organisation", {
        name: name.trim(),
        slug,
        time_zone: zone,
        audit_retention_days: Number(days),
        ...(channel === saved.channel || channel === "keep" ? {} : { default_channel_id: channel === "none" ? null : Number(channel) }),
      }), { slug_in_use: "slug" }),
      t("Réglages enregistrés", "Settings saved"),
      (error) => setRefused(refusedFields(error)),
    );
    if (!done) return;
    const renamed = slug !== saved.slug || name.trim() !== saved.name;
    setSaved({ name: name.trim(), slug, channel });
    if (renamed) {
      // The menu and the next requests must follow the new name and address.
      rememberOrganisation(slug);
      await reload();
    }
  };

  const erase = async () => {
    if (await run(() => remove("/api/v1/organisation", { confirm: saved.name }), t("Organisation supprimée", "Organisation deleted"))) {
      go("/organisations");
      await reload();
    }
  };

  return (
    <>
      <Header title={t("Réglages", "Settings")} text={t(`Ils s’appliquent à toute l’organisation « ${saved.name} ».`, `They apply to the whole organisation “${saved.name}”.`)} />
      <form noValidate className="flex flex-col gap-6" onSubmit={save}>
        <Card title="Organisation" bodyClassName="p-5">
          <div className="flex flex-col gap-5">
            <Input label={t("Nom", "Name")} maxLength={128} value={name} onChange={(event) => { setName(event.target.value); setRefused({}); }} {...fieldError(nameProblem)} />
            <TimeZoneField
              label={t("Fuseau horaire des maintenances", "Time zone of maintenance windows")}
              help={t("Une maintenance prévue à 22:00 commence à 22:00 dans ce fuseau, été comme hiver.", "Maintenance set for 22:00 starts at 22:00 in this zone, summer and winter.")}
              value={zone}
              onChange={setZone}
            />
            {channels.length > 0 && (
              <Select
                label={t("Canal coché d’office", "Channel ticked by default")}
                className="w-full"
                value={channel}
                onValueChange={(value) => setChannel(String(value))}
                items={{
                  ...(initialChannel === "keep" ? { keep: t(`Garder les ${defaults} canaux actuels`, `Keep the ${defaults} current channels`) } : {}),
                  none: t("Aucun", "None"),
                  ...Object.fromEntries(channels.map((item) => [String(item.id), item.name])),
                }}
                description={t("Pour les prochains moniteurs. Vous pourrez le décocher à chaque fois.", "For the next monitors. You can untick it each time.")}
              />
            )}
            <Expandable title={t("Adresse et journal", "Address and audit log")}>
              <Input
                label={t("Identifiant dans l’adresse", "Identifier in the address")}
                className="font-mono"
                value={slug}
                onChange={(event) => { setSlug(event.target.value); setRefused({}); }}
                {...(slugProblem
                  ? fieldError(slugProblem)
                  : { description: slug !== saved.slug ? t("Les liens enregistrés vers cette administration ne fonctionneront plus.", "Saved links to this administration will stop working.") : t("Il figure dans les adresses de l’administration et de l’API.", "It appears in the addresses of the administration and the API.") })}
              />
              <Input label={t("Garder le journal, en jours", "Keep the audit log, in days")} inputMode="numeric" className="sm:w-40" value={days} onChange={(event) => { setDays(event.target.value); setRefused({}); }} {...fieldError(daysProblem)} />
            </Expandable>
          </div>
        </Card>
        <div className="flex justify-end"><Button type="submit" variant="primary" disabled={busy}>{t("Enregistrer", "Save")}</Button></div>
      </form>
      {canDelete && (
        <Card title={t("Supprimer l’organisation", "Delete the organisation")} className="mt-8" bodyClassName="flex-row flex-wrap items-center justify-between gap-4 p-5">
          <p className="m-0 min-w-0 flex-1 basis-72 text-base text-pretty text-kumo-subtle">{t("Ses moniteurs, son historique, ses pages, ses canaux et ses jetons sont effacés.", "Its monitors, history, pages, channels and tokens are erased.")}</p>
          <Button variant="secondary-destructive" onClick={() => setDeleting(true)}>{t("Supprimer…", "Delete…")}</Button>
        </Card>
      )}
      <ConfirmDialog
        open={deleting}
        close={() => { setDeleting(false); setTyped(""); }}
        danger
        title={t(`Supprimer « ${saved.name} » ?`, `Delete “${saved.name}”?`)}
        action={t("Supprimer l’organisation", "Delete the organisation")}
        disabled={typed !== saved.name}
        text={t("Ses moniteurs, ses pages, ses canaux, ses jetons et tout l’historique sont effacés. Rien ne peut être récupéré.", "Its monitors, pages, channels, tokens and all history are erased. Nothing can be recovered.")}
        onConfirm={() => void erase()}
      >
        <Input
          label={<>{t("Écrivez", "Type")} <span className="font-semibold">{saved.name}</span> {t("pour confirmer", "to confirm")}</>}
          aria-label={t(`Écrivez ${saved.name} pour confirmer`, `Type ${saved.name} to confirm`)}
          autoComplete="off"
          value={typed}
          onChange={(event) => setTyped(event.target.value)}
        />
      </ConfirmDialog>
    </>
  );
}

/* ---------------------------------------------------------------------- Audit log */

type AuditDetail =
  | { kind: "role_changed"; name: string; before: string[]; after: string[] }
  | { kind: "role_assigned"; before: string | null; after: string | null; before_name?: string | null; after_name?: string | null };

interface AuditEntry {
  id: number;
  actor_kind: string;
  actor_id: number;
  resource: string;
  resource_id: number | null;
  action: string;
  occurred_at: number;
  provider?: string | null;
  detail?: AuditDetail | null;
}

const resourceName = (resource: string): string =>
  ({
    organisation: "Organisation",
    role: t("Rôle", "Role"),
    membership: t("Membre", "Member"),
    invitation: "Invitation",
    token: t("Jeton", "Token"),
    monitor: t("Moniteur", "Monitor"),
    group: t("Groupe", "Group"),
    tag: t("Étiquette", "Tag"),
    maintenance: "Maintenance",
    channel: t("Canal de notification", "Notification channel"),
    page: "Page",
    component: t("Composant", "Component"),
    incident: "Incident",
    collector: t("Collecteur", "Collector"),
    identity: t("Fournisseur d’identité", "Identity provider"),
  })[resource] ?? resource;

const actionName = (action: string): string =>
  ({
    created: t("Création", "Creation"),
    updated: t("Modification", "Change"),
    deleted: t("Suppression", "Deletion"),
    revoked: t("Révocation", "Revocation"),
    accepted: t("Acceptation", "Acceptance"),
    paused: t("Mise en pause", "Pause"),
    resumed: t("Reprise", "Resumption"),
    started: t("Démarrage", "Start"),
    ended: t("Fin", "End"),
    tested: t("Test", "Test"),
    linked: t("Liaison", "Link"),
    unlinked: t("Suppression de la liaison", "Unlinking"),
    signed_in: t("Connexion", "Sign-in"),
    "incident.create": t("Création", "Creation"),
    "incident.edit": t("Modification", "Change"),
    "incident.publish": t("Publication", "Publication"),
    "incident.resolve": t("Résolution", "Resolution"),
    "incident.template.create": t("Création d’un gabarit", "Template creation"),
    "incident.template.edit": t("Modification d’un gabarit", "Template change"),
    "incident.update.create": t("Ajout d’une mise à jour", "Update added"),
    "maintenance.announce": t("Publication d’une annonce", "Announcement published"),
    "maintenance.withdraw": t("Retrait d’une annonce", "Announcement withdrawn"),
    "page.create": t("Création", "Creation"),
    "page.update": t("Modification", "Change"),
    "page.publish": t("Publication", "Publication"),
    "page.unpublish": t("Dépublication", "Unpublication"),
    "page.delete": t("Suppression", "Deletion"),
    "page.group.create": t("Création d’un groupe", "Group creation"),
    "page.group.update": t("Modification d’un groupe", "Group change"),
    "page.group.delete": t("Suppression d’un groupe", "Group deletion"),
    "page.group.reorder": t("Réorganisation des groupes", "Groups reordered"),
    "page.component.create": t("Création d’un composant", "Component creation"),
    "page.component.update": t("Modification d’un composant", "Component change"),
    "page.component.delete": t("Suppression d’un composant", "Component deletion"),
    "page.component.reorder": t("Réorganisation des composants", "Components reordered"),
    "page.component.override": t("Modification d’un état forcé", "Forced state change"),
  })[action] ?? action;

export function AuditLog() {
  const read = useCan("read_audit");
  const manage = useCan("manage_organisation");
  const manageMembers = useCan("manage_members");
  const readTokens = useCan("read_tokens");
  const first = useResource<Paginated<AuditEntry>>(read ? "/api/v1/audit?limit=50" : null);
  const settings = useResource<OrganisationSettings>(read && manage ? "/api/v1/organisation" : null);
  // The log carries numbers: the lists this role may read give them names.
  const names = useCombined(read ? "audit-names" : null, async () => {
    const [members, tokens] = await Promise.all([
      manageMembers ? getAll<{ account_id: number; email: string }>("/api/v1/members") : [],
      readTokens ? getAll<{ id: number; name: string }>("/api/v1/tokens") : [],
    ]);
    return { members, tokens };
  });
  const [older, setOlder] = useState<{ items: AuditEntry[]; next: Paginated<AuditEntry>["next_cursor"] }>();
  const [busy, run] = useAction();

  if (!read) return <NoAccess title={t("Vous ne consultez pas le journal", "You do not read the audit log")} />;

  const author = (entry: AuditEntry) => {
    if (entry.actor_kind === "token") {
      const token = names.data?.tokens.find((item) => item.id === entry.actor_id);
      return token ? t(`Jeton « ${token.name} »`, `Token “${token.name}”`) : t(`Jeton nº ${entry.actor_id}`, `Token no. ${entry.actor_id}`);
    }
    return names.data?.members.find((item) => item.account_id === entry.actor_id)?.email ?? t(`Compte nº ${entry.actor_id}`, `Account no. ${entry.actor_id}`);
  };

  const days = settings.data?.audit_retention_days;
  const kept = days === undefined ? "" : ` ${t(`Gardé ${days} jours.`, `Kept for ${days} days.`)}`;

  return (
    <Page>
      <Header title={t("Journal", "Audit log")} text={t("Qui a changé quoi dans cette organisation.", "Who changed what in this organisation.") + kept} />
      <Read resource={first} what={t("le journal", "the audit log")} rows={6}>
        {(page) => {
          const entries = [...page.items, ...(older?.items ?? [])];
          const next = older ? older.next : page.next_cursor;
          const more = () => run(async () => {
            const following = await get<Paginated<AuditEntry>>(`/api/v1/audit?limit=50&cursor=${encodeURIComponent(String(next))}`);
            setOlder((old) => ({ items: [...(old?.items ?? []), ...following.items], next: following.next_cursor }));
          });
          return entries.length === 0 ? (
            <EmptyState icon={<ClockCounterClockwiseIcon size={40} className="text-kumo-subtle" />} title={t("Rien pour le moment", "Nothing yet")} text={t("Les changements apparaîtront ici.", "Changes will show up here.")} />
          ) : (
            <Card
              title={t("Changements", "Changes")}
              bodyClassName="p-0"
              {...(next != null ? { footer: <Button size="sm" variant="secondary" disabled={busy} onClick={() => void more()}>{t("Voir les plus anciens", "Show older ones")}</Button> } : {})}
            >
              <ul className="m-0 list-none p-0">{entries.map((entry) => <AuditLine key={entry.id} entry={entry} author={author(entry)} />)}</ul>
            </Card>
          );
        }}
      </Read>
    </Page>
  );
}

function AuditLine({ entry, author }: { entry: AuditEntry; author: string }) {
  const [open, setOpen] = useState(false);
  const detail = entry.detail;
  const rights = (list: string[]) => list.map(permissionName).join(" ; ");
  const role = (key: string | null, name?: string | null) => (key === null && !name ? t("Aucun", "None") : roleName(key ?? "", name));
  const change = detail?.kind === "role_changed" ? { before: rights(detail.before), after: rights(detail.after) }
    : detail?.kind === "role_assigned" ? { before: role(detail.before, detail.before_name), after: role(detail.after, detail.after_name) }
      : null;
  // Dotted codes name their own family, which is what the line is about.
  const resource = resourceName(entry.action.includes(".") ? (entry.action.split(".")[0] ?? entry.resource) : entry.resource);
  const object = detail?.kind === "role_changed" ? `${resource} « ${detail.name} »`
    : entry.provider ? `${resource} « ${entry.provider} »`
      : entry.resource_id !== null ? `${resource} nº ${entry.resource_id}` : resource;
  return (
    <li className="border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
      <Collapsible.Root open={open} onOpenChange={setOpen}>
        <div className="flex flex-wrap items-baseline gap-x-5 gap-y-1">
          <div className="min-w-0 flex-1 basis-72 text-base"><span className="font-medium">{actionName(entry.action)}</span> <span className="break-words text-kumo-subtle">{object}</span></div>
          <span className="text-sm break-all text-kumo-subtle sm:w-56">{author}</span>
          <span className="chiffres text-sm text-kumo-subtle sm:w-40 sm:text-right">{dateTime(entry.occurred_at)}</span>
        </div>
        {change && (
          <>
            <Collapsible.Trigger render={<Button variant="ghost" size="sm" className="mt-1 -ml-2.5"><CaretRightIcon size={12} className={cn("transition-transform duration-200", open && "rotate-90")} />{t("Voir le changement", "Show the change")}</Button>} />
            <Collapsible.Panel><DetailList className="pt-2 pb-1 sm:max-w-[640px]" rows={[{ label: t("Avant", "Before"), value: change.before }, { label: t("Après", "After"), value: change.after }]} /></Collapsible.Panel>
          </>
        )}
      </Collapsible.Root>
    </li>
  );
}

/* ------------------------------------------------------------------ Organisations */

export function Organisations() {
  const { me, organisation, choose } = useSession();
  const create = me.can_create_organisations;
  return (
    <Page narrow>
      <Header
        title={t("Vos organisations", "Your organisations")}
        text={t("Chacune a ses moniteurs, ses pages et ses membres.", "Each has its own monitors, pages and members.")}
        actions={create && <LinkButton href={href("/organisations/new")} variant="primary" icon={PlusIcon}>{t("Créer une organisation", "Create an organisation")}</LinkButton>}
      />
      {me.organisations.length === 0 ? (
        <EmptyState icon={<BuildingsIcon size={40} className="text-kumo-subtle" />} title={t("Vous n’avez pas d’organisation", "You have no organisation")} text={t("Demandez une invitation à un membre, ou créez votre organisation.", "Ask a member for an invitation, or create your organisation.")}>
          <LinkButton href={href("/account")} variant="secondary">{t("J’ai un code d’invitation", "I have an invitation code")}</LinkButton>
        </EmptyState>
      ) : (
        <Card title={count(me.organisations.length, "organisation", "organisations")} bodyClassName="p-0">
          <ul className="m-0 list-none p-0">
            {me.organisations.map((item) => (
              <li key={item.slug} className="flex flex-wrap items-center justify-between gap-3 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
                <div className="min-w-0">
                  <div className="text-base font-medium break-words">{item.name}</div>
                  <div className="mt-0.5 text-sm text-kumo-subtle">{organisationRoleNames(item)}</div>
                </div>
                {item.slug === organisation?.slug
                  ? <Badge variant="outline">{t("Ouverte", "Open")}</Badge>
                  : <Button size="sm" variant="secondary" aria-label={t(`Ouvrir ${item.name}`, `Open ${item.name}`)} onClick={() => { choose(item.slug); go("/"); }}>{t("Ouvrir", "Open")}</Button>}
              </li>
            ))}
          </ul>
        </Card>
      )}
      {!create && <p className="mt-4 mb-0 text-sm text-kumo-subtle">{t("Pour créer une organisation, adressez-vous à un administrateur de la plateforme.", "To create an organisation, ask a platform administrator.")}</p>}
    </Page>
  );
}

export function NewOrganisation() {
  const { me, reload } = useSession();
  const [name, setName] = useState("");
  // `null` while the identifier still follows the name.
  const [typed, setTyped] = useState<string | null>(null);
  const [zone, setZone] = useState(accountTimeZone);
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});
  const [busy, run] = useAction();

  if (!me.can_create_organisations)
    return <NoAccess title={t("Vous ne pouvez pas créer d’organisation", "You cannot create an organisation")} text={t("Demandez à un administrateur de la plateforme, ou faites-vous inviter dans une organisation existante.", "Ask a platform administrator, or get invited to an existing organisation.")} />;

  const slug = typed ?? slugOf(name);
  const nameProblem = tried && !name.trim() ? t("Donnez un nom.", "Give it a name.") : refused["name"] ? t("Valeur refusée.", "Value refused.") : undefined;
  const slugProblem = refused["slug"] === "slug_in_use" ? slugTaken() : refused["slug"] || (tried && !validSlug(slug)) ? slugRule() : undefined;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setRefused({});
    if (!name.trim() || !validSlug(slug)) return;
    const done = await run(
      () => onField(() => post("/api/v1/organisations", { name: name.trim(), slug, time_zone: zone }), { slug_in_use: "slug" }),
      t("Organisation créée", "Organisation created"),
      (error) => setRefused(refusedFields(error)),
    );
    if (!done) return;
    await reload();
    go("/organisations");
  };

  return (
    <Page narrow>
      <Header title={t("Créer une organisation", "Create an organisation")} text={t("Vous en serez propriétaire. Vous inviterez les autres ensuite.", "You will own it. You invite the others afterwards.")} />
      <form noValidate className="flex flex-col gap-6" onSubmit={submit}>
        <Card title="Organisation" bodyClassName="p-5">
          <div className="flex flex-col gap-5">
            <Input label={t("Nom", "Name")} placeholder={t("Mon entreprise", "My company")} maxLength={128} value={name} onChange={(event) => { setName(event.target.value); setRefused({}); }} {...fieldError(nameProblem)} />
            <Input
              label={t("Identifiant dans l’adresse", "Identifier in the address")}
              className="font-mono"
              value={slug}
              onChange={(event) => { setTyped(event.target.value); setRefused({}); }}
              {...(slugProblem ? fieldError(slugProblem) : { description: t("Rempli d’après le nom. Il figure dans les adresses.", "Filled from the name. It appears in addresses.") })}
            />
            <TimeZoneField label={t("Fuseau horaire", "Time zone")} value={zone} onChange={setZone} />
          </div>
        </Card>
        <div className="flex justify-end gap-2">
          <LinkButton href={href("/organisations")} variant="secondary">{t("Annuler", "Cancel")}</LinkButton>
          <Button type="submit" variant="primary" disabled={busy}>{t("Créer l’organisation", "Create the organisation")}</Button>
        </div>
      </form>
    </Page>
  );
}

/* ------------------------------------------------------------------------ Account */

export function AccountPage() {
  const { account } = useSession();
  return (
    <Page narrow>
      <Header
        title={t("Mon compte", "My account")}
        text={account.email_verified ? t(`${account.email}, adresse vérifiée`, `${account.email}, address verified`) : t(`${account.email}, adresse non vérifiée`, `${account.email}, address not verified`)}
      />
      <div className="flex flex-col gap-6">
        {!account.email_verified && <EmailVerification />}
        <TwoStep />
        <Preferences />
        <AcceptInvitation />
        <Card title={t("Comptes reliés", "Linked accounts")} bodyClassName="flex-row flex-wrap items-center justify-between gap-4 p-5">
          <p className="m-0 min-w-0 flex-1 basis-72 text-base text-pretty text-kumo-subtle">{t("Les comptes d’entreprise et les autres comptes externes se relient dans l’ancienne administration.", "Company accounts and other external accounts are linked in the previous administration.")}</p>
          <ClassicLink path="/app/account">{t("Gérer les comptes reliés", "Manage linked accounts")}</ClassicLink>
        </Card>
        <p className="m-0 text-sm text-kumo-subtle">
          {t("Pour changer de mot de passe, utilisez", "To change your password, use")} <a className="text-kumo-link" href="/app/recover">{t("« Mot de passe oublié »", "“Forgotten password”")}</a>.
        </p>
      </div>
    </Page>
  );
}

function EmailVerification() {
  const { account, reload } = useSession();
  const [code, setCode] = useState("");
  const [busy, run] = useAction();

  const verify = async (event: FormEvent) => {
    event.preventDefault();
    if (!code.trim()) return;
    if (await run(() => post("/api/v1/account/verification", { code: code.trim() }), t("Adresse vérifiée", "Address verified"))) await reload();
  };

  return (
    <Card title={t("Vérifier votre adresse", "Verify your address")} bodyClassName="p-5">
      <form noValidate className="flex flex-col gap-4" onSubmit={verify}>
        <p className="m-0 text-base text-pretty text-kumo-subtle">{t(`Un code envoyé à ${account.email} confirme que l’adresse est à vous.`, `A code sent to ${account.email} confirms the address is yours.`)}</p>
        <Input label={t("Code reçu par e-mail", "Code received by email")} autoComplete="off" value={code} onChange={(event) => setCode(event.target.value)} />
        <div className="flex flex-wrap justify-end gap-2">
          <Button type="button" variant="secondary" disabled={busy} onClick={() => void run(() => post("/api/v1/account/verification/send"), t("Code envoyé", "Code sent"))}>{t("Envoyer un code", "Send a code")}</Button>
          <Button type="submit" variant="primary" disabled={busy || !code.trim()}>{t("Vérifier", "Verify")}</Button>
        </div>
      </form>
    </Card>
  );
}

interface Proof {
  password: string;
  code: string;
  recovery: boolean;
}

const NO_PROOF: Proof = { password: "", code: "", recovery: false };

/** What the server takes: the password, and one second factor when there is one. */
const proofBody = ({ password, code, recovery }: Proof) => ({ password, ...(code.trim() ? (recovery ? { recovery_code: code.trim() } : { totp: code.trim() }) : {}) });

function ProofFields({ proof, onChange, factor }: { proof: Proof; onChange: (proof: Proof) => void; factor: boolean }) {
  return (
    <>
      <SecretField label={t("Mot de passe", "Password")} value={proof.password} onValueChange={(password) => onChange({ ...proof, password })} autoComplete="current-password" />
      {factor && (
        <div className="flex flex-col gap-2">
          <Input
            label={proof.recovery ? t("Code de secours", "Recovery code") : t("Code à 6 chiffres", "6-digit code")}
            inputMode={proof.recovery ? "text" : "numeric"}
            autoComplete="one-time-code"
            value={proof.code}
            onChange={(event) => onChange({ ...proof, code: event.target.value })}
          />
          <button type="button" className="w-fit cursor-pointer border-0 bg-transparent p-0 text-sm text-kumo-link underline" onClick={() => onChange({ ...proof, code: "", recovery: !proof.recovery })}>
            {proof.recovery ? t("Utiliser l’application", "Use the application") : t("Utiliser un code de secours", "Use a recovery code")}
          </button>
        </div>
      )}
    </>
  );
}

type Enrolment = { step: "proof" } | { step: "key"; key: string } | { step: "codes"; codes: string[] };

function TwoStep() {
  const { me, account, reload } = useSession();
  const enabled = account.two_factor_enabled;
  const asksCode = me.confirmation === "code" || me.confirmation === "password_and_code";
  const [enrolment, setEnrolment] = useState<Enrolment | null>(null);
  const [disabling, setDisabling] = useState(false);
  const [proof, setProof] = useState(NO_PROOF);
  const [totp, setTotp] = useState("");
  const [busy, run] = useAction();

  const close = () => {
    const enrolled = enrolment?.step === "codes";
    setEnrolment(null);
    setDisabling(false);
    setProof(NO_PROOF);
    setTotp("");
    // Read again only once the recovery codes have been seen.
    if (enrolled) void reload();
  };

  // Each step answers `false`: the window stays for the next one.
  const next = async () => {
    if (enrolment?.step === "proof") {
      await run(async () => {
        const { setup_key } = await post<{ setup_key: string }>("/api/v1/account/totp/start", proofBody(proof));
        setEnrolment({ step: "key", key: setup_key });
      });
    } else if (enrolment?.step === "key") {
      await run(async () => {
        const { recovery_codes } = await post<{ recovery_codes: string[] }>("/api/v1/account/totp/confirm", { totp: totp.trim() });
        setEnrolment({ step: "codes", codes: recovery_codes });
      }, enabled ? t("Application remplacée", "Application replaced") : t("Vérification en deux étapes activée", "Two-step verification turned on"));
    }
    return false;
  };

  return (
    <>
      <Card title={t("Vérification en deux étapes", "Two-step verification")} bodyClassName="flex-row flex-wrap items-center justify-between gap-4 p-5">
        <div className="min-w-0 flex-1 basis-72">
          <div className="text-base font-medium">{enabled ? t("Activée", "On") : t("Pas encore activée", "Not on yet")}</div>
          <p className="m-0 mt-0.5 text-sm text-pretty text-kumo-subtle">
            {enabled
              ? t("Un code de votre téléphone est demandé à la connexion.", "A code from your phone is asked at sign-in.")
              : asksCode
                ? t("Elle est nécessaire pour ajouter un collecteur, créer un jeton ou changer les droits de quelqu’un.", "It is needed to add a collector, create a token or change someone’s rights.")
                : t("Un code de votre téléphone s’ajoute à votre mot de passe à la connexion.", "A code from your phone is added to your password at sign-in.")}
          </p>
        </div>
        {enabled ? (
          <div className="flex flex-wrap gap-2">
            <Button variant="secondary" onClick={() => setEnrolment({ step: "proof" })}>{t("Changer de téléphone", "Change phone")}</Button>
            <Button variant="ghost" onClick={() => setDisabling(true)}>{t("Désactiver…", "Turn off…")}</Button>
          </div>
        ) : <Button variant="primary" onClick={() => setEnrolment({ step: "proof" })}>{t("Activer", "Turn on")}</Button>}
      </Card>

      <FormDialog
        open={enrolment !== null}
        close={close}
        title={enrolment?.step === "codes" ? t("Gardez vos codes de secours", "Keep your recovery codes") : enabled ? t("Changer de téléphone", "Change phone") : t("Activer la vérification en deux étapes", "Turn on two-step verification")}
        {...(enrolment?.step === "proof" ? { action: t("Continuer", "Continue") } : enrolment?.step === "key" ? { action: t("Activer", "Turn on") } : {})}
        busy={busy}
        submit={next}
      >
        {enrolment?.step === "proof" && <ProofFields proof={proof} onChange={setProof} factor={enabled} />}
        {enrolment?.step === "key" && (
          <>
            <p className="m-0 text-base text-pretty">{t("Dans votre application d’authentification, ajoutez un compte avec cette clé, puis saisissez le code qu’elle affiche. La clé vaut cinq minutes.", "In your authenticator application, add an account with this key, then enter the code it shows. The key lasts five minutes.")}</p>
            <CopyValue value={enrolment.key} />
            <Input label={t("Code à 6 chiffres", "6-digit code")} inputMode="numeric" autoComplete="one-time-code" value={totp} onChange={(event) => setTotp(event.target.value)} />
          </>
        )}
        {enrolment?.step === "codes" && (
          <>
            <p className="m-0 text-base text-pretty">{t("Ils ne sont affichés qu’une fois. Chacun remplace une fois votre téléphone s’il est perdu.", "They are shown only once. Each one stands in for your phone, once, if you lose it.")}</p>
            <CommandBlock text={enrolment.codes.join("\n")} label={t("Copier les codes", "Copy the codes")} primary />
            <div className="flex justify-end"><Button variant="secondary" onClick={close}>{t("J’ai noté les codes", "I saved the codes")}</Button></div>
          </>
        )}
      </FormDialog>

      <FormDialog
        open={disabling}
        close={close}
        danger
        title={t("Désactiver la vérification en deux étapes ?", "Turn two-step verification off?")}
        text={asksCode
          ? t("Votre mot de passe suffira pour entrer. Vous serez déconnecté de vos autres appareils, et les actions sensibles vous seront refusées.", "Your password alone will let you in. You will be signed out of your other devices, and sensitive actions will be refused.")
          : t("Votre mot de passe suffira pour entrer. Vous serez déconnecté de vos autres appareils.", "Your password alone will let you in. You will be signed out of your other devices.")}
        action={t("Désactiver", "Turn off")}
        busy={busy}
        submit={async () => {
          const done = await run(() => post("/api/v1/account/totp/disable", proofBody(proof)), t("Vérification désactivée", "Verification turned off"));
          if (done) void reload();
          return done;
        }}
      >
        <ProofFields proof={proof} onChange={setProof} factor />
      </FormDialog>
    </>
  );
}

function Preferences() {
  const { account } = useSession();
  const [language, setLanguage] = useState<string>(account.locale);
  const [zone, setZone] = useState(account.time_zone);
  const [busy, run] = useAction();

  const save = async (event: FormEvent) => {
    event.preventDefault();
    // Both are read when the console opens: loading it again applies them everywhere.
    if (await run(() => post("/api/v1/account/preferences", { locale: language, time_zone: zone }))) window.location.reload();
  };

  return (
    <Card title={t("Langue et heure", "Language and time")} bodyClassName="p-5">
      <form className="flex flex-col gap-5" onSubmit={save}>
        <div className="grid items-start gap-5 sm:grid-cols-2">
          <Select label={t("Langue", "Language")} className="w-full" value={language} onValueChange={(value) => setLanguage(String(value))} items={{ fr: "Français", en: "English" }} />
          <TimeZoneField label={t("Fuseau horaire", "Time zone")} value={zone} onChange={setZone} />
        </div>
        <div className="flex justify-end"><Button type="submit" variant="primary" disabled={busy}>{t("Enregistrer", "Save")}</Button></div>
      </form>
    </Card>
  );
}

function AcceptInvitation() {
  const { account, reload } = useSession();
  const [email, setEmail] = useState(account.email);
  const [code, setCode] = useState("");
  const [busy, run] = useAction();

  const accept = async (event: FormEvent) => {
    event.preventDefault();
    if (!email.trim() || !code.trim()) return;
    if (await run(() => post("/api/v1/account/invitations/accept", { email: email.trim(), code: code.trim() }))) {
      announce(t("Invitation acceptée", "Invitation accepted"));
      setCode("");
      await reload();
    }
  };

  return (
    <Card title={t("Accepter une invitation", "Accept an invitation")} text={t("Saisissez le code reçu pour rejoindre une organisation avec ce compte.", "Enter the code you received to join an organisation with this account.")} bodyClassName="p-5">
      <form noValidate className="flex flex-col gap-4" onSubmit={accept}>
        <div className="grid items-start gap-4 sm:grid-cols-2">
          <Input type="email" label={t("Adresse invitée", "Invited address")} value={email} onChange={(event) => setEmail(event.target.value)} />
          <Input label={t("Code d’invitation", "Invitation code")} autoComplete="off" value={code} onChange={(event) => setCode(event.target.value)} />
        </div>
        <div className="flex justify-end"><Button type="submit" variant="secondary" disabled={busy || !code.trim()}>{t("Rejoindre", "Join")}</Button></div>
      </form>
    </Card>
  );
}
