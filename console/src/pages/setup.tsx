/** The first configuration of a new server: the steps of `/setup`, with its startup code and checks. */
import { Banner, Button, DropdownMenu, Input, Loader, cn } from "@cloudflare/kumo";
import { ArrowLeftIcon, CaretRightIcon, CheckIcon, HardDrivesIcon, StackIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent, type ReactNode } from "react";
import { ApiError, get, request } from "../api.ts";
import { useResource } from "../data.ts";
import { describe } from "../errors.ts";
import { locale, setLocale, t, type Locale } from "../i18n.ts";
import { Brand, CommandBlock, ConfirmDialog, DetailList, Expandable, IconFrame, SecretField, Signature, fieldError } from "../ui.tsx";
import { TimeZoneField } from "./organisation.tsx";

const PATH = "/api/v1/setup";

type Step = "code" | "role" | "collector" | "account" | "organisation" | "review";

interface Review {
  email: string;
  time_zone: string;
  organisation: string;
  public_url: string | null;
  /** The proxies given at startup, or null when the one in use was detected. */
  trusted_proxies: string | null;
  detected_proxy: string | null;
}

/** Where the server is. Another browser than the one that gave the code is told no more than the step. */
interface Progress {
  configured: false;
  csrf_token: string;
  resume: boolean;
  step: Step;
  locale: Locale;
  furthest_step?: Step;
  editing?: boolean;
  values?: { email?: string; time_zone?: string; organisation?: string; server_url?: string };
  has_password?: boolean;
  review?: Review | null;
}

type SetupState = Progress | { configured: true; destination: string };

type Field = "code" | "lang" | "role" | "server_url" | "pairing_code" | "email" | "password" | "time_zone" | "organisation" | "trusted_proxies";

/** One submitted step, with the field names of the `/setup` form. */
type Submission = { step: Step; intent?: "back" | "edit" | "restart"; edit_step?: Step } & Partial<Record<Field, string>>;

interface StepProps {
  state: Progress;
  busy: boolean;
  failure: unknown;
  send: (submission: Submission) => void;
}

const refusals = (): Record<string, string> => ({
  setup_code_invalid: t("Ce n’est pas le bon code. Copiez celui de la ligne la plus récente des journaux.", "That is not the code. Copy the one on the most recent line of the logs."),
  setup_rate_limited: t("Trop d’essais. Réessayez dans une minute au plus.", "Too many attempts. Try again within a minute."),
  setup_forbidden: t("Demande refusée. Ouvrez l’assistant en HTTPS, gardez la même adresse et réessayez.", "Request refused. Open setup over HTTPS, keep the same address and try again."),
  setup_other_browser: t("La configuration a été reprise dans un autre navigateur.", "Setup was resumed in another browser."),
  setup_unavailable: t("L’assistant est indisponible pour le moment. Consultez les journaux du conteneur.", "Setup is unavailable right now. Check the container logs."),
  setup_https_required: t("Ouvrez l’assistant en HTTPS.", "Open setup over HTTPS."),
  setup_finish_failed: t("Les réglages n’ont pas pu être appliqués. La session reste ouverte : consultez les journaux du conteneur et réessayez.", "The settings could not be applied. Your setup is still open: check the container logs and try again."),
  setup_collector_connection: t("Impossible de joindre le serveur en HTTPS. Vérifiez son adresse et son certificat.", "Could not reach the server over HTTPS. Check its address and certificate."),
  setup_collector_storage: t("Impossible d’enregistrer le collecteur. Vérifiez que le volume de données est accessible en écriture.", "Could not save the collector. Check that the data volume is writable."),
});

