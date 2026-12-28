/** The monitor types, and the exact path of each of their settings in the API's JSON (`src/monitor/`). */
import { t } from "../i18n.ts";

export const TYPE_IDS = [
  "http", "keyword", "json-query", "dns", "domain", "port", "ping", "websocket-upgrade", "push", "group",
  "postgres", "mysql", "sqlserver", "mongodb", "redis", "smtp", "grpc-keyword", "mqtt", "rabbitmq",
  "kafka-producer", "snmp", "radius", "sip-options", "docker", "game-server", "tailscale-ping",
  "globalping",
] as const;

export type TypeId = (typeof TYPE_IDS)[number];

export const isTypeId = (value: unknown): value is TypeId => (TYPE_IDS as readonly unknown[]).includes(value);

/** These three share their request settings, so one can become another without losing them. */
export const HTTP_TYPES: readonly TypeId[] = ["http", "keyword", "json-query"];
/** Watched by the server itself, never by a collector. */
export const LOCAL_TYPES: readonly TypeId[] = ["push", "group", "domain"];

/** How the text of an input becomes the JSON value the server expects. */
export type Codec =
  | "text" | "host" | "integer" | "boolean" | "select" | "date"
  | "url" | "websocket" | "sip"
  | "json" | "scalar" | "condition" | "codes" | "ips" | "conditions" | "statuses" | "bootstrap" | "files" | "base64"
  | "tags" | "ids" | "optional-id"
  /** Written only: the server answers `{"set": true}`. */
  | "secret"
  /** A map of header names to secrets. */
  | "headers";

export interface Field {
  /** Unique within a type. Also the server's name for the field in its errors, unless `server` says otherwise. */
  key: string;
  /** Where the value sits in the body sent to the API. */
  path: string[];
  codec: Codec;
  label: string;
  server?: string;
  /** Written into a new monitor. */
  initial?: unknown;
  required?: boolean;
  /** Required as soon as one of these fields is filled. */
  together?: string[];
  /** Secrets erased along with this one, because the server wants them as a pair. */
  clearsWith?: string[];
  options?: [value: string, label: string][];
  /** The label of the empty choice of a select. */
  none?: string;
  /** Sent only while another field has one of these values. */
  when?: [key: string, values: string[]];
  example?: string;
  help?: string;
  code?: boolean;
  multiline?: boolean;
  wide?: boolean;
  /** Sent as typed, without trimming. */
  raw?: boolean;
  /** A secret that has to be JSON. */
  json?: boolean;
  min?: number;
  max?: number;
}

export interface FieldGroup {
  id: string;
  title: string;
  text?: string;
  fields: Field[];
}

export interface TypeDescriptor {
  name: string;
  text: string;
  common?: boolean;
  /** What it takes to start. */
  essentials: Field[];
  /** Folded away: the initial values suit. */
  advanced: FieldGroup[];
  /** The probe reads a TLS certificate, so its expiry can be announced. */
  certificate?: boolean;
  note?: string;
}

type Extra = Omit<Field, "key" | "path" | "codec" | "label">;

const field = (key: string, path: string[], codec: Codec, label: string, extra: Extra = {}): Field => ({ key, path, codec, label, ...extra });
const spec = (...names: string[]): string[] => ["kind", "spec", ...names];

/** The settings every monitor has, at the root of the body. */
export function commonFields(): Field[] {
  return [
    field("name", ["name"], "text", t("Nom", "Name")),
    field("description", ["description"], "text", "Description", { multiline: true, help: t("Visible seulement dans l’administration.", "Only visible in the administration.") }),
    field("location_id", ["location_id"], "integer", t("Vérifier depuis", "Check from"), { required: true }),
    field("interval", ["interval"], "integer", t("Fréquence, en secondes", "Frequency, in seconds"), { required: true, min: 20, max: 86400 }),
    field("retry_interval", ["retry_interval"], "integer", t("Attente entre deux tentatives, en secondes", "Wait between two attempts, in seconds"), { required: true, min: 20, max: 86400 }),
    field("max_retries", ["max_retries"], "integer", t("Échecs tolérés avant l’alerte", "Failures allowed before the alert"), { required: true, min: 0, max: 10, help: t("0 : l’alerte part au premier échec.", "0: the alert goes out on the first failure.") }),
    field("timeout", ["timeout"], "integer", t("Délai de réponse au plus, en secondes", "Longest time to answer, in seconds"), { required: true, min: 1 }),
    field("resend_interval", ["resend_interval"], "integer", t("Rappel après ce nombre d’échecs", "Reminder after this many failures"), { required: true, min: 0, max: 1000, help: t("0 : un seul message par panne.", "0: a single message per outage.") }),
    field("parent", ["parent"], "optional-id", t("Groupe", "Group")),
    field("upside_down", ["upside_down"], "boolean", t("Inverser le résultat : une réponse compte comme une panne", "Invert the result: an answer counts as a failure")),
    field("expiry_notification", ["expiry_notification"], "boolean", t("Prévenir avant l’expiration du certificat", "Warn before the certificate expires")),
    field("notifications", ["notifications"], "ids", t("Prévenir en cas de panne", "Warn on failure")),
    field("children", ["children"], "ids", t("Moniteurs du groupe", "Monitors in the group")),
    field("tags", ["tags"], "tags", t("Étiquettes", "Tags"), { example: t("public, application", "public, application"), help: t("Séparées par des virgules.", "Separated by commas.") }),
    field("active", ["active"], "boolean", t("Moniteur actif", "Monitor active")),
  ];
}

