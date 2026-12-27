/** Settings of the whole server: public address, e-mail relay, company sign-in and the confirmation rule. */
import { Banner, Button, Input, InputArea, LinkButton, Select, Switch } from "@cloudflare/kumo";
import { CheckCircleIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent, type ReactNode } from "react";
import { ApiError, post, put, remove } from "../api.ts";
import { useResource } from "../data.ts";
import { t } from "../i18n.ts";
import { useRoute } from "../route.ts";
import { useSession, type Me } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ConfirmDialog, CopyValue, DetailList, Expandable, fieldError, Header, NoAccess, Page, Read, RouteTabs, SecretField } from "../ui.tsx";
import { refusedFields } from "./access.tsx";

const API = "/api/v1/platform/settings";
const TELEGRAM = "https://api.telegram.org";

type Source = "default" | "database" | "file" | "environment";

interface Setting {
  value: string;
  source: Source;
}

interface Provider {
  name: string;
  issuer: string | null;
  client_id: string;
  label: string | null;
}

interface Instance {
  revision: number;
  public_url: Setting;
  trusted_proxies: Setting;
  telegram_api: Setting;
  smtp: { source: Source; configured: boolean; host: string; port: string; tls: "starttls" | "implicit"; from: string; username: string; password_set: boolean };
  /** `provider` is the saved one, `providers` those a file or the environment sets. */
  oidc: { source: Source; configured: boolean; callback: string; provider: Provider | null; providers: (Provider & { secret_set: boolean })[] };
  confirmation: Me["confirmation"];
  /** After a save that moved the public origin. */
  new_address?: string | null;
}

interface Tab {
  data: Instance;
  saved: (next: Instance) => void;
  reload: () => void;
}

export const platformOnly = () => (
  <NoAccess title={t("Réservé aux administrateurs de la plateforme", "For platform administrators only")} text={t("Cet écran concerne tout le serveur, pas seulement votre organisation. Demandez à un administrateur de la plateforme.", "This screen concerns the whole server, not only your organisation. Ask a platform administrator.")} />
);

export function ServerSettings() {
  const { me } = useSession();
  const { segments } = useRoute();
  const resource = useResource<Instance>(me.platform_admin ? API : null);
  const [newAddress, setNewAddress] = useState<string | null>(null);

  if (!me.platform_admin) return platformOnly();

  const saved = (next: Instance) => {
    if (next.new_address) setNewAddress(next.new_address);
    resource.reload();
  };

  return (
    <Page narrow>
      <Header title={t("Réglages du serveur", "Server settings")} text={t("Ils valent pour toutes les organisations. Ils s’appliquent dès l’enregistrement, sans redémarrage.", "They apply to every organisation, as soon as they are saved, without a restart.")} />
      {newAddress && (
        <Banner
          className="mb-5"
          variant="alert"
          icon={<WarningIcon size={18} weight="fill" />}
          title={t("L’adresse publique a changé", "The public address has changed")}
          description={t("Continuez à la nouvelle adresse : il faudra peut-être vous reconnecter.", "Carry on at the new address: you may have to sign in again.")}
          action={<LinkButton href={`${newAddress}#/platform/settings`} variant="primary">{t("Ouvrir à la nouvelle adresse", "Open at the new address")}</LinkButton>}
        />
      )}
      <div className="mb-5">
        <RouteTabs
          base="/platform/settings"
          tabs={[
            { id: "", title: t("Adresse", "Address") },
            { id: "email", title: t("E-mails", "Email") },
            { id: "sign-in", title: t("Connexion d’entreprise", "Company sign-in") },
            { id: "confirmation", title: t("Actions sensibles", "Sensitive actions") },
          ]}
        />
      </div>
      <Read resource={resource} what={t("les réglages du serveur", "the server settings")} rows={3}>
        {(data) => {
          const tab = { data, saved, reload: resource.reload };
          if (segments[2] === "email") return <Relay {...tab} />;
          if (segments[2] === "sign-in") return <CompanySignIn {...tab} />;
          if (segments[2] === "confirmation") return <SensitiveActions {...tab} />;
          return <Address {...tab} />;
        }}
      </Read>
    </Page>
  );
}

/* --------------------------------------------------------------- Shared pieces */

const locked = (source: Source) => source === "file" || source === "environment";

const lockedText = (source: Source) =>
  source === "file"
    ? t("Défini par settings.json : à modifier dans ce fichier.", "Set by settings.json: change it in that file.")
    : t("Défini au démarrage par les variables d’environnement : à modifier là.", "Set at startup by environment variables: change it there.");

