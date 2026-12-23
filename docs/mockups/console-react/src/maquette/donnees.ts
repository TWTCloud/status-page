/** Données fictives : adresses de documentation (`192.0.2.0/24`) et domaine `example.com` seulement. */

/** L'heure de la maquette. Les dates sont écrites par rapport à elle : elles ne vieillissent pas. */
export const MAINTENANT = new Date("2026-12-22T10:14:00+01:00");

/* ----------------------------------------------------------------------- Droits */

export type Permission =
  | "read" | "operate_monitors" | "manage_monitors" | "manage_maintenance" | "manage_incidents" | "manage_pages" | "manage_channels"
  | "manage_organisation" | "manage_roles" | "manage_members" | "read_tokens" | "issue_tokens" | "revoke_tokens" | "read_audit"
  | "grant_owner" | "delete_organisation";

/** Les droits qu'un rôle sur mesure peut recevoir, rangés comme dans le moteur. */
export const GROUPES_DROITS: { titre: string; droits: { id: Permission; libelle: string; texte?: string }[] }[] = [
  { titre: "Moniteurs", droits: [
    { id: "operate_monitors", libelle: "Mettre en pause, reprendre et tester" },
    { id: "manage_monitors", libelle: "Créer, modifier et supprimer" },
  ] },
  { titre: "Incidents", droits: [{ id: "manage_incidents", libelle: "Rédiger, publier et résoudre" }] },
  { titre: "Maintenances", droits: [{ id: "manage_maintenance", libelle: "Planifier, démarrer et terminer" }] },
  { titre: "Pages de statut", droits: [{ id: "manage_pages", libelle: "Créer, modifier et publier" }] },
  { titre: "Notifications", droits: [{ id: "manage_channels", libelle: "Gérer les canaux de notification" }] },
  { titre: "Membres et rôles", droits: [
    { id: "manage_members", libelle: "Inviter, retirer et changer de rôle" },
    { id: "manage_roles", libelle: "Créer et modifier les rôles" },
  ] },
  { titre: "Jetons d’API", droits: [
    { id: "read_tokens", libelle: "Voir la liste" },
    { id: "issue_tokens", libelle: "Créer" },
    { id: "revoke_tokens", libelle: "Révoquer" },
  ] },
  { titre: "Organisation", droits: [
    { id: "manage_organisation", libelle: "Modifier les réglages et les collecteurs" },
    { id: "read_audit", libelle: "Consulter le journal" },
  ] },
];

export const DROITS_DELEGABLES = GROUPES_DROITS.flatMap((g) => g.droits.map((d) => d.id));

export interface Role { id: string; nom: string; description: string; droits: Permission[]; fixe?: boolean }

export const ROLES_FIXES: Role[] = [
  { id: "owner", nom: "Propriétaire", description: "Tout, y compris supprimer l’organisation et nommer d’autres propriétaires.", droits: ["read", ...DROITS_DELEGABLES, "grant_owner", "delete_organisation"], fixe: true },
  { id: "admin", nom: "Administrateur", description: "Tout, sauf supprimer l’organisation et nommer un propriétaire.", droits: ["read", ...DROITS_DELEGABLES], fixe: true },
  { id: "editor", nom: "Éditeur", description: "Gère les pages, les incidents et les maintenances. Met les moniteurs en pause et les teste.", droits: ["read", "operate_monitors", "manage_maintenance", "manage_pages", "manage_incidents"], fixe: true },
  { id: "viewer", nom: "Lecteur", description: "Consulte tout, ne modifie rien.", droits: ["read"], fixe: true },
];

/* -------------------------------------------------------------------- Moniteurs */

export type EtatMoniteur = "up" | "down" | "pending" | "maintenance" | "paused" | "unknown";

export type TypeMoniteur =
  | "http" | "keyword" | "json-query" | "dns" | "port" | "ping" | "websocket-upgrade" | "push" | "group"
  | "snmp" | "mysql" | "postgres" | "sqlserver" | "mongodb" | "redis" | "smtp" | "grpc-keyword" | "mqtt" | "rabbitmq" | "kafka-producer" | "radius" | "sip-options";

