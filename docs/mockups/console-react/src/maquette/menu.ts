/** Le menu : une seule liste, la même sur tous les écrans, filtrée par les droits. */
import {
  ArrowsClockwiseIcon, BellRingingIcon, BroadcastIcon, CalendarBlankIcon, ClockCounterClockwiseIcon, GearSixIcon, HardDrivesIcon, HouseIcon, IdentificationBadgeIcon, KeyIcon, PulseIcon, SlidersHorizontalIcon, UsersIcon, WarningDiamondIcon, type Icon,
} from "@phosphor-icons/react";
import type { Permission } from "./donnees.ts";

export interface Entree { id: string; titre: string; chemin: string; icone: Icon; /** Un seul de ces droits suffit. */ droits?: Permission[]; mots?: string }
export const MENU: { titre?: string; plateforme?: boolean; entrees: Entree[] }[] = [
  { entrees: [
    { id: "accueil", titre: "Accueil", chemin: "/", icone: HouseIcon },
    { id: "moniteurs", titre: "Moniteurs", chemin: "/moniteurs", icone: PulseIcon, mots: "surveillance http ping disponibilite" },
    { id: "incidents", titre: "Incidents", chemin: "/incidents", icone: WarningDiamondIcon, mots: "panne gabarit" },
    { id: "maintenances", titre: "Maintenances", chemin: "/maintenances", icone: CalendarBlankIcon, mots: "calendrier intervention" },
    { id: "pages", titre: "Pages de statut", chemin: "/pages", icone: BroadcastIcon, mots: "publique composants apparence logo" },
  ] },
  { titre: "Organisation", entrees: [
    { id: "collecteurs", titre: "Collecteurs", chemin: "/collecteurs", icone: HardDrivesIcon, mots: "appairage docker reseau agence" },
    { id: "notifications", titre: "Notifications", chemin: "/notifications", icone: BellRingingIcon, mots: "alerte canal e-mail slack telegram" },
    { id: "membres", titre: "Membres et rôles", chemin: "/membres", icone: UsersIcon, droits: ["manage_members", "manage_roles"], mots: "inviter droits" },
    { id: "jetons", titre: "Jetons d’API", chemin: "/jetons", icone: KeyIcon, droits: ["read_tokens", "issue_tokens"], mots: "push script secret" },
    { id: "journal", titre: "Journal", chemin: "/journal", icone: ClockCounterClockwiseIcon, droits: ["read_audit"], mots: "historique audit" },
    { id: "reglages", titre: "Réglages", chemin: "/reglages", icone: GearSixIcon, droits: ["manage_organisation"], mots: "nom fuseau supprimer" },
  ] },
  { titre: "Plateforme", plateforme: true, entrees: [
    { id: "p-utilisateurs", titre: "Utilisateurs", chemin: "/plateforme/utilisateurs", icone: IdentificationBadgeIcon, mots: "comptes administrateur" },
    { id: "p-collecteurs", titre: "Collecteurs partagés", chemin: "/plateforme/collecteurs", icone: HardDrivesIcon, mots: "region" },
    { id: "p-reglages", titre: "Réglages du serveur", chemin: "/plateforme/reglages", icone: SlidersHorizontalIcon, mots: "smtp adresse publique openid telegram proxy" },
    { id: "p-maj", titre: "Mises à jour", chemin: "/plateforme/mises-a-jour", icone: ArrowsClockwiseIcon, mots: "version docker" },
  ] },
];

export function menuVisible(droits: Permission[], plateforme: boolean) {
  return MENU.filter((g) => !g.plateforme || plateforme)
    .map((g) => ({ ...g, entrees: g.entrees.filter((e) => !e.droits || e.droits.some((d) => droits.includes(d))) }))
    .filter((g) => g.entrees.length > 0);
}
