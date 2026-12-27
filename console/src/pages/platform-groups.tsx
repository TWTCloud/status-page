/** User groups of the server: their members and the role each group gives in an organisation. */
import { Badge, Banner, Button, Combobox, Input, Select } from "@cloudflare/kumo";
import { LockSimpleIcon, PlusIcon, UserMinusIcon, UsersThreeIcon, XIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { ApiError, patch, post, put, remove } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useList, useResource } from "../data.ts";
import { describe } from "../errors.ts";
import { count } from "../format.ts";
import { nameRefused, outsiders, replacements, withoutRole, type Group, type GroupRole, type GroupSummary } from "../groups.ts";
import { t } from "../i18n.ts";
import { go } from "../route.ts";
import { roleName, useSession } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ConfirmDialog, EmptyState, fieldError, FormDialog, Header, NotFound, Page, Read, Row } from "../ui.tsx";
import { onField, refusedFields, roleDescription, useAsked } from "./access.tsx";
import { platformOnly } from "./platform-settings.tsx";
import { UsersHeader, type PlatformUser } from "./platform.tsx";

const API = "/api/v1/platform/groups";
const BASE = "/platform/users/groups";

const label = ({ role, role_name }: GroupRole) => roleName(role, role_name);
const choices = (roles: GroupRole[]) => Object.fromEntries(roles.map((choice) => [choice.role, label(choice)]));

const Nothing = ({ children }: { children: string }) => <p className="m-0 px-4 py-6 text-base text-pretty text-kumo-subtle">{children}</p>;

/* ------------------------------------------------------------------------- List */

export function PlatformGroups() {
  const { me } = useSession();
  const groups = useResource<GroupSummary[]>(me.platform_admin ? API : null);
  const [creating, setCreating] = useState(false);
  useCrumb(t("Groupes", "Groups"));
  if (!me.platform_admin) return platformOnly();

  const create = <Button variant="primary" icon={PlusIcon} onClick={() => setCreating(true)}>{t("Créer un groupe", "Create a group")}</Button>;
  const what = t("Un groupe donne à ses membres un rôle dans chaque organisation choisie, en plus de leurs rôles directs.", "A group gives its members one role in each organisation you choose, on top of their own roles.");
  return (
    <Page>
      <UsersHeader {...(groups.data?.length ? { actions: create } : {})} />
      <Read resource={groups} what={t("les groupes", "the groups")} rows={3}>
        {(all) => all.length === 0 ? (
          <EmptyState icon={<UsersThreeIcon size={40} className="text-kumo-subtle" />} title={t("Aucun groupe", "No group")} text={what}>{create}</EmptyState>
        ) : (
          <Card title={count(all.length, t("groupe", "group"), t("groupes", "groups"))} text={what} bodyClassName="p-0">
            {all.map((group) => (
              <Row
                key={group.id}
                to={`${BASE}/${group.id}`}
                title={group.name}
                text={[
                  group.members === 0 ? t("Aucun membre", "No member") : count(group.members, t("membre", "member"), t("membres", "members")),
                  group.organisations === 0 ? t("aucun rôle", "no role") : t(`un rôle dans ${count(group.organisations, "organisation", "organisations")}`, `a role in ${count(group.organisations, "organisation", "organisations")}`),
                ].join(", ")}
              />
            ))}
          </Card>
        )}
      </Read>
      <NameDialog open={creating} close={() => setCreating(false)} done={({ id }) => go(`${BASE}/${id}`)} />
    </Page>
  );
}

/** Creates a group, or renames `group`. */
function NameDialog({ group, open, close, done }: { group?: Group; open: boolean; close: () => void; done: (saved: Group) => void }) {
  const [typed, setTyped] = useState<string>();
  const [problem, setProblem] = useState<string>();
  const [busy, run] = useAction();
  const name = typed ?? group?.name ?? "";
  const refused = t("Saisissez un nom de 1 à 64 caractères.", "Enter a name of 1 to 64 characters.");

  return (
    <FormDialog
      open={open}
      close={() => { setTyped(undefined); setProblem(undefined); close(); }}
      title={group ? t("Renommer le groupe", "Rename the group") : t("Créer un groupe", "Create a group")}
      {...(group ? {} : { text: t("Vous ajouterez ensuite ses membres et ses rôles.", "You then add its members and roles.") })}
      action={group ? t("Renommer", "Rename") : t("Créer le groupe", "Create the group")}
      busy={busy}
      submit={async () => {
        if (nameRefused(name)) {
          setProblem(refused);
          return false;
        }
        let saved: Group | undefined;
        const written = await run(
          () => onField(async () => {
            const body = { name: name.trim() };
            saved = group ? await patch<Group>(`${API}/${group.id}`, body) : await post<Group>(API, body);
          }, { group_name_in_use: "name" }),
          group ? t("Groupe renommé", "Group renamed") : t("Groupe créé", "Group created"),
          (error) => {
            const code = refusedFields(error)["name"];
            if (code) setProblem(code === "group_name_in_use" ? t("Un autre groupe porte déjà ce nom.", "Another group already has this name.") : refused);
          },
        );
        if (saved) done(saved);
        return written;
      }}
    >
      <Input label={t("Nom du groupe", "Group name")} placeholder={t("Astreinte", "On call")} autoComplete="off" value={name} onChange={(event) => { setTyped(event.target.value); setProblem(undefined); }} {...fieldError(problem)} />
    </FormDialog>
  );
}