export interface Certificat { titulaire: string; emetteur: string; expiration: string; jours: number }

export interface Moniteur {
  id: number;
  nom: string;
  type: TypeMoniteur;
  cible: string;
  description?: string;
  collecteur: number;
  groupe?: number;
  etiquettes: string[];
  etat: EtatMoniteur;
  /** Depuis quand il est dans cet état. */
  depuis: string;
  message?: string;
  dispo: { j1: number | null; j7: number | null; j30: number | null; an: number | null };
  latence: number | null;
  recents: EtatMoniteur[];
  certificat?: Certificat;
  canaux: number[];
  intervalle: number;
  valeurs: Record<string, string>;
}

const recents = (n: number, exceptions: Record<number, EtatMoniteur> = {}, base: EtatMoniteur = "up"): EtatMoniteur[] =>
  Array.from({ length: n }, (_, i) => exceptions[i] ?? base);

const PLEIN = { j1: 100, j7: 100, j30: 99.98, an: 99.95 };

export const MONITEURS: Moniteur[] = [
  { id: 1, nom: "Site public", type: "group", cible: "2 moniteurs", collecteur: 1, etiquettes: [], etat: "up", depuis: "depuis 34 jours", dispo: { j1: 100, j7: 100, j30: 99.97, an: 99.94 }, latence: null, recents: recents(30), canaux: [], intervalle: 60, valeurs: {} },
  { id: 2, nom: "Page d’accueil", type: "http", cible: "https://www.example.com", collecteur: 1, groupe: 1, etiquettes: ["public"], etat: "up", depuis: "depuis 34 jours", dispo: PLEIN, latence: 142, recents: recents(30), certificat: { titulaire: "www.example.com", emetteur: "Autorité d’exemple R3", expiration: "3 mars 2027", jours: 71 }, canaux: [1, 2], intervalle: 60, valeurs: { url: "https://www.example.com" } },
  { id: 3, nom: "Page de connexion", type: "keyword", cible: "https://app.example.com/connexion", collecteur: 1, groupe: 1, etiquettes: ["public", "application"], etat: "up", depuis: "depuis 12 jours", dispo: { j1: 100, j7: 100, j30: 99.91, an: 99.9 }, latence: 208, recents: recents(30), certificat: { titulaire: "app.example.com", emetteur: "Autorité d’exemple R3", expiration: "11 janvier 2027", jours: 20 }, canaux: [1, 2], intervalle: 60, valeurs: { url: "https://app.example.com/connexion", keyword: "Se connecter" } },
  { id: 4, nom: "API, état de santé", type: "json-query", cible: "https://api.example.com/health", collecteur: 4, etiquettes: ["application"], etat: "up", depuis: "depuis 4 jours", dispo: { j1: 100, j7: 99.62, j30: 99.84, an: 99.91 }, latence: 96, recents: recents(30), certificat: { titulaire: "api.example.com", emetteur: "Autorité d’exemple R3", expiration: "3 mars 2027", jours: 71 }, canaux: [1, 2], intervalle: 60, valeurs: { url: "https://api.example.com/health", json_path: "$.status", operator: "==", expected: "\"ok\"" } },
  { id: 5, nom: "Nom de domaine", type: "dns", cible: "example.com, type A", collecteur: 1, etiquettes: ["public"], etat: "up", depuis: "depuis 61 jours", dispo: { j1: 100, j7: 100, j30: 100, an: 100 }, latence: 18, recents: recents(30), canaux: [1], intervalle: 300, valeurs: { host: "example.com", record_type: "A" } },
  { id: 6, nom: "Notifications en direct", type: "websocket-upgrade", cible: "wss://live.example.com/ws", collecteur: 1, etiquettes: ["application"], etat: "up", depuis: "depuis 9 jours", dispo: { j1: 100, j7: 100, j30: 99.72, an: 99.8 }, latence: 64, recents: recents(30, { 11: "pending" }), certificat: { titulaire: "live.example.com", emetteur: "Autorité d’exemple R3", expiration: "3 mars 2027", jours: 71 }, canaux: [1], intervalle: 60, valeurs: { websocket_url: "wss://live.example.com/ws" } },
  { id: 7, nom: "Serveur de fichiers", type: "port", cible: "192.0.2.20:445", collecteur: 2, etiquettes: ["réseau interne"], etat: "up", depuis: "depuis 27 jours", dispo: { j1: 100, j7: 100, j30: 99.99, an: 99.93 }, latence: 3, recents: recents(30), canaux: [1], intervalle: 60, valeurs: { host: "192.0.2.20", port: "445" } },
  { id: 8, nom: "Base de données", type: "postgres", cible: "192.0.2.31:5432", collecteur: 2, etiquettes: ["réseau interne", "application"], etat: "up", depuis: "depuis 27 jours", dispo: { j1: 100, j7: 100, j30: 100, an: 99.97 }, latence: 7, recents: recents(30), canaux: [1, 3], intervalle: 60, valeurs: { host: "192.0.2.31", port: "5432", database: "application" } },
  { id: 9, nom: "Routeur de l’agence", type: "ping", cible: "192.0.2.129", collecteur: 3, etiquettes: ["réseau interne"], etat: "up", depuis: "depuis 2 jours", dispo: { j1: 100, j7: 98.9, j30: 99.6, an: 99.7 }, latence: 11, recents: recents(30), canaux: [1], intervalle: 60, valeurs: { host: "192.0.2.129" } },
  { id: 10, nom: "Sauvegarde de nuit", type: "push", cible: "Signal attendu toutes les 24 h", collecteur: 1, etiquettes: [], etat: "up", depuis: "depuis 58 jours", dispo: { j1: 100, j7: 100, j30: 100, an: 99.4 }, latence: null, recents: recents(30), canaux: [1], intervalle: 86400, valeurs: {} },
  { id: 11, nom: "Envoi d’e-mails", type: "smtp", cible: "smtp.example.com:587", collecteur: 1, etiquettes: ["application"], etat: "up", depuis: "depuis 18 minutes", dispo: { j1: 97.8, j7: 99.68, j30: 99.8, an: 99.88 }, latence: 512, recents: recents(30, Object.fromEntries(Array.from({ length: 12 }, (_, i) => [i, "down" as const]))), canaux: [1], intervalle: 60, valeurs: { host: "smtp.example.com", port: "587" } },
  { id: 12, nom: "Imprimante de l’accueil", type: "ping", cible: "192.0.2.77", collecteur: 2, etiquettes: ["réseau interne"], etat: "paused", depuis: "depuis le 14 décembre", dispo: { j1: null, j7: null, j30: 99.2, an: 98.9 }, latence: null, recents: recents(30, {}, "paused"), canaux: [], intervalle: 300, valeurs: { host: "192.0.2.77" } },
];

