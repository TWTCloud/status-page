/** One's own account: address, two-step verification, linked accounts, password, language and invitations. */
import { Banner, Button, Input, Select } from "@cloudflare/kumo";
import { WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { post } from "../api.ts";
import { useResource } from "../data.ts";
import { t } from "../i18n.ts";
import { replace, useRoute } from "../route.ts";
import { useSession } from "../session.ts";
import { announce, useAction } from "../toast.ts";
import { Card, CommandBlock, ConfirmDialog, CopyValue, FormDialog, Header, Page, Read, Row, SecretField } from "../ui.tsx";
import { TimeZoneField } from "./organisation.tsx";
import { refusalNamed, useSubmit, type Provider } from "./sign-in.tsx";

export interface Identities {
  /** Whether the account has a password. */
  password: boolean;
  /** Whether a password signs this account in, or would once set. */
  password_sign_in: boolean;
  linked: { id: number; label: string }[];
  /** The providers still to link. */
  available: Provider[];
  /** Whether the identity the proxy asserts can be linked. */
  proxy: boolean;
  /** The linked providers that can confirm a recent sign-in. */
  reauthenticate: Provider[];
}

export function AccountPage() {
  const { account } = useSession();
  // A provider sends the browser back here with what it refused.
  const notice = useRoute().params.get("notice");
  const refused = notice ? refusalNamed(notice) : undefined;
  const identities = useResource<Identities>("/api/v1/account/identities");
  return (
    <Page narrow>
      <Header
        title={t("Mon compte", "My account")}
        text={account.email_verified ? t(`${account.email}, adresse vérifiée`, `${account.email}, address verified`) : t(`${account.email}, adresse non vérifiée`, `${account.email}, address not verified`)}
      />
      <div className="flex flex-col gap-6">
        {refused && <div role="alert"><Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} description={refused} /></div>}
        {!account.email_verified && <EmailVerification />}
        <TwoStep passwordless={identities.data?.password === false} />
        <Preferences />
        <Read resource={identities} what={t("vos moyens de connexion", "your ways to sign in")} rows={2}>
          {(data) => (
            <>
              {(data.linked.length > 0 || data.available.length > 0 || data.proxy) && <LinkedAccounts identities={data} reload={identities.reload} />}
              {data.password_sign_in && <Password set={data.password} />}
            </>
          )}
        </Read>
        <AcceptInvitation />
      </div>
    </Page>
  );
}

function EmailVerification() {
  const { account, reload } = useSession();
  const [code, setCode] = useState("");
  const [busy, run] = useAction();

  const verify = async (event: FormEvent) => {
    event.preventDefault();
    if (!code.trim()) return;
    if (await run(() => post("/api/v1/account/verification", { code: code.trim() }), t("Adresse vérifiée", "Address verified"))) await reload();
  };

  return (
    <Card title={t("Vérifier votre adresse", "Verify your address")} bodyClassName="p-5">
      <form noValidate className="flex flex-col gap-4" onSubmit={verify}>
        <p className="m-0 text-base text-pretty text-kumo-subtle">{t(`Un code envoyé à ${account.email} confirme que l’adresse est à vous.`, `A code sent to ${account.email} confirms the address is yours.`)}</p>
        <Input label={t("Code reçu par e-mail", "Code received by email")} autoComplete="off" value={code} onChange={(event) => setCode(event.target.value)} />
        <div className="flex flex-wrap justify-end gap-2">
          <Button type="button" variant="secondary" disabled={busy} onClick={() => void run(() => post("/api/v1/account/verification/send"), t("Code envoyé", "Code sent"))}>{t("Envoyer un code", "Send a code")}</Button>
          <Button type="submit" variant="primary" disabled={busy || !code.trim()}>{t("Vérifier", "Verify")}</Button>
        </div>
      </form>
    </Card>
  );
}

interface Proof {
  password: string;
  code: string;
  recovery: boolean;
}

const NO_PROOF: Proof = { password: "", code: "", recovery: false };

