/**
 * Les 22 types du moteur et leurs champs (`src/admin/monitors/form.rs` et `phase5_form.rs`).
 * `essentiels` : ce qu'il faut pour commencer. `avances` : repliés, avec une valeur d'origine qui convient.
 */
import {
  BroadcastIcon, BrowserIcon, BracketsCurlyIcon, DatabaseIcon, EnvelopeSimpleIcon, FolderIcon, GlobeSimpleIcon, HardDrivesIcon, KeyIcon, PhoneIcon, PlugsConnectedIcon, PlugIcon, QueueIcon, TextAaIcon, TreeStructureIcon, WaveformIcon, type Icon,
} from "@phosphor-icons/react";
import type { TypeMoniteur } from "./donnees.ts";

export interface Champ {
  cle: string;
  libelle: string;
  genre?: "texte" | "nombre" | "liste" | "case" | "zone" | "secret";
  defaut?: string;
  exemple?: string;
  aide?: string;
  options?: Record<string, string>;
  requis?: boolean;
  /** Technique : affiché en chasse fixe. */
  code?: boolean;
  unite?: string;
  /** Affiché seulement si un autre champ a cette valeur. */
  si?: [string, string];
}

export interface TypeDecrit {
  nom: string;
  texte: string;
  icone: Icon;
  courant?: boolean;
  essentiels: Champ[];
  avances: { titre: string; champs: Champ[] }[];
  /** Le certificat TLS est suivi, avec une alerte avant expiration. */
  certificat?: boolean;
  /** Seulement sur le collecteur local. */
  local?: boolean;
}

const url = (exemple: string): Champ => ({ cle: "url", libelle: "Adresse", exemple, requis: true, code: true, aide: "Sans protocole, l’adresse commence par https://." });
const hote = (exemple: string): Champ => ({ cle: "host", libelle: "Hôte", exemple, requis: true, code: true, aide: "Un nom ou une adresse IP." });
const port = (defaut: string): Champ => ({ cle: "port", libelle: "Port", genre: "nombre", defaut, requis: true });

const REQUETE: { titre: string; champs: Champ[] } = {
  titre: "Requête HTTP",
  champs: [
    { cle: "method", libelle: "Méthode", genre: "liste", defaut: "GET", options: { GET: "GET", HEAD: "HEAD", POST: "POST", PUT: "PUT", PATCH: "PATCH", DELETE: "DELETE", OPTIONS: "OPTIONS" } },
    { cle: "accepted_status_codes", libelle: "Codes acceptés", defaut: "200-299", code: true },
    { cle: "max_redirects", libelle: "Redirections suivies au plus", genre: "nombre", defaut: "10" },
    { cle: "headers", libelle: "En-têtes", genre: "zone", exemple: "Accept: application/json", code: true },
    { cle: "body", libelle: "Corps de la requête", genre: "zone", code: true },
    { cle: "basic_user", libelle: "Identifiant HTTP", exemple: "facultatif" },
    { cle: "basic_password", libelle: "Mot de passe HTTP", genre: "secret" },
    { cle: "ignore_tls", libelle: "Accepter un certificat invalide", genre: "case" },
  ],
};
const PROXY: { titre: string; champs: Champ[] } = {
  titre: "Proxy",
  champs: [
    { cle: "proxy_scheme", libelle: "Passer par un proxy", genre: "liste", defaut: "aucun", options: { aucun: "Aucun", http: "HTTP", https: "HTTPS", socks4: "SOCKS4", socks4a: "SOCKS4a", socks5: "SOCKS5", socks5h: "SOCKS5h" } },
    { cle: "proxy_host", libelle: "Hôte du proxy", code: true },
    { cle: "proxy_port", libelle: "Port du proxy", genre: "nombre" },
    { cle: "proxy_username", libelle: "Identifiant du proxy" },
    { cle: "proxy_password", libelle: "Mot de passe du proxy", genre: "secret" },
  ],
};
const TLS: { titre: string; champs: Champ[] } = {
  titre: "Chiffrement",
  champs: [
    { cle: "tls_mode", libelle: "Sécurité du transport", genre: "liste", defaut: "verified", options: { verified: "TLS, certificat vérifié", plain: "Sans chiffrement" } },
    { cle: "ca_pem", libelle: "Autorité de certification supplémentaire (PEM)", genre: "zone", code: true },
  ],
};
const COMPTE: Champ[] = [{ cle: "username", libelle: "Identifiant" }, { cle: "password", libelle: "Mot de passe", genre: "secret" }];
const LECTURE_SQL: { titre: string; champs: Champ[] } = {
  titre: "Lire une valeur",
  champs: [
    { cle: "relation", libelle: "Table ou vue", exemple: "public.etat", code: true, aide: "Laissez vide pour vérifier seulement la connexion." },
    { cle: "column", libelle: "Colonne à lire", code: true },
    { cle: "where_column", libelle: "Colonne de filtre", code: true },
    { cle: "where_value", libelle: "Valeur du filtre (JSON)", code: true },
  ],
};
const sql = (nom: string, defaut: string): TypeDecrit => ({
  nom, texte: "La base accepte la connexion.", icone: DatabaseIcon, certificat: true,
  essentiels: [hote("192.0.2.31"), port(defaut), { cle: "database", libelle: "Base de données", code: true }, ...COMPTE], avances: [TLS, LECTURE_SQL],
});