/* ------------------------------------------------------------------ Collecteurs */

export type EtatCollecteur = "disponible" | "enligne" | "horsligne" | "attente" | "suspendu";
export interface Collecteur {
  id: number;
  nom: string;
  genre: "local" | "prive" | "partage";
  region?: string;
  etat: EtatCollecteur;
  contact: string;
  version: string;
  file: number;
}

export const COLLECTEURS: Collecteur[] = [
  { id: 1, nom: "Collecteur local", genre: "local", etat: "disponible", contact: "en continu", version: "1.3.0", file: 0 },
  { id: 2, nom: "Siège", genre: "prive", etat: "enligne", contact: "il y a 6 s", version: "1.3.0", file: 0 },
  { id: 3, nom: "Agence de Lyon", genre: "prive", etat: "enligne", contact: "il y a 11 s", version: "1.3.0", file: 0 },
  { id: 4, nom: "Europe de l’Ouest", genre: "partage", region: "Europe de l’Ouest", etat: "enligne", contact: "il y a 4 s", version: "1.3.0", file: 0 },
];

/* --------------------------------------------------------------------- Incidents */

export type EtatIncident = "investigating" | "identified" | "monitoring" | "resolved" | "scheduled";
export type Impact = "none" | "minor" | "major" | "critical";
export type EtatComposant = "operational" | "degraded_performance" | "partial_outage" | "major_outage" | "under_maintenance" | "unknown";

