/** Who may enter the organisation and do what: members, invitations, roles and API tokens. */
import { Badge, Banner, Button, Checkbox, DropdownMenu, Input, InputArea, LinkButton, Radio, Select, cn } from "@cloudflare/kumo";
import { CopyIcon, DotsThreeIcon, KeyIcon, LockSimpleIcon, PencilSimpleIcon, PlusIcon, TrashIcon, UserMinusIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent, type ReactNode } from "react";
import { ApiError, get, getAll, patch, post, remove } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useCombined, useList, useResource } from "../data.ts";
import { ago, count, date } from "../format.ts";
import { accessLost, roleHolders, type OrganisationGroup } from "../groups.ts";
import { locale, t } from "../i18n.ts";
import { visibleMenu } from "../menu.ts";
import { go, href } from "../route.ts";
import { roleName, useCan, useSession, type Permission } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, CommandBlock, ConfirmDialog, EmptyState, fieldError, FormDialog, Header, NoAccess, NotFound, Page, Read, RouteTabs, Row, StatusBadge } from "../ui.tsx";

/* --------------------------------------------------- Shared with the other screens */

/** The server's code for each refused field. */
export const refusedFields = (error: unknown): Record<string, string> =>
  error instanceof ApiError ? Object.fromEntries(error.fields.map(({ field, code }) => [field, code])) : {};

/** A conflict the server answers without naming a field, turned into an error of the input it concerns. */
export async function onField<T>(write: () => Promise<T>, fields: Record<string, string>): Promise<T> {
  try {
    return await write();
  } catch (error) {
    const field = error instanceof ApiError ? fields[error.code] : undefined;
    if (!(error instanceof ApiError) || !field) throw error;
    throw new ApiError(422, error.code, [{ field, code: error.code }]);
  }
}

/** What a window is about, kept while it closes. */
export function useAsked<T>() {
  const [state, setState] = useState<{ target?: T; open: boolean }>({ open: false });
  return {
    target: state.target,
    open: state.open,
    ask: (target: T) => setState({ target, open: true }),
    close: () => setState((old) => ({ ...old, open: false })),
  };
}

export const permissionName = (permission: string): string =>
  ({
    read: t("Lecture", "Read"),
    operate_monitors: t("Mettre en pause, reprendre et tester les moniteurs", "Pause, resume and test monitors"),
    manage_monitors: t("Gérer les paramètres des moniteurs", "Manage monitor settings"),
    manage_maintenance: t("Gérer les maintenances", "Manage maintenance"),
    manage_pages: t("Gérer les pages", "Manage pages"),
    manage_incidents: t("Gérer les incidents", "Manage incidents"),
    manage_channels: t("Gérer les canaux de notification", "Manage notification channels"),
    manage_organisation: t("Gérer les paramètres de l’organisation", "Manage organisation settings"),
    manage_roles: t("Gérer les rôles", "Manage roles"),
    manage_members: t("Gérer les membres et les invitations", "Manage members and invitations"),
    read_tokens: t("Consulter les jetons", "View tokens"),
    issue_tokens: t("Créer des jetons", "Create tokens"),
    revoke_tokens: t("Révoquer des jetons", "Revoke tokens"),
    read_audit: t("Consulter le journal", "View the audit log"),
    delete_organisation: t("Supprimer l’organisation", "Delete the organisation"),
    grant_owner: t("Attribuer le rôle Propriétaire", "Assign the Owner role"),
  })[permission] ?? permission;

/* ------------------------------------------------------------------------- Roles */

interface RoleRecord {
  key: string;
  name: string;
  description: string | null;
  permissions: Permission[];
  members: number;
  invitations: number;
  groups: number;
  predefined: boolean;
}

/** The rights a custom role may hold, as the editor lists them. */
const permissionGroups = (): { title: string; rights: [Permission, string][] }[] => [
  { title: t("Moniteurs", "Monitors"), rights: [["operate_monitors", t("Mettre en pause, reprendre et tester", "Pause, resume and test")], ["manage_monitors", t("Créer, modifier et supprimer", "Create, change and delete")]] },
  { title: "Incidents", rights: [["manage_incidents", t("Rédiger, publier et résoudre", "Write, publish and resolve")]] },
  { title: "Maintenances", rights: [["manage_maintenance", t("Planifier, démarrer et terminer", "Schedule, start and end")]] },
  { title: t("Pages de statut", "Status pages"), rights: [["manage_pages", t("Créer, modifier et publier", "Create, change and publish")]] },
  { title: "Notifications", rights: [["manage_channels", t("Gérer les canaux de notification", "Manage notification channels")]] },
  { title: t("Membres et rôles", "Members and roles"), rights: [["manage_members", t("Inviter, retirer et changer de rôle", "Invite, remove and change roles")], ["manage_roles", t("Créer et modifier les rôles", "Create and change roles")]] },
  { title: t("Jetons d’API", "API tokens"), rights: [["read_tokens", t("Voir la liste", "View the list")], ["issue_tokens", t("Créer", "Create")], ["revoke_tokens", t("Révoquer", "Revoke")]] },
  { title: "Organisation", rights: [["manage_organisation", t("Modifier les réglages et les collecteurs", "Change settings and collectors")], ["read_audit", t("Consulter le journal", "View the audit log")]] },
];

const delegable = () => permissionGroups().flatMap((group) => group.rights.map(([id]) => id));

const builtin = (key: string) => ["owner", "admin", "editor", "viewer"].includes(key);

/** The server names its own roles in English: the console says them in the reader's language. */
const labelOf = (role: { key: string; name: string }) => (builtin(role.key) ? roleName(role.key) : role.name);

