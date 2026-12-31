import { Button, KumoLocaleProvider, Toasty, TooltipProvider } from "@cloudflare/kumo";
import { CloudSlashIcon } from "@phosphor-icons/react";
import { useEffect, useState } from "react";
import { ApiError, get, onSignedOut, setOrganisation } from "./api.ts";
import { describe } from "./errors.ts";
import { locale, t } from "./i18n.ts";
import { IdentityDialog } from "./identity.tsx";
import { NewRole, RoleDetail, Members, Roles, Tokens } from "./pages/access.tsx";
import { AccountPage } from "./pages/account.tsx";
import { COLLECTOR_PATH, CollectorStatus } from "./pages/collector-status.tsx";
import { CollectorDetail, Collectors, NewCollector } from "./pages/collectors.tsx";
import { Home } from "./pages/home.tsx";
import { IncidentDetail, Incidents, NewIncident, TemplateForm, Templates } from "./pages/incidents.tsx";
import { MaintenanceForm, Maintenances } from "./pages/maintenances.tsx";
import { MonitorForm } from "./pages/monitor-form.tsx";
import { MonitorDetail, Monitors } from "./pages/monitors.tsx";
import { ChannelForm, Notifications } from "./pages/notifications.tsx";
import { AuditLog, NewOrganisation, Organisations, Settings } from "./pages/organisation.tsx";
import { PlatformGroupDetail, PlatformGroups } from "./pages/platform-groups.tsx";
import { PlatformOrganisationDetail, PlatformOrganisations } from "./pages/platform-organisations.tsx";
import { ServerSettings } from "./pages/platform-settings.tsx";
import { PlatformUsers } from "./pages/platform.tsx";
import { Setup } from "./pages/setup.tsx";
import { SignIn } from "./pages/sign-in.tsx";
import { NewStatusPage, StatusPageDetail, StatusPages } from "./pages/status-pages.tsx";
import { Updates } from "./pages/updates.tsx";
import { useRoute } from "./route.ts";
import { loadSession, pickOrganisation, rememberOrganisation, SessionContext, type Account, type Me, type Session } from "./session.ts";
import { Shell } from "./shell.tsx";
import { useTheme } from "./theme.ts";
import { toasts } from "./toast.ts";
import { EmptyState, Loading, NotFound, Page } from "./ui.tsx";

type State =
  | { step: "loading" }
  | { step: "signed-out" }
  | { step: "failed"; error: unknown }
  // A server not configured yet answers nothing but its setup.
  | { step: "setup" }
  // A collector has no accounts: it only tells about itself.
  | { step: "collector" }
  | { step: "ready"; me: Me; account: Account; slug: string | null };

function Screen() {
  const { segments, params, malformed } = useRoute();
  if (malformed) return <NotFound />;
  const [a, b, c, d] = segments;
  const id = Number(b);
  if (!a) return <Home />;
  if (a === "monitors") {
    if (!b) return <Monitors />;
    if (b === "new") return <MonitorForm key="new" />;
    if (c === "edit" || c === "clone") return <MonitorForm key={`${c}-${b}`} id={id} clone={c === "clone"} />;
    return <MonitorDetail key={b} id={id} />;
  }
  if (a === "pages") return !b ? <StatusPages /> : b === "new" ? <NewStatusPage /> : <StatusPageDetail key={b} id={id} />;
  if (a === "incidents") {
    if (!b) return <Incidents />;
    if (b === "new") return <NewIncident />;
    if (b === "templates") return !c ? <Templates /> : <TemplateForm key={c} {...(c === "new" ? {} : { id: Number(c) })} />;
    return <IncidentDetail key={b} id={id} />;
  }
  if (a === "maintenances") return !b ? <Maintenances /> : <MaintenanceForm key={b} {...(b === "new" ? {} : { id })} />;
  if (a === "notifications") return !b ? <Notifications /> : <ChannelForm key={b} {...(b === "new" ? {} : { id })} />;
  if (a === "collectors") return !b ? <Collectors /> : b === "new" ? <NewCollector /> : <CollectorDetail key={b} id={id} />;
  if (a === "members") {
    if (b !== "roles") return <Members />;
    if (!c) return <Roles />;
    return c === "new" ? <NewRole key={params.get("from") ?? ""} from={params.get("from")} /> : <RoleDetail key={c} role={c} />;
  }
  if (a === "tokens") return <Tokens />;
  if (a === "audit") return <AuditLog />;
  if (a === "settings") return <Settings />;
  if (a === "organisations") return b ? <NewOrganisation /> : <Organisations />;
  // An invitation is accepted on the account screen once signed in.
  if (a === "account" || a === "invitation") return <AccountPage />;
  if (a === "sign-in" || a === "recover" || a === "email-sign-in") return <Home />;
  if (a === "platform") {
    if (b === "users") {
      if (c !== "groups") return <PlatformUsers />;
      return /^\d+$/.test(d ?? "") ? <PlatformGroupDetail key={d} id={Number(d)} /> : <PlatformGroups />;
    }
    if (b === "organisations") return /^\d+$/.test(c ?? "") ? <PlatformOrganisationDetail key={c} id={Number(c)} /> : <PlatformOrganisations />;
    if (b === "collectors") return !c ? <Collectors shared /> : c === "new" ? <NewCollector shared /> : <CollectorDetail key={c} id={Number(c)} shared />;
    if (b === "settings") return <ServerSettings />;
    if (b === "updates") return <Updates />;
  }
  return <NotFound key={d} />;
}

