/** The frame of every screen: menu, top bar, footer. */
import { Breadcrumbs, Button, DropdownMenu, Sidebar, useSidebar } from "@cloudflare/kumo";
import {
  ArrowSquareOutIcon, BookOpenIcon, BuildingsIcon, CaretUpDownIcon, KeyboardIcon, LifebuoyIcon, ListIcon, MagnifyingGlassIcon, MonitorIcon, MoonIcon, PlusIcon, RocketLaunchIcon, SignOutIcon, SunIcon, UserCircleIcon, UserIcon,
} from "@phosphor-icons/react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { post } from "./api.ts";
import { useLeaf } from "./crumbs.ts";
import { t } from "./i18n.ts";
import { menu, visibleMenu } from "./menu.ts";
import { FirstSteps, Shortcuts } from "./help.tsx";
import { go, href, useRoute } from "./route.ts";
import { QuickSearch } from "./search.tsx";
import { roleName, useSession } from "./session.ts";
import { chooseTheme, useTheme, type Theme } from "./theme.ts";
import { announceError } from "./toast.ts";
import { Brand, Signature } from "./ui.tsx";

const DOCUMENTATION = "https://github.com/TWTCloud/status-page#readme";

const initial = (name: string) => name.trim().charAt(0).toUpperCase();

/* --------------------------------------------------------------------- Side menu */

