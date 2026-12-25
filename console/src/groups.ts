/** User groups: what the server answers and what may still be added to one. */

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