const fieldMessage = (field: string): string =>
  ({
    public_url: t("Une adresse complète qui commence par https://, sans chemin.", "A full address starting with https://, without a path."),
    trusted_proxies: t("Des plages comme 192.0.2.0/24, séparées par des virgules.", "Ranges such as 192.0.2.0/24, separated by commas."),
    telegram_api: t("Une adresse qui commence par https://.", "An address starting with https://."),
    "smtp.host": t("Indiquez le serveur d’envoi.", "Enter the mail server."),
    "smtp.port": t("Un numéro de port.", "A port number."),
    "smtp.from": t("Une adresse e-mail complète.", "A full email address."),
    "smtp.password": t("Renseignez le nom d’utilisateur et le mot de passe ensemble.", "Enter the user name and the password together."),
    "smtp.recipient": t("Une adresse e-mail complète.", "A full email address."),
    "oidc.name": t("32 lettres minuscules, chiffres ou tirets au plus.", "Up to 32 lowercase letters, digits or hyphens."),
    "oidc.issuer": t("Une adresse qui commence par https://.", "An address starting with https://."),
    "oidc.client_secret": t("Saisissez le secret que le fournisseur a délivré pour ce client.", "Enter the secret the provider issued for this client."),
  })[field] ?? t("Valeur refusée.", "Value refused.");

/** A settings write: the refused fields, and a fresh read when another change came first. */
function useSave({ saved, reload }: Pick<Tab, "saved" | "reload">) {
  const [busy, run] = useAction();
  const [refused, setRefused] = useState<Record<string, string>>({});
  const save = async (write: () => Promise<Instance>, done: string): Promise<Instance | undefined> => {
    setRefused({});
    let next: Instance | undefined;
    await run(
      async () => {
        next = await write();
      },
      done,
      (error) => {
        setRefused(refusedFields(error));
        // What was typed stays; the next attempt goes against the newer settings.
        if (error instanceof ApiError && error.code === "settings_changed") reload();
      },
    );
    if (next) saved(next);
    return next;
  };
  const problem = (field: string) => (refused[field] ? fieldMessage(field) : undefined);
  return { busy, save, problem, setRefused };
}

const Actions = ({ children }: { children: ReactNode }) => <div className="flex flex-wrap justify-end gap-2">{children}</div>;

/* --------------------------------------------------------------------- Address */