export const ETATS_INCIDENT: Record<EtatIncident, string> = { investigating: "En cours d’analyse", identified: "Cause identifiée", monitoring: "Sous surveillance", resolved: "Résolu", scheduled: "Programmé" };
export const IMPACTS: Record<Impact, string> = { none: "Aucun impact", minor: "Impact mineur", major: "Impact majeur", critical: "Impact critique" };
export const ETATS_COMPOSANT: Record<EtatComposant, string> = { operational: "Opérationnel", degraded_performance: "Performances dégradées", partial_outage: "Panne partielle", major_outage: "Panne majeure", under_maintenance: "En maintenance", unknown: "Données manquantes" };

export interface MiseAJour { etat: EtatIncident; texte: string; quand: string; iso: string }
export interface Incident {
  id: number;
  titre: string;
  page: number;
  etat: EtatIncident;
  impact: Impact;
  publie: boolean;
  automatique?: boolean;
  debut: string;
  fin?: string;
  composants: { id: number; force?: EtatComposant }[];
  mises: MiseAJour[];
}

export const INCIDENTS: Incident[] = [
  { id: 41, titre: "Retards dans l’envoi des e-mails", page: 1, etat: "monitoring", impact: "minor", publie: true, debut: "aujourd’hui à 09:24", composants: [{ id: 5, force: "degraded_performance" }], mises: [
    { etat: "monitoring", texte: "Les e-mails partent de nouveau normalement. Nous gardons le service sous surveillance jusqu’à midi.", quand: "aujourd’hui à 09:58", iso: "2026-12-22T08:58:00Z" },
    { etat: "identified", texte: "Le serveur d’envoi refusait les connexions. Il a été redémarré.", quand: "aujourd’hui à 09:41", iso: "2026-12-22T08:41:00Z" },
    { etat: "investigating", texte: "Les e-mails de confirmation arrivent avec du retard. Nous cherchons la cause.", quand: "aujourd’hui à 09:24", iso: "2026-12-22T08:24:00Z" },
  ] },
  { id: 40, titre: "Lenteurs sur l’API", page: 1, etat: "investigating", impact: "minor", publie: false, debut: "hier à 17:05", composants: [{ id: 3 }], mises: [
    { etat: "investigating", texte: "Certaines requêtes prennent plus de deux secondes.", quand: "hier à 17:05", iso: "2026-12-21T16:05:00Z" },
  ] },
  { id: 38, titre: "API indisponible", page: 1, etat: "resolved", impact: "major", publie: true, debut: "18 décembre à 14:02", fin: "18 décembre à 14:41", composants: [{ id: 3 }], mises: [
    { etat: "resolved", texte: "L’API répond normalement depuis 14 h 41.", quand: "18 décembre à 14:58", iso: "2026-12-18T13:58:00Z" },
    { etat: "identified", texte: "Une mise à jour empêchait l’API de démarrer. Nous revenons à la version précédente.", quand: "18 décembre à 14:20", iso: "2026-12-18T13:20:00Z" },
    { etat: "investigating", texte: "L’API ne répond plus. Nous cherchons la cause.", quand: "18 décembre à 14:02", iso: "2026-12-18T13:02:00Z" },
  ] },
  { id: 35, titre: "Page de connexion inaccessible", page: 1, etat: "resolved", impact: "critical", publie: true, debut: "10 décembre à 08:12", fin: "10 décembre à 08:50", composants: [{ id: 2 }], mises: [
    { etat: "resolved", texte: "La connexion fonctionne de nouveau pour tout le monde.", quand: "10 décembre à 08:50", iso: "2026-12-10T07:50:00Z" },
    { etat: "investigating", texte: "La page de connexion affiche une erreur.", quand: "10 décembre à 08:12", iso: "2026-12-10T07:12:00Z" },
  ] },
];

