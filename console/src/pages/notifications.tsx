/** Notification channels: the list, and one channel's provider, secrets and monitors. */
import { Badge, Banner, Button, Checkbox, DropdownMenu, Input, LinkButton, Select, Switch } from "@cloudflare/kumo";
import {
  BellRingingIcon, CaretRightIcon, ChatCircleTextIcon, DeviceMobileIcon, DotsThreeIcon, EnvelopeSimpleIcon, PaperPlaneTiltIcon, PencilSimpleIcon, PlugIcon, PlusIcon, TrashIcon, type Icon,
} from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { ApiError, patch, post, put, remove } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useList, useResource } from "../data.ts";
import { describe, fieldErrors } from "../errors.ts";
import { count, dateTime } from "../format.ts";
import { t } from "../i18n.ts";
import { go, href, useRoute } from "../route.ts";
import { useCan } from "../session.ts";
import { announce, useAction } from "../toast.ts";
import { Card, ConfirmDialog, EmptyState, Expandable, Header, IconFrame, NoAccess, NotFound, Page, Read, SecretField, StatusBadge, fieldError, type Tone } from "../ui.tsx";

type Kind = "email" | "sms" | "slack" | "teams" | "discord" | "telegram" | "ntfy" | "gotify" | "pushover" | "matrix" | "google_chat" | "mattermost" | "webhook";
type FieldName = "recipient" | "sms_contact" | "url" | "bot_token" | "chat_id" | "server" | "topic" | "token" | "app_token" | "user_key" | "access_token" | "room_id";

interface Channel {
  id: number;
  name: string;
  type: Kind;
  default: boolean;
  enabled: boolean;
  last_delivery_at: number | null;
  last_delivery_outcome: string | null;
  monitor_count: number;
  /** Only on the detail of a channel. */
  monitor_ids?: number[];
  /** Stored values are never sent back, only whether they exist. */
  secrets: Partial<Record<FieldName, { set: boolean }>>;
}

interface MonitorChoice {
  id: number;
  name: string;
}

interface ProviderField {
  name: FieldName;
  label: string;
  placeholder?: string;
  hint?: string;
  optional?: boolean;
  masked?: boolean;
}

interface Provider {
  label: string;
  help: string;
  icon: Icon;
  fields: ProviderField[];
}

const KINDS: Kind[] = ["email", "sms", "slack", "teams", "discord", "google_chat", "mattermost", "matrix", "telegram", "ntfy", "gotify", "pushover", "webhook"];