function OrganisationChoice() {
  const { me, organisation, choose } = useSession();
  const name = organisation?.name ?? t("Choisir une organisation", "Choose an organisation");
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger
        render={
          <Sidebar.MenuButton
            icon={() => <span aria-hidden="true" className="flex size-5 shrink-0 items-center justify-center rounded bg-kumo-contrast text-[11px] font-semibold text-kumo-inverse">{initial(name)}</span>}
            tooltip={`Organisation : ${name}`}
            aria-label={t(`Organisation : ${name}. Changer d’organisation`, `Organisation: ${name}. Change organisation`)}
          >
            <span className="min-w-0 flex-1 truncate text-left">{name}</span>
            <CaretUpDownIcon size={14} className="shrink-0 text-kumo-subtle" />
          </Sidebar.MenuButton>
        }
      />
      <DropdownMenu.Content align="start" className="min-w-64">
        <DropdownMenu.Group>
          <DropdownMenu.Label>{t("Vos organisations", "Your organisations")}</DropdownMenu.Label>
          {me.organisations.map((o) => (
            <DropdownMenu.Item key={o.slug} selected={o.slug === organisation?.slug} onClick={() => { choose(o.slug); go("/"); }}>
              <span className="flex flex-col"><span>{o.name}</span><span className="text-xs text-kumo-subtle">{roleName(o.role, o.role_name)}</span></span>
            </DropdownMenu.Item>
          ))}
        </DropdownMenu.Group>
        <DropdownMenu.Separator />
        <DropdownMenu.LinkItem href={href("/organisations")} icon={BuildingsIcon}>{t("Toutes les organisations", "All organisations")}</DropdownMenu.LinkItem>
        {me.can_create_organisations && <DropdownMenu.LinkItem href={href("/organisations/new")} icon={PlusIcon}>{t("Nouvelle organisation", "New organisation")}</DropdownMenu.LinkItem>}
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

function SideMenu({ search }: { search: () => void }) {
  const { path } = useRoute();
  const { me, organisation } = useSession();
  const { isMobile, setOpenMobile, state, toggleSidebar } = useSidebar();
  const collapsed = state === "collapsed" && !isMobile;

  // On a phone the menu closes when the address changes, the Back button included.
  const close = useRef(setOpenMobile);
  close.current = setOpenMobile;
  // Keeps Kumo's panel in step with the address, a system outside this component.
  useEffect(() => close.current(false), [path]);

  // A shortcut for the whole window: only a window listener can hear it.
  useEffect(() => {
    const toggle = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "b") {
        event.preventDefault();
        toggleSidebar();
      }
    };
    window.addEventListener("keydown", toggle);
    return () => window.removeEventListener("keydown", toggle);
  }, [toggleSidebar]);

  return (
    <Sidebar aria-label={t("Menu principal", "Main menu")}>
      <Sidebar.Header>
        <a href={href("/")} aria-label={t("Status Page, accueil", "Status Page, home")} className="flex min-w-0 items-center gap-2.5 rounded-lg px-1.5 py-1 text-kumo-default no-underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
          <Brand size={24} />
          <span className="truncate text-[15px] font-semibold tracking-[-0.01em] transition-opacity duration-(--sidebar-animation-duration) group-data-[state=collapsed]/sidebar:opacity-0">Status Page</span>
        </a>
        {isMobile && <Sidebar.Close aria-label={t("Fermer le menu", "Close the menu")} className="ml-auto" />}
      </Sidebar.Header>
      <Sidebar.Content>
        <Sidebar.Group>
          <Sidebar.Menu>
            <OrganisationChoice />
            <Sidebar.MenuButton
              icon={MagnifyingGlassIcon}
              tooltip={t("Recherche rapide", "Quick search")}
              onClick={search}
              className="mt-1 mb-3 ring ring-kumo-line transition-[margin] duration-(--sidebar-animation-duration) group-data-[state=collapsed]/sidebar:mb-0 group-data-[state=collapsed]/sidebar:ring-transparent"
            >
              <span className="flex-1 truncate font-normal text-kumo-subtle">{t("Recherche rapide", "Quick search")}</span>
              {!isMobile && <span className="text-xs font-normal text-kumo-subtle">⌘K</span>}
            </Sidebar.MenuButton>
          </Sidebar.Menu>
        </Sidebar.Group>
        {visibleMenu(organisation?.permissions ?? [], me.platform_admin).map((group) => (
          <Sidebar.Group key={group.title ?? "main"}>
            {group.title && <Sidebar.GroupLabel>{group.title}</Sidebar.GroupLabel>}
            <Sidebar.Menu>
              {group.entries.map((entry) => (
                <Sidebar.MenuButton key={entry.id} icon={entry.icon} tooltip={entry.title} href={entry.classic ?? href(entry.path)} active={entry.path === "/" ? path === "/" : path === entry.path || path.startsWith(`${entry.path}/`)}>
                  <span className="min-w-0 flex-1 truncate">{entry.title}</span>
                  {entry.classic && <ArrowSquareOutIcon size={13} className="shrink-0 text-kumo-subtle" aria-label={t("Ancienne administration", "Previous administration")} />}
                </Sidebar.MenuButton>
              ))}
            </Sidebar.Menu>
          </Sidebar.Group>
        ))}
      </Sidebar.Content>
      {!isMobile && (
        <Sidebar.Footer>
          <Sidebar.Trigger aria-label={collapsed ? t("Ouvrir le menu", "Open the menu") : t("Réduire le menu", "Collapse the menu")} />
        </Sidebar.Footer>
      )}
    </Sidebar>
  );
}

/* ----------------------------------------------------------------------- Top bar */

interface Crumb { title: string; to?: string }

function useCrumbs(): Crumb[] {
  const { segments } = useRoute();
  const leaf = useLeaf();
  if (segments.length === 0) return [{ title: t("Accueil", "Home") }];
  const platform = segments[0] === "platform";
  const depth = platform ? 2 : 1;
  const root = `/${segments.slice(0, depth).join("/")}`;
  const section =
    menu().flatMap((group) => group.entries).find((entry) => entry.path === root)?.title ??
    ({ organisations: "Organisations", account: t("Mon compte", "My account") } as Record<string, string>)[segments[0] as string] ??
    t("Page introuvable", "Page not found");
  const crumbs: Crumb[] = platform ? [{ title: t("Plateforme", "Platform") }] : [];
  if (segments.length === depth) return [...crumbs, { title: section }];
  const last = leaf ?? ({ new: t("Nouveau", "New"), templates: t("Gabarits", "Templates"), roles: t("Rôles", "Roles") } as Record<string, string>)[segments[depth] as string] ?? "…";
  return [...crumbs, { title: section, to: root }, { title: last }];
}