export interface Gabarit { id: number; nom: string; titre: string; impact: Impact; message: string }
export const GABARITS: Gabarit[] = [
  { id: 1, nom: "Service inaccessible", titre: "Service inaccessible", impact: "major", message: "Le service ne répond plus. Nous cherchons la cause et donnerons des nouvelles dans 30 minutes." },
  { id: 2, nom: "Lenteurs", titre: "Lenteurs sur le service", impact: "minor", message: "Le service répond plus lentement que d’habitude. Nous cherchons la cause." },
  { id: 3, nom: "Fournisseur en panne", titre: "Perturbation chez un fournisseur", impact: "minor", message: "Un de nos fournisseurs rencontre une panne. Nous suivons son rétablissement." },
];

/* ----------------------------------------------------------------- Maintenances */

export type Strategie = "single" | "interval" | "weekdays" | "monthdays" | "cron" | "manual";
export const STRATEGIES: Record<Strategie, string> = { single: "Une seule fois", interval: "Tous les N jours", weekdays: "Certains jours de la semaine", monthdays: "Certains jours du mois", cron: "Expression cron", manual: "À la main" };
export interface Maintenance {
  id: number;
  nom: string;
  strategie: Strategie;
  /** Résumé en clair de la planification. */
  resume: string;
  /** Jours de la semaine affichée (0 = lundi 21 décembre) et heures. */
  semaine: { jour: number; debut: string; fin: string }[];
  duree: number;
  cibles: number[];
  active: boolean;
  encours?: boolean;
  description?: string;
  annonce?: { page: number; titre: string; message: string; composants: number[] };
}
export const MAINTENANCES: Maintenance[] = [
  { id: 1, nom: "Mise à jour de l’API", strategie: "single", resume: "Mercredi 23 décembre, de 22:00 à 23:00", semaine: [{ jour: 2, debut: "22:00", fin: "23:00" }], duree: 60, cibles: [4], active: true, annonce: { page: 1, titre: "Mise à jour de l’API", message: "L’API sera coupée quelques minutes pendant la mise à jour.", composants: [3] } },
  { id: 2, nom: "Entretien de la base de données", strategie: "weekdays", resume: "Le dimanche, de 02:00 à 03:30", semaine: [{ jour: 6, debut: "02:00", fin: "03:30" }], duree: 90, cibles: [8], active: true },
  { id: 3, nom: "Intervention sur le réseau de l’agence", strategie: "manual", resume: "Démarrée et terminée à la main", semaine: [], duree: 0, cibles: [9], active: true },
];

/* -------------------------------------------------------------- Pages de statut */

export interface Composant { id: number; moniteur: number; nom: string; description: string; groupe: number | null; publie: boolean; seuil?: number; etat: EtatComposant; force?: { etat: EtatComposant; motif: string } }
export interface GroupePage { id: number; nom: string; description: string }
export interface PageStatut {
  id: number;
  titre: string;
  slug: string;
  description: string;
  langue: "fr" | "en";
  visibilite: "public" | "unlisted";
  publiee: boolean;
  accent: string;
  logo: string | null;
  favicon: string | null;
  liens: { libelle: string; url: string }[];
  /** « Propulsé par Status Page · TWT Cloud » en bas de la page publique. */
  mention: boolean;
  batons: "pleins" | "arrondis" | "reperes";
  disposition: "legende" | "liste" | "cartes";
  /** « auto » suit le navigateur et donne au visiteur un bouton pour changer. */
  theme: "auto" | "clair" | "sombre";
  groupes: GroupePage[];
  composants: Composant[];
}