function Address(props: Tab) {
  const { data } = props;
  const [url, setUrl] = useState(data.public_url.value);
  const [proxies, setProxies] = useState(data.trusted_proxies.value);
  const [telegramOn, setTelegramOn] = useState(data.telegram_api.value !== "");
  const [telegram, setTelegram] = useState(data.telegram_api.value || TELEGRAM);
  const { busy, save, problem } = useSave(props);
  const addresses = telegramOn ? telegram.trim() || TELEGRAM : "";

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    // Only what was changed is sent, so that a built-in default is not written down as a choice.
    const next = await save(
      () =>
        put<Instance>(`${API}/connection`, {
          revision: data.revision,
          ...(url !== data.public_url.value ? { public_url: url } : {}),
          ...(proxies !== data.trusted_proxies.value ? { trusted_proxies: proxies } : {}),
          ...(addresses !== data.telegram_api.value ? { telegram_api: addresses } : {}),
        }),
      t("Réglages enregistrés", "Settings saved"),
    );
    if (!next) return;
    setUrl(next.public_url.value);
    setProxies(next.trusted_proxies.value);
    setTelegramOn(next.telegram_api.value !== "");
    setTelegram(next.telegram_api.value || TELEGRAM);
  };

  const urlLocked = locked(data.public_url.source);
  const proxiesLocked = locked(data.trusted_proxies.source);
  const telegramLocked = locked(data.telegram_api.source);
  const networks = proxies.split(/[\s,]+/).filter(Boolean).join(", ");

  return (
    <form noValidate onSubmit={(event) => void submit(event)} className="flex flex-col gap-6">
      <Card title={t("Adresse publique", "Public address")} bodyClassName="p-5">
        <div className="flex flex-col gap-5">
          <Input
            label={t("Adresse de ce serveur", "Address of this server")}
            className="font-mono"
            placeholder="https://status.example.com"
            spellCheck={false}
            disabled={urlLocked}
            value={url}
            onChange={(event) => setUrl(event.target.value)}
            {...(problem("public_url")
              ? fieldError(problem("public_url"))
              : { description: urlLocked ? lockedText(data.public_url.source) : t("Les e-mails et les collecteurs l’utilisent. Si vous la changez, il faudra peut-être vous reconnecter.", "Emails and collectors use it. If you change it, you may have to sign in again.") })}
          />
          <Expandable key={problem("trusted_proxies") ?? ""} open={Boolean(problem("trusted_proxies"))} title={t("Proxys de confiance", "Trusted proxies")} summary={networks || t("aucun", "none")}>
            <InputArea
              label={t("Plages d’adresses", "Address ranges")}
              required={false}
              rows={2}
              className="font-mono"
              placeholder="192.0.2.0/24"
              disabled={proxiesLocked}
              value={proxies}
              onChange={(event) => setProxies(event.target.value)}
              {...(problem("trusted_proxies")
                ? fieldError(problem("trusted_proxies"))
                : {
                    description: proxiesLocked
                      ? data.trusted_proxies.source === "environment"
                        ? t("Défini au démarrage par STATUS_PAGE_TRUSTED_PROXIES.", "Set at startup by STATUS_PAGE_TRUSTED_PROXIES.")
                        : lockedText(data.trusted_proxies.source)
                      : t("Les proxys qui se connectent directement à Status Page. Chacun doit ajouter l’adresse de connexion à X-Forwarded-For.", "The proxies that connect directly to Status Page. Each must append the connecting address to X-Forwarded-For."),
                  })}
            />
          </Expandable>
        </div>
      </Card>
      <Card title="Telegram" bodyClassName="p-5">
        <div className="flex flex-col gap-4">
          <Switch label={t("Permettre les notifications Telegram", "Allow Telegram notifications")} checked={telegramOn} disabled={telegramLocked} onCheckedChange={(on) => setTelegramOn(Boolean(on))} />
          {telegramLocked && <p className="m-0 text-sm text-pretty text-kumo-subtle">{lockedText(data.telegram_api.source)}</p>}
          <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Les jetons et les destinataires se règlent dans les notifications de chaque organisation.", "Bot tokens and recipients are set in the notifications of each organisation.")}</p>
          {telegramOn && (
            <Expandable key={problem("telegram_api") ?? ""} open={Boolean(problem("telegram_api"))} title={t("Adresse de l’API", "API address")} summary={telegram}>
              <Input
                label={t("Adresse de l’API Bot Telegram", "Telegram Bot API address")}
                className="font-mono"
                spellCheck={false}
                disabled={telegramLocked}
                value={telegram}
                onChange={(event) => setTelegram(event.target.value)}
                {...(problem("telegram_api") ? fieldError(problem("telegram_api")) : { description: t("À changer seulement si vous hébergez votre propre serveur Telegram Bot API.", "Change it only if you host your own Telegram Bot API server.") })}
              />
            </Expandable>
          )}
        </div>
      </Card>
      {!(urlLocked && proxiesLocked && telegramLocked) && (
        <Actions>
          <Button type="submit" variant="primary" loading={busy}>{t("Enregistrer", "Save")}</Button>
        </Actions>
      )}
    </form>
  );
}

/* ----------------------------------------------------------------------- Email */

const relayForm = (smtp: Instance["smtp"]) => ({ host: smtp.host, port: smtp.port, tls: smtp.tls, from: smtp.from, username: smtp.username, password: "" });