/* ----------------------------------------------------------------------- Detail */

export function PlatformGroupDetail({ id }: { id: number }) {
  const { me } = useSession();
  const resource = useResource<Group>(me.platform_admin ? `${API}/${id}` : null);
  useCrumb(resource.data?.name, { title: t("Groupes", "Groups"), to: BASE });
  if (!me.platform_admin) return platformOnly();
  if (resource.error instanceof ApiError && resource.error.status === 404)
    return <NotFound title={t("Ce groupe n’existe pas", "This group does not exist")} back={BASE} label={t("Voir les groupes", "View groups")} />;
  return (
    <Page narrow>
      <Read resource={resource} what={t("le groupe", "the group")} rows={3}>
        {(group) => <Detail group={group} reload={resource.reload} />}
      </Read>
    </Page>
  );
}

const signInAgain = () => t("Les membres dont les droits changent devront se reconnecter.", "Members whose rights change will have to sign in again.");
const tokensLost = () => t("Les jetons d’API d’un compte sont révoqués dans les organisations où il ne lui reste aucun rôle.", "The API tokens of an account are revoked in the organisations where it has no role left.");

function Detail({ group, reload }: { group: Group; reload: () => void }) {
  const [dialog, setDialog] = useState<"rename" | "delete" | "member" | "role" | null>(null);
  const removal = useAsked<Group["members"][number]>();
  const change = useAsked<{ organisation: Group["organisations"][number]; to: GroupRole }>();
  const withdrawal = useAsked<Group["organisations"][number]>();
  const [busy, run] = useAction();
  const path = `${API}/${group.id}`;
  const close = () => setDialog(null);

  const write = async (action: () => Promise<unknown>, done: string) => {
    if (await run(action, done)) reload();
  };

  return (
    <>
      <Header
        title={group.name}
        actions={
          <>
            <Button variant="secondary" onClick={() => setDialog("rename")}>{t("Renommer…", "Rename…")}</Button>
            {group.manageable && <Button variant="secondary-destructive" disabled={busy} onClick={() => setDialog("delete")}>{t("Supprimer…", "Delete…")}</Button>}
          </>
        }
      />
      <div className="flex flex-col gap-6">
        {!group.manageable && (
          <Banner variant="secondary" icon={<LockSimpleIcon size={18} />} title={t("Ce groupe détient un rôle qui dépasse vos droits", "This group holds a role beyond your rights")} description={t("Vous ne pouvez ni modifier ses membres ni le supprimer.", "You cannot change its members or delete it.")} />
        )}
        <Card
          title={t("Membres", "Members")}
          {...(group.manageable ? { control: <Button size="sm" variant="secondary" icon={PlusIcon} onClick={() => setDialog("member")}>{t("Ajouter un membre", "Add a member")}</Button> } : {})}
          bodyClassName="p-0"
        >
          {group.members.length === 0 ? <Nothing>{t("Ce groupe n’a aucun membre.", "This group has no members.")}</Nothing> : group.members.map((member) => (
            <Row key={member.account_id} title={<span className="break-all">{member.email}{!member.active && <Badge variant="outline" className="ml-2">{t("Désactivé", "Disabled")}</Badge>}</span>}>
              {group.manageable && <Button variant="ghost" shape="square" icon={UserMinusIcon} disabled={busy} aria-label={t(`Retirer ${member.email}`, `Remove ${member.email}`)} onClick={() => removal.ask(member)} />}
            </Row>
          ))}
        </Card>
        <Card
          title={t("Rôles dans les organisations", "Roles in organisations")}
          text={group.assignable.length === 0
            ? t("Vous n’avez aucun rôle à attribuer : il faut gérer les membres d’une organisation.", "You have no role to give: this takes managing the members of an organisation.")
            : t("Un seul rôle par organisation, dans la limite de vos propres droits. Le rôle Propriétaire reste nominatif.", "One role per organisation, within your own rights. Owner is always given to a person.")}
          {...(withoutRole(group).length > 0 ? { control: <Button size="sm" variant="secondary" icon={PlusIcon} onClick={() => setDialog("role")}>{t("Donner un rôle", "Give a role")}</Button> } : {})}
          bodyClassName="p-0"
        >
          {group.organisations.length === 0 ? <Nothing>{t("Ce groupe n’a encore aucun rôle.", "This group has no role yet.")}</Nothing> : group.organisations.map((organisation) => {
            const offered = replacements(group, organisation.id);
            return (
              <Row key={organisation.id} title={organisation.name}>
                {offered.length > 0 ? (
                  <Select
                    className="w-40"
                    aria-label={t(`Rôle dans ${organisation.name}`, `Role in ${organisation.name}`)}
                    disabled={busy}
                    value={organisation.role}
                    items={choices(offered)}
                    onValueChange={(value) => {
                      const to = offered.find(({ role }) => role === value);
                      if (to && to.role !== organisation.role) change.ask({ organisation, to });
                    }}
                  />
                ) : <Badge variant="outline">{label(organisation)}</Badge>}
                {organisation.removable && <Button variant="ghost" shape="square" icon={XIcon} disabled={busy} aria-label={t(`Retirer le rôle dans ${organisation.name}`, `Withdraw the role in ${organisation.name}`)} onClick={() => withdrawal.ask(organisation)} />}
              </Row>
            );
          })}
        </Card>
      </div>

      <NameDialog group={group} open={dialog === "rename"} close={close} done={reload} />
      <AddMember group={group} open={dialog === "member"} close={close} done={reload} />
      <GiveRole group={group} open={dialog === "role"} close={close} done={reload} />
      <ConfirmDialog
        open={removal.open}
        close={removal.close}
        danger
        title={t("Retirer ce membre du groupe ?", "Remove this member from the group?")}
        action={t("Retirer du groupe", "Remove from the group")}
        text={<><span className="font-medium break-all">{removal.target?.email}</span> {t("perd les rôles donnés par le groupe et garde ses rôles directs.", "loses the roles given by the group and keeps its own.")} {tokensLost()}</>}
        onConfirm={() => {
          const member = removal.target;
          if (member) void write(() => remove(`${path}/members/${member.account_id}`), t("Membre retiré", "Member removed"));
        }}
      />
      <ConfirmDialog
        open={change.open}
        close={change.close}
        title={change.target ? t(`Donner le rôle « ${label(change.target.to)} » ?`, `Give the role “${label(change.target.to)}”?`) : ""}
        action={t("Changer le rôle", "Change the role")}
        text={change.target && <>{t(`Il remplace le rôle « ${label(change.target.organisation)} » dans`, `It replaces the role “${label(change.target.organisation)}” in`)} <span className="font-medium">{change.target.organisation.name}</span>. {roleDescription(change.target.to.role)} {signInAgain()}</>}
        onConfirm={() => {
          const asked = change.target;
          if (asked) void write(() => put(`${path}/organisations/${asked.organisation.id}`, { role: asked.to.role }), t("Rôle modifié", "Role changed"));
        }}
      />
      <ConfirmDialog
        open={withdrawal.open}
        close={withdrawal.close}
        danger
        title={t(`Retirer le rôle dans « ${withdrawal.target?.name ?? ""} » ?`, `Withdraw the role in “${withdrawal.target?.name ?? ""}”?`)}
        action={t("Retirer le rôle", "Withdraw the role")}
        text={<>{t("Les membres du groupe perdent ce rôle dans l’organisation et gardent leurs rôles directs.", "Members of the group lose this role in the organisation and keep their own.")} {tokensLost()}</>}
        onConfirm={() => {
          const organisation = withdrawal.target;
          if (organisation) void write(() => remove(`${path}/organisations/${organisation.id}`), t("Rôle retiré", "Role withdrawn"));
        }}
      />
      <ConfirmDialog
        open={dialog === "delete"}
        close={close}
        danger
        title={t(`Supprimer le groupe « ${group.name} » ?`, `Delete the group “${group.name}”?`)}
        action={t("Supprimer le groupe", "Delete the group")}
        text={<>{t("Les membres perdent les rôles donnés par le groupe. Leurs comptes et leurs rôles directs sont conservés.", "Members lose the roles given by the group. Their accounts and own roles are kept.")} {tokensLost()}</>}
        onConfirm={async () => {
          if (await run(() => remove(path), t("Groupe supprimé", "Group deleted"))) go(BASE);
        }}
      />
    </>
  );
}