export const PAGES: PageStatut[] = [
  {
    id: 1, titre: "Exemple Services", slug: "exemple", description: "État du site, de l’application et de l’API.", langue: "fr", visibilite: "public", publiee: true, accent: "", logo: null, favicon: null, mention: true, batons: "pleins", disposition: "legende", theme: "auto",
    liens: [{ libelle: "Site web", url: "https://www.example.com" }, { libelle: "Contact", url: "https://www.example.com/contact" }],
    groupes: [{ id: 1, nom: "Site et application", description: "" }, { id: 2, nom: "Services techniques", description: "Utilisés par les logiciels reliés à l’application." }],
    composants: [
      { id: 1, moniteur: 2, nom: "Site web", description: "Pages publiques du site.", groupe: 1, publie: true, etat: "operational" },
      { id: 2, moniteur: 3, nom: "Connexion", description: "", groupe: 1, publie: true, etat: "operational" },
      { id: 3, moniteur: 4, nom: "API", description: "", groupe: 2, publie: true, seuil: 800, etat: "operational" },
      { id: 4, moniteur: 6, nom: "Notifications en direct", description: "", groupe: 2, publie: true, etat: "operational" },
      { id: 5, moniteur: 11, nom: "E-mails", description: "Confirmations et mots de passe oubliés.", groupe: null, publie: true, etat: "degraded_performance" },
      { id: 6, moniteur: 5, nom: "Nom de domaine", description: "", groupe: null, publie: false, etat: "operational" },
    ],
  },
  {
    id: 2, titre: "Outils internes", slug: "outils-internes", description: "", langue: "fr", visibilite: "unlisted", publiee: false, accent: "", logo: null, favicon: null, liens: [], mention: true, batons: "pleins", disposition: "legende", theme: "auto",
    groupes: [],
    composants: [
      { id: 21, moniteur: 7, nom: "Serveur de fichiers", description: "", groupe: null, publie: true, etat: "operational" },
      { id: 22, moniteur: 8, nom: "Base de données", description: "", groupe: null, publie: true, etat: "operational" },
    ],
  },
];

/* --------------------------------------------------------------- Notifications */

export type TypeCanal = "email" | "slack" | "discord" | "teams" | "telegram" | "ntfy" | "webhook";
export const TYPES_CANAL: Record<TypeCanal, { nom: string; aide: string; champs: { cle: string; libelle: string; exemple?: string; facultatif?: boolean; secret?: boolean }[] }> = {
  email: { nom: "E-mail", aide: "Un message à une adresse.", champs: [{ cle: "recipient", libelle: "Destinataire", exemple: "astreinte@example.com" }] },
  slack: { nom: "Slack", aide: "Un message dans un salon.", champs: [{ cle: "url", libelle: "URL de notification", exemple: "https://…", secret: true }] },
  teams: { nom: "Microsoft Teams", aide: "Un message dans un canal.", champs: [{ cle: "url", libelle: "URL de notification", exemple: "https://…", secret: true }] },
  discord: { nom: "Discord", aide: "Un message dans un salon.", champs: [{ cle: "url", libelle: "URL de notification", exemple: "https://…", secret: true }] },
  telegram: { nom: "Telegram", aide: "Un message par un robot.", champs: [{ cle: "bot_token", libelle: "Jeton du robot", secret: true }, { cle: "chat_id", libelle: "Conversation de destination" }] },
  ntfy: { nom: "ntfy", aide: "Une notification sur téléphone.", champs: [{ cle: "server", libelle: "Serveur", exemple: "https://ntfy.example.com" }, { cle: "topic", libelle: "Sujet" }, { cle: "token", libelle: "Jeton", facultatif: true, secret: true }] },
  webhook: { nom: "Webhook", aide: "Une requête vers votre logiciel.", champs: [{ cle: "url", libelle: "URL de notification", exemple: "https://…", secret: true }] },
};
export interface Canal { id: number; nom: string; type: TypeCanal; actif: boolean; defaut: boolean; livraison: "livre" | "echec" | "reessai" | "aucune"; quand?: string }
export const CANAUX: Canal[] = [
  { id: 1, nom: "Boîte de l’équipe", type: "email", actif: true, defaut: true, livraison: "livre", quand: "aujourd’hui à 09:56" },
  { id: 2, nom: "Salon des alertes", type: "slack", actif: true, defaut: false, livraison: "livre", quand: "18 décembre à 14:41" },
  { id: 3, nom: "Téléphone d’astreinte", type: "ntfy", actif: true, defaut: false, livraison: "echec", quand: "19 décembre à 23:10" },
  { id: 4, nom: "Ancien outil de suivi", type: "webhook", actif: false, defaut: false, livraison: "aucune" },
];

/* ------------------------------------------------- Membres, jetons, journal, comptes */

export const ROLES_SUR_MESURE: Role[] = [
  { id: "r-support", nom: "Support", description: "Tient les visiteurs informés, sans toucher aux moniteurs.", droits: ["read", "manage_incidents"] },
  { id: "r-exploitation", nom: "Exploitation", description: "Règle les moniteurs et planifie les interventions.", droits: ["read", "operate_monitors", "manage_monitors", "manage_maintenance", "manage_channels"] },
];