const providers = (): Record<Kind, Provider> => {
  const url: ProviderField = { name: "url", label: t("URL de notification", "Notification URL"), placeholder: "https://…", masked: true };
  const channel = t("Un message dans un salon.", "A message in a channel.");
  const phone = t("Une notification sur téléphone.", "A notification on your phone.");
  const appToken: ProviderField = { name: "app_token", label: t("Jeton d’application", "Application token"), masked: true };
  return {
    email: { label: t("E-mail", "Email"), help: t("Un message à une adresse.", "A message to an address."), icon: EnvelopeSimpleIcon, fields: [{ name: "recipient", label: t("Destinataire", "Recipient"), placeholder: "astreinte@example.com" }] },
    sms: {
      label: "SMS", icon: DeviceMobileIcon,
      help: t("Un SMS à un membre de l’équipe qui a confirmé son numéro.", "An SMS to a team member who confirmed their number."),
      fields: [{ name: "sms_contact", label: t("Identifiant du contact SMS", "SMS contact ID"),
        hint: t("Relevez cet identifiant dans les abonnements SMS de la page, après confirmation du numéro pour les alertes d’équipe.", "Find this ID in the page’s SMS subscriptions after the number is confirmed for team alerts.") }],
    },
    slack: { label: "Slack", help: t("Un message dans un salon.", "A message in a channel."), icon: ChatCircleTextIcon, fields: [url] },
    teams: { label: "Microsoft Teams", help: t("Un message dans un canal.", "A message in a channel."), icon: ChatCircleTextIcon, fields: [url] },
    discord: { label: "Discord", help: t("Un message dans un salon.", "A message in a channel."), icon: ChatCircleTextIcon, fields: [url] },
    telegram: {
      label: "Telegram",
      help: t("Un message par un robot.", "A message from a bot."),
      icon: PaperPlaneTiltIcon,
      fields: [
        { name: "bot_token", label: t("Jeton du robot", "Bot token"), masked: true },
        { name: "chat_id", label: t("Conversation de destination", "Destination chat"), hint: t("Identifiant numérique, ou @ suivi du nom.", "Numeric identifier, or @ followed by the name.") },
      ],
    },
    ntfy: {
      label: "ntfy",
      help: phone,
      icon: DeviceMobileIcon,
      fields: [
        { name: "server", label: t("Serveur", "Server"), placeholder: "https://ntfy.example.com" },
        { name: "topic", label: t("Sujet", "Topic") },
        { name: "token", label: t("Jeton", "Token"), optional: true, masked: true },
      ],
    },
    gotify: { label: "Gotify", help: phone, icon: DeviceMobileIcon, fields: [{ name: "server", label: t("Serveur", "Server"), placeholder: "https://gotify.example.com" }, appToken] },
    pushover: { label: "Pushover", help: phone, icon: DeviceMobileIcon, fields: [appToken, { name: "user_key", label: t("Clé d’utilisateur ou de groupe", "User or group key"), masked: true }] },
    matrix: {
      label: "Matrix",
      help: channel,
      icon: ChatCircleTextIcon,
      fields: [
        { name: "server", label: t("Serveur d’accueil", "Homeserver"), placeholder: "https://matrix.example.com" },
        { name: "access_token", label: t("Jeton d’accès", "Access token"), masked: true, hint: t("Celui d’un compte déjà membre du salon.", "From an account that already joined the room.") },
        { name: "room_id", label: t("Identifiant du salon", "Room ID"), placeholder: "!abc123:example.com", hint: t("Dans les paramètres avancés du salon. Le salon ne doit pas être chiffré.", "In the room’s advanced settings. The room must not be encrypted.") },
      ],
    },
    google_chat: { label: "Google Chat", help: t("Un message dans un espace.", "A message in a space."), icon: ChatCircleTextIcon, fields: [url] },
    mattermost: { label: "Mattermost", help: channel, icon: ChatCircleTextIcon, fields: [url] },
    webhook: { label: "Webhook", help: t("Une requête vers votre logiciel.", "A request to your software."), icon: PlugIcon, fields: [url] },
  };
};

/** The server's own rules, said before the request. */
function formatProblem(field: FieldName, value: string): string | undefined {
  switch (field) {
    case "recipient":
      return /^[^\s@]+@[^\s@]+$/.test(value) ? undefined : t("Une adresse e-mail complète.", "A complete email address.");
    case "sms_contact":
      return /^[1-9][0-9]*$/.test(value) ? undefined : t("Saisissez l’identifiant numérique du contact.", "Enter the numeric contact ID.");
    case "url":
    case "server":
      if (!/^https?:\/\/\S+$/.test(value)) return t("L’adresse commence par https:// ou http://.", "The address starts with https:// or http://.");
      return field === "server" && value.includes("?") ? t("L’adresse du serveur ne prend pas de paramètres.", "The server address takes no query.") : undefined;
    case "bot_token":
      return /^\d+:[A-Za-z0-9_-]{1,128}$/.test(value) ? undefined : t("Le jeton a la forme 123456:ABC-xyz.", "The token looks like 123456:ABC-xyz.");
    case "chat_id":
      return /^(@[A-Za-z0-9_-]{1,64}|-?\d*[1-9]\d*)$/.test(value) ? undefined : t("Un identifiant numérique, ou @ suivi du nom.", "A numeric identifier, or @ followed by the name.");
    case "topic":
      return /^[A-Za-z0-9_-]{1,64}$/.test(value) ? undefined : t("64 caractères au plus : lettres, chiffres, tirets.", "Up to 64 letters, digits, hyphens or underscores.");
    case "room_id":
      return /^![!-~]+$/.test(value) ? undefined : t("L’identifiant commence par ! (et non le nom, qui commence par #).", "The ID starts with ! (not the name, which starts with #).");
    case "token":
    case "app_token":
    case "user_key":
    case "access_token":
      return /^[!-~]+$/.test(value) ? undefined : t("Sans espace ni accent.", "No spaces or accented letters.");
  }
}