/* ------------------------------------------------------------------ Shared pieces */

const address = (root: string[]): Field =>
  field("url", [...root, "url"], "url", t("Adresse", "Address"), {
    required: true, code: true, wide: true, example: "https://www.example.com",
    help: t("Sans protocole, l’adresse commence par https://.", "Without a scheme, the address starts with https://."),
  });

const host = (example: string, path = spec("host")): Field =>
  field("host", path, "host", t("Hôte", "Host"), { required: true, code: true, example, help: t("Un nom ou une adresse IP.", "A name or an IP address.") });

const port = (initial: number, path = spec("port")): Field => field("port", path, "integer", "Port", { initial, required: true, min: 1, max: 65535 });

const database = (): Field => field("database", spec("database"), "text", t("Base de données", "Database"), { required: true, code: true });

/** Which credential the server asks for when the other one is given (`phase5::validate`). */
type Pairing = "required" | "both" | "password-with-username" | "username-with-password";

function credentials(pairing: Pairing): Field[] {
  const username: Extra = {};
  const password: Extra = {};
  if (pairing === "required") {
    username.required = true;
    password.required = true;
  }
  if (pairing === "both" || pairing === "username-with-password") {
    username.together = ["password"];
    username.clearsWith = ["password"];
  }
  if (pairing === "both" || pairing === "password-with-username") {
    password.together = ["username"];
    password.clearsWith = ["username"];
  }
  return [
    field("username", spec("username"), "secret", t("Identifiant", "User name"), username),
    field("password", spec("password"), "secret", t("Mot de passe", "Password"), password),
  ];
}

function tls(verifiedOnly: boolean): FieldGroup {
  const options: [string, string][] = [["verified", t("TLS, certificat vérifié", "TLS, certificate checked")]];
  if (!verifiedOnly) options.push(["plain", t("Sans chiffrement", "No encryption")]);
  return {
    id: "tls",
    title: t("Chiffrement", "Encryption"),
    fields: [
      field("tls_mode", spec("tls", "mode"), "select", t("Sécurité du transport", "Transport security"), { initial: "verified", options }),
      field("ca_pem", spec("tls", "ca_pem"), "text", t("Autorité de certification supplémentaire (PEM)", "Additional certificate authority (PEM)"), { multiline: true, code: true, raw: true, when: ["tls_mode", ["verified"]] }),
    ],
  };
}

