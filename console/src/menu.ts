/** One menu, the same on every screen, filtered by rights. */
import {
  ArrowsClockwiseIcon, BellRingingIcon, BroadcastIcon, BuildingsIcon, CalendarBlankIcon, ClockCounterClockwiseIcon, GearSixIcon, HardDrivesIcon, HouseIcon, IdentificationBadgeIcon, KeyIcon, PulseIcon, SlidersHorizontalIcon, UsersIcon, WarningDiamondIcon, type Icon,
} from "@phosphor-icons/react";
import { t } from "./i18n.ts";
import type { Permission } from "./session.ts";

export interface Entry {
  id: string;
  title: string;
  path: string;
  icon: Icon;
  /** One of these rights is enough. */
  rights?: Permission[];
  /** Extra words for the quick search. */
  words?: string;
}

export interface Group {
  title?: string;
  platform?: boolean;
  entries: Entry[];
}

export const menu = (): Group[] => [
  { entries: [
    { id: "home", title: t("Accueil", "Home"), path: "/", icon: HouseIcon },
    { id: "monitors", title: t("Moniteurs", "Monitors"), path: "/monitors", icon: PulseIcon, words: "http ping uptime" },
    { id: "incidents", title: "Incidents", path: "/incidents", icon: WarningDiamondIcon },
    { id: "maintenances", title: "Maintenances", path: "/maintenances", icon: CalendarBlankIcon },
    { id: "pages", title: t("Pages de statut", "Status pages"), path: "/pages", icon: BroadcastIcon, words: "public logo" },
  ] },
  { title: "Organisation", entries: [
    { id: "collectors", title: t("Collecteurs", "Collectors"), path: "/collectors", icon: HardDrivesIcon, words: "docker pairing appairage" },
    { id: "notifications", title: "Notifications", path: "/notifications", icon: BellRingingIcon, words: "e-mail slack telegram gotify pushover matrix mattermost" },
    { id: "members", title: t("Membres et rôles", "Members and roles"), path: "/members", icon: UsersIcon, rights: ["manage_members", "manage_roles"] },
    { id: "tokens", title: t("Jetons d’API", "API tokens"), path: "/tokens", icon: KeyIcon, rights: ["read_tokens", "issue_tokens"] },
    { id: "audit", title: t("Journal", "Audit log"), path: "/audit", icon: ClockCounterClockwiseIcon, rights: ["read_audit"] },
    { id: "settings", title: t("Réglages", "Settings"), path: "/settings", icon: GearSixIcon, rights: ["manage_organisation"] },
  ] },
  { title: t("Plateforme", "Platform"), platform: true, entries: [
    { id: "platform-users", title: t("Utilisateurs", "Users"), path: "/platform/users", icon: IdentificationBadgeIcon, words: "comptes accounts groupes groups" },
    { id: "platform-organisations", title: "Organisations", path: "/platform/organisations", icon: BuildingsIcon, words: "quota limites limits inscription sign-up cibles targets suspension" },
    { id: "platform-collectors", title: t("Collecteurs partagés", "Shared collectors"), path: "/platform/collectors", icon: HardDrivesIcon },
    { id: "platform-settings", title: t("Réglages du serveur", "Server settings"), path: "/platform/settings", icon: SlidersHorizontalIcon, words: "smtp oidc telegram" },
    { id: "platform-updates", title: t("Mises à jour", "Updates"), path: "/platform/updates", icon: ArrowsClockwiseIcon, words: "version docker" },
  ] },
];

export function visibleMenu(rights: Permission[], platform: boolean): Group[] {
  return menu()
    .filter((group) => !group.platform || platform)
    .map((group) => ({ ...group, entries: group.entries.filter((entry) => !entry.rights || entry.rights.some((right) => rights.includes(right))) }))
    .filter((group) => group.entries.length > 0);
}
