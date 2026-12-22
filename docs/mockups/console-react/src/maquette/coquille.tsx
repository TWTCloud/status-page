import { Breadcrumbs, Button, DropdownMenu, Sidebar, Tooltip, cn, useSidebar } from "@cloudflare/kumo";
import {
  BookOpenIcon, BuildingsIcon, CaretUpDownIcon, FlaskIcon, KeyboardIcon, LifebuoyIcon, ListIcon, MagnifyingGlassIcon, MonitorIcon, MoonIcon, PlusIcon, RocketLaunchIcon, SignOutIcon, SunIcon, UserCircleIcon, UserIcon,
} from "@phosphor-icons/react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { AidePremiersPas, AideRaccourcis } from "./aide.tsx";
import { Marque } from "./composants.tsx";
import { LIBELLES_SITUATIONS, SITUATIONS, annoncer, modifier, montrerSituations, nomRole, nonSimule, useDroits, useMaquette, type ChoixTheme, type Situation } from "./magasin.ts";
import { menuVisible } from "./menu.ts";
import { aller, lien, useRoute } from "./route.ts";

export const ouvrirRecherche = () => modifier({ rechercheOuverte: true });

const initiale = (nom: string) => nom.trim().charAt(0).toUpperCase();

/* ------------------------------------------------------------------ Menu latéral */

function ChoixOrganisation() {
  const e = useMaquette();
  const courante = e.organisations.find((o) => o.id === e.org);
  const nom = courante?.nom ?? "Choisir une organisation";
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger
        render={
          <Sidebar.MenuButton
            icon={() => <span aria-hidden="true" className="flex size-5 shrink-0 items-center justify-center rounded bg-kumo-contrast text-[11px] font-semibold text-kumo-inverse">{initiale(nom)}</span>}
            tooltip={`Organisation : ${nom}`}
            aria-label={`Organisation : ${nom}. Changer d’organisation`}
          >
            <span className="min-w-0 flex-1 truncate text-left">{nom}</span>
            <CaretUpDownIcon size={14} className="shrink-0 text-kumo-subtle" />
          </Sidebar.MenuButton>
        }
      />
      <DropdownMenu.Content align="start" className="min-w-64">
        <DropdownMenu.Group>
          <DropdownMenu.Label>Vos organisations</DropdownMenu.Label>
          {e.organisations.map((o) => (
            <DropdownMenu.Item key={o.id} selected={o.id === e.org} onClick={() => ouvrirOrganisation(o.id)}>
              <span className="flex flex-col"><span>{o.nom}</span><span className="text-xs text-kumo-subtle">{nomRole(e, o.role)}</span></span>
            </DropdownMenu.Item>
          ))}
        </DropdownMenu.Group>
        <DropdownMenu.Separator />
        <DropdownMenu.LinkItem href={lien("/organisations")} icon={BuildingsIcon}>Toutes les organisations</DropdownMenu.LinkItem>
        {e.adminPlateforme && <DropdownMenu.LinkItem href={lien("/organisations/nouvelle")} icon={PlusIcon}>Nouvelle organisation</DropdownMenu.LinkItem>}
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

/** Les données d'exemple n'existent que pour la première organisation : les autres changent le nom et le rôle. */
export function ouvrirOrganisation(id: string) {
  modifier((e) => ({ org: id, role: e.organisations.find((o) => o.id === id)?.role ?? "viewer" }));
  aller("/");
}

function MenuLateral() {
  const { chemin } = useRoute();
  const { droits, plateforme } = useDroits();
  const { majDisponible } = useMaquette();
  const { isMobile, setOpenMobile, state, toggleSidebar } = useSidebar();
  const reduit = state === "collapsed" && !isMobile;

  // Sur téléphone, le menu se referme quand on change de page.
  const fermerMobile = useRef(setOpenMobile);
  fermerMobile.current = setOpenMobile;
  // Synchronise le panneau de Kumo avec l'adresse, qui peut changer sans clic (bouton « Précédent »).
  useEffect(() => fermerMobile.current(false), [chemin]);

  // Raccourci clavier global : un écouteur sur la fenêtre est le seul moyen.
  useEffect(() => {
    const basculer = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "b") {
        e.preventDefault();
        toggleSidebar();
      }
    };
    window.addEventListener("keydown", basculer);
    return () => window.removeEventListener("keydown", basculer);
  }, [toggleSidebar]);

  return (
    <Sidebar aria-label="Menu principal">
      <Sidebar.Header>
        <a href={lien("/")} aria-label="Status Page, accueil" className="flex min-w-0 items-center gap-2.5 rounded-lg px-1.5 py-1 text-kumo-default no-underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
          <Marque taille={24} />
          <span className="truncate text-[15px] font-semibold tracking-[-0.01em] transition-opacity duration-(--sidebar-animation-duration) group-data-[state=collapsed]/sidebar:opacity-0">Status Page</span>
        </a>
        {isMobile && <Sidebar.Close aria-label="Fermer le menu" className="ml-auto" />}
      </Sidebar.Header>
      <Sidebar.Content>
        <Sidebar.Group>
          <Sidebar.Menu>
            <ChoixOrganisation />
            <Sidebar.MenuButton
              icon={MagnifyingGlassIcon}
              tooltip="Recherche rapide"
              onClick={ouvrirRecherche}
              className="mt-1 mb-3 ring ring-kumo-line transition-[margin] duration-(--sidebar-animation-duration) group-data-[state=collapsed]/sidebar:mb-0 group-data-[state=collapsed]/sidebar:ring-transparent"
            >
              <span className="flex-1 truncate font-normal text-kumo-subtle">Recherche rapide</span>
              {!isMobile && <span className="text-xs font-normal text-kumo-subtle">⌘K</span>}
            </Sidebar.MenuButton>
          </Sidebar.Menu>
        </Sidebar.Group>
        {menuVisible(droits, plateforme).map((groupe) => (
          <Sidebar.Group key={groupe.titre ?? "principal"}>
            {groupe.titre && <Sidebar.GroupLabel>{groupe.titre}</Sidebar.GroupLabel>}
            <Sidebar.Menu>
              {groupe.entrees.map((entree) => (
                <Sidebar.MenuButton key={entree.id} icon={entree.icone} tooltip={entree.titre} href={lien(entree.chemin)} active={entree.chemin === "/" ? chemin === "/" : chemin === entree.chemin || chemin.startsWith(`${entree.chemin}/`)}>
                  <span className="min-w-0 flex-1 truncate">{entree.titre}</span>
                  {entree.id === "p-maj" && majDisponible && <span className="chiffres shrink-0 rounded bg-kumo-tint px-1.5 text-xs font-normal text-kumo-default ring ring-kumo-hairline">{majDisponible}</span>}
                </Sidebar.MenuButton>
              ))}
            </Sidebar.Menu>
          </Sidebar.Group>
        ))}
      </Sidebar.Content>
      {!isMobile && (
        <Sidebar.Footer>
          <Sidebar.Trigger aria-label={reduit ? "Ouvrir le menu" : "Réduire le menu"} />
        </Sidebar.Footer>
      )}
    </Sidebar>
  );
}

