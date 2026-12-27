/** User groups: what the server answers, what may still be added to one and what withdrawing one takes away. */
import { count } from "./format.ts";
import { locale, t } from "./i18n.ts";

export interface GroupSummary {
  id: number;
  name: string;
  members: number;
  organisations: number;
}

export interface GroupRole {
  role: string;
  /** Set for a role made by the organisation. */
  role_name?: string | null;
}

export interface Group {
  id: number;
  name: string;
  /** Whether the reader may change the members or delete the group. */
  manageable: boolean;
  members: { account_id: number; email: string; active: boolean }[];
  organisations: (GroupRole & { id: number; name: string; removable: boolean })[];
  /** Where the reader may set the group's role, and which ones. */
  assignable: { id: number; name: string; roles: GroupRole[] }[];
}

/** The server's rule: 1 to 64 characters once trimmed, on one line. */
export function nameRefused(typed: string): boolean {
  const name = typed.trim();
  return name === "" || [...name].length > 64 || /\p{Cc}/u.test(name);
}

/** Organisations where the group has no role yet: a role it holds is changed on its own line. */
export const withoutRole = ({ organisations, assignable }: Group): Group["assignable"] =>
  assignable.filter(({ id }) => !organisations.some((held) => held.id === id));

/** The roles that may replace the one held there; none when the reader may not change it. */
export const replacements = ({ assignable }: Group, organisation: number): GroupRole[] =>
  assignable.find(({ id }) => id === organisation)?.roles ?? [];

/** Accounts that may join. A pending invitation has no account yet. */
export const outsiders = <T extends { id: number | null }>(accounts: T[], { members }: Group): (T & { id: number })[] =>
  accounts.filter((account): account is T & { id: number } => account.id !== null && !members.some((member) => member.account_id === account.id));

/** A group with access to the organisation on screen. */
export interface OrganisationGroup extends GroupRole {
  id: number;
  name: string;
  /** Email addresses. */
  members: string[];
}

/** Said before a group loses its role in an organisation: only the platform can give it back. */
export function accessLost({ members }: OrganisationGroup, role: string, organisation: string): string {
  const back = t("Seul un administrateur de la plateforme pourra lui rendre ce rôle.", "Only a platform administrator can give this role back.");
  if (members.length === 0) return `${t("Ce groupe n’a aucun membre : personne ne perd d’accès.", "This group has no members: nobody loses access.")} ${back}`;
  const lost = members.length === 1
    ? t(`Le membre de ce groupe perd le rôle « ${role} » dans ${organisation}.`, `The member of this group loses the role “${role}” in ${organisation}.`)
    : t(`Les ${members.length} membres de ce groupe perdent le rôle « ${role} » dans ${organisation}.`, `The ${members.length} members of this group lose the role “${role}” in ${organisation}.`);
  const then = t("Sans autre rôle ici, un compte perd l’accès et ses jetons d’API. Avec un autre rôle, il devra se reconnecter si ses droits changent.", "With no other role here, an account loses access and its API tokens. With another role, it has to sign in again if its rights change.");
  return `${lost} ${then} ${back}`;
}

/** Who holds a role, in words; nothing when nobody does. A role that is held cannot be deleted. */
export function roleHolders({ members, invitations, groups }: { members: number; invitations: number; groups: number }): string | undefined {
  const held = [
    ...(members ? [count(members, t("membre", "member"), t("membres", "members"))] : []),
    ...(invitations ? [count(invitations, "invitation", "invitations")] : []),
    ...(groups ? [count(groups, t("groupe", "group"), t("groupes", "groups"))] : []),
  ];
  return held.length > 0 ? new Intl.ListFormat(locale(), { type: "conjunction" }).format(held) : undefined;
}