const RETRIED = new Set(["http_429", "timeout", "network_error", "smtp_deferred", "smtp_unavailable", "smtp_timeout", "smtp_network", "telegram_unavailable"]);

function outcome(code: string): { tone: Tone; label: string } {
  if (code === "sent") return { tone: "success", label: t("Livré", "Delivered") };
  if (code === "expired") return { tone: "error", label: t("Expiré", "Expired") };
  if (code === "disabled") return { tone: "neutral", label: t("Désactivé", "Disabled") };
  if (code === "target_refused") return { tone: "error", label: t("Adresse non autorisée", "Address not allowed") };
  if (code === "mail_limit_reached") return { tone: "error", label: t("Limite d’e-mails atteinte", "Email limit reached") };
  if (code === "sms_limit_reached") return { tone: "error", label: t("Limite de SMS atteinte", "SMS limit reached") };
  if (code.startsWith("http_5") || RETRIED.has(code)) return { tone: "warning", label: t("Nouvel essai", "Retry scheduled") };
  return { tone: "error", label: t("Échec", "Failed") };
}

function Delivery({ channel }: { channel: Channel }) {
  if (!channel.last_delivery_outcome) return <span className="text-sm text-kumo-subtle">{t("Aucun envoi", "No delivery yet")}</span>;
  const { tone, label } = outcome(channel.last_delivery_outcome);
  return <StatusBadge tone={tone}>{label}</StatusBadge>;
}

function DeleteDialog({ channel, close, done }: { channel: Channel; close: () => void; done: () => void }) {
  const [, run] = useAction();
  const erase = async () => {
    if (await run(() => remove(`/api/v1/notifications/${channel.id}`), t("Canal supprimé", "Channel deleted"))) done();
  };
  return (
    <ConfirmDialog
      open
      close={close}
      danger
      title={t(`Supprimer le canal « ${channel.name} » ?`, `Delete the channel “${channel.name}”?`)}
      text={t("Les moniteurs associés ne l’utiliseront plus. Les messages en attente sont annulés.", "Assigned monitors will stop using it. Queued messages are cancelled.")}
      action={t("Supprimer le canal", "Delete the channel")}
      onConfirm={() => void erase()}
    />
  );
}

/* ------------------------------------------------------------------------- List */

