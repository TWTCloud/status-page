/** Said before an organisation is deleted. */
import { count } from "./format.ts";
import { locale, t } from "./i18n.ts";

/** What deleting the organisation takes away, counted by the server. */
export interface Losses {
  monitors: number;
  pages: number;
  /** Accounts that lose access, the reader included. */
  members: number;
  incidents: number;
}

export function lossesOf({ monitors, pages, members, incidents }: Losses): string {
  const lost = [
    ...(monitors ? [count(monitors, t("moniteur", "monitor"), t("moniteurs", "monitors"))] : []),
    ...(pages ? [count(pages, t("page de statut", "status page"), t("pages de statut", "status pages"))] : []),
    ...(incidents ? [count(incidents, "incident", "incidents")] : []),
  ];
  const list = new Intl.ListFormat(locale(), { type: "conjunction" }).format(lost);
  return [
    ...(list ? [t(`Vous perdez ${list}.`, `You lose ${list}.`)] : []),
    members > 1
      ? t(`Les ${members} membres, vous compris, n’auront plus accès.`, `All ${members} members, you included, lose access.`)
      : t("Vous êtes le seul membre.", "You are the only member."),
  ].join(" ");
}
