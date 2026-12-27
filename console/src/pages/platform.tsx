/** Every account of the server: invitations, platform rights and deactivation. Groups are the second tab. */
import { Badge, Button, Checkbox, DropdownMenu, Input } from "@cloudflare/kumo";
import { CheckIcon, DotsThreeIcon, PlusIcon, ProhibitIcon, SlidersHorizontalIcon } from "@phosphor-icons/react";
import { useState, type ReactNode } from "react";
import { post, put } from "../api.ts";
import { useList } from "../data.ts";
import { count } from "../format.ts";
import { t } from "../i18n.ts";
import { href } from "../route.ts";
import { roleName, useSession } from "../session.ts";
import { announce, useAction } from "../toast.ts";
import { Card, CommandBlock, ConfirmDialog, CopyValue, fieldError, FormDialog, Header, Page, Read, RouteTabs } from "../ui.tsx";
import { onField, refusedFields, useAsked } from "./access.tsx";
import { platformOnly } from "./platform-settings.tsx";

export interface PlatformUser {
  /** `null` while the account only exists as an invitation. */
  id: number | null;
  email: string;
  status: "active" | "pending" | "disabled";
  rights: { platform_admin: boolean; can_create_organisations: boolean };
  organisations: { slug: string; name: string; role: string; role_name?: string | null }[];
  groups: { id: number; name: string }[];
}

export function UsersHeader({ actions }: { actions?: ReactNode }) {
  return (
    <>
      <Header title={t("Utilisateurs", "Users")} text={t("Tous les comptes de ce serveur. Les rôles se donnent dans chaque organisation, ou par un groupe.", "Every account of this server. Roles are given inside each organisation, or through a group.")} actions={actions} />
      <div className="mb-5"><RouteTabs base="/platform/users" tabs={[{ id: "", title: t("Comptes", "Accounts") }, { id: "groups", title: t("Groupes", "Groups") }]} /></div>
    </>
  );
}