export interface Membre { id: number; email: string; role: string; actif: boolean; vous?: boolean }
export const MEMBRES: Membre[] = [
  { id: 1, email: "admin@example.com", role: "owner", actif: true, vous: true },
  { id: 2, email: "exploitation@example.com", role: "r-exploitation", actif: true },
  { id: 3, email: "support@example.com", role: "r-support", actif: true },
  { id: 4, email: "direction@example.com", role: "viewer", actif: true },
];
export interface Invitation { id: number; email: string; role: string; etat: "attente" | "expiree"; quand: string }
export const INVITATIONS: Invitation[] = [
  { id: 1, email: "reseau@example.com", role: "editor", etat: "attente", quand: "envoyée hier, valable encore 6 jours" },
  { id: 2, email: "stage@example.com", role: "viewer", etat: "expiree", quand: "envoyée le 9 décembre" },
];

export type Portee = "read" | "write" | "admin" | "push";
export const PORTEES: Record<Portee, { nom: string; texte: string }> = {
  read: { nom: "Lecture", texte: "Consulter les données, sans rien modifier." },
  write: { nom: "Écriture", texte: "Modifier les moniteurs, les incidents et les maintenances." },
  push: { nom: "Push", texte: "Envoyer les signaux d’un seul moniteur Push." },
  admin: { nom: "Administration", texte: "Tout ce que permet votre rôle." },
};
export interface Jeton { id: number; nom: string; portee: Portee; moniteur?: number; expire: string; utilise: string }
export const JETONS: Jeton[] = [
  { id: 1, nom: "Signal de la sauvegarde", portee: "push", moniteur: 10, expire: "Jamais", utilise: "aujourd’hui à 03:12" },
  { id: 2, nom: "Rapport mensuel", portee: "read", expire: "30 juin 2027", utilise: "1er décembre" },
  { id: 3, nom: "Script de déploiement", portee: "write", expire: "31 janvier 2027", utilise: "Jamais" },
];

export interface Evenement { id: number; quand: string; auteur: string; action: string; objet: string; genre: string; avant?: string; apres?: string }
export const JOURNAL: Evenement[] = [
  { id: 9, quand: "aujourd’hui à 09:58", auteur: "support@example.com", action: "Mise à jour ajoutée", objet: "Retards dans l’envoi des e-mails", genre: "Incident" },
  { id: 8, quand: "aujourd’hui à 09:24", auteur: "support@example.com", action: "Incident publié", objet: "Retards dans l’envoi des e-mails", genre: "Incident" },
  { id: 7, quand: "hier à 16:40", auteur: "admin@example.com", action: "Rôle modifié", objet: "Exploitation", genre: "Rôle", avant: "Mettre en pause, reprendre et tester ; Planifier, démarrer et terminer", apres: "Mettre en pause, reprendre et tester ; Créer, modifier et supprimer ; Planifier, démarrer et terminer ; Gérer les canaux de notification" },
  { id: 6, quand: "hier à 16:31", auteur: "admin@example.com", action: "Invitation envoyée", objet: "reseau@example.com", genre: "Invitation" },
  { id: 5, quand: "19 décembre à 11:08", auteur: "exploitation@example.com", action: "Moniteur modifié", objet: "Base de données", genre: "Moniteur" },
  { id: 4, quand: "18 décembre à 14:58", auteur: "support@example.com", action: "Incident résolu", objet: "API indisponible", genre: "Incident" },
  { id: 3, quand: "14 décembre à 10:22", auteur: "exploitation@example.com", action: "Moniteur mis en pause", objet: "Imprimante de l’accueil", genre: "Moniteur" },
  { id: 2, quand: "2 décembre à 09:15", auteur: "admin@example.com", action: "Collecteur appairé", objet: "Agence de Lyon", genre: "Collecteur" },
  { id: 1, quand: "2 décembre à 09:02", auteur: "Jeton « Script de déploiement »", action: "Page modifiée", objet: "Exemple Services", genre: "Page" },
];

