/**
 * The screens of a visitor who is not signed in: password and second factor, identity providers and
 * the trusted proxy, codes by email, a forgotten password and invitations.
 */
import { Banner, Button, DropdownMenu, Input, Loader, cn } from "@cloudflare/kumo";
import { CheckCircleIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent, type ReactNode } from "react";
import { ApiError, get, request } from "../api.ts";
import { useResource } from "../data.ts";
import { describe } from "../errors.ts";
import { locale, setLocale, t, type Locale } from "../i18n.ts";
import { href, replace, useRoute } from "../route.ts";
import { Brand, fieldError, SecretField, Signature } from "../ui.tsx";

export interface Provider {
  name: string;
  label: string;
  /** Whether it can prove a recent sign-in, to confirm a sensitive action. */
  reauthenticates: boolean;
}

/** How this instance lets people in, with the token that the requests made signed out carry. */
interface Options {
  csrf_token: string;
  providers: Provider[];
  proxy: boolean;
  /** Whether every account may use a password; when not, only platform administrators may. */
  local: boolean;
  /** Whether anyone may create an account, on the page of the current administration. */
  sign_up: boolean;
}

interface Answer {
  next: "authenticated" | "second_factor";
}

const PRE_SESSION = "/api/v1/auth/pre-session";
const EMAIL = /^\S+@\S+$/;
/** The screens below that have an address of their own. */
const SCREENS = ["sign-in", "recover", "email-sign-in", "invitation"];
const TEXT_BUTTON = "w-fit cursor-pointer rounded border-0 bg-transparent p-0 text-sm text-kumo-link hover:underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none";

/** The server's rule for passwords. */
const longEnough = (password: string): boolean => [...password].length >= 12;
const passwordRule = (): string => t("12 caractères au moins.", "At least 12 characters.");

/** A request made signed out. The server renews the pre-session between steps, so its token is read each time. */
async function anonymous<T = void>(path: string, body?: unknown): Promise<T> {
  const { csrf_token: csrf } = await get<Options>(PRE_SESSION);
  return request<T>("POST", path, body, { csrf });
}

/** What identity providers, the proxy and account linking refuse. */
const refusals = (): Record<string, string> => ({
  provider_unknown: t("Ce mode de connexion n’est pas disponible.", "This sign-in method is not available."),
  external_expired: t("Cette connexion a expiré ou a été commencée dans un autre navigateur. Recommencez.", "This sign-in has expired or was started in another browser. Start again."),
  external_unreachable: t("Le fournisseur d’identité est injoignable. Réessayez plus tard.", "The identity provider cannot be reached. Try again later."),
  external_denied: t("Le fournisseur d’identité ne vous a pas connecté.", "The identity provider did not sign you in."),
  external_invalid: t("La réponse du fournisseur d’identité n’a pas pu être vérifiée.", "The identity provider’s answer could not be verified."),
  external_unknown: t("Aucun compte n’utilise cette identité. Demandez une invitation à un administrateur.", "No account uses this identity. Ask an administrator for an invitation."),
  external_invitation: t("Cette invitation n’est pas valide, ou le fournisseur d’identité n’a pas confirmé l’adresse invitée.", "This invitation is not valid, or the identity provider did not confirm the invited address."),
  external_existing: t("Un compte utilise déjà cette adresse. Connectez-vous à ce compte, puis reliez le fournisseur depuis « Mon compte ».", "An account already uses this address. Sign in to it, then link the provider from “My account”."),
  proxy_missing: t("Votre proxy ne vous a pas identifié.", "Your proxy did not identify you."),
  not_reauthenticated: t("Le fournisseur d’identité n’a pas confirmé de connexion récente.", "The identity provider did not confirm a recent sign-in."),
  link_already: t("Cette identité est déjà reliée à votre compte.", "This identity is already linked to your account."),
  link_taken: t("Cette identité est reliée à un autre compte, ou votre compte en a déjà une chez ce fournisseur.", "This identity is linked to another account, or your account already has one from this provider."),
  link_not_fresh: t("Saisissez votre mot de passe, ou confirmez votre identité, avant de relier un compte.", "Enter your password, or confirm your identity, before linking an account."),
  unlink_last: t("Votre compte n’a pas de mot de passe : gardez au moins un compte relié pour vous connecter.", "Your account has no password: keep at least one linked account to sign in."),
});