export function Notifications() {
  const canManage = useCan("manage_channels");
  // Read again while on screen: a test is delivered after its request has answered.
  const channels = useList<Channel>("/api/v1/notifications", 5000);
  const gateway = useResource<Gateway | null>(canManage ? "/api/v1/sms-gateway" : null, 15000);
  const [removing, setRemoving] = useState<Channel | null>(null);
  const [busy, run] = useAction();
  const kinds = providers();

  const test = async (channel: Channel) => {
    if (await run(() => post(`/api/v1/notifications/${channel.id}/test`), t("Message de test ajouté à la file", "Test message queued"))) channels.reload();
  };

  return (
    <Page>
      <Header
        title="Notifications"
        text={t("Où TWT Status vous prévient quand un moniteur tombe en panne, puis quand il revient.", "Where TWT Status tells you that a monitor went down, then that it is back.")}
        actions={canManage && (channels.data?.length ?? 0) > 0 ? <LinkButton href={href("/notifications/new")} variant="primary" icon={PlusIcon}>{t("Ajouter un canal", "Add a channel")}</LinkButton> : undefined}
      />
      {canManage && (
        <Card title={t("Passerelle SMS", "SMS gateway")}>
          <Read resource={gateway} what={t("la passerelle SMS", "the SMS gateway")} rows={1}>
            {(current) => (
              <>
                {current?.limit_reached && <Banner variant="alert" size="sm"
                  description={t("La limite quotidienne de SMS est atteinte.", "The daily SMS limit has been reached.")} />}
                <Expandable title={t("Configurer l’adresse HTTPS", "Configure the HTTPS address")}>
                  <GatewayForm current={current} reload={gateway.reload} />
                </Expandable>
              </>
            )}
          </Read>
        </Card>
      )}
      <Read resource={channels} what={t("les canaux de notification", "the notification channels")} rows={4}>
        {(items) =>
          items.length === 0 ? (
            <EmptyState icon={<BellRingingIcon size={40} className="text-kumo-subtle" />} title={t("Personne n’est prévenu", "Nobody is told")} text={t("Ajoutez un canal, un e-mail ou un salon de discussion par exemple, pour savoir quand un moniteur tombe en panne.", "Add a channel, an email or a chat for example, to know when a monitor goes down.")}>
              {canManage && <LinkButton href={href("/notifications/new")} variant="primary">{t("Ajouter un canal", "Add a channel")}</LinkButton>}
            </EmptyState>
          ) : (
            <Card title={count(items.length, t("canal", "channel"), t("canaux", "channels"))} bodyClassName="p-0">
              <ul className="m-0 list-none p-0">
                {items.map((channel) => {
                  const provider = kinds[channel.type];
                  const ProviderIcon = provider.icon;
                  return (
                    <li key={channel.id} className="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-4 first:border-t-0">
                      <IconFrame><ProviderIcon size={18} /></IconFrame>
                      <div className="min-w-0 flex-1 basis-52">
                        <div className="flex flex-wrap items-center gap-2 text-base font-medium break-words">
                          {canManage ? <a href={href(`/notifications/${channel.id}`)} className="text-kumo-default no-underline hover:underline">{channel.name}</a> : <span className="text-kumo-default">{channel.name}</span>}
                          {channel.default && <Badge variant="outline">{t("Par défaut", "Default")}</Badge>}
                          {!channel.enabled && <Badge variant="outline">{t("Désactivé", "Disabled")}</Badge>}
                        </div>
                        <div className="mt-0.5 text-sm text-kumo-subtle">
                          {provider.label}, {channel.monitor_count === 0 ? t("aucun moniteur", "no monitor") : count(channel.monitor_count, t("moniteur", "monitor"), t("moniteurs", "monitors"))}
                        </div>
                      </div>
                      <div className="flex flex-col items-end gap-0.5 max-sm:items-start">
                        <Delivery channel={channel} />
                        {channel.last_delivery_at !== null && <span className="text-sm text-kumo-subtle">{dateTime(channel.last_delivery_at)}</span>}
                      </div>
                      {canManage && (
                        <span className="flex items-center gap-1">
                          {channel.type !== "sms" && <Button size="sm" variant="secondary" disabled={busy || !channel.enabled} aria-label={t(`Tester ${channel.name}`, `Test ${channel.name}`)} onClick={() => void test(channel)}>{t("Tester", "Test")}</Button>}
                          <DropdownMenu>
                            <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={t(`Actions pour ${channel.name}`, `Actions for ${channel.name}`)}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                            <DropdownMenu.Content align="end" className="min-w-52">
                              <DropdownMenu.LinkItem href={href(`/notifications/${channel.id}`)} icon={PencilSimpleIcon}>{t("Modifier", "Edit")}</DropdownMenu.LinkItem>
                              <DropdownMenu.Separator />
                              <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setRemoving(channel)}>{t("Supprimer…", "Delete…")}</DropdownMenu.Item>
                            </DropdownMenu.Content>
                          </DropdownMenu>
                        </span>
                      )}
                    </li>
                  );
                })}
              </ul>
            </Card>
          )
        }
      </Read>
      {removing && <DeleteDialog channel={removing} close={() => setRemoving(null)} done={channels.reload} />}
    </Page>
  );
}

interface GatewaySettings {
  url: string;
  country_prefixes: string[];
  daily_limit: number;
  recipient_field: string;
  message_field: string;
  idempotency_header: string;
  extra_fields: Record<string, unknown>;
}

interface Gateway {
  settings: GatewaySettings;
  limit_reached: boolean;
}