export const TYPES: Record<TypeMoniteur, TypeDecrit> = {
  http: { nom: "Site ou API (HTTP)", texte: "L’adresse répond avec un code de réussite.", icone: BrowserIcon, courant: true, certificat: true, essentiels: [url("https://www.example.com")], avances: [REQUETE, PROXY] },
  keyword: {
    nom: "Mot-clé dans une page", texte: "La page contient un texte précis.", icone: TextAaIcon, courant: true, certificat: true,
    essentiels: [url("https://www.example.com"), { cle: "keyword", libelle: "Texte recherché", exemple: "Se connecter", requis: true }, { cle: "inverted", libelle: "Réussir si le texte est absent", genre: "case" }], avances: [REQUETE, PROXY],
  },
  "json-query": {
    nom: "Valeur dans un JSON (JSONPath)", texte: "Une réponse JSON contient la valeur attendue.", icone: BracketsCurlyIcon, courant: true, certificat: true,
    essentiels: [url("https://api.example.com/health"), { cle: "json_path", libelle: "Expression JSONPath", exemple: "$.status", requis: true, code: true }, { cle: "operator", libelle: "Comparaison", genre: "liste", defaut: "==", options: { "==": "est égal à", "!=": "est différent de", "<": "est inférieur à", "<=": "est inférieur ou égal à", ">": "est supérieur à", ">=": "est supérieur ou égal à", contains: "contient" } }, { cle: "expected", libelle: "Valeur attendue (JSON)", exemple: "\"ok\"", requis: true, code: true, aide: "Un texte s’écrit entre guillemets droits." }],
    avances: [REQUETE, PROXY],
  },
  dns: {
    nom: "Nom de domaine (DNS)", texte: "Un nom se résout, avec la réponse voulue.", icone: GlobeSimpleIcon, courant: true,
    essentiels: [{ cle: "host", libelle: "Nom de domaine", exemple: "example.com", requis: true, code: true }, { cle: "record_type", libelle: "Type d’enregistrement", genre: "liste", defaut: "A", options: Object.fromEntries(["A", "AAAA", "CAA", "CNAME", "MX", "NS", "PTR", "SOA", "SRV", "TXT"].map((x) => [x, x])) }],
    avances: [{ titre: "Résolution DNS", champs: [{ cle: "servers", libelle: "Serveurs DNS à interroger", exemple: "192.0.2.53", code: true, aide: "Vide : ceux de la machine du collecteur." }, { cle: "port", libelle: "Port", genre: "nombre", defaut: "53" }, { cle: "conditions", libelle: "Réponses attendues, une par ligne", genre: "zone", exemple: "== 192.0.2.10", code: true }] }],
  },
  port: { nom: "Port TCP", texte: "Un service accepte les connexions sur un port.", icone: PlugIcon, courant: true, certificat: true, essentiels: [hote("192.0.2.20"), port("443")], avances: [{ titre: "Chiffrement", champs: [{ cle: "tls", libelle: "Ouvrir une connexion TLS et suivre le certificat", genre: "case" }] }] },
  ping: { nom: "Machine (ping ICMP)", texte: "Une machine répond sur le réseau.", icone: WaveformIcon, courant: true, essentiels: [hote("192.0.2.1")], avances: [{ titre: "Ping", champs: [{ cle: "ip_family", libelle: "Famille d’adresses", genre: "liste", defaut: "aucun", options: { aucun: "Automatique", ipv4: "IPv4", ipv6: "IPv6" } }, { cle: "packet_count", libelle: "Paquets envoyés", genre: "nombre", defaut: "3" }] }] },
  "websocket-upgrade": {
    nom: "WebSocket", texte: "Une connexion WebSocket s’ouvre.", icone: PlugsConnectedIcon, courant: true, certificat: true,
    essentiels: [{ cle: "websocket_url", libelle: "Adresse", exemple: "wss://live.example.com/ws", requis: true, code: true, aide: "Sans protocole, l’adresse commence par wss://." }],
    avances: [{ titre: "Connexion WebSocket", champs: [{ cle: "subprotocol", libelle: "Sous-protocole attendu", code: true }, { cle: "authorization", libelle: "En-tête Authorization", genre: "secret" }, { cle: "query", libelle: "Paramètres de requête", genre: "secret" }] }],
  },
  push: { nom: "Signal reçu (Push)", texte: "Votre script prévient Status Page. S’il se tait, c’est une panne.", icone: BroadcastIcon, courant: true, local: true, essentiels: [], avances: [] },
  group: { nom: "Groupe de moniteurs", texte: "Réunit des moniteurs et résume leur état.", icone: FolderIcon, courant: true, local: true, essentiels: [], avances: [] },

  postgres: sql("PostgreSQL", "5432"),
  mysql: sql("MySQL ou MariaDB", "3306"),
  sqlserver: sql("SQL Server", "1433"),
  mongodb: {
    nom: "MongoDB", texte: "La base accepte la connexion.", icone: DatabaseIcon, certificat: true, essentiels: [hote("192.0.2.31"), port("27017"), { cle: "database", libelle: "Base de données", code: true }, ...COMPTE],
    avances: [TLS, { titre: "Lire une valeur", champs: [{ cle: "auth_database", libelle: "Base d’authentification", code: true }, { cle: "collection", libelle: "Collection", code: true }, { cle: "where_field", libelle: "Champ de filtre", code: true }, { cle: "where_value", libelle: "Valeur du filtre (JSON)", code: true }] }],
  },
  redis: { nom: "Redis", texte: "Le serveur répond, avec une clé au besoin.", icone: DatabaseIcon, certificat: true, essentiels: [hote("192.0.2.32"), port("6379"), ...COMPTE], avances: [TLS, { titre: "Clé", champs: [{ cle: "database", libelle: "Numéro de base", genre: "nombre", defaut: "0" }, { cle: "key", libelle: "Clé à vérifier", code: true }] }] },
  smtp: { nom: "Serveur d’e-mails (SMTP)", texte: "Le serveur accepte une session SMTP.", icone: EnvelopeSimpleIcon, certificat: true, essentiels: [hote("smtp.example.com"), port("587"), { cle: "smtp_tls", libelle: "Sécurité", genre: "liste", defaut: "starttls", options: { starttls: "STARTTLS", implicit_tls: "TLS dès la connexion", plain: "Sans chiffrement" } }], avances: [] },
  "grpc-keyword": {
    nom: "gRPC avec mot-clé", texte: "Une méthode gRPC renvoie un texte précis.", icone: TreeStructureIcon, certificat: true,
    essentiels: [hote("api.example.com"), port("443"), { cle: "service", libelle: "Service", exemple: "exemple.v1.Sante", requis: true, code: true }, { cle: "grpc_method", libelle: "Méthode", exemple: "Verifier", requis: true, code: true }, { cle: "keyword", libelle: "Texte recherché", requis: true }, { cle: "schema_format", libelle: "Format du schéma", genre: "liste", defaut: "descriptor_set", options: { descriptor_set: "Ensemble de descripteurs", proto_files: "Fichiers proto" } }, { cle: "schema", libelle: "Schéma Protobuf", genre: "zone", requis: true, code: true }],
    avances: [TLS, { titre: "Requête gRPC", champs: [{ cle: "request", libelle: "Requête (JSON)", genre: "zone", code: true }, { cle: "authorization", libelle: "En-tête Authorization", genre: "secret" }, { cle: "inverted", libelle: "Réussir si le texte est absent", genre: "case" }] }],
  },
  mqtt: { nom: "MQTT", texte: "Le courtier répond, avec un message au besoin.", icone: QueueIcon, certificat: true, essentiels: [hote("mqtt.example.com"), port("8883"), ...COMPTE], avances: [TLS, { titre: "Abonnement", champs: [{ cle: "topic", libelle: "Sujet", code: true }, { cle: "payload", libelle: "Message attendu", genre: "zone", code: true }] }] },
  rabbitmq: { nom: "RabbitMQ", texte: "Le courtier accepte la connexion.", icone: QueueIcon, certificat: true, essentiels: [hote("mq.example.com"), port("5671"), { cle: "virtual_host", libelle: "Hôte virtuel", defaut: "/", requis: true, code: true }, ...COMPTE], avances: [TLS] },
  "kafka-producer": { nom: "Kafka (producteur)", texte: "Un message de test est accepté.", icone: QueueIcon, certificat: true, essentiels: [{ cle: "bootstrap", libelle: "Serveurs d’amorçage (JSON)", exemple: "[{\"host\":\"192.0.2.40\",\"port\":9093}]", requis: true, code: true }, { cle: "topic", libelle: "Sujet", requis: true, code: true }, ...COMPTE], avances: [TLS, { titre: "Partition", champs: [{ cle: "partition", libelle: "Partition", genre: "nombre", defaut: "0" }] }] },
  snmp: {
    nom: "SNMP", texte: "Un équipement renvoie la valeur attendue.", icone: HardDrivesIcon,
    essentiels: [hote("192.0.2.2"), port("161"), { cle: "oid", libelle: "OID numérique", exemple: "1.3.6.1.2.1.1.3.0", requis: true, code: true }, { cle: "condition_operator", libelle: "Comparaison", genre: "liste", defaut: "equals", options: { equals: "est égal à", contains: "contient", lt: "est inférieur à", le: "est inférieur ou égal à", gt: "est supérieur à", ge: "est supérieur ou égal à" } }, { cle: "condition", libelle: "Valeur (JSON)", requis: true, code: true }, { cle: "version", libelle: "Version", genre: "liste", defaut: "v2c", options: { v1: "v1", v2c: "v2c", v3: "v3" } }, { cle: "community", libelle: "Communauté", genre: "secret", aide: "Elle circule en clair : gardez ce moniteur sur un réseau de confiance." }],
    avances: [{ titre: "Sécurité SNMP v3", champs: [{ cle: "security", libelle: "Niveau", genre: "liste", defaut: "aucun", options: { aucun: "Aucun", noAuthNoPriv: "Sans authentification", authNoPriv: "Authentification", authPriv: "Authentification et chiffrement" } }, { cle: "security_name", libelle: "Nom de sécurité" }, { cle: "auth_passphrase", libelle: "Phrase de passe d’authentification", genre: "secret" }, { cle: "privacy_passphrase", libelle: "Phrase de passe de chiffrement", genre: "secret" }] }],
  },
  radius: { nom: "RADIUS", texte: "Le serveur accepte un compte de test.", icone: KeyIcon, essentiels: [hote("192.0.2.5"), port("1812"), ...COMPTE, { cle: "shared_secret", libelle: "Secret partagé", genre: "secret" }], avances: [] },
  "sip-options": { nom: "Téléphonie (SIP OPTIONS)", texte: "Un serveur SIP répond.", icone: PhoneIcon, certificat: true, essentiels: [{ cle: "sip_uri", libelle: "URI SIP", exemple: "sip:accueil@example.com", requis: true, code: true }, hote("192.0.2.8"), port("5060"), { cle: "transport", libelle: "Transport", genre: "liste", defaut: "udp", options: { udp: "UDP", tcp: "TCP", tls: "TLS" } }], avances: [{ titre: "Réponse", champs: [{ cle: "statuses", libelle: "Codes acceptés (JSON)", defaut: "[200]", code: true }] }] },
};

export const ORDRE_TYPES = Object.keys(TYPES) as TypeMoniteur[];