function Relay(props: Tab) {
  const { data, reload } = props;
  const { account } = useSession();
  const [form, setForm] = useState(() => relayForm(data.smtp));
  const [recipient, setRecipient] = useState(account.email);
  const [accepted, setAccepted] = useState(false);
  const [asking, setAsking] = useState(false);
  const { busy, save, problem, setRefused } = useSave(props);
  const [testing, runTest] = useAction();
  const readOnly = locked(data.smtp.source);

  const change = (part: Partial<typeof form>) => {
    setForm((old) => ({ ...old, ...part }));
    setAccepted(false);
  };

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const next = await save(() => put<Instance>(`${API}/smtp`, { revision: data.revision, ...form }), t("Relais enregistré", "Relay saved"));
    if (next) setForm(relayForm(next.smtp));
  };

  const test = async () => {
    setRefused({});
    setAccepted(false);
    const sent = await runTest(
      () => post(`${API}/smtp/test`, { revision: data.revision, ...form, recipient }),
      undefined,
      (error) => {
        setRefused(refusedFields(error));
        if (error instanceof ApiError && error.code === "settings_changed") reload();
      },
    );
    setAccepted(sent);
  };

  const disable = async () => {
    const next = await save(() => remove<Instance>(`${API}/smtp`, { revision: data.revision }), t("Relais désactivé", "Relay turned off"));
    if (next) setForm(relayForm(next.smtp));
  };

  return (
    <form noValidate onSubmit={(event) => void submit(event)} className="flex flex-col gap-6">
      {!data.smtp.configured && (
        <Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title={t("Ce serveur n’envoie pas encore d’e-mails", "This server does not send email yet")} description={t("Les invitations, les codes de connexion et les notifications par e-mail attendent ce réglage.", "Invitations, sign-in codes and email notifications wait for this setting.")} />
      )}
      <Card
        title={t("Relais d’envoi", "Mail relay")}
        {...(readOnly ? { text: lockedText(data.smtp.source) } : {})}
        control={!readOnly && data.smtp.configured && <Button size="sm" variant="ghost" onClick={() => setAsking(true)}>{t("Désactiver…", "Turn off…")}</Button>}
        bodyClassName="p-5"
      >
        <div className="flex flex-col gap-5">
          <div className="grid items-start gap-5 sm:grid-cols-[minmax(0,1fr)_120px] [&_input]:w-full [&_input]:min-w-0">
            <Input label={t("Serveur SMTP", "SMTP server")} className="font-mono" placeholder="smtp.example.com" spellCheck={false} disabled={readOnly} value={form.host} onChange={(event) => change({ host: event.target.value })} {...fieldError(problem("smtp.host"))} />
            <Input label="Port" inputMode="numeric" className="font-mono" placeholder={form.tls === "implicit" ? "465" : "587"} disabled={readOnly} value={form.port} onChange={(event) => change({ port: event.target.value })} {...fieldError(problem("smtp.port"))} />
          </div>
          <Select label={t("Chiffrement", "Encryption")} className="w-full" disabled={readOnly} value={form.tls} onValueChange={(value) => change({ tls: String(value) as Instance["smtp"]["tls"] })} items={{ starttls: "STARTTLS (port 587)", implicit: "TLS (port 465)" }} />
          <Input type="email" label={t("Expéditeur", "Sender")} placeholder="status@example.com" disabled={readOnly} value={form.from} onChange={(event) => change({ from: event.target.value })} {...fieldError(problem("smtp.from"))} />
          <div className="grid items-start gap-5 sm:grid-cols-2">
            <Input label={t("Nom d’utilisateur", "User name")} required={false} autoComplete="off" disabled={readOnly} value={form.username} onChange={(event) => change({ username: event.target.value })} />
            {readOnly ? (
              <Input type="password" label={t("Mot de passe", "Password")} disabled value={data.smtp.password_set ? "••••••" : ""} readOnly />
            ) : (
              <SecretField
                label={t("Mot de passe", "Password")}
                autoComplete="new-password"
                value={form.password}
                onValueChange={(password) => change({ password })}
                error={problem("smtp.password")}
                {...(data.smtp.password_set ? { placeholder: t("Enregistré", "Saved"), description: t("Laissez vide pour le garder.", "Leave empty to keep it.") } : {})}
              />
            )}
          </div>
        </div>
      </Card>
      {(!readOnly || data.smtp.configured) && (
        <Card title={t("Essai", "Test")} bodyClassName="p-5">
          <div className="flex flex-col gap-4">
            <div className="flex items-end gap-2 max-sm:flex-col max-sm:items-stretch">
              <Input type="email" label={t("Envoyer un e-mail d’essai à", "Send a test email to")} className="w-full" value={recipient} onChange={(event) => { setRecipient(event.target.value); setAccepted(false); }} {...fieldError(problem("smtp.recipient"))} />
              <Button variant="secondary" className="shrink-0 max-sm:justify-center" loading={testing} onClick={() => void test()}>{t("Envoyer un essai", "Send a test")}</Button>
            </div>
            <div role="status" className="text-sm text-kumo-subtle">
              {accepted ? (
                <span className="flex items-center gap-2 text-kumo-default">
                  <CheckCircleIcon size={16} weight="fill" className="shrink-0 text-kumo-success" />
                  {t("Le relais a accepté l’e-mail. Vérifiez qu’il arrive.", "The relay accepted the email. Check that it arrives.")}
                </span>
              ) : testing ? (
                t("Envoi…", "Sending…")
              ) : readOnly ? (
                t("L’essai utilise le relais en service.", "The test uses the relay in service.")
              ) : (
                t("L’essai utilise les valeurs ci-dessus, même si elles ne sont pas enregistrées.", "The test uses the values above, even before they are saved.")
              )}
            </div>
          </div>
        </Card>
      )}
      {!readOnly && (
        <Actions>
          <Button type="submit" variant="primary" loading={busy}>{t("Enregistrer", "Save")}</Button>
        </Actions>
      )}
      <ConfirmDialog
        open={asking}
        close={() => setAsking(false)}
        danger
        title={t("Désactiver le relais ?", "Turn off the relay?")}
        text={t("Ce serveur n’enverra plus aucun e-mail : ni notification, ni invitation, ni code de connexion. Le relais et ses identifiants sont effacés.", "This server will send no more email: no notification, invitation or sign-in code. The relay and its credentials are erased.")}
        action={t("Désactiver le relais", "Turn off the relay")}
        onConfirm={() => void disable()}
      />
    </form>
  );
}