export const roleDescription = (key: string, custom?: string | null): string =>
  custom ??
  ({
    owner: t("Tout, y compris supprimer l’organisation et nommer d’autres propriétaires.", "Everything, including deleting the organisation and naming other owners."),
    admin: t("Tout, sauf supprimer l’organisation et nommer un propriétaire.", "Everything except deleting the organisation and naming an owner."),
    editor: t("Gère les pages, les incidents et les maintenances. Met les moniteurs en pause et les teste.", "Manages pages, incidents and maintenance. Pauses and tests monitors."),
    viewer: t("Consulte tout, ne modifie rien.", "Sees everything, changes nothing."),
  }[key] ?? "");

function AccessHeader({ actions }: { actions?: ReactNode }) {
  const { organisation } = useSession();
  const name = organisation?.name ?? "";
  return (
    <>
      <Header title={t("Membres et rôles", "Members and roles")} text={t(`Qui peut entrer dans ${name}, et ce que chacun peut y faire.`, `Who can enter ${name}, and what each of them can do there.`)} actions={actions} />
      <div className="mb-5"><RouteTabs base="/members" tabs={[{ id: "", title: t("Membres", "Members") }, { id: "roles", title: t("Rôles", "Roles") }]} /></div>
    </>
  );
}

/** One of the two tabs is closed to this role: the other stays one click away. */
function ClosedTab({ title }: { title: string }) {
  return (
    <Page>
      <AccessHeader />
      <EmptyState icon={<LockSimpleIcon size={40} className="text-kumo-subtle" />} title={title} text={t("Votre rôle dans cette organisation ne le permet pas. Demandez à un propriétaire ou à un administrateur.", "Your role in this organisation does not allow it. Ask an owner or an administrator.")} />
    </Page>
  );
}

/* ----------------------------------------------------------------------- Members */

interface Member {
  account_id: number;
  email: string;
  role: string;
  role_name?: string | null;
  active: boolean;
}

interface Invitation {
  id: number;
  email: string;
  role: string;
  role_name?: string | null;
  created_at: number;
  expires_at: number;
  accepted_at: number | null;
  revoked_at: number | null;
}

/** Whether the server can send an invitation. */
interface Delivery {
  email: boolean;
}

interface RoleChoice {
  key: string;
  name: string;
}