/** What the server takes: the password, and one second factor when there is one. */
const proofBody = ({ password, code, recovery }: Proof) => ({ password, ...(code.trim() ? (recovery ? { recovery_code: code.trim() } : { totp: code.trim() }) : {}) });

function ProofFields({ proof, onChange, factor }: { proof: Proof; onChange: (proof: Proof) => void; factor: boolean }) {
  return (
    <>
      <SecretField label={t("Mot de passe", "Password")} value={proof.password} onValueChange={(password) => onChange({ ...proof, password })} autoComplete="current-password" />
      {factor && (
        <div className="flex flex-col gap-2">
          <Input
            label={proof.recovery ? t("Code de secours", "Recovery code") : t("Code à 6 chiffres", "6-digit code")}
            inputMode={proof.recovery ? "text" : "numeric"}
            autoComplete="one-time-code"
            value={proof.code}
            onChange={(event) => onChange({ ...proof, code: event.target.value })}
          />
          <button type="button" className="w-fit cursor-pointer border-0 bg-transparent p-0 text-sm text-kumo-link underline" onClick={() => onChange({ ...proof, code: "", recovery: !proof.recovery })}>
            {proof.recovery ? t("Utiliser l’application", "Use the application") : t("Utiliser un code de secours", "Use a recovery code")}
          </button>
        </div>
      )}
    </>
  );
}

type Enrolment = { step: "proof" } | { step: "key"; key: string } | { step: "codes"; codes: string[] };