function Trail() {
  const crumbs = useCrumbs();
  if (crumbs.length === 1) return <span className="truncate text-sm font-medium text-kumo-default">{crumbs[0]?.title}</span>;
  return (
    <Breadcrumbs>
      {crumbs.map((crumb, i) => {
        if (i === crumbs.length - 1) return <Breadcrumbs.Current key={i}>{crumb.title}</Breadcrumbs.Current>;
        return (
          <span key={i} className="contents max-md:hidden">
            {crumb.to ? <Breadcrumbs.Link href={href(crumb.to)}>{crumb.title}</Breadcrumbs.Link> : <span className="text-kumo-subtle">{crumb.title}</span>}
            <Breadcrumbs.Separator />
          </span>
        );
      })}
    </Breadcrumbs>
  );
}

const themes = (): { value: Theme; label: string; icon: typeof SunIcon }[] => [
  { value: "system", label: t("Comme l’ordinateur", "As the computer"), icon: MonitorIcon },
  { value: "light", label: t("Clair", "Light"), icon: SunIcon },
  { value: "dark", label: t("Sombre", "Dark"), icon: MoonIcon },
];

export async function signOut() {
  try {
    await post("/api/v1/auth/sign-out");
    window.location.reload();
  } catch (error) {
    announceError(error);
  }
}