/* ------------------------------------------------------------------ Barre du haut */

const RUBRIQUES: Record<string, string> = {
  moniteurs: "Moniteurs", incidents: "Incidents", maintenances: "Maintenances", pages: "Pages de statut", collecteurs: "Collecteurs", notifications: "Notifications", membres: "Membres et rôles",
  jetons: "Jetons d’API", journal: "Journal", reglages: "Réglages", organisations: "Organisations", compte: "Mon compte",
};
const RUBRIQUES_PLATEFORME: Record<string, string> = { utilisateurs: "Utilisateurs", collecteurs: "Collecteurs partagés", reglages: "Réglages du serveur", "mises-a-jour": "Mises à jour" };
const FEUILLES: Record<string, string> = { nouveau: "Nouveau", nouvelle: "Nouvelle", gabarits: "Gabarits", roles: "Rôles" };

function useFil(): { titre: string; vers?: string }[] {
  const e = useMaquette();
  const { segments } = useRoute();
  const plateforme = segments[0] === "plateforme";
  const [racine = "", id, sous] = plateforme ? segments.slice(1) : segments;
  const base = plateforme ? `/plateforme/${racine}` : `/${racine}`;
  if (!racine) return [{ titre: "Accueil" }];
  const rubrique = (plateforme ? RUBRIQUES_PLATEFORME : RUBRIQUES)[racine];
  if (!rubrique) return [{ titre: "Page introuvable" }];
  const debut = plateforme ? [{ titre: "Plateforme" }] : [];
  if (!id || (racine === "reglages") || racine === "compte") return [...debut, { titre: rubrique }];
  if (racine === "membres") {
    if (!sous) return [{ titre: rubrique }];
    return [{ titre: rubrique, vers: base }, { titre: "Rôles", vers: "/membres/roles" }, { titre: sous === "nouveau" ? "Nouveau" : (e.roles.find((r) => r.id === sous)?.nom ?? "Rôle") }];
  }
  const n = Number(id);
  const nom =
    FEUILLES[id] ??
    (racine === "moniteurs" ? e.moniteurs.find((m) => m.id === n)?.nom
      : racine === "incidents" ? e.incidents.find((i) => i.id === n)?.titre
        : racine === "maintenances" ? e.maintenances.find((m) => m.id === n)?.nom
          : racine === "pages" ? e.pages.find((p) => p.id === n)?.titre
            : racine === "collecteurs" ? e.collecteurs.find((c) => c.id === n)?.nom
              : racine === "notifications" ? e.canaux.find((c) => c.id === n)?.nom : undefined) ?? "Introuvable";
  const suite = racine === "maintenances" && sous === "annonce" ? "Annonce" : racine === "collecteurs" && sous === "appairage" ? "Appairage" : undefined;
  return [...debut, { titre: rubrique, vers: base }, suite ? { titre: nom, vers: `${base}/${id}` } : { titre: nom }, ...(suite ? [{ titre: suite }] : [])];
}