/** `passwordless`: the account signs in through a provider only, which then holds the second step. */
function TwoStep({ passwordless }: { passwordless: boolean }) {
  const { me, account, reload } = useSession();
  const enabled = account.two_factor_enabled;
  const asksCode = me.confirmation === "code" || me.confirmation === "password_and_code";
  const [enrolment, setEnrolment] = useState<Enrolment | null>(null);
  const [disabling, setDisabling] = useState(false);
  const [proof, setProof] = useState(NO_PROOF);
  const [totp, setTotp] = useState("");
  const [busy, run] = useAction();

  const close = () => {
    const enrolled = enrolment?.step === "codes";
    setEnrolment(null);
    setDisabling(false);
    setProof(NO_PROOF);
    setTotp("");
    // Read again only once the recovery codes have been seen.
    if (enrolled) void reload();
  };

  // Each step answers `false`: the window stays for the next one.
  const next = async () => {
    if (enrolment?.step === "proof") {
      await run(async () => {
        const { setup_key } = await post<{ setup_key: string }>("/api/v1/account/totp/start", proofBody(proof));
        setEnrolment({ step: "key", key: setup_key });
      });
    } else if (enrolment?.step === "key") {
      await run(async () => {
        const { recovery_codes } = await post<{ recovery_codes: string[] }>("/api/v1/account/totp/confirm", { totp: totp.trim() });
        setEnrolment({ step: "codes", codes: recovery_codes });
      }, enabled ? t("Application remplacée", "Application replaced") : t("Vérification en deux étapes activée", "Two-step verification turned on"));
    }
    return false;
  };

  return (
    <>
      <Card title={t("Vérification en deux étapes", "Two-step verification")} bodyClassName="flex-row flex-wrap items-center justify-between gap-4 p-5">
        <div className="min-w-0 flex-1 basis-72">
          <div className="text-base font-medium">{enabled ? t("Activée", "On") : t("Pas encore activée", "Not on yet")}</div>
          <p className="m-0 mt-0.5 text-sm text-pretty text-kumo-subtle">
            {passwordless
              ? t("Votre compte se connecte par un fournisseur d’identité et n’a pas de mot de passe : la vérification en deux étapes se gère chez lui.", "Your account signs in through an identity provider and has no password: two-step verification is managed there.")
              : enabled
                ? t("Un code de votre téléphone est demandé à la connexion.", "A code from your phone is asked at sign-in.")
                : asksCode
                  ? t("Elle est nécessaire pour ajouter un collecteur, créer un jeton ou changer les droits de quelqu’un.", "It is needed to add a collector, create a token or change someone’s rights.")
                  : t("Un code de votre téléphone s’ajoute à votre mot de passe à la connexion.", "A code from your phone is added to your password at sign-in.")}
          </p>
        </div>
        {passwordless ? null : enabled ? (
          <div className="flex flex-wrap gap-2">
            <Button variant="secondary" onClick={() => setEnrolment({ step: "proof" })}>{t("Changer de téléphone", "Change phone")}</Button>
            <Button variant="ghost" onClick={() => setDisabling(true)}>{t("Désactiver…", "Turn off…")}</Button>
          </div>
        ) : <Button variant="primary" onClick={() => setEnrolment({ step: "proof" })}>{t("Activer", "Turn on")}</Button>}
      </Card>

      <FormDialog
        open={enrolment !== null}
        close={close}
        title={enrolment?.step === "codes" ? t("Gardez vos codes de secours", "Keep your recovery codes") : enabled ? t("Changer de téléphone", "Change phone") : t("Activer la vérification en deux étapes", "Turn on two-step verification")}
        {...(enrolment?.step === "proof" ? { action: t("Continuer", "Continue") } : enrolment?.step === "key" ? { action: t("Activer", "Turn on") } : {})}
        busy={busy}
        submit={next}
      >
        {enrolment?.step === "proof" && <ProofFields proof={proof} onChange={setProof} factor={enabled} />}
        {enrolment?.step === "key" && (
          <>
            <p className="m-0 text-base text-pretty">{t("Dans votre application d’authentification, ajoutez un compte avec cette clé, puis saisissez le code qu’elle affiche. La clé vaut cinq minutes.", "In your authenticator application, add an account with this key, then enter the code it shows. The key lasts five minutes.")}</p>
            <CopyValue value={enrolment.key} />
            <Input label={t("Code à 6 chiffres", "6-digit code")} inputMode="numeric" autoComplete="one-time-code" value={totp} onChange={(event) => setTotp(event.target.value)} />
          </>
        )}
        {enrolment?.step === "codes" && (
          <>
            <p className="m-0 text-base text-pretty">{t("Ils ne sont affichés qu’une fois. Chacun remplace une fois votre téléphone s’il est perdu.", "They are shown only once. Each one stands in for your phone, once, if you lose it.")}</p>
            <CommandBlock text={enrolment.codes.join("\n")} label={t("Copier les codes", "Copy the codes")} primary />
            <div className="flex justify-end"><Button variant="secondary" onClick={close}>{t("J’ai noté les codes", "I saved the codes")}</Button></div>
          </>
        )}
      </FormDialog>

      <FormDialog
        open={disabling}
        close={close}
        danger
        title={t("Désactiver la vérification en deux étapes ?", "Turn two-step verification off?")}
        text={asksCode
          ? t("Votre mot de passe suffira pour entrer. Vous serez déconnecté de vos autres appareils, et les actions sensibles vous seront refusées.", "Your password alone will let you in. You will be signed out of your other devices, and sensitive actions will be refused.")
          : t("Votre mot de passe suffira pour entrer. Vous serez déconnecté de vos autres appareils.", "Your password alone will let you in. You will be signed out of your other devices.")}
        action={t("Désactiver", "Turn off")}
        busy={busy}
        submit={async () => {
          const done = await run(() => post("/api/v1/account/totp/disable", proofBody(proof)), t("Vérification désactivée", "Verification turned off"));
          if (done) void reload();
          return done;
        }}
      >
        <ProofFields proof={proof} onChange={setProof} factor />
      </FormDialog>
    </>
  );
}