export function PlatformUsers() {
  const { me, account, reload } = useSession();
  const users = useList<PlatformUser>(me.platform_admin ? "/api/v1/platform/users" : null);
  const [inviting, setInviting] = useState(false);
  // Set when the server cannot send mail: the code then has to be handed over.
  const [handover, setHandover] = useState<{ email: string; code: string } | null>(null);
  const editing = useAsked<PlatformUser>();
  const [draft, setDraft] = useState({ admin: false, create: false });
  const disabling = useAsked<PlatformUser>();
  const [busy, run] = useAction();

  if (!me.platform_admin) return platformOnly();

  const setStatus = async (user: PlatformUser, enabled: boolean) => {
    if (await run(() => put(`/api/v1/platform/users/${user.id}/status`, { enabled }), enabled ? t("Compte réactivé", "Account enabled again") : t("Compte désactivé", "Account disabled"))) users.reload();
  };

  const rightsOf = (user: PlatformUser) =>
    user.rights.platform_admin ? t("Administrateur de la plateforme", "Platform administrator")
      : user.rights.can_create_organisations ? t("Peut créer des organisations", "Can create organisations") : null;

  const admins = users.data?.filter((user) => user.status === "active" && user.rights.platform_admin) ?? [];
  const lastAdmin = admins.length === 1 && admins[0]?.id === editing.target?.id;

  return (
    <Page>
      <UsersHeader actions={<Button variant="primary" icon={PlusIcon} onClick={() => setInviting(true)}>{t("Inviter sur la plateforme", "Invite to the platform")}</Button>} />
      <Read resource={users} what={t("les utilisateurs", "the users")} rows={5}>
        {(all) => (
          <Card title={count(all.length, t("compte", "account"), t("comptes", "accounts"))} bodyClassName="p-0">
            <ul className="m-0 list-none p-0">
              {all.map((user) => {
                const self = user.email === account.email;
                return (
                  <li key={user.id ?? user.email} className="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
                    <div className="min-w-0 flex-1 basis-60">
                      <div className="flex flex-wrap items-center gap-2 text-base font-medium">
                        <span className="break-all">{user.email}{self && <span className="ml-1.5 font-normal text-kumo-subtle">{t("(vous)", "(you)")}</span>}</span>
                        {user.status === "disabled" && <Badge variant="outline">{t("Désactivé", "Disabled")}</Badge>}
                        {user.status === "pending" && <Badge variant="outline">{t("Invité", "Invited")}</Badge>}
                      </div>
                      <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">
                        {user.organisations.length > 0 ? user.organisations.map((item) => `${item.name} (${roleName(item.role, item.role_name)})`).join(", ") : user.groups.length === 0 && t("Aucune organisation", "No organisation")}
                        {user.groups.length > 0 && (
                          <div>
                            {user.groups.length > 1 ? t("Groupes : ", "Groups: ") : t("Groupe : ", "Group: ")}
                            {user.groups.map((group, i) => <span key={group.id}>{i > 0 && ", "}<a className="text-kumo-link" href={href(`/platform/users/groups/${group.id}`)}>{group.name}</a></span>)}
                          </div>
                        )}
                      </div>
                    </div>
                    {rightsOf(user) && <span className="text-sm text-kumo-subtle">{rightsOf(user)}</span>}
                    {user.id !== null && (
                      <DropdownMenu>
                        <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={t(`Actions pour ${user.email}`, `Actions for ${user.email}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                        <DropdownMenu.Content align="end" className="min-w-56">
                          <DropdownMenu.Item icon={SlidersHorizontalIcon} onClick={() => { setDraft({ admin: user.rights.platform_admin, create: user.rights.can_create_organisations }); editing.ask(user); }}>{t("Droits sur la plateforme…", "Platform rights…")}</DropdownMenu.Item>
                          {!self && <DropdownMenu.Separator />}
                          {!self && (user.status === "disabled"
                            ? <DropdownMenu.Item icon={CheckIcon} onClick={() => void setStatus(user, true)}>{t("Réactiver", "Enable again")}</DropdownMenu.Item>
                            : <DropdownMenu.Item icon={ProhibitIcon} variant="danger" onClick={() => disabling.ask(user)}>{t("Désactiver…", "Disable…")}</DropdownMenu.Item>)}
                        </DropdownMenu.Content>
                      </DropdownMenu>
                    )}
                  </li>
                );
              })}
            </ul>
          </Card>
        )}
      </Read>

      <Invite open={inviting} close={() => setInviting(false)} done={(email, code) => {
        users.reload();
        if (code) setHandover({ email, code });
        else announce(t("Invitation envoyée", "Invitation sent"));
      }} />

      <FormDialog
        open={handover !== null}
        close={() => setHandover(null)}
        title={t("Transmettez ce code", "Pass this code on")}
        text={t(`Ce serveur n’envoie pas d’e-mails. Donnez ce code à ${handover?.email ?? ""} : il n’est affiché qu’une fois et vaut 7 jours.`, `This server sends no email. Give this code to ${handover?.email ?? ""}: it is shown only once and lasts 7 days.`)}
      >
        {handover && <CommandBlock text={handover.code} label={t("Copier le code", "Copy the code")} primary />}
        <p className="m-0 text-sm text-kumo-subtle">{t("Page où le saisir :", "Page where it is entered:")} <CopyValue value={`${window.location.origin}/console/#/invitation`} /></p>
        <div className="flex justify-end">
          <Button variant="secondary" onClick={() => setHandover(null)}>{t("J’ai terminé", "I am done")}</Button>
        </div>
      </FormDialog>

      <FormDialog
        open={editing.open}
        close={editing.close}
        title={t("Droits sur la plateforme", "Platform rights")}
        text={<span className="break-all">{editing.target?.email}</span>}
        action={t("Enregistrer", "Save")}
        busy={busy}
        submit={async () => {
          const user = editing.target;
          if (!user) return true;
          const done = await run(() => put(`/api/v1/platform/users/${user.id}/rights`, { platform_admin: draft.admin, can_create_organisations: draft.create }), t("Droits enregistrés", "Rights saved"));
          if (done) {
            users.reload();
            // One's own rights decide what the menu offers.
            if (user.email === account.email) void reload();
          }
          return done;
        }}
      >
        <div className="flex flex-col gap-4">
          <div>
            <Checkbox label={t("Administrateur de la plateforme", "Platform administrator")} checked={draft.admin} disabled={lastAdmin} onCheckedChange={(checked) => setDraft((old) => ({ ...old, admin: checked }))} />
            <p className="mt-1 mb-0 ml-6 text-sm text-pretty text-kumo-subtle">
              {lastAdmin
                ? t("Seul administrateur actif : nommez-en un autre avant de retirer ce droit.", "Only active administrator: name another before removing this right.")
                : t("Voit la rubrique « Plateforme » : comptes, réglages du serveur et mises à jour.", "Sees the “Platform” section: accounts, server settings and updates.")}
            </p>
          </div>
          <div>
            <Checkbox label={t("Créer des organisations", "Create organisations")} checked={draft.admin || draft.create} disabled={draft.admin} onCheckedChange={(checked) => setDraft((old) => ({ ...old, create: checked }))} />
            <p className="mt-1 mb-0 ml-6 text-sm text-pretty text-kumo-subtle">
              {draft.admin ? t("Compris dans le droit d’administrateur.", "Included in the administrator right.") : t("Devient propriétaire de celles qu’il crée.", "Becomes the owner of those they create.")}
            </p>
          </div>
        </div>
      </FormDialog>

      <ConfirmDialog
        open={disabling.open}
        close={disabling.close}
        danger
        title={t("Désactiver ce compte ?", "Disable this account?")}
        action={t("Désactiver le compte", "Disable the account")}
        text={<><span className="font-medium break-all">{disabling.target?.email}</span> {t("est déconnecté partout et ses jetons d’API sont révoqués. Vous pourrez réactiver le compte, pas les jetons.", "is signed out everywhere and their API tokens are revoked. You can enable the account again, not the tokens.")}</>}
        onConfirm={() => {
          if (disabling.target) void setStatus(disabling.target, false);
        }}
      />
    </Page>
  );
}

function Invite({ open, close, done }: { open: boolean; close: () => void; done: (email: string, code: string | null) => void }) {
  const [email, setEmail] = useState("");
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Record<string, string>>({});
  const [busy, run] = useAction();
  const incomplete = !/^\S+@\S+\.\S+$/.test(email.trim());
  const messages: Record<string, string> = {
    account_exists: t("Un compte utilise déjà cette adresse.", "An account already uses this address."),
    invitation_pending: t("Une invitation est déjà en attente pour cette adresse.", "An invitation is already pending for this address."),
  };
  const problem = refused["email"] ? (messages[refused["email"]] ?? t("Saisissez une adresse e-mail complète.", "Enter a full email address."))
    : tried && incomplete ? t("Saisissez une adresse e-mail complète.", "Enter a full email address.") : undefined;

  return (
    <FormDialog
      open={open}
      close={() => { setTried(false); setRefused({}); close(); }}
      title={t("Inviter sur la plateforme", "Invite to the platform")}
      text={t("La personne crée son compte avec le code reçu, valable 7 jours. Vous réglerez ensuite ses droits.", "They create their account with the code they receive, valid for 7 days. You then set their rights.")}
      action={t("Envoyer l’invitation", "Send the invitation")}
      busy={busy}
      submit={async () => {
        setTried(true);
        setRefused({});
        if (incomplete) return false;
        let code: string | null = null;
        const sent = await run(
          () => onField(async () => {
            code = (await post<{ code: string | null }>("/api/v1/platform/users/invitations", { email: email.trim() })).code;
          }, { account_exists: "email", invitation_pending: "email" }),
          undefined,
          (error) => setRefused(refusedFields(error)),
        );
        if (sent) {
          done(email.trim(), code);
          setEmail("");
        }
        return sent;
      }}
    >
      <Input
        type="email"
        label={t("Adresse e-mail", "Email address")}
        placeholder="prenom@example.com"
        value={email}
        onChange={(event) => { setEmail(event.target.value); setRefused({}); }}
        {...(problem ? fieldError(problem) : { description: t("Pour donner accès à une seule organisation, invitez plutôt depuis « Membres et rôles ».", "To give access to a single organisation, invite from “Members and roles” instead.") })}
      />
    </FormDialog>
  );
}