function GatewayForm({ current, reload }: { current: Gateway | null; reload: () => void }) {
  const original = current?.settings;
  const [url, setUrl] = useState(original?.url ?? "");
  const [key, setKey] = useState("");
  const [prefixes, setPrefixes] = useState(original?.country_prefixes.join(", ") ?? "");
  const [limit, setLimit] = useState(String(original?.daily_limit ?? 100));
  const [recipient, setRecipient] = useState(original?.recipient_field ?? "to");
  const [message, setMessage] = useState(original?.message_field ?? "message");
  const [header, setHeader] = useState(original?.idempotency_header ?? "Idempotency-Key");
  const [extra, setExtra] = useState(original ? JSON.stringify(original.extra_fields) : "{}");
  const [extraError, setExtraError] = useState<string>();
  const [busy, run] = useAction();
  const save = async (event: FormEvent) => {
    event.preventDefault();
    let fields: unknown;
    try { fields = JSON.parse(extra); } catch { fields = null; }
    if (fields === null || typeof fields !== "object" || Array.isArray(fields)) {
      setExtraError(t("Saisissez un objet JSON pour les champs fixes.", "Enter a JSON object for the fixed fields."));
      return;
    }
    const settings = { url: url.trim(), country_prefixes: prefixes.split(",").map((prefix) => prefix.trim()),
      daily_limit: Number(limit), recipient_field: recipient, message_field: message, idempotency_header: header, extra_fields: fields };
    if (await run(() => put("/api/v1/sms-gateway", { settings, ...(key ? { key } : {}) }),
      t("Passerelle SMS enregistrée", "SMS gateway saved"))) {
      setKey("");
      reload();
    }
  };
  return (
    <form className="flex flex-col gap-3" onSubmit={(event) => void save(event)}>
      <Input label={t("Adresse HTTPS", "HTTPS address")} type="url" required value={url} onChange={(event) => setUrl(event.target.value)} />
      <SecretField label={t("Clé d’autorisation", "Authorisation key")} value={key} onValueChange={setKey}
        required={!original || url.trim() !== original.url}
        description={t("La clé est envoyée dans l’en-tête Authorization Bearer.", "The key is sent in the Bearer Authorization header.")} />
      <Input label={t("Indicatifs autorisés séparés par des virgules", "Allowed dialling codes separated by commas")}
        placeholder="+33, +44" required value={prefixes} onChange={(event) => setPrefixes(event.target.value)} />
      <Input label={t("Limite quotidienne de SMS pour votre organisation", "Daily SMS limit for your organisation")}
        type="number" min={1} max={4294967295} step={1} required value={limit} onChange={(event) => setLimit(event.target.value)} />
      <Input label={t("Champ JSON du numéro", "JSON field for the number")} required value={recipient} onChange={(event) => setRecipient(event.target.value)} />
      <Input label={t("Champ JSON du message", "JSON field for the message")} required value={message} onChange={(event) => setMessage(event.target.value)} />
      <Input label={t("En-tête d’idempotence", "Idempotency header")} required value={header} onChange={(event) => setHeader(event.target.value)} />
      <Input label={t("Champs JSON fixes sans valeur confidentielle", "Fixed JSON fields without confidential values")}
        required value={extra} onChange={(event) => { setExtra(event.target.value); setExtraError(undefined); }} {...fieldError(extraError)} />
      <div><Button type="submit" disabled={busy}>{t("Enregistrer la passerelle", "Save gateway")}</Button></div>
    </form>
  );
}

/* ------------------------------------------------------------------------- Form */

export function ChannelForm({ id }: { id?: number }) {
  if (!useCan("manage_channels")) return <NoAccess title={t("Vous ne pouvez pas gérer les notifications", "You cannot manage notifications")} />;
  return id === undefined ? <NewChannel /> : <ExistingChannel id={id} />;
}