/** Linking adds a way to sign in: it takes the password and second factor, as the server asks. */
function LinkedAccounts({ identities, reload }: { identities: Identities; reload: () => void }) {
  const { account } = useSession();
  const { busy, failure, submit, clear } = useSubmit();
  /** The provider whose link waits for the password, or the proxy. */
  const [linking, setLinking] = useState<Provider | "proxy" | null>(null);
  const [unlinking, setUnlinking] = useState<Identities["linked"][number] | null>(null);
  const [proof, setProof] = useState(NO_PROOF);
  const linkable = identities.available.length > 0 || identities.proxy;

  const link = async (target: Provider | "proxy", body: unknown) => {
    if (target === "proxy") {
      const { result } = await post<{ result: "linked" | "already_linked" }>("/api/v1/account/identities/proxy", body);
      announce(result === "linked" ? t("Compte relié", "Account linked") : t("Ce compte est déjà relié", "This account is already linked"));
      reload();
      return;
    }
    const { url } = await post<{ url: string }>(`/api/v1/account/identities/oidc/${target.name}`, body);
    window.location.assign(url);
  };
  // Without a password, a confirmation at a linked provider takes its place.
  const choose = (target: Provider | "proxy") => {
    clear();
    if (identities.password) setLinking(target);
    else void submit(() => link(target, {}));
  };
  const confirm = (provider: Provider) =>
    void submit(async () => {
      const { url } = await post<{ url: string }>(`/api/v1/account/reauthenticate/oidc/${provider.name}`, { return_to: "/account" });
      window.location.assign(url);
    });
  const close = () => {
    setLinking(null);
    setProof(NO_PROOF);
    clear();
  };

  return (
    <>
      <Card title={t("Comptes reliés", "Linked accounts")} bodyClassName="p-0">
        {failure && linking === null && <p role="alert" className="m-0 px-4 pt-3.5 text-sm text-kumo-danger">{failure}</p>}
        {identities.linked.length === 0 ? (
          <p className="m-0 px-4 py-3.5 text-base text-kumo-subtle">{t("Aucun compte relié.", "No linked account.")}</p>
        ) : identities.linked.map((item) => (
          <Row key={item.id} title={item.label}>
            <Button size="sm" variant="ghost" disabled={busy} aria-label={t(`Délier ${item.label}`, `Unlink ${item.label}`)} onClick={() => { clear(); setUnlinking(item); }}>{t("Délier…", "Unlink…")}</Button>
          </Row>
        ))}
        {linkable && (
          <div className="flex flex-col gap-3 border-t border-kumo-hairline p-4">
            {!identities.password && (
              <>
                <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Confirmez votre identité, puis reliez un compte dans les 5 minutes.", "Confirm your identity, then link an account within 5 minutes.")}</p>
                {identities.reauthenticate.length > 0 && (
                  <div className="flex flex-wrap gap-2">
                    {identities.reauthenticate.map((provider) => <Button key={provider.name} size="sm" variant="secondary" disabled={busy} onClick={() => confirm(provider)}>{t(`Confirmer avec ${provider.label}`, `Confirm with ${provider.label}`)}</Button>)}
                  </div>
                )}
              </>
            )}
            <div className="flex flex-wrap gap-2">
              {identities.available.map((provider) => <Button key={provider.name} size="sm" variant="secondary" disabled={busy} onClick={() => choose(provider)}>{t(`Relier ${provider.label}`, `Link ${provider.label}`)}</Button>)}
              {identities.proxy && <Button size="sm" variant="secondary" disabled={busy} onClick={() => choose("proxy")}>{t("Relier mon identité du proxy", "Link my proxy identity")}</Button>}
            </div>
          </div>
        )}
      </Card>

      <FormDialog
        open={linking !== null}
        close={close}
        title={t("Relier un compte", "Link an account")}
        text={t("Saisissez votre mot de passe, et votre second facteur si vous en avez un.", "Enter your password, and your second factor if you use one.")}
        action={t("Continuer", "Continue")}
        busy={busy}
        submit={() => (linking === null ? false : submit(() => link(linking, proofBody(proof))))}
      >
        <ProofFields proof={proof} onChange={setProof} factor={account.two_factor_enabled} />
        {failure && <p role="alert" className="m-0 text-sm text-kumo-danger">{failure}</p>}
      </FormDialog>

      <ConfirmDialog
        open={unlinking !== null}
        close={() => setUnlinking(null)}
        title={t(`Délier ${unlinking?.label ?? ""} ?`, `Unlink ${unlinking?.label ?? ""}?`)}
        text={t("Vous ne pourrez plus vous connecter avec ce compte.", "You will no longer sign in with this account.")}
        action={t("Délier", "Unlink")}
        danger
        onConfirm={() => {
          if (!unlinking) return;
          void submit(async () => {
            await post("/api/v1/account/identities/unlink", { identity: unlinking.id });
            announce(t("Compte délié", "Account unlinked"));
            reload();
          });
        }}
      />
    </>
  );
}