function AddMember({ group, open, close, done }: { group: Group; open: boolean; close: () => void; done: () => void }) {
  const users = useList<PlatformUser>(open ? "/api/v1/platform/users" : null);
  const [email, setEmail] = useState<string | null>(null);
  const [tried, setTried] = useState(false);
  const [busy, run] = useAction();
  const accounts = outsiders(users.data ?? [], group);
  const problem = users.error !== undefined ? describe(users.error) : tried && !email ? t("Choisissez un compte.", "Choose an account.") : undefined;

  return (
    <FormDialog
      open={open}
      close={() => { setEmail(null); setTried(false); close(); }}
      title={t("Ajouter un membre", "Add a member")}
      text={t("Ce compte reçoit les rôles du groupe, en plus des siens. Si ses droits changent, il devra se reconnecter.", "This account gets the roles of the group on top of its own. If its rights change, it will have to sign in again.")}
      action={t("Ajouter au groupe", "Add to the group")}
      busy={busy}
      submit={async () => {
        setTried(true);
        const account = accounts.find((candidate) => candidate.email === email);
        if (!account) return false;
        const added = await run(() => put(`${API}/${group.id}/members/${account.id}`), t("Membre ajouté", "Member added"));
        if (added) done();
        return added;
      }}
    >
      <Combobox
        items={accounts.map((account) => account.email)}
        value={email}
        onValueChange={(value) => setEmail(value === null ? null : String(value))}
        label={t("Compte", "Account")}
        {...(problem ? { error: problem } : { description: t("La personne doit déjà avoir un compte sur ce serveur.", "The person must already have an account on this server.") })}
      >
        <Combobox.TriggerValue className="w-full" placeholder={t("Choisir un compte", "Choose an account")} />
        <Combobox.Content>
          <Combobox.Input placeholder={t("Chercher une adresse", "Search for an address")} aria-label={t("Chercher un compte", "Search for an account")} />
          <Combobox.Empty>{users.loading ? t("Lecture des comptes…", "Reading the accounts…") : t("Aucun autre compte à cette adresse.", "No other account at this address.")}</Combobox.Empty>
          <Combobox.List>{(item: string) => <Combobox.Item key={item} value={item}>{item}</Combobox.Item>}</Combobox.List>
        </Combobox.Content>
      </Combobox>
    </FormDialog>
  );
}