function NewChannel() {
  const type = useRoute().params.get("type");
  const kind = KINDS.find((candidate) => candidate === type);
  // The first channel is offered as the default one.
  const channels = useList<Channel>("/api/v1/notifications");
  const kinds = providers();

  if (!kind)
    return (
      <Page narrow>
        <Header title={t("Où voulez-vous être prévenu ?", "Where do you want to be told?")} text={t("Vous pourrez envoyer un message de test avant de vous y fier.", "You can send a test message before relying on it.")} />
        <ul className="m-0 grid list-none gap-2.5 p-0 sm:grid-cols-2">
          {KINDS.map((candidate) => {
            const ProviderIcon = kinds[candidate].icon;
            return (
              <li key={candidate}>
                <a href={href(`/notifications/new?type=${candidate}`)} className="group flex h-full items-center gap-3.5 rounded-xl bg-kumo-base px-3.5 py-3 no-underline ring ring-kumo-line transition-colors hover:bg-kumo-tint focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
                  <IconFrame><ProviderIcon size={18} /></IconFrame>
                  <span className="min-w-0 flex-1">
                    <span className="block text-base font-medium text-kumo-default">{kinds[candidate].label}</span>
                    <span className="mt-0.5 block text-sm text-kumo-subtle">{kinds[candidate].help}</span>
                  </span>
                  <CaretRightIcon size={14} className="shrink-0 text-kumo-subtle transition-transform group-hover:translate-x-0.5" />
                </a>
              </li>
            );
          })}
        </ul>
      </Page>
    );

  return (
    <Page narrow>
      <Read resource={channels} what={t("les canaux de notification", "the notification channels")}>
        {(items) => <Editor key={kind} initialKind={kind} first={items.length === 0} />}
      </Read>
    </Page>
  );
}

function ExistingChannel({ id }: { id: number }) {
  const channel = useResource<Channel>(`/api/v1/notifications/${id}`);
  useCrumb(channel.data?.name);
  if (channel.error instanceof ApiError && channel.error.status === 404)
    return <NotFound title={t("Ce canal n’existe pas", "This channel does not exist")} back="/notifications" label={t("Voir les notifications", "See the notifications")} />;
  return (
    <Page narrow>
      <Read resource={channel} what={t("ce canal", "this channel")}>
        {(data) => <Editor channel={data} initialKind={data.type} first={false} />}
      </Read>
    </Page>
  );
}