export interface Organisation { id: string; nom: string; slug: string; role: string }
export const ORGANISATIONS: Organisation[] = [
  { id: "exemple", nom: "Exemple Services", slug: "exemple", role: "owner" },
  { id: "laboratoire", nom: "Laboratoire", slug: "laboratoire", role: "admin" },
  { id: "association", nom: "Association locale", slug: "association", role: "viewer" },
];

export interface Compte { id: number; email: string; actif: boolean; admin: boolean; cree: boolean; organisations: { nom: string; role: string }[]; vous?: boolean }
export const COMPTES: Compte[] = [
  { id: 1, email: "admin@example.com", actif: true, admin: true, cree: true, vous: true, organisations: [{ nom: "Exemple Services", role: "Propriétaire" }, { nom: "Laboratoire", role: "Administrateur" }, { nom: "Association locale", role: "Lecteur" }] },
  { id: 2, email: "exploitation@example.com", actif: true, admin: false, cree: true, organisations: [{ nom: "Exemple Services", role: "Exploitation" }, { nom: "Laboratoire", role: "Éditeur" }] },
  { id: 3, email: "support@example.com", actif: true, admin: false, cree: false, organisations: [{ nom: "Exemple Services", role: "Support" }] },
  { id: 4, email: "direction@example.com", actif: true, admin: false, cree: false, organisations: [{ nom: "Exemple Services", role: "Lecteur" }] },
  { id: 5, email: "ancien@example.com", actif: false, admin: false, cree: false, organisations: [{ nom: "Association locale", role: "Éditeur" }] },
];

/* ---------------------------------------------------------------------- Mesures */

/** Suite pseudo-aléatoire stable : deux captures du même écran sont identiques. */
export function suite(graine: number) {
  let x = (graine * 2654435761) >>> 0 || 1;
  return () => {
    x ^= x << 13; x >>>= 0;
    x ^= x >>> 17;
    x ^= x << 5; x >>>= 0;
    return x / 4294967296;
  };
}

export type Periode = "24h" | "7d" | "30d" | "1y";
export const PERIODES: Record<Periode, { libelle: string; points: number; pas: number }> = {
  "24h": { libelle: "24 h", points: 96, pas: 15 * 60 },
  "7d": { libelle: "7 jours", points: 84, pas: 2 * 3600 },
  "30d": { libelle: "30 jours", points: 90, pas: 8 * 3600 },
  "1y": { libelle: "1 an", points: 73, pas: 5 * 86400 },
};

export interface Mesure { t: number; ms: number | null; panne: boolean }

export function mesures(m: Moniteur, periode: Periode): Mesure[] {
  const { points, pas } = PERIODES[periode];
  const alea = suite(m.id * 31 + points);
  const base = m.latence ?? 200;
  const fin = MAINTENANT.getTime();
  return Array.from({ length: points }, (_, i) => {
    const t = fin - (points - 1 - i) * pas * 1000;
    const vague = Math.sin((i / points) * Math.PI * 4 + m.id) * 0.12;
    const pic = alea() > 0.965 ? 0.9 + alea() : 0;
    const enPanne = m.etat === "down" && periode === "24h" && i > points - 4;
    return { t, ms: enPanne || m.etat === "paused" ? null : Math.max(1, Math.round(base * (1 + vague + (alea() - 0.5) * 0.22 + pic))), panne: enPanne };
  });
}

/** Les 90 jours affichés par la page publique. */
export function jours(composant: Composant): { etat: EtatComposant; uptime: number }[] {
  const alea = suite(composant.id * 97 + 5);
  return Array.from({ length: 90 }, (_, i) => {
    if (composant.moniteur === 4 && i === 85) return { etat: "major_outage", uptime: 97.3 };
    if (composant.moniteur === 3 && i === 77) return { etat: "major_outage", uptime: 97.4 };
    if (composant.moniteur === 11 && i === 89) return { etat: "degraded_performance", uptime: 97.8 };
    if (alea() > 0.985) return { etat: "partial_outage", uptime: 99.1 };
    return { etat: "operational", uptime: 100 };
  });
}