/** The text of a code that came with an address, which anyone may have written. */
export const refusalNamed = (code: string): string | undefined => {
  const known = refusals();
  return Object.hasOwn(known, code) ? known[code] : undefined;
};

const refusal = (error: unknown): string => {
  if (!(error instanceof ApiError)) return describe(error);
  // A delay set on an address or an account answers like a wrong password.
  if (error.status === 429) return t("Trop de tentatives. Patientez avant de réessayer.", "Too many attempts. Wait before trying again.");
  return refusalNamed(error.code) ?? describe(error);
};

/** One request at a time, and why the last one failed, shown where it was asked. */
export function useSubmit() {
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string>();
  const submit = async (work: () => Promise<unknown>): Promise<boolean> => {
    setBusy(true);
    setFailure(undefined);
    try {
      await work();
      return true;
    } catch (error) {
      setFailure(refusal(error));
      return false;
    } finally {
      setBusy(false);
    }
  };
  return { busy, failure, submit, clear: () => setFailure(undefined) };
}

/** Leaves for the identity provider. The server has bound the round trip to this browser. */
async function goToProvider(path: string, body?: unknown) {
  const { url } = await anonymous<{ url: string }>(path, body);
  window.location.assign(url);
}

export function SignIn({ done }: { done: () => void }) {
  const { segments, params } = useRoute();
  const screen = segments[0] ?? "";
  const options = useResource<Options>(PRE_SESSION);
  const [email, setEmail] = useState("");
  const [factor, setFactor] = useState(false);
  const [language, setLanguage] = useState<Locale>(locale);
  const notice = params.get("notice");
  // The link of an email leads straight to its code.
  const received = params.get("step") === "code";

  const enter = () => {
    // The sign-in screens are no part of the console: their address is left behind.
    if (SCREENS.includes(screen)) replace("/");
    done();
  };
  const signedIn = (answer: Answer) => (answer.next === "second_factor" ? setFactor(true) : enter());

  let card: ReactNode;
  if (factor) card = <SecondFactor enter={enter} />;
  else if (options.data) {
    if (screen === "recover") card = <ByCode key="recover" reset received={received} email={email} setEmail={setEmail} signedIn={signedIn} />;
    else if (screen === "email-sign-in") card = <ByCode key="email" received={received} email={email} setEmail={setEmail} signedIn={signedIn} />;
    else if (screen === "invitation") card = <Invitation options={options.data} email={email} setEmail={setEmail} enter={enter} />;
    else card = <Password options={options.data} email={email} setEmail={setEmail} signedIn={signedIn} />;
  } else if (options.error) {
    card = (
      <Step title={t("Connexion", "Sign in")} failure={refusal(options.error)}>
        <Button variant="primary" className="w-full justify-center" onClick={options.reload}>{t("Réessayer", "Try again")}</Button>
      </Step>
    );
  } else card = <div role="status" aria-label={t("Chargement", "Loading")} className="flex justify-center py-10"><Loader size={22} /></div>;

  return (
    <div className="flex min-h-full flex-col overflow-x-clip bg-kumo-canvas">
      <header className="relative z-1 flex h-[58px] shrink-0 items-center justify-between px-4 md:px-7">
        <span className="flex items-center gap-2.5 text-kumo-default">
          <Brand size={24} />
          <span className="font-heading text-[15px] font-semibold tracking-[-0.01em]">TWT Status</span>
        </span>
        <Language value={language} onChange={(next) => { setLocale(next); setLanguage(next); }} />
      </header>
      <main className="relative mx-auto grid w-full max-w-[1440px] flex-1 content-start gap-x-14 px-4 pt-4 pb-10 lg:grid-cols-[1fr_540px_1fr] lg:px-7 lg:pt-[58px]">
        <Guides />
        <div className="relative pb-5 lg:pt-7 lg:pb-0 lg:text-right">
          <h1 className="m-0 text-base font-medium text-kumo-default">Administration</h1>
          <div className="mt-0.5 text-sm break-all text-kumo-subtle">{window.location.host}</div>
        </div>
        <div className="relative min-w-0 lg:pt-7">
          {notice && !factor && <Returned code={notice} />}
          {card}
          <div className="mt-5 px-2 text-center text-sm text-pretty text-kumo-subtle">
            {factor ? (
              <button type="button" className={TEXT_BUTTON} onClick={() => { setFactor(false); replace("/sign-in"); }}>{t("Revenir à la connexion", "Back to sign-in")}</button>
            ) : screen !== "sign-in" && SCREENS.includes(screen) ? (
              <a className="text-kumo-link" href={href("/sign-in")}>{t("Revenir à la connexion", "Back to sign-in")}</a>
            ) : (
              <>
                {t("Vous avez reçu une invitation ?", "Have you been invited?")} <a className="text-kumo-link" href={href("/invitation")}>{t("Saisir le code", "Enter the code")}</a>
                {options.data?.sign_up && <div className="mt-1.5">{t("Pas encore de compte ?", "No account yet?")} <a className="text-kumo-link" href="/app/sign-up">{t("Créer un compte", "Create an account")}</a></div>}
              </>
            )}
          </div>
        </div>
      </main>
      <footer className="relative z-1 shrink-0 px-4 pb-4 text-center text-sm text-kumo-subtle"><Signature /></footer>
    </div>
  );
}