export function Members() {
  const { account, me, organisation } = useSession();
  const manage = useCan("manage_members");
  const manageRoles = useCan("manage_roles");
  const data = useCombined(manage ? "members" : null, async () => {
    const [members, invitations, delivery, groups, assignable, roles] = await Promise.all([
      getAll<Member>("/api/v1/members"),
      getAll<Invitation>("/api/v1/invitations"),
      get<Delivery>("/api/v1/invitations/delivery"),
      get<OrganisationGroup[]>("/api/v1/groups"),
      get<RoleChoice[]>("/api/v1/roles/assignable"),
      manageRoles ? get<RoleRecord[]>("/api/v1/roles") : Promise.resolve<RoleRecord[]>([]),
    ]);
    return { members, invitations: invitations.filter((i) => i.accepted_at === null && i.revoked_at === null), delivers: delivery.email, groups, assignable, roles };
  });
  const [inviting, setInviting] = useState(false);
  const change = useAsked<{ member: Member; role: string; label: string; description: string }>();
  const removal = useAsked<Member>();
  const cancellation = useAsked<Invitation>();
  const withdrawal = useAsked<OrganisationGroup>();
  const [busy, run] = useAction();

  if (!manage) return manageRoles ? <ClosedTab title={t("Vous ne gérez pas les membres", "You do not manage members")} /> : <NoAccess title={t("Vous ne gérez pas les membres", "You do not manage members")} />;

  const write = async (action: () => Promise<unknown>, done: string) => {
    if (await run(action, done)) data.reload();
  };
  const choices = data.data?.assignable ?? [];
  const options = Object.fromEntries(choices.map((choice) => [choice.key, labelOf(choice)]));
  const assignable = (key: string) => choices.some((choice) => choice.key === key);
  const descriptionOf = (key: string) => roleDescription(key, data.data?.roles.find((role) => role.key === key && !role.predefined)?.description);

  return (
    <Page>
      <AccessHeader actions={<Button variant="primary" icon={PlusIcon} disabled={!data.data} onClick={() => setInviting(true)}>{t("Inviter quelqu’un", "Invite someone")}</Button>} />
      <Read resource={data} what={t("les membres", "the members")} rows={4}>
        {({ members, invitations, delivers, groups }) => {
          const owners = members.filter((member) => member.role === "owner" && member.active).length;
          return (
            <div className="flex flex-col gap-6">
              <Card title={count(members.length, t("membre", "member"), t("membres", "members"))} bodyClassName="p-0">
                <ul className="m-0 list-none p-0">
                  {members.map((member) => {
                    const soleOwner = member.role === "owner" && member.active && owners === 1;
                    const editable = !soleOwner && assignable(member.role);
                    return (
                      <li key={member.account_id} className="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
                        <div className="min-w-0 flex-1 basis-60">
                          <div className="text-base font-medium break-all">
                            {member.email}
                            {member.email === account.email && <span className="ml-1.5 font-normal text-kumo-subtle">{t("(vous)", "(you)")}</span>}
                            {!member.active && <Badge variant="outline" className="ml-2">{t("Désactivé", "Disabled")}</Badge>}
                          </div>
                          <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">
                            {soleOwner ? t("Seul propriétaire : nommez-en un autre avant de changer ce rôle.", "Only owner: name another before changing this role.") : descriptionOf(member.role)}
                          </div>
                        </div>
                        {editable ? (
                          <Select
                            className="w-40"
                            aria-label={t(`Rôle de ${member.email}`, `Role of ${member.email}`)}
                            disabled={busy}
                            value={member.role}
                            items={options}
                            onValueChange={(value) => {
                              const role = String(value);
                              if (value !== null && role !== member.role) change.ask({ member, role, label: options[role] ?? role, description: descriptionOf(role) });
                            }}
                          />
                        ) : <Badge variant="outline">{roleName(member.role, member.role_name)}</Badge>}
                        <Button variant="ghost" shape="square" icon={UserMinusIcon} aria-label={t(`Retirer ${member.email}`, `Remove ${member.email}`)} disabled={!editable || busy} className={cn(!editable && "invisible max-sm:hidden")} onClick={() => removal.ask(member)} />
                      </li>
                    );
                  })}
                </ul>
              </Card>
              {groups.length > 0 && (
                <Card title={t("Groupes", "Groups")} text={t("Gérés par la plateforme. Leurs membres reçoivent ce rôle en plus de leurs propres droits.", "Managed by the platform. Their members get this role on top of their own rights.")} bodyClassName="p-0">
                  {groups.map((group) => {
                    // As for a member: a role beyond one's own rights cannot be taken away.
                    const removable = assignable(group.role);
                    return (
                      <Row
                        key={group.id}
                        title={group.name}
                        {...(me.platform_admin ? { to: `/platform/users/groups/${group.id}` } : {})}
                        text={group.members.length > 0 ? <span className="wrap-anywhere">{group.members.join(", ")}</span> : t("Aucun membre", "No member")}
                      >
                        <Badge variant="outline">{roleName(group.role, group.role_name)}</Badge>
                        <Button variant="ghost" shape="square" icon={UserMinusIcon} aria-label={t(`Retirer l’accès du groupe ${group.name}`, `Withdraw the access of the group ${group.name}`)} disabled={!removable || busy} className={cn(!removable && "invisible max-sm:hidden")} onClick={() => withdrawal.ask(group)} />
                      </Row>
                    );
                  })}
                </Card>
              )}
              {invitations.length > 0 && !delivers && <EmailOff />}
              {invitations.length > 0 && (
                <Card title="Invitations" bodyClassName="p-0">
                  {invitations.map((invitation) => {
                    const expired = invitation.expires_at * 1000 <= Date.now();
                    const when = expired
                      ? t(`expirée le ${date(invitation.expires_at)}`, `expired on ${date(invitation.expires_at)}`)
                      : delivers
                        ? t(`envoyée ${ago(invitation.created_at)}, valable jusqu’au ${date(invitation.expires_at)}`, `sent ${ago(invitation.created_at)}, valid until ${date(invitation.expires_at)}`)
                        : t(`créée ${ago(invitation.created_at)}, valable jusqu’au ${date(invitation.expires_at)}`, `created ${ago(invitation.created_at)}, valid until ${date(invitation.expires_at)}`);
                    return (
                      <Row key={invitation.id} title={<span className="break-all">{invitation.email}</span>} text={`${roleName(invitation.role, invitation.role_name)}, ${when}`}>
                        {expired ? <Badge variant="outline">{t("Expirée", "Expired")}</Badge> : <StatusBadge tone="warning">{t("En attente", "Pending")}</StatusBadge>}
                        {assignable(invitation.role) && (
                          <Select
                            size="sm"
                            className="w-36"
                            aria-label={t(`Rôle proposé à ${invitation.email}`, `Role offered to ${invitation.email}`)}
                            disabled={busy}
                            value={invitation.role}
                            items={options}
                            onValueChange={(value) => {
                              const role = String(value);
                              if (value !== null && role !== invitation.role) void write(() => patch(`/api/v1/invitations/${invitation.id}`, { role }), t("Rôle de l’invitation modifié", "Invitation role changed"));
                            }}
                          />
                        )}
                        <Button size="sm" variant="secondary" disabled={busy} aria-label={t(`Renvoyer l’invitation à ${invitation.email}`, `Send the invitation to ${invitation.email} again`)} onClick={() => void write(() => post(`/api/v1/invitations/${invitation.id}/resend`, null), delivers ? t("Invitation renvoyée", "Invitation sent again") : t("Invitation renouvelée, en attente d’envoi", "Invitation renewed, waiting to be sent"))}>{t("Renvoyer", "Resend")}</Button>
                        <Button size="sm" variant="ghost" disabled={busy} aria-label={t(`Annuler l’invitation de ${invitation.email}`, `Cancel the invitation of ${invitation.email}`)} onClick={() => cancellation.ask(invitation)}>{t("Annuler", "Cancel")}</Button>
                      </Row>
                    );
                  })}
                </Card>
              )}
            </div>
          );
        }}
      </Read>
      <Invite open={inviting} close={() => setInviting(false)} choices={choices} delivers={data.data?.delivers ?? true} describe={descriptionOf} done={data.reload} />
      <ConfirmDialog
        open={change.open}
        close={change.close}
        title={t(`Donner le rôle « ${change.target?.label ?? ""} » ?`, `Give the role “${change.target?.label ?? ""}”?`)}
        action={t("Changer le rôle", "Change the role")}
        text={<><span className="font-medium break-all">{change.target?.member.email}</span> {t("devra se reconnecter.", "will have to sign in again.")} {change.target?.description}</>}
        onConfirm={() => {
          const asked = change.target;
          if (asked) void write(() => patch(`/api/v1/members/${asked.member.account_id}`, { role: asked.role }), t("Rôle modifié", "Role changed"));
        }}
      />
      <ConfirmDialog
        open={removal.open}
        close={removal.close}
        danger
        title={t("Retirer ce membre ?", "Remove this member?")}
        action={t("Retirer de l’organisation", "Remove from the organisation")}
        text={<><span className="font-medium break-all">{removal.target?.email}</span> {t("perd l’accès tout de suite. Les jetons d’API créés par ce compte cessent de fonctionner.", "loses access right away. The API tokens this account created stop working.")}</>}
        onConfirm={() => {
          const member = removal.target;
          if (member) void write(() => remove(`/api/v1/members/${member.account_id}`), t("Membre retiré", "Member removed"));
        }}
      />
      <ConfirmDialog
        open={withdrawal.open}
        close={withdrawal.close}
        danger
        title={t(`Retirer l’accès du groupe « ${withdrawal.target?.name ?? ""} » ?`, `Withdraw the access of the group “${withdrawal.target?.name ?? ""}”?`)}
        action={t("Retirer l’accès", "Withdraw access")}
        text={withdrawal.target && accessLost(withdrawal.target, roleName(withdrawal.target.role, withdrawal.target.role_name), organisation?.name ?? "")}
        onConfirm={() => {
          const group = withdrawal.target;
          if (group) void write(() => remove(`/api/v1/groups/${group.id}`), t("Le groupe n’a plus accès", "The group no longer has access"));
        }}
      />
      <ConfirmDialog
        open={cancellation.open}
        close={cancellation.close}
        danger
        title={t("Annuler cette invitation ?", "Cancel this invitation?")}
        action={t("Annuler l’invitation", "Cancel the invitation")}
        text={<>{t("Le code déjà envoyé à", "The code already sent to")} <span className="font-medium break-all">{cancellation.target?.email}</span> {t("ne fonctionnera plus.", "will no longer work.")}</>}
        onConfirm={() => {
          const invitation = cancellation.target;
          if (invitation) void write(() => remove(`/api/v1/invitations/${invitation.id}`), t("Invitation annulée", "Invitation cancelled"));
        }}
      />
    </Page>
  );
}