function httpGroups(root: string[]): FieldGroup[] {
  const at = (...names: string[]) => [...root, ...names];
  const schemes = ["http", "https", "socks4", "socks4a", "socks5", "socks5h"];
  const names = ["HTTP", "HTTPS", "SOCKS4", "SOCKS4a", "SOCKS5", "SOCKS5h"];
  const authenticated = ["http", "https", "socks5", "socks5h"];
  return [
    {
      id: "request",
      title: t("Requête HTTP", "HTTP request"),
      fields: [
        field("method", at("method"), "select", t("Méthode", "Method"), { initial: "GET", options: ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"].map((method) => [method, method]) }),
        field("accepted_status_codes", at("accepted_status_codes"), "codes", t("Codes acceptés", "Accepted codes"), { initial: ["200-299"], required: true, code: true, example: "200-299" }),
        field("max_redirects", at("max_redirects"), "integer", t("Redirections suivies au plus", "Redirects followed at most"), { initial: 10, min: 0, max: 255 }),
        field("headers", at("headers"), "headers", t("En-têtes", "Headers"), { code: true, multiline: true, example: "Accept: application/json" }),
        field("body", at("body"), "secret", t("Corps de la requête", "Request body"), { code: true, multiline: true, raw: true }),
        field("query", at("query"), "secret", t("Paramètres de requête", "Query parameters")),
        field("basic_user", at("basic_auth", "username"), "secret", t("Identifiant HTTP", "HTTP user name"), { server: "basic_auth", together: ["basic_password"], clearsWith: ["basic_password"] }),
        field("basic_password", at("basic_auth", "password"), "secret", t("Mot de passe HTTP", "HTTP password"), { server: "basic_auth", together: ["basic_user"], clearsWith: ["basic_user"] }),
        field("ignore_tls", at("ignore_tls"), "boolean", t("Accepter un certificat invalide", "Accept an invalid certificate")),
      ],
    },
    {
      id: "proxy",
      title: "Proxy",
      text: t(
        "L’authentification HTTP ou SOCKS5 peut exposer les identifiants sur la connexion au proxy. HTTPS protège cette connexion. SOCKS4 et SOCKS4a n’acceptent aucun identifiant.",
        "HTTP or SOCKS5 authentication may expose the credentials on the way to the proxy. HTTPS protects that connection. SOCKS4 and SOCKS4a accept no credentials.",
      ),
      fields: [
        field("proxy_scheme", at("proxy", "scheme"), "select", t("Passer par un proxy", "Go through a proxy"), { none: t("Aucun", "None"), options: schemes.map((scheme, i) => [scheme, names[i] ?? scheme]) }),
        field("proxy_host", at("proxy", "host"), "host", t("Hôte du proxy", "Proxy host"), { required: true, code: true, when: ["proxy_scheme", schemes] }),
        field("proxy_port", at("proxy", "port"), "integer", t("Port du proxy", "Proxy port"), { required: true, min: 1, max: 65535, when: ["proxy_scheme", schemes] }),
        field("proxy_username", at("proxy", "auth", "username"), "secret", t("Identifiant du proxy", "Proxy user name"), { server: "proxy_auth", together: ["proxy_password"], clearsWith: ["proxy_password"], when: ["proxy_scheme", authenticated] }),
        field("proxy_password", at("proxy", "auth", "password"), "secret", t("Mot de passe du proxy", "Proxy password"), { server: "proxy_auth", together: ["proxy_username"], clearsWith: ["proxy_username"], when: ["proxy_scheme", authenticated] }),
      ],
    },
  ];
}

function sql(name: string, initialPort: number, pairing: Pairing, verifiedOnly: boolean, certificate: boolean): TypeDescriptor {
  const read = ["relation", "column", "where_column", "where_value"];
  const others = (key: string) => read.filter((other) => other !== key);
  return {
    name,
    text: t("La base accepte la connexion.", "The database accepts the connection."),
    certificate,
    essentials: [host("192.0.2.31"), port(initialPort), database(), ...credentials(pairing)],
    advanced: [
      tls(verifiedOnly),
      {
        id: "read",
        title: t("Lire une valeur", "Read a value"),
        fields: [
          field("relation", spec("read", "relation"), "text", t("Table ou vue", "Table or view"), { together: others("relation"), code: true, example: "public.status", help: t("Laissez vide pour vérifier seulement la connexion.", "Leave empty to check the connection only.") }),
          field("column", spec("read", "column"), "text", t("Colonne à lire", "Column to read"), { together: others("column"), code: true }),
          field("where_column", spec("read", "where_equal", "column"), "text", t("Colonne de filtre", "Filter column"), { together: ["where_value"], code: true }),
          field("where_value", spec("read", "where_equal", "value"), "scalar", t("Valeur du filtre (JSON)", "Filter value (JSON)"), { together: ["where_column"], code: true }),
        ],
      },
    ],
  };
}

/* ------------------------------------------------------------------------- Types */

const TYPES: Record<TypeId, () => TypeDescriptor> = {
  http: () => ({
    name: t("Site ou API (HTTP)", "Website or API (HTTP)"),
    text: t("L’adresse répond avec un code de réussite.", "The address answers with a success code."),
    common: true,
    certificate: true,
    essentials: [address(spec())],
    advanced: httpGroups(spec()),
  }),
  keyword: () => ({
    name: t("Mot-clé dans une page", "Keyword in a page"),
    text: t("La page contient un texte précis.", "The page contains a given text."),
    common: true,
    certificate: true,
    essentials: [
      address(spec("http")),
      field("keyword", spec("check", "keyword"), "text", t("Texte recherché", "Text to find"), { required: true, raw: true, example: t("Se connecter", "Sign in") }),
      field("inverted", spec("check", "inverted"), "boolean", t("Réussir si le texte est absent", "Succeed when the text is absent"), { initial: false }),
    ],
    advanced: httpGroups(spec("http")),
  }),
  "json-query": () => ({
    name: t("Valeur dans un JSON (JSONPath)", "Value in a JSON (JSONPath)"),
    text: t("Une réponse JSON contient la valeur attendue.", "A JSON answer contains the expected value."),
    common: true,
    certificate: true,
    essentials: [
      address(spec("http")),
      field("json_path", spec("check", "path"), "text", t("Expression JSONPath", "JSONPath expression"), { required: true, code: true, example: "$.status" }),
      field("operator", spec("check", "operator"), "select", t("Comparaison", "Comparison"), {
        initial: "==",
        options: [
          ["==", t("est égal à", "equals")], ["!=", t("est différent de", "differs from")], ["<", t("est inférieur à", "is less than")],
          ["<=", t("est inférieur ou égal à", "is at most")], [">", t("est supérieur à", "is greater than")], [">=", t("est supérieur ou égal à", "is at least")],
          ["contains", t("contient", "contains")],
        ],
      }),
      field("expected", spec("check", "expected"), "json", t("Valeur attendue (JSON)", "Expected value (JSON)"), { required: true, code: true, example: "\"ok\"", help: t("Un texte s’écrit entre guillemets droits.", "A text goes between straight double quotes.") }),
    ],
    advanced: httpGroups(spec("http")),
  }),
  dns: () => ({
    name: t("Nom de domaine (DNS)", "Domain name (DNS)"),
    text: t("Un nom se résout, avec la réponse voulue.", "A name resolves, with the wanted answer."),
    common: true,
    essentials: [
      field("host", spec("host"), "host", t("Nom de domaine", "Domain name"), { required: true, code: true, example: "example.com" }),
      field("record_type", spec("record_type"), "select", t("Type d’enregistrement", "Record type"), { initial: "A", options: ["A", "AAAA", "CAA", "CNAME", "MX", "NS", "PTR", "SOA", "SRV", "TXT"].map((type) => [type, type]) }),
      field("servers", spec("servers"), "ips", t("Serveurs DNS à interroger", "DNS servers to ask"), { required: true, code: true, wide: true, example: "192.0.2.53", help: t("Adresses IP, séparées par des virgules.", "IP addresses, separated by commas.") }),
    ],
    advanced: [
      {
        id: "dns",
        title: t("Résolution DNS", "DNS resolution"),
        fields: [
          port(53),
          field("conditions", spec("conditions"), "conditions", t("Réponses attendues, une par ligne", "Expected answers, one per line"), { initial: [], multiline: true, code: true, example: "== 192.0.2.10", help: t("Chaque ligne commence par == ou contains.", "Each line starts with == or contains.") }),
        ],
      },
    ],
  }),
  domain: () => ({
    name: t("Échéance d’un domaine", "Domain expiry"),
    text: t("Soyez prévenu avant l’expiration d’un nom de domaine.", "Get notified before a domain name expires."),
    common: true,
    essentials: [
      field("host", spec("host"), "text", t("Nom de domaine enregistré", "Registered domain name"), { required: true, code: true, example: "example.com" }),
      field("manual_expiry", spec("manual_expiry"), "date", t("Date d’échéance saisie à la main", "Manually entered expiry date"), {
        help: t("Vous pouvez saisir la date si le registre ne la donne pas.", "You can enter the date if the registry does not provide it."),
      }),
      field("confirm_registered_domain", spec("confirm_registered_domain"), "boolean", t("Je confirme qu’il s’agit du nom enregistré.", "I confirm that this is the registered name.")),
    ],
    advanced: [],
  }),
  port: () => ({
    name: t("Port TCP", "TCP port"),
    text: t("Un service accepte les connexions sur un port.", "A service accepts connections on a port."),
    common: true,
    certificate: true,
    essentials: [host("192.0.2.20"), port(443)],
    advanced: [{ id: "tls", title: t("Chiffrement", "Encryption"), fields: [field("tls", spec("tls"), "boolean", t("Ouvrir une connexion TLS et suivre le certificat", "Open a TLS connection and follow the certificate"), { initial: false })] }],
  }),
  ping: () => ({
    name: t("Machine (ping ICMP)", "Machine (ICMP ping)"),
    text: t("Une machine répond sur le réseau.", "A machine answers on the network."),
    common: true,
    essentials: [host("192.0.2.1")],
    advanced: [{ id: "ping", title: "Ping", fields: [field("packet_count", spec("packet_count"), "integer", t("Paquets envoyés", "Packets sent"), { initial: 3, min: 1, max: 255 })] }],
  }),
  "websocket-upgrade": () => ({
    name: "WebSocket",
    text: t("Une connexion WebSocket s’ouvre.", "A WebSocket connection opens."),
    common: true,
    certificate: true,
    essentials: [
      field("websocket_url", spec("url"), "websocket", t("Adresse", "Address"), { required: true, code: true, wide: true, example: "wss://live.example.com/ws", help: t("Sans protocole, l’adresse commence par wss://.", "Without a scheme, the address starts with wss://.") }),
    ],
    advanced: [
      {
        id: "websocket",
        title: t("Connexion WebSocket", "WebSocket connection"),
        fields: [
          field("subprotocol", spec("subprotocol"), "text", t("Sous-protocole attendu", "Expected subprotocol"), { code: true }),
          field("authorization", spec("authorization"), "secret", t("En-tête Authorization", "Authorization header")),
          field("query", spec("query"), "secret", t("Paramètres de requête", "Query parameters")),
        ],
      },
    ],
  }),
  push: () => ({
    name: t("Signal reçu (Push)", "Signal received (Push)"),
    text: t("Votre script prévient TWT Status. S’il se tait, c’est une panne.", "Your script tells TWT Status. Silence means an outage."),
    common: true,
    essentials: [],
    advanced: [],
  }),
  group: () => ({
    name: t("Groupe de moniteurs", "Monitor group"),
    text: t("Réunit des moniteurs et résume leur état.", "Gathers monitors and sums up their state."),
    common: true,
    essentials: [],
    advanced: [],
  }),
  // The MySQL and SQL Server probes read no certificate.
  postgres: () => sql("PostgreSQL", 5432, "both", false, true),
  mysql: () => sql(t("MySQL ou MariaDB", "MySQL or MariaDB"), 3306, "both", false, false),
  sqlserver: () => sql("SQL Server", 1433, "required", true, false),
  mongodb: () => ({
    name: "MongoDB",
    text: t("La base accepte la connexion.", "The database accepts the connection."),
    certificate: true,
    essentials: [
      host("192.0.2.31"), port(27017), database(),
      field("auth_database", spec("auth_database"), "text", t("Base d’authentification", "Authentication database"), { required: true, code: true, example: "admin" }),
      ...credentials("required"),
    ],
    advanced: [
      tls(true),
      {
        id: "read",
        title: t("Lire une valeur", "Read a value"),
        fields: [
          field("collection", spec("read", "collection"), "text", "Collection", { together: ["where_field", "where_value"], code: true }),
          field("where_field", spec("read", "where_equal", "field"), "text", t("Champ de filtre", "Filter field"), { together: ["collection", "where_value"], code: true }),
          field("where_value", spec("read", "where_equal", "value"), "scalar", t("Valeur du filtre (JSON)", "Filter value (JSON)"), { together: ["collection", "where_field"], code: true }),
        ],
      },
    ],
  }),
  redis: () => ({
    name: "Redis",
    text: t("Le serveur répond, avec une clé au besoin.", "The server answers, with a key if needed."),
    certificate: true,
    essentials: [host("192.0.2.32"), port(6379), ...credentials("password-with-username")],
    advanced: [
      tls(false),
      {
        id: "key",
        title: t("Clé", "Key"),
        fields: [
          field("database", spec("database"), "integer", t("Numéro de base", "Database number"), { initial: 0, min: 0, max: 4294967295 }),
          field("key", spec("key"), "text", t("Clé à vérifier", "Key to check"), { code: true, raw: true }),
        ],
      },
    ],
  }),
  smtp: () => ({
    name: t("Serveur d’e-mails (SMTP)", "Mail server (SMTP)"),
    text: t("Le serveur accepte une session SMTP.", "The server accepts an SMTP session."),
    certificate: true,
    essentials: [
      host("smtp.example.com"), port(587),
      field("smtp_tls", spec("tls"), "select", t("Sécurité", "Security"), { initial: "starttls", options: [["starttls", "STARTTLS"], ["implicit_tls", t("TLS dès la connexion", "TLS from the start")], ["plain", t("Sans chiffrement", "No encryption")]] }),
    ],
    advanced: [],
  }),
  "grpc-keyword": () => ({
    name: t("gRPC avec mot-clé", "gRPC with keyword"),
    text: t("Une méthode gRPC renvoie un texte précis.", "A gRPC method returns a given text."),
    certificate: true,
    essentials: [
      host("api.example.com", spec("address", "host")), port(443, spec("address", "port")),
      field("service", spec("service"), "text", "Service", { required: true, code: true, example: t("exemple.v1.Sante", "example.v1.Health") }),
      field("grpc_method", spec("method"), "text", t("Méthode", "Method"), { required: true, code: true, example: t("Verifier", "Check") }),
      field("keyword", spec("keyword"), "text", t("Texte recherché", "Text to find"), { required: true, raw: true }),
      field("schema_format", spec("schema", "format"), "select", t("Format du schéma", "Schema format"), { initial: "descriptor_set", options: [["descriptor_set", t("Ensemble de descripteurs", "Descriptor set")], ["proto_files", t("Fichiers proto", "Proto files")]] }),
      field("descriptor_set", spec("schema", "data"), "base64", t("Schéma Protobuf", "Protobuf schema"), { server: "schema", required: true, code: true, multiline: true, help: t("Ensemble de descripteurs en base64.", "Descriptor set in base64."), when: ["schema_format", ["descriptor_set"]] }),
      field("proto_files", spec("schema", "files"), "files", t("Schéma Protobuf", "Protobuf schema"), { server: "schema", required: true, code: true, multiline: true, help: t("Objet JSON : nom du fichier .proto et son contenu.", "JSON object: .proto file name and its content."), when: ["schema_format", ["proto_files"]] }),
      field("request", spec("request"), "secret", t("Requête (JSON)", "Request (JSON)"), { required: true, code: true, multiline: true, json: true, raw: true, example: "{}" }),
    ],
    advanced: [
      tls(false),
      {
        id: "grpc",
        title: t("Requête gRPC", "gRPC request"),
        fields: [
          field("authorization", spec("authorization"), "secret", t("En-tête Authorization", "Authorization header")),
          field("inverted", spec("inverted"), "boolean", t("Réussir si le texte est absent", "Succeed when the text is absent"), { initial: false }),
        ],
      },
    ],
  }),
  mqtt: () => ({
    name: "MQTT",
    text: t("Le courtier répond, avec un message au besoin.", "The broker answers, with a message if needed."),
    certificate: true,
    essentials: [host("mqtt.example.com"), port(8883), ...credentials("username-with-password")],
    advanced: [
      tls(false),
      {
        id: "subscription",
        title: t("Abonnement", "Subscription"),
        fields: [
          field("topic", spec("subscription", "topic"), "text", t("Sujet", "Topic"), { together: ["payload"], code: true }),
          field("payload", spec("subscription", "payload"), "text", t("Message attendu", "Expected message"), { multiline: true, code: true, raw: true }),
        ],
      },
    ],
  }),
  rabbitmq: () => ({
    name: "RabbitMQ",
    text: t("Le courtier accepte la connexion.", "The broker accepts the connection."),
    certificate: true,
    essentials: [
      host("mq.example.com"), port(5671),
      field("virtual_host", spec("virtual_host"), "text", t("Hôte virtuel", "Virtual host"), { initial: "/", required: true, code: true }),
      ...credentials("required"),
    ],
    advanced: [tls(true)],
  }),
  "kafka-producer": () => ({
    name: t("Kafka (producteur)", "Kafka (producer)"),
    text: t("Un message de test est accepté.", "A test message is accepted."),
    essentials: [
      field("bootstrap", spec("bootstrap"), "bootstrap", t("Serveurs d’amorçage (JSON)", "Bootstrap servers (JSON)"), { required: true, code: true, wide: true, example: "[{\"host\":\"192.0.2.40\",\"port\":9093}]" }),
      field("topic", spec("topic"), "text", t("Sujet", "Topic"), { required: true, code: true }),
      ...credentials("both"),
    ],
    advanced: [tls(false), { id: "partition", title: "Partition", fields: [field("partition", spec("partition"), "integer", "Partition", { initial: 0, required: true, min: 0, max: 2147483647 })] }],
  }),
  snmp: () => ({
    name: "SNMP",
    text: t("Un équipement renvoie la valeur attendue.", "A device returns the expected value."),
    note: t(
      "SNMP v1 et v2c transmettent la communauté en clair. Utilisez un réseau de confiance ou SNMP v3 avec authentification et chiffrement.",
      "SNMP v1 and v2c send the community in clear text. Use a trusted network, or SNMP v3 with authentication and encryption.",
    ),
    essentials: [
      host("192.0.2.2"), port(161),
      field("oid", spec("oid"), "text", t("OID numérique", "Numeric OID"), { required: true, code: true, example: "1.3.6.1.2.1.1.3.0" }),
      field("condition_operator", spec("condition", "operator"), "select", t("Comparaison", "Comparison"), {
        initial: "equals",
        options: [
          ["equals", t("est égal à", "equals")], ["contains", t("contient", "contains")], ["lt", t("est inférieur à", "is less than")],
          ["le", t("est inférieur ou égal à", "is at most")], ["gt", t("est supérieur à", "is greater than")], ["ge", t("est supérieur ou égal à", "is at least")],
        ],
      }),
      field("condition", spec("condition", "value"), "condition", t("Valeur (JSON)", "Value (JSON)"), { required: true, code: true }),
      field("version", spec("version"), "select", "Version", { initial: "v2c", options: [["v1", "v1"], ["v2c", "v2c"], ["v3", "v3"]] }),
      field("community", spec("community"), "secret", t("Communauté", "Community"), { required: true, when: ["version", ["v1", "v2c"]] }),
      field("security", spec("security"), "select", t("Niveau de sécurité SNMP v3", "SNMP v3 security level"), {
        initial: "authPriv", required: true, when: ["version", ["v3"]],
        options: [["noAuthNoPriv", t("Sans authentification", "No authentication")], ["authNoPriv", t("Authentification", "Authentication")], ["authPriv", t("Authentification et chiffrement", "Authentication and encryption")]],
      }),
      field("security_name", spec("security_name"), "secret", t("Nom de sécurité", "Security name"), { required: true, when: ["version", ["v3"]] }),
      field("auth_protocol", spec("auth_protocol"), "select", t("Protocole d’authentification", "Authentication protocol"), { initial: "sha256", required: true, options: [["sha256", "SHA-256"], ["sha1", "SHA-1"]], when: ["security", ["authNoPriv", "authPriv"]] }),
      field("auth_passphrase", spec("auth_passphrase"), "secret", t("Phrase de passe d’authentification", "Authentication passphrase"), { required: true, min: 8, when: ["security", ["authNoPriv", "authPriv"]] }),
      field("privacy_protocol", spec("privacy_protocol"), "select", t("Protocole de chiffrement", "Privacy protocol"), { initial: "aes128-cfb", required: true, options: [["aes128-cfb", "AES-128-CFB"]], when: ["security", ["authPriv"]] }),
      field("privacy_passphrase", spec("privacy_passphrase"), "secret", t("Phrase de passe de chiffrement", "Privacy passphrase"), { required: true, min: 8, when: ["security", ["authPriv"]] }),
    ],
    advanced: [],
  }),
  radius: () => ({
    name: "RADIUS",
    text: t("Le serveur accepte un compte de test.", "The server accepts a test account."),
    note: t(
      "RADIUS sur UDP ne chiffre pas le transport. Utilisez un réseau de confiance et un serveur qui prend en charge Message-Authenticator.",
      "RADIUS over UDP does not encrypt the transport. Use a trusted network and a server that supports Message-Authenticator.",
    ),
    essentials: [host("192.0.2.5"), port(1812), ...credentials("required"), field("shared_secret", spec("shared_secret"), "secret", t("Secret partagé", "Shared secret"), { required: true })],
    advanced: [],
  }),
  "sip-options": () => ({
    name: t("Téléphonie (SIP OPTIONS)", "Telephony (SIP OPTIONS)"),
    text: t("Un serveur SIP répond.", "A SIP server answers."),
    certificate: true,
    essentials: [
      field("sip_uri", spec("uri"), "sip", t("URI SIP", "SIP URI"), { required: true, code: true, wide: true, example: "sip:reception@example.com" }),
      host("192.0.2.8"), port(5060),
      field("transport", spec("transport"), "select", "Transport", { initial: "udp", options: [["udp", "UDP"], ["tcp", "TCP"], ["tls", "TLS"]] }),
    ],
    advanced: [{ id: "reply", title: t("Réponse", "Reply"), fields: [field("statuses", spec("statuses"), "statuses", t("Codes acceptés (JSON)", "Accepted codes (JSON)"), { initial: [200], code: true, example: "[200]" })] }],
  }),
  docker: () => ({
    name: t("Conteneur Docker", "Docker container"),
    text: t("Le conteneur tourne et n’est pas en mauvaise santé.", "The container runs and is not unhealthy."),
    common: true,
    note: t(
      "Sans adresse, TWT Status lit le socket Docker déclaré dans TWT_STATUS_DOCKER_SOCKET sur le serveur ou le collecteur choisi.",
      "Without an address, TWT Status reads the Docker socket declared in TWT_STATUS_DOCKER_SOCKET on the chosen server or collector.",
    ),
    essentials: [field("container", spec("container"), "text", t("Nom ou identifiant du conteneur", "Container name or ID"), { required: true, code: true, example: "web-1" })],
    advanced: [{
      id: "docker",
      title: t("Accès à Docker", "Access to Docker"),
      fields: [field("docker_url", spec("url"), "url", t("Adresse de l’API Docker", "Docker API address"), { code: true, wide: true, example: "http://docker-proxy:2375", help: t("De préférence un relais limité à la lecture.", "Preferably a relay restricted to reads.") })],
    }],
  }),
  "game-server": () => ({
    name: t("Serveur de jeu", "Game server"),
    text: t("Le serveur répond à une demande d’état.", "The server answers a status query."),
    essentials: [
      field("game_protocol", spec("protocol"), "select", t("Protocole", "Protocol"), { initial: "minecraft", options: [["minecraft", "Minecraft Java"], ["source", "Source (Steam)"]] }),
      host("192.0.2.12"),
      field("port", spec("port"), "integer", "Port", { initial: 25565, required: true, min: 1, max: 65535, help: t("Port d’interrogation. 25565 pour Minecraft, souvent 27015 pour Source.", "Query port. 25565 for Minecraft, often 27015 for Source.") }),
    ],
    advanced: [],
  }),
  "tailscale-ping": () => ({
    name: t("Machine Tailscale", "Tailscale machine"),
    text: t("Une machine de votre réseau Tailscale répond.", "A machine of your Tailscale network answers."),
    note: t(
      "Le serveur ou le collecteur choisi doit être dans ce réseau Tailscale, et déclarer le socket de tailscaled dans TWT_STATUS_TAILSCALE_SOCKET.",
      "The chosen server or collector must be in this Tailscale network, and declare the tailscaled socket in TWT_STATUS_TAILSCALE_SOCKET.",
    ),
    essentials: [
      field("host", spec("host"), "host", t("Machine", "Machine"), { required: true, code: true, example: "100.100.10.20", help: t("Son adresse Tailscale, ou son nom MagicDNS complet.", "Its Tailscale address, or its full MagicDNS name.") }),
    ],
    advanced: [],
  }),
  globalping: () => ({
    name: "Globalping",
    text: t("Une sonde publique vérifie une adresse depuis un autre pays.", "A public probe checks an address from another country."),
    note: t(
      "La cible et le résultat sont transmis à Globalping, un service public. Sans jeton, il accorde 250 mesures par heure à l’adresse IP du serveur.",
      "The target and the result are sent to Globalping, a public service. Without a token, it grants 250 measurements per hour to the server’s IP address.",
    ),
    essentials: [
      field("measurement", spec("measurement"), "select", t("Mesure", "Measurement"), { initial: "http", options: [["http", "HTTP"], ["ping", "Ping"], ["dns", "DNS"]] }),
      field("target", spec("target"), "text", t("Cible", "Target"), { required: true, code: true, example: "https://example.com", help: t("Une URL sans paramètres pour HTTP, un nom ou une adresse publique sinon.", "A URL without parameters for HTTP, a public name or address otherwise.") }),
      field("probe_location", spec("location"), "text", t("Emplacement de la sonde", "Probe location"), { required: true, initial: "world", example: "France", help: t("Un pays, une ville, un continent ou un réseau, en anglais.", "A country, city, continent or network, in English.") }),
    ],
    advanced: [{ id: "account", title: t("Compte Globalping", "Globalping account"), fields: [field("token", spec("token"), "secret", t("Jeton", "Token"), { help: t("Augmente le quota. Nécessaire pour une URL avec un chemin.", "Raises the quota. Needed for a URL with a path.") })] }],
  }),
};

/** Built on demand: the labels follow the language of the account. */
export const monitorType = (id: TypeId): TypeDescriptor => TYPES[id]();

export function specFields(id: TypeId): Field[] {
  const type = monitorType(id);
  return [...type.essentials, ...type.advanced.flatMap((group) => group.fields)];
}