/** What brought the visitor back here: a step just finished, or a provider that did not sign them in. */
function Returned({ code }: { code: string }) {
  const finished =
    code === "password_changed" ? t("Votre mot de passe est changé. Connectez-vous avec le nouveau.", "Your password is changed. Sign in with the new one.")
      : code === "account_created" ? t("Votre compte est créé. Connectez-vous.", "Your account is created. Sign in.")
        : undefined;
  if (finished) return <div role="status" className="mb-4"><Banner size="sm" icon={<CheckCircleIcon size={16} weight="fill" />} description={finished} /></div>;
  const refused = refusalNamed(code);
  return refused ? <div role="alert" className="mb-4"><Banner variant="error" size="sm" icon={<WarningIcon size={16} weight="fill" />} description={refused} /></div> : null;
}

function Step({ title, text, failure, children }: { title: string; text?: ReactNode; failure?: string | undefined; children: ReactNode }) {
  return (
    <section className="rounded-2xl bg-kumo-base p-5 ring ring-kumo-line sm:p-7">
      <h2 className="m-0 text-lg leading-6 font-semibold text-kumo-default">{title}</h2>
      {text && <p className="mt-1 mb-0 text-base text-pretty text-kumo-subtle">{text}</p>}
      <div className="mt-6 flex flex-col gap-5">
        {failure && <div role="alert"><Banner variant="error" size="sm" icon={<WarningIcon size={16} weight="fill" />} description={failure} /></div>}
        {children}
      </div>
    </section>
  );
}

function Submit({ busy, children }: { busy: boolean; children: string }) {
  return <Button type="submit" variant="primary" className="w-full justify-center" loading={busy}>{children}</Button>;
}

interface Typed {
  email: string;
  setEmail: (email: string) => void;
}