/** Said before an invitation is made or renewed: its code exists only in the email. */
function EmailOff() {
  const { me } = useSession();
  const waits = t("Une invitation n’est transmise que par e-mail. Elle restera en attente, et partira si l’envoi est configuré avant son expiration.", "An invitation is only given by email. It will wait, and leave if email is set up before it expires.");
  return (
    <Banner
      variant="alert"
      icon={<WarningIcon size={18} weight="fill" />}
      title={t("Ce serveur ne peut pas envoyer d’e-mails", "This server cannot send email")}
      description={me.platform_admin ? waits : `${waits} ${t("Demandez ce réglage à un administrateur de la plateforme.", "Ask a platform administrator to set it up.")}`}
      {...(me.platform_admin ? { action: <LinkButton href={href("/platform/settings/email")} variant="secondary">{t("Configurer l’envoi", "Set up email")}</LinkButton> } : {})}
    />
  );
}

function Invite({ open, close, choices, delivers, describe, done }: { open: boolean; close: () => void; choices: RoleChoice[]; delivers: boolean; describe: (key: string) => string; done: () => void }) {
  const [email, setEmail] = useState("");
  const [picked, setPicked] = useState("viewer");
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});
  const [busy, run] = useAction();
  const role = choices.some((choice) => choice.key === picked) ? picked : (choices[0]?.key ?? picked);
  const incomplete = !/^\S+@\S+\.\S+$/.test(email.trim());
  const messages: Record<string, string> = {
    already_a_member: t("Cette adresse appartient déjà à un membre.", "This address already belongs to a member."),
    invitation_pending: t("Une invitation est déjà en attente pour cette adresse.", "An invitation is already pending for this address."),
  };
  const problem = refused["email"] ? (messages[refused["email"]] ?? t("Saisissez une adresse e-mail complète.", "Enter a full email address."))
    : tried && incomplete ? t("Saisissez une adresse e-mail complète.", "Enter a full email address.") : undefined;

  const reset = () => {
    setTried(false);
    setRefused({});
  };

  return (
    <FormDialog
      open={open}
      close={() => { reset(); close(); }}
      title={t("Inviter quelqu’un", "Invite someone")}
      text={delivers ? t("La personne reçoit un code par e-mail. Il est valable 7 jours.", "They receive a code by email. It is valid for 7 days.") : t("L’invitation est valable 7 jours.", "The invitation is valid for 7 days.")}
      action={delivers ? t("Envoyer l’invitation", "Send the invitation") : t("Créer l’invitation", "Create the invitation")}
      busy={busy}
      submit={async () => {
        setTried(true);
        setRefused({});
        if (incomplete) return false;
        const sent = await run(
          () => onField(() => post("/api/v1/invitations", { email: email.trim(), role }), { already_a_member: "email", invitation_pending: "email" }),
          delivers ? t("Invitation envoyée", "Invitation sent") : t("Invitation créée, en attente d’envoi", "Invitation created, waiting to be sent"),
          (error) => setRefused(refusedFields(error)),
        );
        if (sent) {
          setEmail("");
          done();
        }
        return sent;
      }}
    >
      {!delivers && <EmailOff />}
      <Input type="email" label={t("Adresse e-mail", "Email address")} placeholder="prenom@example.com" value={email} onChange={(event) => { setEmail(event.target.value); setRefused({}); }} {...fieldError(problem)} />
      <Select label={t("Rôle", "Role")} className="w-full" value={role} onValueChange={(value) => setPicked(String(value))} items={Object.fromEntries(choices.map((choice) => [choice.key, labelOf(choice)]))} description={describe(role)} />
    </FormDialog>
  );
}

/* -------------------------------------------------------------------- Role list */