/* ------------------------------------------------------------- Company sign-in */

const providerForm = (provider: Provider | null) => ({
  name: provider?.name ?? t("entreprise", "company"),
  issuer: provider?.issuer ?? "",
  client_id: provider?.client_id ?? "",
  label: provider?.label ?? "",
  client_secret: "",
});

function CompanySignIn(props: Tab) {
  const { data } = props;
  const { oidc } = data;
  const [form, setForm] = useState(() => providerForm(oidc.provider));
  const [asking, setAsking] = useState(false);
  const { busy, save, problem } = useSave(props);
  const change = (part: Partial<typeof form>) => setForm((old) => ({ ...old, ...part }));

  if (locked(oidc.source))
    return (
      <div className="flex flex-col gap-6">
        {oidc.providers.length === 0 ? (
          <Card title="OpenID Connect" text={lockedText(oidc.source)} bodyClassName="p-5">
            <p className="m-0 text-base text-kumo-subtle">{t("Aucun fournisseur n’est configuré par cette source.", "No provider is configured by this source.")}</p>
          </Card>
        ) : (
          oidc.providers.map((provider) => (
            <Card key={provider.name} title={provider.label ?? provider.name} text={lockedText(oidc.source)} bodyClassName="p-5">
              <DetailList
                rows={[
                  { label: t("Identifiant du fournisseur", "Provider name"), value: provider.name },
                  ...(provider.issuer ? [{ label: t("Adresse de l’émetteur", "Issuer address"), value: provider.issuer }] : []),
                  { label: t("Identifiant du client", "Client ID"), value: provider.client_id },
                  ...(provider.secret_set ? [{ label: t("Secret du client", "Client secret"), value: t("Configuré", "Configured") }] : []),
                ]}
              />
            </Card>
          ))
        )}
      </div>
    );

  const usable = /^[a-z0-9-]+$/.test(form.name);
  const callback = usable ? oidc.callback.replace("{name}", form.name) : oidc.callback;

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const next = await save(() => put<Instance>(`${API}/oidc`, { revision: data.revision, ...form }), t("Connexion d’entreprise enregistrée", "Company sign-in saved"));
    if (next) setForm(providerForm(next.oidc.provider));
  };

  const disable = async () => {
    const next = await save(() => remove<Instance>(`${API}/oidc`, { revision: data.revision }), t("Connexion d’entreprise désactivée", "Company sign-in turned off"));
    if (next) setForm(providerForm(next.oidc.provider));
  };

  return (
    <form noValidate onSubmit={(event) => void submit(event)} className="flex flex-col gap-6">
      <Card
        title="OpenID Connect"
        text={t("Facultatif. Vos collègues se connectent avec le compte qu’ils ont déjà.", "Optional. Your colleagues sign in with the account they already have.")}
        control={oidc.configured && <Button size="sm" variant="ghost" onClick={() => setAsking(true)}>{t("Désactiver…", "Turn off…")}</Button>}
        bodyClassName="p-5"
      >
        <div className="flex flex-col gap-5">
          <div>
            <div className="mb-1.5 text-base font-medium">{t("1. Donnez cette adresse de retour à votre fournisseur", "1. Give this callback address to your provider")}</div>
            <CopyValue value={callback} />
          </div>
          <div className="text-base font-medium">{t("2. Recopiez ce qu’il vous donne", "2. Copy what it gives you")}</div>
          <Input label={t("Adresse de l’émetteur", "Issuer address")} className="font-mono" placeholder="https://login.example.com" spellCheck={false} value={form.issuer} onChange={(event) => change({ issuer: event.target.value })} {...fieldError(problem("oidc.issuer"))} />
          <div className="grid items-start gap-5 sm:grid-cols-2">
            <Input label={t("Identifiant du client", "Client ID")} className="font-mono" autoComplete="off" spellCheck={false} value={form.client_id} onChange={(event) => change({ client_id: event.target.value })} {...fieldError(problem("oidc.client_id"))} />
            <SecretField
              label={t("Secret du client", "Client secret")}
              value={form.client_secret}
              onValueChange={(client_secret) => change({ client_secret })}
              error={problem("oidc.client_secret")}
              {...(oidc.provider ? { placeholder: t("Enregistré", "Saved"), description: t("Laissez vide pour le garder, si le reste du client ne change pas.", "Leave empty to keep it, if the rest of the client does not change.") } : {})}
            />
          </div>
          <Input label={t("Texte du bouton de connexion", "Sign-in button label")} required={false} value={form.label} onChange={(event) => change({ label: event.target.value })} {...fieldError(problem("oidc.label"))} />
          <Expandable key={problem("oidc.name") ?? ""} open={Boolean(problem("oidc.name"))} title={t("Identifiant du fournisseur", "Provider name")} summary={form.name}>
            <Input
              label={t("Identifiant", "Name")}
              className="font-mono"
              spellCheck={false}
              value={form.name}
              onChange={(event) => change({ name: event.target.value })}
              {...(problem("oidc.name") ? fieldError(problem("oidc.name")) : { description: t("Il fait partie de l’adresse de retour. Changez-le avant de la donner.", "It is part of the callback address. Change it before you give that address.") })}
            />
          </Expandable>
        </div>
      </Card>
      <Actions>
        <Button type="submit" variant="primary" loading={busy}>{t("Enregistrer", "Save")}</Button>
      </Actions>
      <ConfirmDialog
        open={asking}
        close={() => setAsking(false)}
        danger
        title={t("Désactiver la connexion d’entreprise ?", "Turn off company sign-in?")}
        text={t("Le bouton disparaît de la page de connexion et le fournisseur est effacé avec son secret. Les comptes sans mot de passe ne pourront plus entrer.", "The button leaves the sign-in page and the provider is erased with its secret. Accounts without a password will no longer get in.")}
        action={t("Désactiver", "Turn off")}
        onConfirm={() => void disable()}
      />
    </form>
  );
}