function Password({ options, email, setEmail, signedIn }: Typed & { options: Options; signedIn: (answer: Answer) => void }) {
  const [password, setPassword] = useState("");
  const [administrator, setAdministrator] = useState(false);
  const { busy, failure, submit } = useSubmit();
  const external = options.providers.length > 0 || options.proxy;
  const passwords = options.local || administrator;

  const send = (event: FormEvent) => {
    event.preventDefault();
    void submit(async () => signedIn(await anonymous<Answer>("/api/v1/auth/sign-in", { email: email.trim(), password })));
  };

  return (
    <Step title={t("Connexion", "Sign in")} failure={failure}>
      {options.providers.map((provider, index) => (
        <Button
          key={provider.name}
          variant={!options.local && index === 0 ? "primary" : "secondary"}
          className="w-full justify-center"
          disabled={busy}
          onClick={() => void submit(() => goToProvider(`/api/v1/auth/sign-in/oidc/${provider.name}`))}
        >
          {t(`Se connecter avec ${provider.label}`, `Sign in with ${provider.label}`)}
        </Button>
      ))}
      {options.proxy && (
        <Button
          variant={!options.local && options.providers.length === 0 ? "primary" : "secondary"}
          className="w-full justify-center"
          disabled={busy}
          onClick={() => void submit(async () => signedIn(await anonymous<Answer>("/app/sign-in/proxy")))}
        >
          {t("Continuer avec mon identité du proxy", "Continue with my proxy identity")}
        </Button>
      )}
      {external && passwords && <div className="flex items-center gap-3 text-sm text-kumo-subtle before:h-px before:flex-1 before:bg-kumo-line after:h-px after:flex-1 after:bg-kumo-line">{t("ou", "or")}</div>}
      {passwords ? (
        <form noValidate className="flex flex-col gap-5" onSubmit={send}>
          <Input type="email" autoFocus label={t("Adresse e-mail", "Email address")} autoComplete="username" value={email} onChange={(event) => setEmail(event.target.value)} />
          <SecretField label={t("Mot de passe", "Password")} autoComplete="current-password" value={password} onValueChange={setPassword} />
          <Submit busy={busy}>{t("Se connecter", "Sign in")}</Submit>
          <div className="flex flex-wrap justify-between gap-x-4 gap-y-2 text-sm">
            <a className="text-kumo-link" href={href("/recover")}>{t("Mot de passe oublié", "Forgotten password")}</a>
            <a className="text-kumo-link" href={href("/email-sign-in")}>{t("Recevoir un code par e-mail", "Get a code by email")}</a>
          </div>
        </form>
      ) : (
        <button type="button" className={TEXT_BUTTON} onClick={() => setAdministrator(true)}>{t("Connexion par mot de passe (administrateurs)", "Sign in with a password (administrators)")}</button>
      )}
    </Step>
  );
}

function SecondFactor({ enter }: { enter: () => void }) {
  const [code, setCode] = useState("");
  const [recovery, setRecovery] = useState(false);
  const { busy, failure, submit } = useSubmit();

  const send = (event: FormEvent) => {
    event.preventDefault();
    void submit(async () => {
      await anonymous("/api/v1/auth/second-factor", recovery ? { recovery_code: code.trim() } : { totp: code.trim() });
      enter();
    });
  };

  return (
    <Step
      title={recovery ? t("Code de secours", "Recovery code") : t("Code de votre téléphone", "Code from your phone")}
      text={recovery
        ? t("Un des codes gardés quand vous avez activé la vérification en deux étapes. Il ne servira qu’une fois.", "One of the codes you saved when you turned two-step verification on. It works once.")
        : t("Ouvrez votre application d’authentification et recopiez le code de TWT Status.", "Open your authenticator application and copy the TWT Status code.")}
      failure={failure}
    >
      <form noValidate className="flex flex-col gap-5" onSubmit={send}>
        <Input key={String(recovery)} autoFocus className="font-mono" label={recovery ? t("Code de secours", "Recovery code") : t("Code à 6 chiffres", "6-digit code")} value={code} onChange={(event) => setCode(event.target.value)} inputMode={recovery ? "text" : "numeric"} autoComplete="one-time-code" />
        <Submit busy={busy}>{t("Vérifier", "Verify")}</Submit>
        <button type="button" className={TEXT_BUTTON} onClick={() => { setRecovery(!recovery); setCode(""); }}>
          {recovery ? t("Utiliser l’application", "Use the application") : t("Je n’ai pas mon téléphone", "I do not have my phone")}
        </button>
      </form>
    </Step>
  );
}

