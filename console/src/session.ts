/** Who is signed in, their organisations and what they may do there. */
import { createContext, useContext } from "react";
import { get, setCsrf } from "./api.ts";
import { setTimeZone } from "./format.ts";
import { setLocale, t, type Locale } from "./i18n.ts";

export type Permission =
  | "read" | "operate_monitors" | "manage_monitors" | "manage_maintenance" | "manage_pages" | "manage_incidents"
  | "manage_channels" | "manage_organisation" | "manage_members" | "grant_owner" | "read_tokens" | "issue_tokens"
  | "revoke_tokens" | "read_audit" | "delete_organisation" | "manage_roles";

export interface MyOrganisation {
  slug: string;
  name: string;
  /** The direct role and those held through user groups. */
  roles: { role: string; role_name: string | null }[];
  permissions: Permission[];
  preferred: boolean;
}

export interface Me {
  platform_admin: boolean;
  can_create_organisations: boolean;
  confirmation: "none" | "password" | "code" | "password_and_code";
  organisations: MyOrganisation[];
}

export interface Account {
  email: string;
  email_verified: boolean;
  locale: Locale;
  time_zone: string;
  two_factor_enabled: boolean;
  reauthenticated: boolean;
  csrf_token: string;
}

export interface Session {
  me: Me;
  account: Account;
  /** The organisation on screen; `null` for an account that belongs to none. */
  organisation: MyOrganisation | null;
  choose: (slug: string) => void;
  reload: () => Promise<void>;
}

const STORED = "twt-status-console-organisation";

export async function loadSession(): Promise<{ me: Me; account: Account }> {
  const account = await get<Account>("/api/v1/account");
  setCsrf(account.csrf_token);
  setLocale(account.locale);
  setTimeZone(account.time_zone);
  return { me: await get<Me>("/api/v1/me"), account };
}

/** The link of an alert names its organisation: the console opens there, once. */
function linkedOrganisation(me: Me): MyOrganisation | undefined {
  const [path = "", query = ""] = window.location.hash.split("?");
  const params = new URLSearchParams(query);
  const slug = params.get("organisation");
  if (slug === null) return undefined;
  params.delete("organisation");
  const rest = params.toString();
  window.history.replaceState(null, "", rest ? `${path}?${rest}` : path);
  const linked = me.organisations.find((o) => o.slug === slug);
  if (linked) rememberOrganisation(linked.slug);
  return linked;
}

export function pickOrganisation(me: Me): MyOrganisation | null {
  const linked = linkedOrganisation(me);
  if (linked) return linked;
  let stored: string | null = null;
  try {
    stored = window.localStorage.getItem(STORED);
  } catch {
    /* Without storage the server's preference applies. */
  }
  return me.organisations.find((o) => o.slug === stored) ?? me.organisations.find((o) => o.preferred) ?? me.organisations[0] ?? null;
}

export function rememberOrganisation(slug: string): void {
  try {
    window.localStorage.setItem(STORED, slug);
  } catch {
    /* The choice then lasts for this visit only. */
  }
}

export const SessionContext = createContext<Session | null>(null);

export function useSession(): Session {
  const session = useContext(SessionContext);
  if (!session) throw new Error("no session");
  return session;
}

/** A menu or button hint only: the server checks every right again. */
export function useCan(permission: Permission): boolean {
  return useSession().organisation?.permissions.includes(permission) ?? false;
}

export const roleName = (role: string, custom?: string | null): string =>
  custom ??
  ({
    owner: t("Propriétaire", "Owner"),
    admin: t("Administrateur", "Administrator"),
    editor: t("Éditeur", "Editor"),
    viewer: t("Lecteur", "Viewer"),
  }[role] ?? role);

/** Every role an account holds in an organisation, each named once. */
export const roleNames = ({ roles }: MyOrganisation): string =>
  [...new Set(roles.map(({ role, role_name }) => roleName(role, role_name)))].join(", ");
