/** The limits of an organisation: how they are typed, checked and refused. */
import { number } from "./format.ts";
import { t } from "./i18n.ts";

export const LIMITS = ["max_monitors", "max_pages", "max_collectors", "min_interval_s", "max_emails_per_day"] as const;
export type Limit = (typeof LIMITS)[number];

/** `null` is no limit. */
export type Quota = Record<Limit, number | null>;
/** As typed: empty is no limit. */
export type TypedQuota = Record<Limit, string>;

const perLimit = <T>(value: (limit: Limit) => T) => Object.fromEntries(LIMITS.map((limit) => [limit, value(limit)])) as Record<Limit, T>;

export const typedQuota = (quota: Quota): TypedQuota => perLimit((limit) => (quota[limit] === null ? "" : String(quota[limit])));

export const readQuota = (typed: TypedQuota): Quota => perLimit((limit) => (typed[limit].trim() === "" ? null : Number(typed[limit])));

export function limitProblem(limit: Limit, code: string): string {
  if (code === "required") return t("À fixer avant d’ouvrir l’inscription.", "Set it before opening sign-up.");
  if (limit === "min_interval_s") return t("De 20 à 86 400 secondes, ou rien.", "From 20 to 86,400 seconds, or nothing.");
  return t("Un nombre entier, ou rien.", "A whole number, or nothing.");
}

/** The server's rules. `every` when no limit may be missing. */
export function quotaProblems(typed: TypedQuota, every = false): Partial<Record<Limit, string>> {
  const problems: Partial<Record<Limit, string>> = {};
  for (const limit of LIMITS) {
    const text = typed[limit].trim();
    if (text === "") {
      if (every) problems[limit] = limitProblem(limit, "required");
      continue;
    }
    const value = Number(text);
    if (!/^\d{1,9}$/.test(text) || (limit === "min_interval_s" && (value < 20 || value > 86_400))) problems[limit] = limitProblem(limit, "invalid");
  }
  return problems;
}

/** Nothing used of a limit of zero is no news. */
export const reached = (used: number, limit: number | null): boolean => limit !== null && used > 0 && used >= limit;

/** "3 sur 10", or "3" without a limit. */
export const usedOf = (used: number, limit: number | null): string =>
  limit === null ? number(used) : t(`${number(used)} sur ${number(limit)}`, `${number(used)} of ${number(limit)}`);

/** Networks typed one a line, or separated by commas. */
export const readNetworks = (typed: string): string[] => typed.split(/[\s,]+/).filter(Boolean);
