/**
 * État de la maquette, en mémoire : recharger la page remet les données d'exemple.
 * Aucun appel réseau. Les délais simulent ceux du moteur, en plus court.
 */
import { createKumoToastManager } from "@cloudflare/kumo";
import { useSyncExternalStore } from "react";
import {
  CANAUX, COLLECTEURS, COMPTES, GABARITS, INCIDENTS, INVITATIONS, JETONS, JOURNAL, MAINTENANCES, MEMBRES, MONITEURS, ORGANISATIONS, PAGES, ROLES_FIXES, ROLES_SUR_MESURE,
  type Canal, type Collecteur, type Compte, type EtatComposant, type EtatMoniteur, type Evenement, type Gabarit, type Incident, type Invitation, type Jeton, type Maintenance,
  type Membre, type Moniteur, type Organisation, type PageStatut, type Permission, type Role,
} from "./donnees.ts";

export type ChoixTheme = "systeme" | "clair" | "sombre";

/** Les situations à juger, dans l'adresse : `?montrer=panne,collecteur`. Elles se cumulent. */
export const SITUATIONS = {
  vide: "Instance neuve",
  panne: "Moniteur en panne",
  collecteur: "Collecteur hors ligne",
  maj: "Mise à jour disponible",
  chargement: "Chargement",
  echec: "Serveur injoignable",
  "sans-adresse": "Adresse publique non réglée",
  "maj-echec": "Mise à jour annulée",
  "maj-bloquee": "Mise à jour sans accès à Docker",
  administrateur: "Vu par un administrateur d’organisation",
  editeur: "Vu par un éditeur",
  lecteur: "Vu par un lecteur",
} as const;
/** Les erreurs de l'assistant et de la connexion. Elles tombent une fois, puis l'essai suivant réussit. */
export const SITUATIONS_ENTREE = {
  "code-refuse": "Code de démarrage refusé",
  "code-expire": "Code de démarrage expiré",
  "trop-essais": "Trop d’essais",
  "autre-navigateur": "Assistant ouvert ailleurs",
  "sans-https": "Assistant ouvert sans HTTPS",
  proxy: "Proxy détecté",
  "serveur-injoignable": "Serveur à rejoindre injoignable",
  "appairage-refuse": "Code d’appairage refusé",
  "mdp-refuse": "Mot de passe refusé",
  entreprise: "Connexion d’entreprise réglée",
} as const;
export type Situation = keyof typeof SITUATIONS | keyof typeof SITUATIONS_ENTREE;

export const LIBELLES_SITUATIONS: Record<Situation, string> = { ...SITUATIONS, ...SITUATIONS_ENTREE };

export type EtapeDepart = "moniteur" | "collecteur" | "page" | "smtp" | "telegram" | "oidc";

export type PhaseMaj = "preparing" | "pulling" | "stopping" | "backing_up" | "recreating" | "checking_health" | "rolling_back" | "succeeded" | "rolled_back";

export interface Etat {
  situations: Situation[];
  theme: ChoixTheme;
  rechercheOuverte: boolean;
  org: string;
  /** Rôle affiché dans l'organisation courante. */
  role: string;
  adminPlateforme: boolean;
  /** Sans vérification en deux étapes, le moteur refuse toute action sensible. */
  deuxFacteurs: boolean;
  /** La fenêtre d'identité sert aussi à changer d'application d'authentification. */
  enrolement: boolean;
  identiteConfirmee: boolean;
  /** Ce qui attend que la personne confirme son identité. */
  apresIdentite: (() => void) | null;
  moniteurs: Moniteur[];
  collecteurs: Collecteur[];
  incidents: Incident[];
  gabarits: Gabarit[];
  maintenances: Maintenance[];
  pages: PageStatut[];
  canaux: Canal[];
  membres: Membre[];
  invitations: Invitation[];
  roles: Role[];
  jetons: Jeton[];
  journal: Evenement[];
  comptes: Compte[];
  organisations: Organisation[];
  premiersPas: { visible: boolean; faits: EtapeDepart[] };
  plateforme: { adresse: string; smtp: boolean; telegram: boolean; oidc: boolean };
  version: string;
  majDisponible: string | null;
  maj: PhaseMaj | null;
}

const copie = <T,>(x: T): T => structuredClone(x);