/** A code sent by email, to get in once or to choose a new password. */
function ByCode({ reset, received, email, setEmail, signedIn }: Typed & { reset?: boolean; received: boolean; signedIn: (answer: Answer) => void }) {
  const [step, setStep] = useState<"ask" | "sent" | "typed">(received ? "typed" : "ask");
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  const [tried, setTried] = useState(false);
  const { busy, failure, submit } = useSubmit();
  const asking = step === "ask";
  const move = (next: typeof step) => {
    setStep(next);
    setTried(false);
  };

  const send = (event: FormEvent) => {
    event.preventDefault();
    setTried(true);
    if (asking) {
      if (!EMAIL.test(email.trim())) return;
      // The server answers the same whether or not the address has an account.
      void submit(async () => {
        await anonymous(reset ? "/api/v1/auth/recover" : "/api/v1/auth/email-sign-in", { email: email.trim() });
        move("sent");
      });
      return;
    }
    if (!code.trim() || (reset && !longEnough(password))) return;
    void submit(async () => {
      if (!reset) return signedIn(await anonymous<Answer>("/api/v1/auth/email-sign-in/confirm", { code: code.trim() }));
      await anonymous("/api/v1/auth/recover/confirm", { code: code.trim(), password });
      replace("/sign-in?notice=password_changed");
    });
  };

  return (
    <Step
      title={!asking ? t("Saisissez le code", "Enter the code") : reset ? t("Mot de passe oublié", "Forgotten password") : t("Recevoir un code par e-mail", "Get a code by email")}
      text={step === "sent"
        ? t(`Si un compte correspond à ${email.trim()}, un code vient d’y être envoyé. Il est valable 15 minutes.`, `If an account matches ${email.trim()}, a code was just sent to it. It lasts 15 minutes.`)
        : step === "typed"
          ? t("Le code reçu par e-mail est valable 15 minutes.", "The code received by email lasts 15 minutes.")
          : reset ? t("Un code par e-mail vous permettra d’en choisir un nouveau.", "A code by email lets you choose a new one.") : t("Pour entrer sans mot de passe, cette fois.", "To sign in without a password, this time.")}
      failure={failure}
    >
      <form noValidate className="flex flex-col gap-5" onSubmit={send}>
        {asking ? (
          <Input key="email" type="email" autoFocus label={t("Adresse e-mail", "Email address")} autoComplete="username" value={email} onChange={(event) => setEmail(event.target.value)} {...fieldError(tried && !EMAIL.test(email.trim()) && t("Saisissez votre adresse e-mail complète.", "Enter your full email address."))} />
        ) : (
          <>
            <Input key="code" autoFocus className="font-mono" label={t("Code reçu par e-mail", "Code received by email")} autoComplete="one-time-code" value={code} onChange={(event) => setCode(event.target.value)} {...fieldError(tried && !code.trim() && t("Collez le code de l’e-mail.", "Paste the code from the email."))} />
            {reset && <SecretField label={t("Nouveau mot de passe", "New password")} autoComplete="new-password" value={password} onValueChange={setPassword} {...(tried && !longEnough(password) ? { error: passwordRule() } : { description: passwordRule() })} />}
          </>
        )}
        <Submit busy={busy}>{asking ? t("Envoyer le code", "Send the code") : reset ? t("Changer le mot de passe", "Change the password") : t("Se connecter", "Sign in")}</Submit>
        <button type="button" className={TEXT_BUTTON} onClick={() => { setCode(""); move(asking ? "typed" : "ask"); }}>
          {asking ? t("J’ai déjà un code", "I already have a code") : t("Je n’ai rien reçu", "I received nothing")}
        </button>
      </form>
    </Step>
  );
}