const fieldProblems = (): Record<string, string> => ({
  email: t("Saisissez une adresse e-mail complète.", "Enter a complete email address."),
  password: t("Saisissez un mot de passe d’au moins 12 caractères.", "Enter a password of at least 12 characters."),
  time_zone: t("Choisissez un fuseau horaire.", "Choose a time zone."),
  organisation: t("Saisissez un nom, 128 caractères au plus.", "Enter a name, 128 characters at most."),
  trusted_proxies: t("Saisissez des plages CIDR valides, séparées par des virgules.", "Enter valid CIDR ranges separated by commas."),
  server_url: t("Saisissez une adresse HTTPS sans chemin, paramètre ni fragment.", "Enter an HTTPS address without a path, query or fragment."),
  pairing_code: t("Le code d’appairage est manquant, expiré ou refusé. Créez-en un nouveau sur le serveur.", "The pairing code is missing, expired or refused. Create a new one on the server."),
});

const explain = (error: unknown): string => (error instanceof ApiError ? refusals()[error.code] : undefined) ?? describe(error);

const refusedWith = (error: unknown, code: string): boolean => error instanceof ApiError && error.code === code;

/** The refused fields this screen has words for. */
function problemsOf(failure: unknown): Record<string, string> {
  const problems: Record<string, string> = {};
  if (!(failure instanceof ApiError)) return problems;
  const known = fieldProblems();
  for (const { field } of failure.fields) {
    const problem = known[field];
    if (problem) problems[field] = problem;
  }
  return problems;
}