function depart(situations: Situation[]): Omit<Etat, "theme" | "rechercheOuverte"> {
  const a = (s: Situation) => situations.includes(s);
  const neuve = a("vide");
  let moniteurs = neuve ? [] : copie(MONITEURS);
  let collecteurs = neuve ? copie(COLLECTEURS.slice(0, 1)) : copie(COLLECTEURS);
  let incidents = neuve ? [] : copie(INCIDENTS);
  let pages = neuve ? [] : copie(PAGES);

  if (a("panne") && !neuve) {
    const fin = (n: number): EtatMoniteur[] => Array.from({ length: 30 }, (_, i) => (i >= 30 - n ? "down" : "up"));
    moniteurs = moniteurs.map((m) =>
      m.id === 3 ? { ...m, etat: "down", depuis: "depuis 4 minutes", message: "Le texte « Se connecter » est absent de la page (code 500).", latence: null, recents: fin(4), dispo: { ...m.dispo, j1: 99.7 } }
        : m.id === 1 ? { ...m, etat: "down", depuis: "depuis 4 minutes", recents: fin(4), dispo: { ...m.dispo, j1: 99.7 } } : m);
    incidents = [
      { id: 42, titre: "Panne : Connexion", page: 1, etat: "investigating", impact: "major", publie: false, automatique: true, debut: "aujourd’hui à 10:10", composants: [{ id: 2 }], mises: [{ etat: "investigating", texte: "Nous rencontrons un problème sur ce service et cherchons la cause.", quand: "aujourd’hui à 10:10", iso: "2026-12-22T09:10:00Z" }] },
      ...incidents,
    ];
    pages = pages.map((p) => ({ ...p, composants: p.composants.map((c) => (c.moniteur === 3 ? { ...c, etat: "major_outage" as EtatComposant } : c)) }));
  }
  if (a("collecteur") && !neuve) {
    collecteurs = collecteurs.map((c) => (c.id === 3 ? { ...c, etat: "horsligne", contact: "il y a 26 minutes", file: 0 } : c));
    moniteurs = moniteurs.map((m) => (m.collecteur === 3 ? { ...m, etat: "unknown", depuis: "depuis 26 minutes", latence: null, recents: m.recents.map((x, i) => (i < 4 ? x : "unknown")) } : m));
  }

  const role = a("lecteur") ? "viewer" : a("editeur") ? "editor" : a("administrateur") ? "admin" : "owner";
  const limite = role !== "owner";
  return {
    situations,
    org: "exemple",
    role,
    adminPlateforme: !limite,
    deuxFacteurs: !neuve,
    enrolement: false,
    identiteConfirmee: false,
    apresIdentite: null,
    moniteurs,
    collecteurs,
    incidents,
    gabarits: neuve ? [] : copie(GABARITS),
    maintenances: neuve ? [] : copie(MAINTENANCES),
    pages,
    canaux: neuve ? [] : copie(CANAUX),
    membres: neuve ? copie(MEMBRES.slice(0, 1)) : copie(MEMBRES).map((m) => (m.vous ? { ...m, role } : m)).concat(limite ? [{ id: 9, email: "direction-technique@example.com", role: "owner", actif: true }] : []),
    invitations: neuve ? [] : copie(INVITATIONS),
    roles: neuve ? [] : copie(ROLES_SUR_MESURE),
    jetons: neuve ? [] : copie(JETONS),
    journal: neuve ? [{ id: 1, quand: "aujourd’hui à 10:12", auteur: "admin@example.com", action: "Organisation créée", objet: "Exemple Services", genre: "Organisation" }] : copie(JOURNAL),
    comptes: neuve ? [{ ...copie(COMPTES[0]!), organisations: [{ nom: "Exemple Services", role: "Propriétaire" }] }] : copie(COMPTES),
    organisations: neuve ? copie(ORGANISATIONS.slice(0, 1)) : copie(ORGANISATIONS).map((o) => (o.id === "exemple" ? { ...o, role } : o)),
    premiersPas: { visible: neuve, faits: [] },
    plateforme: { adresse: neuve || a("sans-adresse") ? "" : "https://status.example.com", smtp: !neuve, telegram: false, oidc: a("entreprise") },
    version: "1.3.0",
    majDisponible: a("maj") || a("maj-echec") || a("maj-bloquee") ? "1.4.0" : null,
    maj: a("maj-echec") ? "rolled_back" : null,
  };
}

let etat: Etat = { ...depart([]), theme: "systeme", rechercheOuverte: false };
const abonnes = new Set<() => void>();

export const lireEtat = () => etat;

export function modifier(changement: Partial<Etat> | ((e: Etat) => Partial<Etat>)) {
  etat = { ...etat, ...(typeof changement === "function" ? changement(etat) : changement) };
  for (const prevenir of abonnes) prevenir();
}

export const useMaquette = (): Etat =>
  useSyncExternalStore((prevenir) => {
    abonnes.add(prevenir);
    return () => abonnes.delete(prevenir);
  }, lireEtat);