/** A password is chosen or changed with a code by email, from the sign-in screen. */
function Password({ set }: { set: boolean }) {
  const { reload } = useSession();
  const [busy, run] = useAction();

  const leave = () =>
    run(async () => {
      await post("/api/v1/auth/sign-out");
      // Signed out first, so that the recovery screen is drawn by the sign-in screens.
      await reload();
      replace("/recover");
    });

  return (
    <Card title={t("Mot de passe", "Password")} bodyClassName="flex-row flex-wrap items-center justify-between gap-4 p-5">
      <p className="m-0 min-w-0 flex-1 basis-72 text-base text-pretty text-kumo-subtle">
        {set
          ? t("Pour le changer, déconnectez-vous puis demandez un code par e-mail. Toutes vos sessions seront fermées.", "To change it, sign out and ask for a code by email. All your sessions will be closed.")
          : t("Ce compte n’en a pas. Pour en définir un, déconnectez-vous puis demandez un code par e-mail.", "This account has none. To set one, sign out and ask for a code by email.")}
      </p>
      <Button variant="secondary" disabled={busy} onClick={() => void leave()}>{set ? t("Se déconnecter et le changer", "Sign out and change it") : t("Se déconnecter et en définir un", "Sign out and set one")}</Button>
    </Card>
  );
}

function Preferences() {
  const { account } = useSession();
  const [language, setLanguage] = useState<string>(account.locale);
  const [zone, setZone] = useState(account.time_zone);
  const [busy, run] = useAction();

  const save = async (event: FormEvent) => {
    event.preventDefault();
    // Both are read when the console opens: loading it again applies them everywhere.
    if (await run(() => post("/api/v1/account/preferences", { locale: language, time_zone: zone }))) window.location.reload();
  };

  return (
    <Card title={t("Langue et heure", "Language and time")} bodyClassName="p-5">
      <form className="flex flex-col gap-5" onSubmit={save}>
        <div className="grid items-start gap-5 sm:grid-cols-2">
          <Select label={t("Langue", "Language")} className="w-full" value={language} onValueChange={(value) => setLanguage(String(value))} items={{ fr: "Français", en: "English" }} />
          <TimeZoneField label={t("Fuseau horaire", "Time zone")} value={zone} onChange={setZone} />
        </div>
        <div className="flex justify-end"><Button type="submit" variant="primary" disabled={busy}>{t("Enregistrer", "Save")}</Button></div>
      </form>
    </Card>
  );
}

function AcceptInvitation() {
  const { account, reload } = useSession();
  const [email, setEmail] = useState(account.email);
  const [code, setCode] = useState("");
  const [busy, run] = useAction();

  const accept = async (event: FormEvent) => {
    event.preventDefault();
    if (!email.trim() || !code.trim()) return;
    if (await run(() => post("/api/v1/account/invitations/accept", { email: email.trim(), code: code.trim() }))) {
      announce(t("Invitation acceptée", "Invitation accepted"));
      setCode("");
      await reload();
    }
  };

  return (
    <Card title={t("Accepter une invitation", "Accept an invitation")} text={t("Saisissez le code reçu pour rejoindre une organisation avec ce compte.", "Enter the code you received to join an organisation with this account.")} bodyClassName="p-5">
      <form noValidate className="flex flex-col gap-4" onSubmit={accept}>
        <div className="grid items-start gap-4 sm:grid-cols-2">
          <Input type="email" label={t("Adresse invitée", "Invited address")} value={email} onChange={(event) => setEmail(event.target.value)} />
          <Input label={t("Code d’invitation", "Invitation code")} autoComplete="off" value={code} onChange={(event) => setCode(event.target.value)} />
        </div>
        <div className="flex justify-end"><Button type="submit" variant="secondary" disabled={busy || !code.trim()}>{t("Rejoindre", "Join")}</Button></div>
      </form>
    </Card>
  );
}