export function Setup({ done }: { done: () => void }) {
  const first = useResource<SetupState>(PATH);
  const [latest, setLatest] = useState<SetupState>();
  const [chosen, setChosen] = useState<Locale>(locale);
  const [failure, setFailure] = useState<unknown>();
  const [busy, setBusy] = useState(false);
  const [restarting, setRestarting] = useState(false);
  const state = latest ?? first.data;
  const progress = state && !state.configured ? state : undefined;
  // The language is chosen with the code, then kept by the server.
  if (progress) setLocale(progress.step === "code" ? chosen : progress.locale);
  const expired = refusedWith(failure, "setup_expired") || refusedWith(first.error, "setup_expired");

  const send = async (csrf: string, submission: Submission) => {
    setBusy(true);
    setFailure(undefined);
    try {
      const answer = await request<SetupState | undefined>("POST", PATH, submission, { csrf });
      if (answer?.configured && answer.destination === "/collector") {
        window.location.assign("/collector");
        return;
      }
      setLatest(answer ?? (await get<SetupState>(PATH)));
    } catch (error) {
      setFailure(error);
      // The screen is behind the server, which says where setup stands now.
      if (refusedWith(error, "setup_other_browser") || refusedWith(error, "setup_forbidden")) await get<SetupState>(PATH).then(setLatest, setFailure);
    } finally {
      setBusy(false);
    }
  };

  const leave = (destination: string) => {
    const target = new URL(destination, window.location.href);
    if (destination === "/collector") window.location.assign(destination);
    // The address kept for the server may not be the one in use: sign in there.
    else if (target.origin !== window.location.origin) window.location.assign(new URL("/console/", target));
    else done();
  };

  let screen: ReactNode;
  if (expired) screen = <Expired />;
  else if (state?.configured) screen = <Ready leave={() => leave(state.destination)} />;
  else if (progress) {
    const props: StepProps = { state: progress, busy, failure, send: (submission) => void send(progress.csrf_token, submission) };
    if (progress.step === "code") screen = <CodeStep key={String(progress.resume)} {...props} lang={chosen} />;
    else if (progress.step === "role") screen = <RoleStep {...props} />;
    else if (progress.step === "collector") screen = <CollectorStep {...props} />;
    else if (progress.step === "account") screen = <AccountStep {...props} />;
    else if (progress.step === "organisation") screen = <OrganisationStep {...props} />;
    else screen = <ReviewStep {...props} />;
  } else if (first.error) {
    screen = (
      <StepCard title={t("L’assistant ne répond pas", "Setup does not answer")} text={explain(first.error)}>
        <Button variant="primary" onClick={first.reload}>{t("Réessayer", "Try again")}</Button>
      </StepCard>
    );
  } else {
    screen = <div role="status" aria-label={t("Chargement", "Loading")} className="flex justify-center py-10"><Loader size={22} /></div>;
  }
  const underway = expired ? undefined : progress;

  return (
    <div className="flex min-h-full flex-col overflow-x-clip bg-kumo-canvas">
      <header className="relative z-1 flex h-[58px] shrink-0 items-center justify-between px-4 md:px-7">
        <span className="flex items-center gap-2.5 text-kumo-default">
          <Brand size={24} />
          <span className="font-heading text-[15px] font-semibold tracking-[-0.01em]">Status Page</span>
        </span>
        {underway?.step === "code" && !underway.resume && <Language value={chosen} onChange={setChosen} />}
      </header>
      <main className="relative mx-auto grid w-full max-w-[1440px] flex-1 content-start gap-x-14 px-4 pt-4 pb-10 lg:grid-cols-[1fr_540px_1fr] lg:px-7 lg:pt-[58px]">
        <Guides />
        <div className="relative pb-5 lg:pt-7 lg:pb-0 lg:text-right">
          <h1 className="m-0 text-base font-medium text-kumo-default">{underway?.step === "collector" ? t("Installer un collecteur", "Set up a collector") : t("Installer Status Page", "Set up Status Page")}</h1>
          <div className="mt-0.5 text-sm text-kumo-subtle">{t("Première configuration", "First configuration")}</div>
        </div>
        <div className="relative min-w-0 lg:pt-7">
          {screen}
          {underway && underway.step !== "code" && (
            <div className="mt-5 text-center">
              <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={() => setRestarting(true)}>{t("Recommencer depuis le début", "Start over")}</Button>
              <ConfirmDialog
                open={restarting}
                close={() => setRestarting(false)}
                title={t("Recommencer depuis le début ?", "Start over?")}
                text={t("Ce que vous avez saisi est effacé. Le code de démarrage reste accepté.", "What you entered is erased. The startup code stays accepted.")}
                action={t("Recommencer", "Start over")}
                onConfirm={() => void send(underway.csrf_token, { step: underway.step, intent: "restart" })}
              />
            </div>
          )}
        </div>
        <div className="relative max-lg:order-first max-lg:pb-3 lg:pt-7">{underway && !underway.resume && <Stepper state={underway} />}</div>
      </main>
      <footer className="relative z-1 shrink-0 px-4 pb-4 text-center text-sm text-kumo-subtle"><Signature /></footer>
    </div>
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

function Stepper({ state }: { state: Progress }) {
  const collector = state.step === "collector";
  const steps: Step[] = collector ? ["code", "role", "collector"] : ["code", "role", "account", "organisation", "review"];
  const titles: Record<Step, string> = {
    code: t("Code de démarrage", "Startup code"),
    role: t("Rôle", "Role"),
    collector: t("Serveur à rejoindre", "Server to join"),
    account: t("Compte", "Account"),
    organisation: t("Organisation", "Organisation"),
    review: t("Vérification", "Review"),
  };
  const current = steps.indexOf(state.step);
  const reached = Math.max(current, steps.indexOf(state.furthest_step ?? state.step));
  const chosen: Partial<Record<Step, string>> = { code: t("Accepté", "Accepted"), role: collector ? t("Collecteur", "Collector") : t("Serveur", "Server") };
  return (
    <>
      <p className="m-0 text-sm text-kumo-subtle lg:hidden">{t(`Étape ${current + 1} sur ${steps.length} : ${titles[state.step]}`, `Step ${current + 1} of ${steps.length}: ${titles[state.step]}`)}</p>
      <ol aria-label={t("Étapes de configuration", "Setup steps")} className="m-0 hidden list-none flex-col gap-3.5 p-0 text-sm lg:flex">
        {steps.map((step, index) => {
          const passed = index !== current && index < reached;
          return (
            <li key={step} aria-current={index === current ? "step" : undefined} className="flex gap-2.5">
              <span className="mt-[5px] flex size-2.5 shrink-0 items-center justify-center">
                {passed ? <CheckIcon size={12} weight="bold" className="text-kumo-subtle" /> : <span className={cn("size-1.5 rounded-full", index === current ? "bg-kumo-contrast" : "bg-kumo-fill")} />}
              </span>
              <span className="min-w-0">
                <span className={cn("block leading-5", index === current ? "font-medium text-kumo-default" : "text-kumo-subtle")}>{titles[step]}</span>
                {passed && chosen[step] && <span className="block text-kumo-default">{chosen[step]}</span>}
                {passed && <span className="sr-only">{t("Terminée", "Completed")}</span>}
              </span>
            </li>
          );
        })}
      </ol>
    </>
  );
}

/** Puts the keyboard and screen readers at the start of the new step. Defined once, so it runs on mount only. */
const focusOnMount = (heading: HTMLHeadingElement | null): void => {
  heading?.focus({ preventScroll: true });
};

function StepCard({ title, text, children }: { title: string; text?: string; children?: ReactNode }) {
  return (
    <section className="rounded-2xl bg-kumo-base p-5 ring ring-kumo-line sm:p-7">
      <h2 ref={focusOnMount} tabIndex={-1} className="m-0 text-lg leading-6 font-semibold text-kumo-default outline-none">{title}</h2>
      {text && <p className="mt-1 mb-0 text-base text-pretty text-kumo-subtle">{text}</p>}
      {children && <div className="mt-6">{children}</div>}
    </section>
  );
}

/** Why the step was refused, unless a field already says it. */
function Failure({ failure }: { failure: unknown }) {
  if (failure === undefined || Object.keys(problemsOf(failure)).length > 0 || refusedWith(failure, "setup_code_invalid")) return null;
  return <p role="alert" className="mt-4 mb-0 text-sm text-pretty text-kumo-danger">{explain(failure)}</p>;
}

/** The two ways on from a step: back where the server allows it, and its action. */
function Actions({ state, send, busy, action }: { state: Progress; send: StepProps["send"]; busy: boolean; action: string }) {
  return (
    <div className="mt-7 flex items-center justify-between gap-2">
      <Button type="button" variant="ghost" icon={ArrowLeftIcon} className="-ml-3" disabled={busy} onClick={() => send({ step: state.step, intent: "back" })}>
        {state.editing ? t("Annuler", "Cancel") : t("Retour", "Back")}
      </Button>
      <Button type="submit" variant="primary" loading={busy}>{state.editing ? t("Enregistrer la modification", "Save change") : action}</Button>
    </div>
  );
}

const submitting = (run: () => void) => (event: FormEvent) => {
  event.preventDefault();
  run();
};

function CodeStep({ state, busy, failure, send, lang }: StepProps & { lang: Locale }) {
  const [code, setCode] = useState("");
  const [tried, setTried] = useState(false);
  const problem = tried && !code.trim() ? t("Collez le code lu dans les journaux.", "Paste the code from the logs.") : refusedWith(failure, "setup_code_invalid") ? explain(failure) : undefined;
  return (
    <StepCard
      title={state.resume ? t("La configuration a commencé dans un autre navigateur", "Setup has already started in another browser") : t("Saisissez le code de démarrage", "Enter the startup code")}
      text={state.resume ? t("Saisissez le code de démarrage pour la reprendre ici.", "Enter the startup code to resume here.") : t("Il prouve que cette machine est à vous. Il est écrit dans les journaux du conteneur.", "It proves this machine is yours. It is written in the container logs.")}
    >
      <form
        noValidate
        onSubmit={submitting(() => {
          setTried(true);
          if (code.trim()) send({ step: "code", code: code.trim(), lang });
        })}
      >
        <div className="flex flex-col gap-5">
          <div>
            <div className="mb-1.5 text-base font-medium">{t("1. Lancez cette commande sur la machine", "1. Run this command on the machine")}</div>
            <CommandBlock text="docker logs status-page" />
            <p className="mt-2 mb-0 text-sm text-pretty text-kumo-subtle">{t("Ou ouvrez les journaux du conteneur dans Docker Desktop.", "Or open the container logs in Docker Desktop.")}</p>
          </div>
          <div>
            <div className="mb-1.5 text-base font-medium">{t("2. Trouvez la ligne", "2. Find the line")}</div>
            <p className="donnee m-0 rounded-lg bg-kumo-canvas px-3.5 py-3 break-words text-kumo-default ring ring-kumo-line">Code de démarrage : …</p>
          </div>
          <SecretField label={t("3. Collez le code", "3. Paste the code")} autoComplete="one-time-code" value={code} onValueChange={setCode} error={problem} />
        </div>
        <Failure failure={failure} />
        <div className="mt-7 flex justify-end">
          <Button type="submit" variant="primary" loading={busy}>{state.resume ? t("Reprendre ici", "Resume here") : t("Continuer", "Continue")}</Button>
        </div>
      </form>
    </StepCard>
  );
}

function RoleStep({ busy, failure, send }: StepProps) {
  const roles = [
    { role: "server", icon: <StackIcon size={18} />, title: t("Serveur", "Server"), text: t("L’administration et les pages de statut. Il fait aussi des vérifications. C’est le choix habituel pour une première installation.", "Administration and status pages. It also runs checks. The usual choice for a first installation.") },
    { role: "collector", icon: <HardDrivesIcon size={18} />, title: t("Collecteur", "Collector"), text: t("Une machine de plus pour un serveur déjà installé, qui vérifie depuis un autre réseau. Il vous faudra son adresse et un code d’appairage.", "One more machine for a server already installed, checking from another network. You will need its address and a pairing code.") },
  ];
  return (
    <StepCard title={t("Que doit faire cette machine ?", "What should this machine do?")}>
      <ul className="m-0 flex list-none flex-col gap-2.5 p-0">
        {roles.map((choice) => (
          <li key={choice.role}>
            <button
              type="button"
              disabled={busy}
              onClick={() => send({ step: "role", role: choice.role })}
              className="group flex w-full cursor-pointer items-center gap-3.5 rounded-xl border-0 bg-kumo-base px-3.5 py-3.5 text-left ring ring-kumo-line transition-colors hover:bg-kumo-tint focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none"
            >
              <IconFrame>{choice.icon}</IconFrame>
              <span className="min-w-0 flex-1">
                <span className="block text-base font-medium text-kumo-default">{choice.title}</span>
                <span className="mt-0.5 block text-sm text-pretty text-kumo-subtle">{choice.text}</span>
              </span>
              <CaretRightIcon size={14} className="shrink-0 text-kumo-subtle transition-transform group-hover:translate-x-0.5" />
            </button>
          </li>
        ))}
      </ul>
      <Failure failure={failure} />
    </StepCard>
  );
}

function CollectorStep({ state, busy, failure, send }: StepProps) {
  const [server, setServer] = useState(state.values?.server_url ?? "");
  const [pairing, setPairing] = useState("");
  const problems = problemsOf(failure);
  return (
    <StepCard title={t("Quel serveur rejoindre ?", "Which server should it join?")} text={t("Ces deux valeurs se trouvent dans l’administration du serveur.", "Both values are in the server’s administration.")}>
      <form noValidate onSubmit={submitting(() => send({ step: "collector", server_url: server.trim(), pairing_code: pairing.trim() }))}>
        <div className="flex flex-col gap-5">
          <Expandable title={t("Où les trouver", "Where to find them")} open={!state.values?.server_url}>
            <p className="m-0 text-base text-pretty">{t("Sur le serveur, ouvrez « Collecteurs », ajoutez un collecteur et créez son code d’appairage.", "On the server, open “Collectors”, add a collector and create its pairing code.")}</p>
          </Expandable>
          <Input type="url" label={t("Adresse HTTPS du serveur", "Server HTTPS address")} className="font-mono" placeholder="https://status.example.com" spellCheck={false} maxLength={1024} value={server} onChange={(event) => setServer(event.target.value)} {...fieldError(problems.server_url)} />
          <SecretField label={t("Code d’appairage", "Pairing code")} value={pairing} onValueChange={setPairing} error={problems.pairing_code} />
          <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Une fois relié, ce collecteur garde ce serveur. Pour en changer, il faudra repartir d’un volume vide.", "Once paired, this collector keeps this server. Changing it means starting from an empty volume.")}</p>
        </div>
        <Failure failure={failure} />
        <Actions state={state} send={send} busy={busy} action={t("Relier le collecteur", "Connect collector")} />
      </form>
    </StepCard>
  );
}

function AccountStep({ state, busy, failure, send }: StepProps) {
  const [email, setEmail] = useState(state.values?.email ?? "");
  const [password, setPassword] = useState("");
  const [zone, setZone] = useState(state.values?.time_zone ?? "UTC");
  const problems = problemsOf(failure);
  return (
    <StepCard title={t("Créez votre compte", "Create your account")} text={t("Il permet de se connecter et de gérer la plateforme. Vous inviterez les autres ensuite.", "Use it to sign in and manage the platform. You will invite others later.")}>
      <form noValidate onSubmit={submitting(() => send({ step: "account", email: email.trim(), password, time_zone: zone }))}>
        <div className="flex flex-col gap-5">
          <Input type="email" label={t("Votre adresse e-mail", "Your email address")} autoComplete="username" maxLength={254} value={email} onChange={(event) => setEmail(event.target.value)} {...fieldError(problems.email)} />
          <SecretField
            label={t("Mot de passe", "Password")}
            autoComplete="new-password"
            value={password}
            onValueChange={setPassword}
            error={problems.password}
            description={state.has_password ? t("Laissez vide pour conserver le mot de passe déjà saisi. Sinon, 12 caractères au moins.", "Leave blank to keep the password already entered. Otherwise, 12 characters at least.") : t("12 caractères au moins.", "At least 12 characters.")}
          />
          <div>
            <TimeZoneField label={t("Fuseau horaire", "Time zone")} value={zone} onChange={setZone} />
            {problems.time_zone && <p role="alert" className="mt-1.5 mb-0 text-sm text-kumo-danger">{problems.time_zone}</p>}
          </div>
        </div>
        <Failure failure={failure} />
        <Actions state={state} send={send} busy={busy} action={t("Continuer", "Continue")} />
      </form>
    </StepCard>
  );
}

function OrganisationStep({ state, busy, failure, send }: StepProps) {
  const [name, setName] = useState(state.values?.organisation ?? "");
  const problems = problemsOf(failure);
  return (
    <StepCard title={t("Nommez votre organisation", "Name your organisation")} text={t("Elle regroupe vos moniteurs, vos pages et votre équipe. Votre compte en sera propriétaire.", "It holds your monitors, pages and team. Your account will own it.")}>
      <form noValidate onSubmit={submitting(() => send({ step: "organisation", organisation: name }))}>
        <Input label={t("Nom de l’organisation", "Organisation name")} maxLength={128} value={name} onChange={(event) => setName(event.target.value)} {...fieldError(problems.organisation)} />
        <Failure failure={failure} />
        <Actions state={state} send={send} busy={busy} action={t("Continuer", "Continue")} />
      </form>
    </StepCard>
  );
}

function Summary({ title, edit, busy, children }: { title: string; edit?: () => void; busy?: boolean; children: ReactNode }) {
  return (
    <div className="border-t border-kumo-hairline py-4 first:border-t-0 first:pt-0">
      <div className="mb-2.5 flex items-center justify-between gap-3">
        <h3 className="m-0 text-base font-medium">{title}</h3>
        {edit && <Button type="button" variant="ghost" size="sm" disabled={busy ?? false} aria-label={t(`Modifier : ${title}`, `Edit: ${title}`)} onClick={edit}>{t("Modifier", "Edit")}</Button>}
      </div>
      {children}
    </div>
  );
}

function ReviewStep({ state, busy, failure, send }: StepProps) {
  const review = state.review;
  const [proxies, setProxies] = useState(review?.detected_proxy ?? "");
  const problems = problemsOf(failure);
  if (!review) return null;
  const detected = review.detected_proxy !== null;
  const edit = (step: Step) => () => send({ step: "review", intent: "edit", edit_step: step });
  return (
    <StepCard title={t("Tout est bon ?", "Is everything right?")} text={t("Rien n’est encore installé. Vous pouvez revenir sur chaque point.", "Nothing is installed yet. You can go back on each point.")}>
      <form noValidate onSubmit={submitting(() => send({ step: "review", ...(detected ? { trusted_proxies: proxies } : {}) }))}>
        <Summary title={t("Compte", "Account")} edit={edit("account")} busy={busy}>
          <DetailList
            rows={[
              { label: t("Adresse e-mail", "Email address"), value: review.email },
              { label: t("Mot de passe", "Password"), value: t("Saisi", "Entered") },
              { label: t("Fuseau horaire", "Time zone"), value: review.time_zone },
            ]}
          />
        </Summary>
        <Summary title={t("Organisation", "Organisation")} edit={edit("organisation")} busy={busy}>
          <DetailList rows={[{ label: t("Nom", "Name"), value: review.organisation }]} />
        </Summary>
        <Summary title={t("Adresse d’accès", "Access address")}>
          <DetailList
            rows={[
              { label: t("Adresse publique", "Public address"), value: <span className="donnee break-all">{review.public_url}</span> },
              ...(review.trusted_proxies === null ? [] : [{ label: t("Proxys de confiance", "Trusted proxies"), value: review.trusted_proxies || t("Aucun", "None") }]),
            ]}
          />
          {detected && (
            <div className="mt-4">
              <Input label={t("Proxys de confiance (facultatif)", "Trusted proxies (optional)")} className="font-mono" autoComplete="off" spellCheck={false} value={proxies} onChange={(event) => setProxies(event.target.value)} {...fieldError(problems.trusted_proxies)} />
              <p className="mt-1.5 mb-0 text-sm text-pretty text-kumo-subtle">{t("Votre connexion passe par ce proxy. Gardez-le s’il est à vous, sinon effacez le champ.", "Your connection goes through this proxy. Keep it if it is yours, otherwise clear the field.")}</p>
            </div>
          )}
        </Summary>
        <Failure failure={failure} />
        <Actions state={state} send={send} busy={busy} action={t("Terminer l’installation", "Finish setup")} />
      </form>
    </StepCard>
  );
}

function Ready({ leave }: { leave: () => void }) {
  return (
    <StepCard title={t("Status Page est prêt", "Status Page is ready")} text={t("Connectez-vous avec votre compte administrateur.", "Sign in with your administrator account.")}>
      <Button variant="primary" onClick={leave}>{t("Se connecter", "Sign in")}</Button>
    </StepCard>
  );
}

function Expired() {
  return (
    <StepCard title={t("Ce code a expiré", "This code has expired")}>
      <div className="flex flex-col gap-5">
        <Banner variant="error" icon={<WarningIcon size={18} weight="fill" />} title={t("La session de configuration est fermée", "The setup session is closed")} description={t("Redémarrez Status Page pour obtenir un nouveau code, puis relisez les journaux.", "Restart Status Page to get a new code, then read the logs again.")} />
        <CommandBlock text="docker restart status-page" />
        <Button variant="primary" className="w-fit" onClick={() => window.location.reload()}>{t("J’ai redémarré", "I have restarted")}</Button>
      </div>
    </StepCard>
  );
}