export function montrerSituations(situations: Situation[]) {
  modifier(depart(situations.filter((s) => s in SITUATIONS || s in SITUATIONS_ENTREE)));
}

/** Lève une erreur montrée, pour que l'essai suivant réussisse. L'adresse n'est pas relue ensuite. */
export const leverSituation = (situation: Situation) => modifier((e) => ({ situations: e.situations.filter((s) => s !== situation) }));

/* --------------------------------------------------------------------- Messages */

export const messages = createKumoToastManager();

export const annoncer = (title: string, description?: string, variant: "success" | "error" | "info" | "default" = "success") => {
  messages.add({ title, variant, ...(description ? { description } : {}) });
};

export const nonSimule = (quoi: string) => annoncer("Maquette", `${quoi} n’est pas simulé ici.`, "info");

/* ----------------------------------------------------------------------- Droits */

export const tousLesRoles = (e: Etat): Role[] => [...ROLES_FIXES, ...e.roles];
export const trouverRole = (e: Etat, id: string): Role | undefined => tousLesRoles(e).find((r) => r.id === id);
export const nomRole = (e: Etat, id: string): string => trouverRole(e, id)?.nom ?? "Rôle supprimé";

/** Ce que la personne connectée peut faire. Le serveur refait toujours le contrôle. */
export function useDroits() {
  const e = useMaquette();
  const droits = trouverRole(e, e.role)?.droits ?? ["read"];
  return { peut: (p: Permission) => droits.includes(p), droits, plateforme: e.adminPlateforme };
}

/* ---------------------------------------------------------------------- Actions */

/** Les actions sensibles demandent une identité confirmée depuis moins de cinq minutes, comme dans le moteur. */
export const avecIdentite = (action: () => void) => (etat.identiteConfirmee ? action() : modifier({ apresIdentite: action }));

let prochain = 100;
export const nouvelId = () => (prochain += 1);

export const nomCollecteur = (e: Etat, id: number) => e.collecteurs.find((c) => c.id === id)?.nom ?? "Collecteur supprimé";

export const changer = <K extends "moniteurs" | "collecteurs" | "incidents" | "gabarits" | "maintenances" | "pages" | "canaux" | "membres" | "invitations" | "jetons" | "comptes">(
  liste: K, id: number, valeurs: Partial<Etat[K][number]>,
) => modifier((e) => ({ [liste]: (e[liste] as { id: number }[]).map((x) => (x.id === id ? { ...x, ...valeurs } : x)) }) as unknown as Partial<Etat>);

export const retirer = (liste: "moniteurs" | "collecteurs" | "incidents" | "gabarits" | "maintenances" | "pages" | "canaux" | "membres" | "invitations" | "jetons", id: number) =>
  modifier((e) => ({ [liste]: (e[liste] as { id: number }[]).filter((x) => x.id !== id) }) as unknown as Partial<Etat>);

export function pauser(ids: number[], pause: boolean) {
  modifier((e) => ({
    moniteurs: e.moniteurs.map((m) => (ids.includes(m.id) || (m.groupe !== undefined && ids.includes(m.groupe)) ? { ...m, etat: pause ? "paused" : "pending", depuis: "à l’instant" } : m)),
  }));
  if (!pause)
    window.setTimeout(() => modifier((e) => ({ moniteurs: e.moniteurs.map((m) => (m.etat === "pending" && ids.includes(m.id) ? { ...m, etat: "up", depuis: "à l’instant", latence: m.latence ?? 40 } : m)) })), 2500);
}

export const noter = (etape: EtapeDepart) => modifier((e) => ({ premiersPas: { ...e.premiersPas, faits: [...new Set([...e.premiersPas.faits, etape])] } }));

const SUITE_MAJ: [PhaseMaj, number][] = [["preparing", 900], ["pulling", 2600], ["stopping", 900], ["backing_up", 1200], ["recreating", 1400], ["checking_health", 1800], ["succeeded", 0]];

/** Déroule les phases réelles de la mise à jour, en quelques secondes au lieu de quelques minutes. */
export function mettreAJour() {
  const avancer = (i: number) => {
    const phase = SUITE_MAJ[i];
    if (!phase) return;
    modifier((e) => ({ maj: phase[0], ...(phase[0] === "succeeded" ? { version: e.majDisponible ?? e.version, majDisponible: null, collecteurs: e.collecteurs.map((c) => (c.genre === "local" ? { ...c, version: e.majDisponible ?? c.version } : c)) } : {}) }));
    if (phase[1]) window.setTimeout(() => avancer(i + 1), phase[1]);
  };
  avancer(0);
}