export function App() {
  useTheme();
  const [state, setState] = useState<State>({ step: "loading" });
  const [turn, setTurn] = useState(0);

  const open = async () => {
    try {
      const { me, account } = await loadSession();
      const slug = pickOrganisation(me)?.slug ?? null;
      setOrganisation(slug);
      setState((old) => ({ step: "ready", me, account, slug: old.step === "ready" && me.organisations.some((o) => o.slug === old.slug) ? old.slug : slug }));
    } catch (error) {
      if (error instanceof ApiError && error.code === "setup_required") return setState({ step: "setup" });
      if (error instanceof ApiError && error.status === 404 && (await get(COLLECTOR_PATH).then(() => true, () => false))) return setState({ step: "collector" });
      setState(error instanceof ApiError && error.status === 401 ? { step: "signed-out" } : { step: "failed", error });
    }
  };

  // Reads the session from the server when the console opens, and after sign-in.
  useEffect(() => {
    onSignedOut(() => setState({ step: "signed-out" }));
    void open();
    // `open` only reaches stable setters.
  }, [turn]);

  if (state.step === "loading") return <Page><Loading /></Page>;
  if (state.step === "signed-out") return <SignIn done={() => { setState({ step: "loading" }); setTurn((value) => value + 1); }} />;
  if (state.step === "setup") return <Setup done={() => { setState({ step: "loading" }); setTurn((value) => value + 1); }} />;
  if (state.step === "collector") return <CollectorStatus />;
  if (state.step === "failed")
    return (
      <Page narrow>
        <EmptyState icon={<CloudSlashIcon size={40} className="text-kumo-subtle" />} title={t("Impossible d’ouvrir la console", "Cannot open the console")} text={describe(state.error)}>
          <Button variant="primary" onClick={() => { setState({ step: "loading" }); setTurn((value) => value + 1); }}>{t("Réessayer", "Try again")}</Button>
        </EmptyState>
      </Page>
    );

  const organisation = state.me.organisations.find((o) => o.slug === state.slug) ?? null;
  // Set while drawing, so that the screens below read with the organisation they show.
  setOrganisation(organisation?.slug ?? null);
  const session: Session = {
    me: state.me,
    account: state.account,
    organisation,
    choose: (slug) => {
      rememberOrganisation(slug);
      setOrganisation(slug);
      // Also called right after a reload: what was drawn before it must not come back.
      setState((old) => (old.step === "ready" ? { ...old, slug } : old));
    },
    reload: open,
  };
  const translations =
    locale() === "fr"
      ? { layerDialog: { close: "Fermer", cancel: "Annuler" }, breadcrumbs: { label: "Fil d’Ariane", copy: "Copier", copyTooltip: "Copier" }, label: { optional: "facultatif", tooltip: "Aide" } }
      : {};
  return (
    <KumoLocaleProvider translations={translations}>
      <TooltipProvider>
        <Toasty toastManager={toasts}>
          <SessionContext.Provider value={session}>
            <Shell>
              <div key={organisation?.slug ?? ""} className="contents">
                <Screen />
              </div>
            </Shell>
            <IdentityDialog />
          </SessionContext.Provider>
        </Toasty>
      </TooltipProvider>
    </KumoLocaleProvider>
  );
}