function Editor({ channel, initialKind, first }: { channel?: Channel; initialKind: Kind; first: boolean }) {
  const [busy, run] = useAction();
  const monitors = useList<MonitorChoice>("/api/v1/monitors");
  const [kind, setKind] = useState(initialKind);
  const [name, setName] = useState(channel?.name ?? "");
  const [values, setValues] = useState<Partial<Record<FieldName, string>>>({});
  const [cleared, setCleared] = useState<FieldName[]>([]);
  const [enabled, setEnabled] = useState(channel?.enabled ?? true);
  const [isDefault, setDefault] = useState(channel?.default ?? first);
  const [assigned, setAssigned] = useState<number[]>(channel?.monitor_ids ?? []);
  const [tried, setTried] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [removing, setRemoving] = useState(false);
  const kinds = providers();
  const provider = kinds[kind];

  const value = (field: FieldName) => values[field]?.trim() ?? "";
  const saved = (field: FieldName) => kind === channel?.type && (channel.secrets[field]?.set ?? false);
  // Another provider or another server keeps nothing of what is stored.
  const moving = kind === channel?.type && value("server") !== "";
  const stored = (field: FieldName) => saved(field) && (field === "server" || !moving);
  // The server refuses an enabled channel that lacks a required value.
  const erasing = provider.fields.some((field) => !field.optional && cleared.includes(field.name));
  const active = enabled && !erasing;
  const problem = (field: ProviderField): string | undefined => {
    if (cleared.includes(field.name)) return undefined;
    const typed = value(field.name);
    if (typed) return formatProblem(field.name, typed);
    if (saved(field.name) && !stored(field.name)) return t("Saisissez de nouveau cette valeur ou effacez-la.", "Enter this value again or clear it.");
    return active && !field.optional && !stored(field.name) ? t("À remplir.", "Required.") : undefined;
  };

  const write = (field: FieldName, text: string) => {
    setValues({ ...values, [field]: text });
    setCleared(cleared.filter((other) => other !== field));
  };
  const erase = (field: FieldName, on: boolean) => {
    if (on) setValues({ ...values, [field]: "" });
    setCleared(on ? [...cleared, field] : cleared.filter((other) => other !== field));
  };
  const changeKind = (next: Kind) => {
    setKind(next);
    setValues({});
    setCleared([]);
    setTried(false);
    setErrors({});
  };

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    setErrors({});
    if (!name.trim() || provider.fields.some(problem)) return;
    // A field left out keeps its stored value; `null` clears it.
    const secrets: Partial<Record<FieldName, string | null>> = {};
    for (const field of provider.fields) {
      if (cleared.includes(field.name)) secrets[field.name] = null;
      else if (value(field.name)) secrets[field.name] = value(field.name);
    }
    const before = channel?.monitor_ids ?? [];
    const reassigned = assigned.length !== before.length || assigned.some((monitor) => !before.includes(monitor));
    const body = { name: name.trim(), type: kind, default: isDefault, enabled: active, secrets, ...(reassigned ? { monitor_ids: assigned } : {}) };
    let taken = false;
    const done = await run(
      async () => {
        try {
          await (channel ? patch(`/api/v1/notifications/${channel.id}`, body) : post("/api/v1/notifications", body));
        } catch (error) {
          // Said under the name rather than as a refusal code.
          if (error instanceof ApiError && error.code === "channel_name_exists") taken = true;
          else throw error;
        }
      },
      undefined,
      (error) => setErrors(fieldErrors(error)),
    );
    if (taken) setErrors({ name: t("Un canal porte déjà ce nom.", "A channel already has this name.") });
    else if (done) {
      announce(channel ? t("Canal enregistré", "Channel saved") : t("Canal ajouté", "Channel added"), channel ? name.trim() : t("Envoyez un message de test pour vérifier.", "Send a test message to check it."));
      go("/notifications");
    }
  };

  const lowered = kind === "email" || kind === "webhook" ? provider.label.toLowerCase() : provider.label;

  return (
    <>
      <Header
        title={channel ? channel.name : t(`Ajouter un canal ${lowered}`, `New ${lowered} channel`)}
        text={channel ? kinds[channel.type].label : <>{provider.help} <a className="text-kumo-link" href={href("/notifications/new")}>{t("Changer de type", "Change the type")}</a></>}
        actions={channel ? <Button variant="secondary-destructive" onClick={() => setRemoving(true)}>{t("Supprimer…", "Delete…")}</Button> : undefined}
      />
      <form noValidate onSubmit={(event) => void submit(event)} className="flex flex-col gap-6">
        <Card title={t("Canal", "Channel")} bodyClassName="p-5">
          <div className="flex flex-col gap-5">
            <Input label={t("Nom", "Name")} placeholder={t("Équipe technique", "Technical team")} maxLength={100} value={name} onChange={(event) => setName(event.target.value)} {...fieldError(errors["name"] ?? (tried && !name.trim() ? t("Donnez un nom à ce canal.", "Give this channel a name.") : undefined))} />
            {channel && (
              <Select label="Type" className="w-full sm:w-64" value={kind} onValueChange={(next) => changeKind(String(next) as Kind)} items={Object.fromEntries(KINDS.map((candidate) => [candidate, kinds[candidate].label]))} />
            )}
            {provider.fields.map((field) => {
              const erased = cleared.includes(field.name);
              const message = errors[field.name] ?? (tried ? problem(field) : undefined);
              const hint = moving && field.name === "server" ? t("Avec une nouvelle adresse, saisissez de nouveau les autres valeurs.", "With a new address, enter the other values again.") : field.hint;
              const placeholder = erased
                ? t("Sera effacé à l’enregistrement", "Will be cleared on save")
                : stored(field.name) ? t("Enregistré. Laissez vide pour le garder.", "Saved. Leave empty to keep it.") : field.placeholder ?? "";
              return (
                <div key={`${kind}-${field.name}`} className="flex flex-col gap-2">
                  {field.masked ? (
                    <SecretField label={field.label} value={values[field.name] ?? ""} onValueChange={(text) => write(field.name, text)} error={message} description={hint} placeholder={placeholder} required={!field.optional} />
                  ) : (
                    <Input
                      label={field.label}
                      className={field.name === "server" ? "font-mono" : undefined}
                      autoComplete="off"
                      spellCheck={false}
                      placeholder={placeholder}
                      value={values[field.name] ?? ""}
                      onChange={(event) => write(field.name, event.target.value)}
                      {...(message ? fieldError(message) : hint ? { description: hint } : {})}
                    />
                  )}
                  {saved(field.name) && <Checkbox label={t("Effacer la valeur enregistrée", "Clear the saved value")} checked={erased} onCheckedChange={(on) => erase(field.name, Boolean(on))} />}
                </div>
              );
            })}
            <p className="m-0 text-sm text-kumo-subtle">{t("Les destinations et identifiants enregistrés restent masqués.", "Saved destinations and credentials are write-only.")}</p>
          </div>
        </Card>
        <Card title={t("Utilisation", "Use")} bodyClassName="p-5">
          <div className="flex flex-col gap-4">
            <Switch label={t("Cocher ce canal d’office pour les prochains moniteurs", "Select this channel by default for new monitors")} checked={isDefault} onCheckedChange={(on) => setDefault(Boolean(on))} />
            <Switch label={t("Canal actif", "Channel enabled")} checked={active} disabled={erasing} onCheckedChange={(on) => setEnabled(Boolean(on))} />
            {erasing && <p className="m-0 text-sm text-kumo-subtle">{t("Sans cette valeur requise, le canal est désactivé.", "Without this required value, the channel is disabled.")}</p>}
          </div>
        </Card>
        <Card title={t("Moniteurs associés", "Assigned monitors")} text={count(assigned.length, t("moniteur coché", "monitor selected"), t("moniteurs cochés", "monitors selected"))} bodyClassName="p-5">
          {monitors.data === undefined ? (
            <p className="m-0 text-sm text-kumo-subtle" role="status">{monitors.error === undefined ? t("Chargement…", "Loading…") : describe(monitors.error)}</p>
          ) : monitors.data.length === 0 ? (
            <p className="m-0 text-sm text-kumo-subtle">{t("Aucun moniteur pour l’instant.", "No monitor yet.")}</p>
          ) : (
            <MonitorChoices monitors={monitors.data} selected={assigned} onChange={setAssigned} />
          )}
        </Card>
        <div className="flex justify-end gap-2">
          <LinkButton href={href("/notifications")} variant="secondary">{t("Annuler", "Cancel")}</LinkButton>
          <Button type="submit" variant="primary" disabled={busy}>{channel ? t("Enregistrer", "Save") : t("Ajouter le canal", "Add the channel")}</Button>
        </div>
      </form>
      {removing && channel && <DeleteDialog channel={channel} close={() => setRemoving(false)} done={() => go("/notifications")} />}
    </>
  );
}