/* ----------------------------------------------------------- Sensitive actions */

function SensitiveActions(props: Tab) {
  const session = useSession();
  const [mode, setMode] = useState(props.data.confirmation);
  const { busy, save } = useSave(props);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    // The identity window asks for what the session says is required.
    if (await save(() => put<Instance>(`${API}/confirmation`, { mode }), t("Réglages enregistrés", "Settings saved"))) await session.reload();
  };

  return (
    <form noValidate onSubmit={(event) => void submit(event)} className="flex flex-col gap-6">
      <Card title={t("Confirmation des actions sensibles", "Confirmation of sensitive actions")} bodyClassName="p-5">
        <Select
          label={t("Demander avant une action sensible", "Ask before a sensitive action")}
          className="w-full"
          value={mode}
          onValueChange={(value) => setMode(String(value) as Me["confirmation"])}
          items={{
            none: t("Rien", "Nothing"),
            password: t("Le mot de passe", "The password"),
            code: t("Le code de vérification", "The verification code"),
            password_and_code: t("Le mot de passe et le code de vérification", "The password and the verification code"),
          }}
          description={t(
            "S’applique notamment à l’ajout d’un collecteur, à la création d’un jeton et aux changements de droits. La connexion et la vérification en deux étapes de chaque compte ne changent pas. Avec « Rien », toute session ouverte, même volée ou laissée sans surveillance, peut créer des jetons et donner des droits. Un code demandé oblige chaque compte à activer la vérification en deux étapes.",
            "Applies to actions such as adding a collector, creating a token and changing rights. Signing in and each account’s two-step verification do not change. With “Nothing”, any open session, even a stolen or unattended one, can create tokens and grant rights. Asking for a code makes every account turn on two-step verification.",
          )}
        />
      </Card>
      <Actions>
        <Button type="submit" variant="primary" loading={busy}>{t("Enregistrer", "Save")}</Button>
      </Actions>
    </form>
  );
}