function AccountMenu() {
  const { me, account, organisation } = useSession();
  const theme = useTheme();
  const role = organisation ? roleName(organisation.role, organisation.role_name) : "";
  const platform = me.platform_admin ? t("administrateur de la plateforme", "platform administrator") : "";
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger render={<Button variant="ghost" shape="square" aria-label={t("Mon compte", "My account")}><UserCircleIcon size={20} /></Button>} />
      <DropdownMenu.Content align="end" className="min-w-64">
        <div className="px-2 pt-1.5 pb-2">
          <div className="text-sm font-medium break-all text-kumo-default">{account.email}</div>
          <div className="text-xs text-kumo-subtle">{[role, platform].filter(Boolean).join(", ")}</div>
        </div>
        <DropdownMenu.Separator />
        <DropdownMenu.LinkItem href={href("/account")} icon={UserIcon}>{t("Mon compte", "My account")}</DropdownMenu.LinkItem>
        <DropdownMenu.LinkItem href={href("/organisations")} icon={BuildingsIcon}>{t("Changer d’organisation", "Change organisation")}</DropdownMenu.LinkItem>
        <DropdownMenu.Separator />
        <DropdownMenu.Group>
          <DropdownMenu.Label>{t("Apparence", "Appearance")}</DropdownMenu.Label>
          {themes().map((choice) => <DropdownMenu.Item key={choice.value} icon={choice.icon} selected={theme === choice.value} closeOnClick={false} onClick={() => chooseTheme(choice.value)}>{choice.label}</DropdownMenu.Item>)}
        </DropdownMenu.Group>
        <DropdownMenu.Separator />
        <DropdownMenu.Item icon={SignOutIcon} onClick={() => void signOut()}>{t("Se déconnecter", "Sign out")}</DropdownMenu.Item>
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

function HelpMenu() {
  const [dialog, setDialog] = useState<"steps" | "shortcuts" | null>(null);
  return (
    <>
      <DropdownMenu>
        <DropdownMenu.Trigger render={<Button variant="ghost" aria-label={t("Aide", "Help")} className="max-sm:px-2.5"><LifebuoyIcon size={18} /><span className="max-sm:hidden">{t("Aide", "Help")}</span></Button>} />
        <DropdownMenu.Content align="end" className="min-w-64">
          <DropdownMenu.Item icon={RocketLaunchIcon} onClick={() => setDialog("steps")}>{t("Comprendre Status Page", "How Status Page works")}</DropdownMenu.Item>
          <DropdownMenu.LinkItem href={DOCUMENTATION} target="_blank" rel="noopener noreferrer" icon={BookOpenIcon}>Documentation</DropdownMenu.LinkItem>
          <DropdownMenu.Item icon={KeyboardIcon} onClick={() => setDialog("shortcuts")}>{t("Raccourcis clavier", "Keyboard shortcuts")}</DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu>
      <FirstSteps open={dialog === "steps"} close={() => setDialog(null)} />
      <Shortcuts open={dialog === "shortcuts"} close={() => setDialog(null)} />
    </>
  );
}

function TopBar({ search }: { search: () => void }) {
  const { isMobile, setOpenMobile } = useSidebar();
  return (
    <div className="flex h-[58px] shrink-0 items-center gap-1 border-b border-kumo-hairline bg-kumo-base pr-3 pl-4 md:pr-5 md:pl-8">
      {isMobile && <Button variant="ghost" shape="square" aria-label={t("Ouvrir le menu", "Open the menu")} className="mr-1 -ml-2" onClick={() => setOpenMobile(true)}><ListIcon size={18} /></Button>}
      <div className="min-w-0 flex-1 overflow-hidden"><Trail /></div>
      {isMobile && <Button variant="ghost" shape="square" aria-label={t("Recherche rapide", "Quick search")} onClick={search}><MagnifyingGlassIcon size={18} /></Button>}
      <HelpMenu />
      <AccountMenu />
    </div>
  );
}

/* ------------------------------------------------------------------------ Footer */

function Footer() {
  const { me } = useSession();
  const link = "text-sm text-kumo-subtle no-underline hover:text-kumo-default hover:underline";
  return (
    <footer className="mt-auto flex min-h-12 shrink-0 flex-wrap items-center gap-x-4 gap-y-1 border-t border-kumo-hairline px-4 py-2 md:px-8">
      <a className={link} href={DOCUMENTATION} target="_blank" rel="noopener noreferrer">Documentation</a>
      <a className={link} href="/app">{t("Ancienne administration", "Previous administration")}</a>
      <span aria-hidden="true" className="h-3.5 w-px bg-kumo-line" />
      <span className="text-sm text-kumo-subtle"><Signature to={me.platform_admin ? "/platform/updates" : undefined} /></span>
    </footer>
  );
}

/* ------------------------------------------------------------------------- Shell */

export function Shell({ children }: { children: ReactNode }) {
  const { segments } = useRoute();
  const [searching, setSearching] = useState(false);
  const screen = segments.slice(0, 2).join("/");

  // The browser owns the scrolling: back to the top when the screen changes, not its tab.
  useEffect(() => {
    document.getElementById("content")?.scrollTo({ top: 0 });
  }, [screen]);

  return (
    <Sidebar.Provider defaultOpen collapsible="icon" className="h-dvh min-h-0!">
      <a href="#content" onClick={(event) => { event.preventDefault(); document.getElementById("content")?.focus(); }} className="sr-only focus:not-sr-only focus:fixed focus:top-3 focus:left-3 focus:z-50 focus:rounded-lg focus:bg-kumo-base focus:px-3 focus:py-2 focus:text-sm focus:ring-2 focus:ring-kumo-brand">
        {t("Aller au contenu", "Skip to content")}
      </a>
      <SideMenu search={() => setSearching(true)} />
      <div className="flex min-w-0 flex-1 flex-col">
        <TopBar search={() => setSearching(true)} />
        <main id="content" tabIndex={-1} className="relative flex min-h-0 flex-1 flex-col overflow-x-clip overflow-y-auto outline-none">
          <div className="flex shrink-0 grow flex-col">{children}</div>
          <Footer />
        </main>
      </div>
      <QuickSearch open={searching} setOpen={setSearching} />
    </Sidebar.Provider>
  );
}