function MonitorChoices({ monitors, selected, onChange }: { monitors: MonitorChoice[]; selected: number[]; onChange: (ids: number[]) => void }) {
  const [search, setSearch] = useState("");
  const shown = monitors.filter((monitor) => monitor.name.toLowerCase().includes(search.trim().toLowerCase()));
  const ids = new Set(shown.map((monitor) => monitor.id));
  return (
    <div className="flex flex-col gap-4">
      {monitors.length > 8 && (
        <Input
          aria-label={t("Chercher un moniteur", "Search for a monitor")}
          placeholder={t("Chercher un moniteur", "Search for a monitor")}
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          // The search sits in the channel form: Enter must not save it.
          onKeyDown={(event) => { if (event.key === "Enter") event.preventDefault(); }}
        />
      )}
      <div className="flex flex-wrap gap-2">
        <Button type="button" size="sm" variant="secondary" onClick={() => onChange([...new Set([...selected, ...ids])])}>{t("Tout cocher", "Select all")}</Button>
        <Button type="button" size="sm" variant="ghost" onClick={() => onChange(selected.filter((id) => !ids.has(id)))}>{t("Tout décocher", "Clear all")}</Button>
      </div>
      <ul className="m-0 grid max-h-72 list-none gap-2.5 overflow-y-auto p-1 sm:grid-cols-2">
        {shown.map((monitor) => (
          <li key={monitor.id} className="min-w-0 break-words">
            <Checkbox label={monitor.name} checked={selected.includes(monitor.id)} onCheckedChange={(on) => onChange(on ? [...selected, monitor.id] : selected.filter((id) => id !== monitor.id))} />
          </li>
        ))}
      </ul>
    </div>
  );
}