function GiveRole({ group, open, close, done }: { group: Group; open: boolean; close: () => void; done: () => void }) {
  const [picked, setPicked] = useState<{ organisation?: number; role?: string }>({});
  const [tried, setTried] = useState(false);
  const [busy, run] = useAction();
  const free = withoutRole(group);
  const organisation = free.find(({ id }) => id === picked.organisation) ?? (free.length === 1 ? free[0] : undefined);
  const roles = organisation?.roles ?? [];
  // The least right first, as when inviting someone.
  const role = (roles.find((choice) => choice.role === picked.role) ?? roles.find((choice) => choice.role === "viewer") ?? roles[0])?.role;

  return (
    <FormDialog
      open={open}
      close={() => { setPicked({}); setTried(false); close(); }}
      title={t("Donner un rôle", "Give a role")}
      text={<>{t("Chaque membre du groupe l’aura dans cette organisation, en plus de ses rôles directs.", "Every member of the group will have it in this organisation, on top of their own roles.")} {signInAgain()}</>}
      action={t("Donner le rôle", "Give the role")}
      busy={busy}
      submit={async () => {
        setTried(true);
        if (!organisation || !role) return false;
        const given = await run(() => put(`${API}/${group.id}/organisations/${organisation.id}`, { role }), t("Rôle donné", "Role given"));
        if (given) done();
        return given;
      }}
    >
      <Select
        label="Organisation"
        className="w-full"
        placeholder={t("Choisir une organisation", "Choose an organisation")}
        value={organisation ? String(organisation.id) : null}
        onValueChange={(value) => setPicked({ organisation: Number(value) })}
        items={Object.fromEntries(free.map(({ id, name }) => [String(id), name]))}
        {...(tried && !organisation ? { error: t("Choisissez une organisation.", "Choose an organisation.") } : {})}
      />
      {organisation && role && (
        <Select
          label={t("Rôle", "Role")}
          className="w-full"
          value={role}
          onValueChange={(value) => setPicked({ organisation: organisation.id, role: String(value) })}
          items={choices(roles)}
          description={roleDescription(role)}
        />
      )}
    </FormDialog>
  );
}