function FilAriane() {
  const fil = useFil();
  if (fil.length === 1) return <span className="truncate text-sm font-medium text-kumo-default">{fil[0]?.titre}</span>;
  return (
    <Breadcrumbs>
      {fil.map((f, i) => {
        const dernier = i === fil.length - 1;
        if (dernier) return <Breadcrumbs.Current key={i}>{f.titre}</Breadcrumbs.Current>;
        return (
          <span key={i} className="contents max-md:hidden">
            {f.vers ? <Breadcrumbs.Link href={lien(f.vers)}>{f.titre}</Breadcrumbs.Link> : <span className="text-kumo-subtle">{f.titre}</span>}
            <Breadcrumbs.Separator />
          </span>
        );
      })}
    </Breadcrumbs>
  );
}

const THEMES: { valeur: ChoixTheme; libelle: string; icone: typeof SunIcon }[] = [
  { valeur: "systeme", libelle: "Comme l’ordinateur", icone: MonitorIcon },
  { valeur: "clair", libelle: "Clair", icone: SunIcon },
  { valeur: "sombre", libelle: "Sombre", icone: MoonIcon },
];

function MenuCompte() {
  const e = useMaquette();
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger render={<Button variant="ghost" shape="square" aria-label="Mon compte"><UserCircleIcon size={20} /></Button>} />
      <DropdownMenu.Content align="end" className="min-w-64">
        <div className="px-2 pt-1.5 pb-2">
          <div className="text-sm font-medium text-kumo-default">admin@example.com</div>
          <div className="text-xs text-kumo-subtle">{nomRole(e, e.role)}{e.adminPlateforme ? ", administrateur de la plateforme" : ""}</div>
        </div>
        <DropdownMenu.Separator />
        <DropdownMenu.LinkItem href={lien("/compte")} icon={UserIcon}>Mon compte</DropdownMenu.LinkItem>
        <DropdownMenu.LinkItem href={lien("/organisations")} icon={BuildingsIcon}>Changer d’organisation</DropdownMenu.LinkItem>
        <DropdownMenu.Separator />
        <DropdownMenu.Group>
          <DropdownMenu.Label>Apparence</DropdownMenu.Label>
          {THEMES.map((t) => <DropdownMenu.Item key={t.valeur} icon={t.icone} selected={e.theme === t.valeur} closeOnClick={false} onClick={() => choisirTheme(t.valeur)}>{t.libelle}</DropdownMenu.Item>)}
        </DropdownMenu.Group>
        <DropdownMenu.Separator />
        <DropdownMenu.LinkItem href={lien("/connexion")} icon={SignOutIcon}>Se déconnecter</DropdownMenu.LinkItem>
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

function MenuAide() {
  const [fenetre, setFenetre] = useState<"pas" | "raccourcis" | null>(null);
  return (
    <>
      <DropdownMenu>
        <DropdownMenu.Trigger render={<Button variant="ghost" aria-label="Aide" className="max-sm:px-2.5"><LifebuoyIcon size={18} /><span className="max-sm:hidden">Aide</span></Button>} />
        <DropdownMenu.Content align="end" className="min-w-64">
          <DropdownMenu.Item icon={RocketLaunchIcon} onClick={() => setFenetre("pas")}>Comprendre Status Page</DropdownMenu.Item>
          <DropdownMenu.Item icon={BookOpenIcon} onClick={() => nonSimule("L’ouverture de la documentation")}>Documentation</DropdownMenu.Item>
          <DropdownMenu.Item icon={KeyboardIcon} onClick={() => setFenetre("raccourcis")}>Raccourcis clavier</DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu>
      <AidePremiersPas ouvert={fenetre === "pas"} fermer={() => setFenetre(null)} />
      <AideRaccourcis ouvert={fenetre === "raccourcis"} fermer={() => setFenetre(null)} />
    </>
  );
}

function BarreHaut() {
  const { isMobile, setOpenMobile } = useSidebar();
  return (
    <div className="flex h-[58px] shrink-0 items-center gap-1 border-b border-kumo-hairline bg-kumo-base pr-3 pl-4 md:pr-5 md:pl-8">
      {isMobile && <Button variant="ghost" shape="square" aria-label="Ouvrir le menu" className="mr-1 -ml-2" onClick={() => setOpenMobile(true)}><ListIcon size={18} /></Button>}
      <div className="min-w-0 flex-1 overflow-hidden"><FilAriane /></div>
      {isMobile && <Button variant="ghost" shape="square" aria-label="Recherche rapide" onClick={ouvrirRecherche}><MagnifyingGlassIcon size={18} /></Button>}
      <MenuAide />
      <MenuCompte />
    </div>
  );
}

/* ------------------------------------------------------------------ Pied de page */

const ROLES_VUS: Situation[] = ["administrateur", "editeur", "lecteur"];

function PiedDePage() {
  const { situations, version, adminPlateforme } = useMaquette();
  const basculer = (s: Situation) => {
    const reste = situations.filter((x) => x !== s && !(ROLES_VUS.includes(s) && ROLES_VUS.includes(x)));
    montrerSituations(situations.includes(s) ? situations.filter((x) => x !== s) : [...reste, s]);
    if (s === "vide" || ROLES_VUS.includes(s)) aller("/");
  };
  const classe = "text-sm text-kumo-subtle no-underline hover:text-kumo-default hover:underline";
  const titre = situations.length === 0 ? "données d’exemple" : situations.length === 1 ? LIBELLES_SITUATIONS[situations[0]!].toLowerCase() : `${situations.length} situations`;
  return (
    <footer className="mt-auto flex min-h-12 shrink-0 flex-wrap items-center gap-x-4 gap-y-1 border-t border-kumo-hairline px-4 py-2 md:px-8">
      <a className={classe} href={lien("/")} onClick={(e) => { e.preventDefault(); nonSimule("L’ouverture de la documentation"); }}>Documentation</a>
      <span aria-hidden="true" className="h-3.5 w-px bg-kumo-line" />
      {adminPlateforme ? <a className={cn(classe, "chiffres")} href={lien("/plateforme/mises-a-jour")}>Version {version}</a> : <span className="chiffres text-sm text-kumo-subtle">Version {version}</span>}
      <div className="ml-auto">
        <DropdownMenu>
          <Tooltip
            content="Cette commande n’existe que dans la maquette"
            render={
              <DropdownMenu.Trigger
                render={
                  <button type="button" className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-md border border-dashed border-kumo-line px-2 text-xs text-kumo-subtle hover:text-kumo-default focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
                    <FlaskIcon size={13} />Maquette : {titre}
                  </button>
                }
              />
            }
          />
          <DropdownMenu.Content align="end" className="max-h-[70vh] min-w-72 overflow-y-auto">
            <DropdownMenu.Group>
              <DropdownMenu.Label>Situations à montrer</DropdownMenu.Label>
              {(Object.keys(SITUATIONS) as Situation[]).filter((s) => !ROLES_VUS.includes(s)).map((s) => <DropdownMenu.CheckboxItem key={s} checked={situations.includes(s)} onCheckedChange={() => basculer(s)}>{LIBELLES_SITUATIONS[s]}</DropdownMenu.CheckboxItem>)}
            </DropdownMenu.Group>
            <DropdownMenu.Separator />
            <DropdownMenu.Group>
              <DropdownMenu.Label>Personne connectée</DropdownMenu.Label>
              {ROLES_VUS.map((s) => <DropdownMenu.CheckboxItem key={s} checked={situations.includes(s)} onCheckedChange={() => basculer(s)}>{LIBELLES_SITUATIONS[s]}</DropdownMenu.CheckboxItem>)}
            </DropdownMenu.Group>
            <DropdownMenu.Separator />
            <DropdownMenu.LinkItem href={lien("/assistant")}>Assistant de première configuration</DropdownMenu.LinkItem>
            <DropdownMenu.LinkItem href={lien("/connexion")}>Écran de connexion</DropdownMenu.LinkItem>
            <DropdownMenu.Item onClick={() => { montrerSituations([]); aller("/"); annoncer("Données d’exemple rétablies"); }}>Rétablir les données d’exemple</DropdownMenu.Item>
          </DropdownMenu.Content>
        </DropdownMenu>
      </div>
    </footer>
  );
}

/* ------------------------------------------------------------------------- Thème */

const CLE_THEME = "status-page-maquette-theme";

export function choisirTheme(theme: ChoixTheme) {
  try {
    localStorage.setItem(CLE_THEME, theme);
  } catch {
    /* Le choix vaut alors pour cette visite seulement. */
  }
  modifier({ theme });
}

/** Applique le thème à la page. `?mode=` dans l'ancre l'emporte sur le choix enregistré. */
export function useTheme() {
  const { parametres } = useRoute();
  const { theme } = useMaquette();
  const mode = parametres.get("mode");

  // Lit le stockage du navigateur : un système externe, à lire une fois par adresse.
  useEffect(() => {
    if (mode === "clair" || mode === "sombre") {
      modifier({ theme: mode });
      return;
    }
    try {
      const garde = localStorage.getItem(CLE_THEME);
      if (garde === "clair" || garde === "sombre") modifier({ theme: garde });
    } catch {
      /* Pas de choix enregistré : on suit l'ordinateur. */
    }
  }, [mode]);

  // Suit la préférence de l'ordinateur et l'écrit sur <html>, hors de l'arbre React.
  useEffect(() => {
    const preference = window.matchMedia("(prefers-color-scheme: dark)");
    const appliquer = () => {
      const sombre = theme === "sombre" || (theme === "systeme" && preference.matches);
      document.documentElement.dataset.mode = sombre ? "dark" : "light";
    };
    appliquer();
    preference.addEventListener("change", appliquer);
    return () => preference.removeEventListener("change", appliquer);
  }, [theme]);
}

/* ---------------------------------------------------------------------- Coquille */

export function Coquille({ children }: { children: ReactNode }) {
  const { segments, parametres } = useRoute();
  const ecran = segments.slice(0, 2).join("/");

  // Le défilement appartient au navigateur : on le remet en haut quand l'écran change (pas l'onglet).
  useEffect(() => {
    document.getElementById("contenu")?.scrollTo({ top: 0 });
  }, [ecran]);

  return (
    <Sidebar.Provider defaultOpen={parametres.get("menu") !== "reduit"} collapsible="icon" className="h-dvh min-h-0!">
      <a href="#contenu" onClick={(e) => { e.preventDefault(); document.getElementById("contenu")?.focus(); }} className="sr-only focus:not-sr-only focus:fixed focus:top-3 focus:left-3 focus:z-50 focus:rounded-lg focus:bg-kumo-base focus:px-3 focus:py-2 focus:text-sm focus:ring-2 focus:ring-kumo-brand">
        Aller au contenu
      </a>
      <MenuLateral />
      <div className="flex min-w-0 flex-1 flex-col">
        <BarreHaut />
        <main id="contenu" tabIndex={-1} className="relative flex min-h-0 flex-1 flex-col overflow-x-clip overflow-y-auto outline-none">
          {children}
          <PiedDePage />
        </main>
      </div>
    </Sidebar.Provider>
  );
}