export function Roles() {
  const { organisation } = useSession();
  const manage = useCan("manage_roles");
  const manageMembers = useCan("manage_members");
  const roles = useResource<RoleRecord[]>(manage ? "/api/v1/roles" : null);
  const deletion = useAsked<RoleRecord>();
  const [, run] = useAction();

  if (!manage) return manageMembers ? <ClosedTab title={t("Vous ne gérez pas les rôles", "You do not manage roles")} /> : <NoAccess title={t("Vous ne gérez pas les rôles", "You do not manage roles")} />;

  // A right one does not hold can neither be given nor taken away.
  const holds = (permissions: Permission[]) => permissions.every((permission) => organisation?.permissions.includes(permission));
  const canCopy = (role: RoleRecord) => holds(role.permissions.filter((permission) => delegable().includes(permission)));
  const members = (role: RoleRecord) => roleHolders(role) ?? t("Aucun membre", "No member");
  const summary = (role: RoleRecord) => {
    const rights = role.permissions.filter((permission) => permission !== "read").length;
    return rights === 0 ? t("Lecture seule", "Read only") : rights === 1 ? t("Lecture et 1 droit", "Read and 1 right") : t(`Lecture et ${rights} droits`, `Read and ${rights} rights`);
  };
  const holders = deletion.target && roleHolders(deletion.target);

  return (
    <Page>
      <AccessHeader actions={<LinkButton href={href("/members/roles/new")} variant="primary" icon={PlusIcon}>{t("Créer un rôle", "Create a role")}</LinkButton>} />
      <Read resource={roles} what={t("les rôles", "the roles")} rows={5}>
        {(all) => {
          const custom = all.filter((role) => !role.predefined);
          return (
            <div className="flex flex-col gap-6">
              <Card title={t("Rôles de cette organisation", "Roles of this organisation")} text={t("Vous les avez créés. Les autres organisations ne les voient pas.", "You created them. Other organisations do not see them.")} bodyClassName="p-0">
                {custom.length === 0 ? (
                  <p className="m-0 px-4 py-6 text-base text-pretty text-kumo-subtle">{t("Aucun pour le moment. Créez-en un si les quatre rôles fournis ne conviennent pas.", "None yet. Create one if the four provided roles do not fit.")}</p>
                ) : custom.map((role) => {
                  const editable = holds(role.permissions);
                  return (
                    <Row
                      key={role.key}
                      title={role.name}
                      {...(editable ? { to: `/members/roles/${role.key}` } : {})}
                      text={<>{role.description}<span className="mt-0.5 block">{summary(role)}, {members(role)}</span></>}
                    >
                      {(editable || canCopy(role)) && (
                        <DropdownMenu>
                          <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={t(`Actions pour le rôle ${role.name}`, `Actions for the role ${role.name}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                          <DropdownMenu.Content align="end" className="min-w-48">
                            {editable && <DropdownMenu.LinkItem href={href(`/members/roles/${role.key}`)} icon={PencilSimpleIcon}>{t("Modifier", "Edit")}</DropdownMenu.LinkItem>}
                            {canCopy(role) && <DropdownMenu.LinkItem href={href(`/members/roles/new?from=${role.key}`)} icon={CopyIcon}>{t("Dupliquer", "Duplicate")}</DropdownMenu.LinkItem>}
                            {editable && (
                              <>
                                <DropdownMenu.Separator />
                                <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => deletion.ask(role)}>{t("Supprimer…", "Delete…")}</DropdownMenu.Item>
                              </>
                            )}
                          </DropdownMenu.Content>
                        </DropdownMenu>
                      )}
                    </Row>
                  );
                })}
              </Card>
              <Card title={t("Rôles fournis", "Provided roles")} text={t("Les mêmes dans toutes les organisations. Ils ne se modifient pas, mais se dupliquent.", "The same in every organisation. They cannot be changed, only duplicated.")} bodyClassName="p-0">
                {all.filter((role) => role.predefined).map((role) => (
                  <Row key={role.key} title={labelOf(role)} text={<>{roleDescription(role.key)}<span className="mt-0.5 block">{members(role)}</span></>}>
                    {role.key !== "owner" && canCopy(role) && (
                      <LinkButton size="sm" variant="secondary" aria-label={t(`Dupliquer le rôle ${labelOf(role)}`, `Duplicate the role ${labelOf(role)}`)} href={href(`/members/roles/new?from=${role.key}`)}>{t("Dupliquer", "Duplicate")}</LinkButton>
                    )}
                  </Row>
                ))}
              </Card>
            </div>
          );
        }}
      </Read>
      <ConfirmDialog
        open={deletion.open}
        close={deletion.close}
        danger
        disabled={holders !== undefined}
        title={t(`Supprimer le rôle « ${deletion.target?.name ?? ""} » ?`, `Delete the role “${deletion.target?.name ?? ""}”?`)}
        action={t("Supprimer le rôle", "Delete the role")}
        text={holders ? (
          <>
            {t(`Impossible pour le moment, ce rôle est encore utilisé : ${holders}.`, `Not possible yet, this role is still in use: ${holders}.`)}{" "}
            <a className="text-kumo-link" href={href("/members")} onClick={deletion.close}>{t("Changez ou retirez d’abord ces accès", "Change or withdraw these first")}</a>.
          </>
        ) : t("Cette suppression est définitive.", "This cannot be undone.")}
        onConfirm={async () => {
          const role = deletion.target;
          if (role && (await run(() => remove(`/api/v1/roles/${role.key}`), t("Rôle supprimé", "Role deleted")))) roles.reload();
        }}
      />
    </Page>
  );
}

/* ------------------------------------------------------------------ Role editor */

export function RoleDetail({ role }: { role: string }) {
  const { organisation } = useSession();
  const manage = useCan("manage_roles");
  const resource = useResource<RoleRecord>(manage ? `/api/v1/roles/${encodeURIComponent(role)}` : null);
  const found = resource.data;
  useCrumb(found?.name);

  if (!manage) return <NoAccess title={t("Vous ne gérez pas les rôles", "You do not manage roles")} />;
  // The provided roles cannot be edited, so they have no editor to open.
  if (found?.predefined || (resource.error instanceof ApiError && resource.error.status === 404))
    return <NotFound title={t("Ce rôle n’existe pas", "This role does not exist")} back="/members/roles" label={t("Voir les rôles", "View roles")} />;
  return (
    <Page>
      <Read resource={resource} what={t("ce rôle", "this role")} rows={4}>
        {(record) =>
          record.permissions.every((permission) => organisation?.permissions.includes(permission))
            ? <RoleForm role={record} />
            : <EmptyState icon={<LockSimpleIcon size={40} className="text-kumo-subtle" />} title={t("Vous ne pouvez pas modifier ce rôle", "You cannot change this role")} text={t("Il a des droits que vous n’avez pas. Demandez à un propriétaire.", "It holds rights you do not have. Ask an owner.")} />
        }
      </Read>
    </Page>
  );
}

export function NewRole({ from }: { from: string | null }) {
  const manage = useCan("manage_roles");
  const roles = useResource<RoleRecord[]>(manage && from ? "/api/v1/roles" : null);

  if (!manage) return <NoAccess title={t("Vous ne gérez pas les rôles", "You do not manage roles")} />;
  if (!from) return <Page><RoleForm /></Page>;
  return (
    <Page>
      <Read resource={roles} what={t("les rôles", "the roles")} rows={4}>
        {(all) => {
          const source = all.find((role) => role.key === from);
          return source ? <RoleForm source={source} /> : <RoleForm />;
        }}
      </Read>
    </Page>
  );
}

/** Edits `role`, or creates one, prefilled from `source` when it is a copy. */
function RoleForm({ role, source }: { role?: RoleRecord; source?: RoleRecord }) {
  const { organisation, reload } = useSession();
  const mine = organisation?.permissions ?? [];
  const [name, setName] = useState(role ? role.name : source ? t(`${labelOf(source)} (copie)`, `${labelOf(source)} (copy)`) : "");
  const [description, setDescription] = useState(role ? (role.description ?? "") : source ? roleDescription(source.key, source.description) : "");
  const [rights, setRights] = useState<Permission[]>(() => ((role ?? source)?.permissions ?? []).filter((permission) => delegable().includes(permission) && mine.includes(permission)));
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});
  const [busy, run] = useAction();

  const taken = t("Un rôle porte déjà ce nom.", "A role already has this name.");
  const nameProblem = refused["name"] ? taken
    : !tried ? undefined
      : !name.trim() ? t("Donnez un nom au rôle.", "Give the role a name.")
        : name.trim().length > 64 ? t("64 caractères au plus.", "64 characters at most.") : undefined;
  const tooLong = description.trim().length > 240;
  // An invitation gives no right yet.
  const concerned = role && roleHolders({ ...role, invitations: 0 });
  const seen = visibleMenu(["read", ...rights], false).flatMap((group) => group.entries.map((entry) => ({ id: entry.id, title: entry.title })));

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setRefused({});
    if (!name.trim() || name.trim().length > 64 || tooLong) return;
    const body = { name: name.trim(), description: description.trim(), permissions: rights };
    const saved = await run(
      () => onField(() => (role ? patch(`/api/v1/roles/${role.key}`, body) : post("/api/v1/roles", body)), { role_name_in_use: "name" }),
      role ? t("Rôle enregistré", "Role saved") : t("Rôle créé", "Role created"),
      (error) => setRefused(refusedFields(error)),
    );
    if (!saved) return;
    // Changing one's own role changes what the menu offers.
    if (role && organisation?.roles.some((held) => held.role === role.key)) await reload();
    go("/members/roles");
  };

  return (
    <>
      <Header title={role ? role.name : t("Créer un rôle", "Create a role")} text={t("Cochez ce que ce rôle peut faire. Consulter est toujours permis.", "Tick what this role can do. Reading is always allowed.")} />
      <form noValidate onSubmit={submit} className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_300px]">
        <div className="flex min-w-0 flex-col gap-6">
          <Card title={t("Rôle", "Role")} bodyClassName="p-5">
            <div className="flex flex-col gap-5">
              <Input label={t("Nom", "Name")} placeholder={t("Astreinte", "On call")} value={name} onChange={(event) => { setName(event.target.value); setRefused({}); }} {...fieldError(nameProblem)} />
              <InputArea
                label="Description"
                required={false}
                rows={2}
                value={description}
                onValueChange={setDescription}
                {...(tooLong || refused["description"] ? { error: t("240 caractères au plus.", "240 characters at most.") } : { description: t("Aide à choisir le bon rôle au moment d’inviter.", "Helps pick the right role when inviting.") })}
              />
            </div>
          </Card>
          <Card title={t("Droits", "Rights")} bodyClassName="p-0">
            {permissionGroups().map((group) => (
              <fieldset key={group.title} className="m-0 grid min-w-0 gap-x-6 gap-y-3 border-0 border-t border-solid border-kumo-hairline px-5 py-4 first:border-t-0 sm:grid-cols-[180px_minmax(0,1fr)]">
                <legend className="sr-only">{group.title}</legend>
                <span aria-hidden="true" className="text-base font-medium">{group.title}</span>
                <div className="flex flex-col gap-3">
                  {group.rights.map(([id, label]) => (
                    <Checkbox
                      key={id}
                      label={label}
                      checked={rights.includes(id)}
                      disabled={!mine.includes(id)}
                      onCheckedChange={(checked) => setRights((old) => (checked ? [...old, id] : old.filter((right) => right !== id)))}
                    />
                  ))}
                </div>
              </fieldset>
            ))}
          </Card>
          {concerned && (
            <p className="m-0 text-sm text-kumo-subtle">
              {t(`Le changement s’applique tout de suite à ceux qui ont ce rôle : ${concerned}.`, `The change applies right away to those holding this role: ${concerned}.`)}
            </p>
          )}
          <div className="flex justify-end gap-2">
            <LinkButton href={href("/members/roles")} variant="secondary">{t("Annuler", "Cancel")}</LinkButton>
            <Button type="submit" variant="primary" disabled={busy}>{role ? t("Enregistrer", "Save") : t("Créer le rôle", "Create the role")}</Button>
          </div>
        </div>
        <Card title={t("Menu vu avec ce rôle", "Menu seen with this role")} className="lg:sticky lg:top-6">
          <ul className="m-0 flex list-none flex-col gap-2 p-0 text-base" aria-live="polite">{seen.map((entry) => <li key={entry.id}>{entry.title}</li>)}</ul>
        </Card>
      </form>
    </>
  );
}

/* ------------------------------------------------------------------------ Tokens */

type Scope = "read" | "write" | "push" | "admin";

interface Token {
  id: number;
  name: string;
  scope: Scope | "pages" | "agent";
  monitor_id: number | null;
  expires_at: number | null;
  last_used_at: number | null;
  revoked_at: number | null;
}

interface PushMonitor {
  id: number;
  name: string;
}

const scopes = (): Record<Token["scope"], { name: string; text: string }> => ({
  read: { name: t("Lecture", "Read"), text: t("Consulter les données, sans rien modifier.", "Read the data, without changing anything.") },
  write: { name: t("Écriture", "Write"), text: t("Modifier les moniteurs, les incidents et les maintenances.", "Change monitors, incidents and maintenance.") },
  push: { name: "Push", text: t("Envoyer les signaux d’un seul moniteur Push.", "Send the signals of a single Push monitor.") },
  admin: { name: t("Administration", "Administration"), text: t("Tout ce que permet votre rôle.", "Everything your role allows.") },
  pages: { name: t("Pages", "Pages"), text: "" },
  agent: { name: t("Collecteur", "Collector"), text: "" },
});

/** An expiry is the midnight that ends the chosen day, in UTC. */
const lastDay = (expiresAt: number) => new Intl.DateTimeFormat(locale() === "fr" ? "fr-FR" : "en-GB", { dateStyle: "long", timeZone: "UTC" }).format((expiresAt - 1) * 1000);
const endOfDay = (day: string) => Date.parse(`${day}T00:00:00Z`) / 1000 + 86400;

export function Tokens() {
  const read = useCan("read_tokens");
  const issue = useCan("issue_tokens");
  const revoke = useCan("revoke_tokens");
  const tokens = useList<Token>(read ? "/api/v1/tokens" : null);
  const monitors = useList<PushMonitor>(read || issue ? "/api/v1/monitors?kind=push" : null);
  const [creating, setCreating] = useState(false);
  const [secret, setSecret] = useState<{ name: string; value: string } | null>(null);
  const revocation = useAsked<Token>();
  const [, run] = useAction();

  if (!read && !issue) return <NoAccess title={t("Vous ne gérez pas les jetons d’API", "You do not manage API tokens")} />;

  const create = t("Créer un jeton", "Create a token");
  const monitorName = (id: number) => monitors.data?.find((monitor) => monitor.id === id)?.name ?? t("moniteur supprimé", "deleted monitor");

  return (
    <Page>
      <Header
        title={t("Jetons d’API", "API tokens")}
        text={t("Un jeton laisse un script ou un autre logiciel agir dans cette organisation, sans mot de passe.", "A token lets a script or another program act in this organisation, without a password.")}
        actions={issue && <Button variant="primary" icon={PlusIcon} onClick={() => setCreating(true)}>{create}</Button>}
      />
      {read && (
        <Read resource={tokens} what={t("les jetons", "the tokens")} rows={3}>
          {(all) => {
            const live = all.filter((token) => token.revoked_at === null);
            return live.length === 0 ? (
              <EmptyState icon={<KeyIcon size={40} className="text-kumo-subtle" />} title={t("Aucun jeton", "No token")} text={t("Créez-en un quand un script ou un moniteur Push doit parler à Status Page.", "Create one when a script or a Push monitor needs to talk to Status Page.")}>
                {issue && <Button variant="primary" onClick={() => setCreating(true)}>{create}</Button>}
              </EmptyState>
            ) : (
              <Card title={count(live.length, t("jeton", "token"), t("jetons", "tokens"))} bodyClassName="p-0">
                {live.map((token) => (
                  <Row
                    key={token.id}
                    title={<span className="inline-flex flex-wrap items-center gap-2">{token.name}<Badge variant="outline">{scopes()[token.scope]?.name ?? token.scope}</Badge></span>}
                    text={
                      <>
                        {token.scope === "push" && token.monitor_id !== null && <span className="block">{t(`Pour « ${monitorName(token.monitor_id)} »`, `For “${monitorName(token.monitor_id)}”`)}</span>}
                        {t("Utilisé :", "Used:")} {token.last_used_at === null ? t("Jamais", "Never") : ago(token.last_used_at)}
                        {" · "}
                        {token.expires_at === null ? t("N’expire pas", "Does not expire") : t(`Expire le ${lastDay(token.expires_at)}`, `Expires on ${lastDay(token.expires_at)}`)}
                      </>
                    }
                  >
                    {revoke && <Button size="sm" variant="secondary" aria-label={t(`Révoquer ${token.name}`, `Revoke ${token.name}`)} onClick={() => revocation.ask(token)}>{t("Révoquer…", "Revoke…")}</Button>}
                  </Row>
                ))}
              </Card>
            );
          }}
        </Read>
      )}
      {issue && (
        <NewToken
          open={creating}
          close={() => setCreating(false)}
          monitors={monitors.data ?? []}
          tokens={tokens.data ?? []}
          done={(name, value) => {
            setSecret({ name, value });
            tokens.reload();
          }}
        />
      )}
      {/* The secret leaves the page's memory as soon as the window closes. */}
      <FormDialog
        open={secret !== null}
        close={() => setSecret(null)}
        title={t(`Copiez le jeton « ${secret?.name ?? ""} »`, `Copy the token “${secret?.name ?? ""}”`)}
        text={t("Il n’est affiché qu’une fois. Gardez-le comme un mot de passe.", "It is shown only once. Keep it like a password.")}
      >
        {secret && <CommandBlock text={secret.value} label={t("Copier le jeton", "Copy the token")} primary />}
        <div className="flex justify-end"><Button variant="secondary" onClick={() => setSecret(null)}>{t("J’ai terminé", "I am done")}</Button></div>
      </FormDialog>
      <ConfirmDialog
        open={revocation.open}
        close={revocation.close}
        danger
        title={t(`Révoquer « ${revocation.target?.name ?? ""} » ?`, `Revoke “${revocation.target?.name ?? ""}”?`)}
        action={t("Révoquer le jeton", "Revoke the token")}
        text={t("Ce qui utilise ce jeton perd l’accès tout de suite. C’est définitif.", "Whatever uses this token loses access right away. This cannot be undone.")}
        onConfirm={async () => {
          const token = revocation.target;
          if (token && (await run(() => remove(`/api/v1/tokens/${token.id}`), t("Jeton révoqué", "Token revoked")))) tokens.reload();
        }}
      />
    </Page>
  );
}

function NewToken({ open, close, monitors, tokens, done }: { open: boolean; close: () => void; monitors: PushMonitor[]; tokens: Token[]; done: (name: string, secret: string) => void }) {
  const [name, setName] = useState("");
  const [picked, setPicked] = useState<Scope>("read");
  const [chosen, setChosen] = useState<number | null>(null);
  const [expiry, setExpiry] = useState("");
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});
  const [busy, run] = useAction();

  // Push exists only where there is a Push monitor to speak for.
  const scope: Scope = picked === "push" && monitors.length === 0 ? "read" : picked;
  const monitorId = monitors.find((item) => item.id === chosen)?.id ?? monitors[0]?.id ?? null;
  const offered: Scope[] = monitors.length > 0 ? ["read", "write", "push", "admin"] : ["read", "write", "admin"];
  const holder = tokens.find((token) => token.scope === "push" && token.monitor_id === monitorId && token.revoked_at === null);
  const past = expiry !== "" && endOfDay(expiry) * 1000 <= Date.now();

  const nameProblem = refused["name"] || (tried && !name.trim()) ? t("Donnez un nom : ce qui utilisera ce jeton.", "Give it a name: what will use this token.") : undefined;
  const monitorProblem = refused["monitor_id"] === "push_token_exists"
    ? t(`Il a déjà le jeton « ${holder?.name ?? "…"} ». Révoquez-le avant d’en créer un autre.`, `It already has the token “${holder?.name ?? "…"}”. Revoke it before creating another.`)
    : refused["monitor_id"] ? t("Valeur refusée.", "Value refused.") : undefined;
  const expiryProblem = refused["expires_at"] || (tried && past) ? t("Choisissez une date à venir.", "Choose a date to come.") : undefined;

  const reset = () => {
    setName("");
    setExpiry("");
    setTried(false);
    setRefused({});
  };

  return (
    <FormDialog
      open={open}
      close={() => { reset(); close(); }}
      title={t("Créer un jeton", "Create a token")}
      action={t("Créer le jeton", "Create the token")}
      busy={busy}
      submit={async () => {
        setTried(true);
        setRefused({});
        if (!name.trim() || past) return false;
        let value = "";
        const issued = await run(
          () => onField(async () => {
            value = (await post<{ secret: string }>("/api/v1/tokens", {
              name: name.trim(),
              scope,
              monitor_id: scope === "push" ? monitorId : null,
              expires_at: expiry ? endOfDay(expiry) : null,
            })).secret;
          }, { push_token_exists: "monitor_id" }),
          undefined,
          (error) => setRefused(refusedFields(error)),
        );
        if (issued) done(name.trim(), value);
        return issued;
      }}
    >
      <Input label={t("Nom", "Name")} placeholder={t("Rapport de disponibilité", "Availability report")} maxLength={128} value={name} onChange={(event) => { setName(event.target.value); setRefused({}); }} {...(nameProblem ? fieldError(nameProblem) : { description: t("Ce qui l’utilisera.", "What will use it.") })} />
      <Radio.Group legend={t("Ce qu’il permet", "What it allows")} value={scope} onValueChange={(value) => { setPicked(value as Scope); setRefused({}); }}>
        {offered.map((id) => <Radio.Item key={id} value={id} label={scopes()[id].name} description={scopes()[id].text} />)}
      </Radio.Group>
      {scope === "push" && (
        <Select
          label={t("Moniteur Push", "Push monitor")}
          className="w-full"
          value={String(monitorId)}
          onValueChange={(value) => { setChosen(Number(value)); setRefused({}); }}
          items={Object.fromEntries(monitors.map((item) => [String(item.id), item.name]))}
          {...(monitorProblem ? { error: monitorProblem } : {})}
        />
      )}
      <Input
        type="date"
        label={t("Expire le", "Expires on")}
        required={false}
        min={new Date().toISOString().slice(0, 10)}
        value={expiry}
        onChange={(event) => { setExpiry(event.target.value); setRefused({}); }}
        {...(expiryProblem ? fieldError(expiryProblem) : { description: t("À la fin de la journée, heure UTC. Vide : il n’expire pas.", "At the end of that day, UTC. Empty: it does not expire.") })}
      />
    </FormDialog>
  );
}