/** A new account from an invitation. Someone who has an account accepts it once signed in. */
function Invitation({ options, email, setEmail, enter }: Typed & { options: Options; enter: () => void }) {
  const [code, setCode] = useState("");
  const [password, setPassword] = useState("");
  // A provider or the proxy takes the address and the code, and no password.
  const [tried, setTried] = useState<"password" | "external">();
  const { busy, failure, submit } = useSubmit();
  const invited = { email: email.trim(), code: code.trim() };
  const complete = EMAIL.test(invited.email) && invited.code !== "";

  const create = (event: FormEvent) => {
    event.preventDefault();
    if (!options.local) return;
    setTried("password");
    if (!complete || !longEnough(password)) return;
    void submit(async () => {
      await anonymous("/api/v1/auth/invitations/accept", { ...invited, password });
      replace("/sign-in?notice=account_created");
    });
  };
  const through = (work: () => Promise<unknown>) => {
    setTried("external");
    if (complete) void submit(work);
  };

  return (
    <Step
      title={t("Accepter une invitation", "Accept an invitation")}
      text={t("L’e-mail d’invitation contient un code, valable 7 jours. Vous avez déjà un compte ? Connectez-vous d’abord avec l’adresse invitée, puis saisissez le code dans « Mon compte ».", "The invitation email holds a code, valid for 7 days. Already have an account? Sign in with the invited address first, then enter the code in “My account”.")}
      failure={failure}
    >
      <form noValidate className="flex flex-col gap-5" onSubmit={create}>
        <Input type="email" autoFocus label={t("Adresse invitée", "Invited address")} autoComplete="username" value={email} onChange={(event) => setEmail(event.target.value)} {...fieldError(tried !== undefined && !EMAIL.test(invited.email) && t("L’adresse qui a reçu l’invitation.", "The address that received the invitation."))} />
        <Input className="font-mono" label={t("Code d’invitation", "Invitation code")} autoComplete="off" value={code} onChange={(event) => setCode(event.target.value)} {...fieldError(tried !== undefined && !invited.code && t("Collez le code de l’e-mail.", "Paste the code from the email."))} />
        {options.local && (
          <>
            <SecretField label={t("Choisissez un mot de passe", "Choose a password")} autoComplete="new-password" value={password} onValueChange={setPassword} {...(tried === "password" && !longEnough(password) ? { error: passwordRule() } : { description: passwordRule() })} />
            <Submit busy={busy}>{t("Créer mon compte", "Create my account")}</Submit>
          </>
        )}
        {options.providers.map((provider) => (
          <Button key={provider.name} type="button" variant="secondary" className="w-full justify-center" disabled={busy} onClick={() => through(() => goToProvider(`/api/v1/auth/invitations/accept/oidc/${provider.name}`, invited))}>
            {t(`Accepter avec ${provider.label}`, `Accept with ${provider.label}`)}
          </Button>
        ))}
        {options.proxy && (
          <Button type="button" variant="secondary" className="w-full justify-center" disabled={busy} onClick={() => through(async () => { await anonymous("/app/invitations/accept/proxy", invited); enter(); })}>
            {t("Accepter avec mon identité du proxy", "Accept with my proxy identity")}
          </Button>
        )}
      </form>
    </Step>
  );
}

function Language({ value, onChange }: { value: Locale; onChange: (value: Locale) => void }) {
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" aria-label={t("Langue", "Language")}>{value === "fr" ? "Français" : "English"}</Button>} />
      <DropdownMenu.Content align="end" className="min-w-36">
        <DropdownMenu.CheckboxItem checked={value === "fr"} onCheckedChange={() => onChange("fr")}>Français</DropdownMenu.CheckboxItem>
        <DropdownMenu.CheckboxItem checked={value === "en"} onCheckedChange={() => onChange("en")}>English</DropdownMenu.CheckboxItem>
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

/** Dashed guides behind the three columns. */
function Guides() {
  const square = "absolute size-2 rounded-[2px] bg-kumo-canvas ring ring-kumo-line";
  return (
    <div aria-hidden="true" className="pointer-events-none absolute inset-0 max-lg:hidden">
      <div className="absolute top-[58px] left-1/2 h-px w-screen -translate-x-1/2 border-t border-dashed border-kumo-line" />
      <div className="absolute top-[-58px] left-[calc(50%-298px)] h-[max(100%,100dvh)] border-l border-dashed border-kumo-line" />
      <div className="absolute top-[-58px] left-[calc(50%+298px)] h-[max(100%,100dvh)] border-l border-dashed border-kumo-line" />
      <span className={cn(square, "top-[54px] left-[calc(50%-302px)]")} />
      <span className={cn(square, "top-[54px] left-[calc(50%+294px)]")} />
    </div>
  );
}
