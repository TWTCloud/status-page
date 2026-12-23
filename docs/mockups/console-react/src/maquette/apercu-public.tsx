/**
 * L'aperçu de la page publique : la structure écrite par `web/public-status/status.js`, avec les vraies feuilles de style.
 * Rien n'est redessiné ici. La page publique n'est pas en React et ne le sera pas : le moteur la sert et sait l'exporter.
 */
import { Tabs, cn, useSidebar } from "@cloudflare/kumo";
import { DesktopIcon, DeviceMobileIcon, MoonIcon, SunIcon } from "@phosphor-icons/react";
import { useMemo, useRef, useState } from "react";
import tokens from "../../../../../web/public-status/ui-tokens.css?raw";
import styles from "../../../../../web/public-status/status.css?raw";
import police from "../../../../../web/fonts/hanken-grotesk-latin.woff2?inline";
import { MAINTENANT, jours, type Composant, type EtatComposant, type Incident, type Maintenance, type PageStatut } from "./donnees.ts";
import { useMaquette } from "./magasin.ts";

const cercle = "M18 10a8 8 0 1 1-16 0 8 8 0 0 1 16 0Z";
const DESSINS = {
  check: `${cercle} M6.5 10 9 12.5l4.8-5`, pulse: `${cercle} M5.5 10.5h2.3l1.5-3 2 5 1.2-2h2`, minus: `${cercle} M6.5 10h7`, cross: `${cercle} M7.5 7.5l5 5m0-5-5 5`, clock: `${cercle} M10 6v4.3l2.7 1.6`,
  question: `${cercle} M8 7.5a2 2 0 1 1 3.2 1.7c-.8.6-1.2 1.2-1.2 2m0 2.7h.01`, info: `${cercle} M10 9v4.6m0-7.2h.01`, search: "M13.5 8.5a5 5 0 1 1-10 0 5 5 0 0 1 10 0Zm-1.5 3.5 4 4", target: `${cercle} M12.7 10a2.7 2.7 0 1 1-5.4 0 2.7 2.7 0 0 1 5.4 0Z`, chevron: "m5.5 8 4.5 4.5L14.5 8",
  sun: "M13.5 10a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0ZM10 1.8v1.7m0 13v1.7M1.8 10h1.7m13 0h1.7M4.2 4.2l1.2 1.2m9.2 9.2 1.2 1.2m0-11.6-1.2 1.2m-9.2 9.2-1.2 1.2", moon: "M17 11.8A7.3 7.3 0 0 1 8.2 3a7.3 7.3 0 1 0 8.8 8.8Z",
};
const icone = (nom: keyof typeof DESSINS) => `<svg class="icon" viewBox="0 0 20 20" aria-hidden="true"><path d="${DESSINS[nom]}"/></svg>`;

const ETATS: Record<EtatComposant, [string, keyof typeof DESSINS]> = { operational: ["ok", "check"], degraded_performance: ["warn", "pulse"], partial_outage: ["partial", "minus"], major_outage: ["outage", "cross"], under_maintenance: ["info", "clock"], unknown: ["unknown", "question"] };
const EVENEMENTS: Record<string, [string, keyof typeof DESSINS]> = { investigating: ["info", "search"], identified: ["warn", "target"], monitoring: ["info", "pulse"], resolved: ["ok", "check"], scheduled: ["info", "clock"] };
const GRAVITE: Record<EtatComposant, number> = { operational: 0, under_maintenance: 0, unknown: 1, degraded_performance: 2, partial_outage: 3, major_outage: 4 };

const TEXTES = {
  fr: {
    subscribe: "S’abonner", history: "Historique", system: "État du système", incidents: "Incidents en cours", maintenances: "Maintenances annoncées", updated: "Mis à jour le", affected: "Composants concernés", updates: "S’abonner aux mises à jour", ok: "Tous les systèmes sont opérationnels", mention: "Propulsé par Status Page", jours: (n: number) => `${n} jours`, derniers: (n: number) => `${n} derniers jours`, aujourdhui: "Aujourd’hui",
    dispo: (v: string) => `${v} de disponibilité`, count: (n: number) => `${n} composant${n === 1 ? "" : "s"}`,
    etat: { operational: "Opérationnel", degraded_performance: "Performances dégradées", partial_outage: "Panne partielle", major_outage: "Panne majeure", under_maintenance: "En maintenance", unknown: "Données manquantes" } as Record<EtatComposant, string>,
    evenement: { investigating: "En cours d’analyse", identified: "Cause identifiée", monitoring: "Sous surveillance", resolved: "Résolu", scheduled: "Planifiée" } as Record<string, string>,
  },
  en: {
    subscribe: "Subscribe", history: "History", system: "System status", incidents: "Ongoing incidents", maintenances: "Scheduled maintenance", updated: "Updated", affected: "Affected components", updates: "Subscribe to updates", ok: "All systems operational", mention: "Powered by Status Page", jours: (n: number) => `${n} days`, derniers: (n: number) => `Last ${n} days`, aujourdhui: "Today",
    dispo: (v: string) => `${v} availability`, count: (n: number) => `${n} component${n === 1 ? "" : "s"}`,
    etat: { operational: "Operational", degraded_performance: "Degraded performance", partial_outage: "Partial outage", major_outage: "Major outage", under_maintenance: "Under maintenance", unknown: "Missing data" } as Record<EtatComposant, string>,
    evenement: { investigating: "Investigating", identified: "Identified", monitoring: "Monitoring", resolved: "Resolved", scheduled: "Scheduled" } as Record<string, string>,
  },
};

/** La même règle que `setAccent` : 4,5:1 sur tous les fonds, sinon la page garde son vert. */
export function contrasteAccent(couleur: string): { clair: boolean; sombre: boolean } {
  if (!/^#[a-f0-9]{6}$/i.test(couleur)) return { clair: false, sombre: false };
  const luminance = (c: string) => {
    const [r = 0, v = 0, b = 0] = (c.slice(1).match(/../g) ?? []).map((h) => { const x = parseInt(h, 16) / 255; return x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4; });
    return 0.2126 * r + 0.7152 * v + 0.0722 * b;
  };
  const accent = luminance(couleur);
  const lisible = (fonds: string[]) => fonds.every((f) => { const base = luminance(f); return (Math.max(base, accent) + 0.05) / (Math.min(base, accent) + 0.05) >= 4.5; });
  return { clair: lisible(["#ffffff", "#fafafa", "#f7f8f6"]), sombre: lisible(["#18251e", "#161616", "#1e1e1e", "#262626"]) };
}

const proteger = (t: string) => t.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c] ?? c);

/** L'état affiché : forcé, sinon déduit du moniteur, sinon dicté par un incident publié. */
export function etatAffiche(c: Composant, incidents: Incident[]): EtatComposant {
  if (c.force) return c.force.etat;
  const dicte = incidents.filter((i) => i.publie && i.etat !== "resolved").flatMap((i) => i.composants).find((x) => x.id === c.id && x.force);
  return dicte?.force ?? c.etat;
}

/** Le créneau en UTC. En décembre, l'heure de Paris a une heure d'avance. */
function creneau(m: Maintenance, date: Intl.DateTimeFormat, langue: string): string {
  const s = m.semaine[0] ?? { jour: 2, debut: "22:00", fin: "23:00" };
  const utc = (h: string) => `${String((Number(h.slice(0, 2)) + 23) % 24).padStart(2, "0")}${h.slice(2)}&nbsp;UTC`;
  return `${date.format(new Date(Date.UTC(2026, 11, 21 + s.jour)))}${langue === "fr" ? ", de " : ", "}${utc(s.debut)}${langue === "fr" ? " à " : " to "}${utc(s.fin)}`;
}

/* Seul écart avec les vraies feuilles : la forme des badges choisie pour les maquettes, que le produit n'a pas encore. */
const AJOUTS_MAQUETTE = `.event-tag{gap:6px;padding:2px 8px;border:1px solid var(--line);border-radius:8px;background:transparent;color:var(--ink);font-size:12.5px;line-height:16px;font-weight:500}.event-tag .icon{display:none}.event-tag::before{content:"";inline-size:7px;block-size:7px;border-radius:50%;background:var(--tone)}`;

/* Les réglages de la page, sous les noms que le serveur publie. */
const BATONS = { pleins: "solid", arrondis: "rounded", reperes: "markers" } as const;
const DISPOSITIONS = { legende: "legend", liste: "list", cartes: "cards" } as const;

function composer(page: PageStatut, incidents: Incident[], annonces: Maintenance[], sombre: boolean, etroit: boolean): string {
  const t = TEXTES[page.langue];
  const date = (o: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat(page.langue, { ...o, timeZone: "UTC" });
  const complete = date({ dateStyle: "medium", timeStyle: "short" });
  const courte = date({ day: "numeric", month: "short" });
  const longue = date({ day: "numeric", month: "short", year: "numeric" });
  const part = new Intl.NumberFormat(page.langue, { style: "percent", maximumFractionDigits: 2 });
  const visibles = page.composants.filter((c) => c.publie);
  const etat = (c: Composant) => etatAffiche(c, incidents);
  const enCours = incidents.filter((i) => i.page === page.id && i.publie && i.etat !== "resolved");

  const etats = visibles.map(etat);
  const pire = etats.reduce<EtatComposant>((a, b) => (GRAVITE[b] > GRAVITE[a] ? b : a), "operational");
  const global: EtatComposant = etats.length === 0 ? "unknown" : etats.every((e) => e === "major_outage") ? "major_outage" : pire === "major_outage" ? "partial_outage" : pire;

  const evenement = (titre: string, quand: string, noms: string[], etatE: string, texte: string) => {
    const [ton, dessin] = EVENEMENTS[etatE] ?? ["info", "info"];
    return `<article class="card event-card"><header class="event-heading"><div><h3><a href="#">${proteger(titre)}</a></h3><p class="meta event-meta"><span>${quand}</span></p>${noms.length ? `<p class="meta affected"><strong>${t.affected}</strong><span> · ${noms.map(proteger).join(", ")}</span></p>` : ""}</div><span class="event-tag" data-tone="${ton}">${icone(dessin)}<span>${t.evenement[etatE]}</span></span></header><p class="event-excerpt">${proteger(texte)}</p></article>`;
  };
  const section = (titre: string, cartes: string[]) => (cartes.length ? `<section class="page-section"><h2>${titre}</h2><div class="events">${cartes.join("")}</div></section>` : "");

  const disposition = DISPOSITIONS[page.disposition];
  const pastille = (e: EtatComposant) => `<span class="component-state" data-tone="${ETATS[e][0]}"><i class="state-dot"></i>${t.etat[e]}</span>`;
  const ligne = (c: Composant) => {
    const e = etat(c);
    const serie = jours(c).slice(etroit ? -45 : -90);
    const taux = part.format(serie.reduce((s, j) => s + j.uptime, 0) / serie.length / 100);
    const nom = `<div class="component-label" data-tone="${ETATS[e][0]}"><h3>${proteger(c.nom)}</h3><details class="component-info"><summary>${icone("info")}</summary></details></div>`;
    const tete = disposition === "cards"
      ? `<div>${nom}${pastille(e)}</div><p class="component-measure"><strong>${taux}</strong><span class="meta">${t.derniers(serie.length)}</span></p>`
      : `${nom}${disposition === "list" ? `<p class="availability">${t.dispo(taux)}</p>` : pastille(e)}`;
    const barres = `<div class="scrubber"><div class="daily-bars">${serie.map((j) => `<span class="day-bar${j.etat === "operational" ? "" : " has-incident"}" data-tone="${ETATS[j.etat][0]}"></span>`).join("")}</div></div>`;
    const pied = disposition === "legend" ? `<div class="chart-footer"><span>${t.jours(serie.length)}</span><hr><span>${t.dispo(taux)}</span><hr><span>${t.aujourdhui}</span></div>` : "";
    return `<article class="${disposition === "cards" ? "card " : ""}component-row"><div class="component-heading">${tete}</div>${barres}${pied}</article>`;
  };
  const groupes = page.groupes.map((g) => {
    const membres = visibles.filter((c) => c.groupe === g.id);
    if (membres.length === 0) return "";
    const e = membres.map(etat);
    const resume: EtatComposant = e.every((x) => x === "major_outage") ? "major_outage" : e.some((x) => x === "major_outage") ? "partial_outage" : e.reduce((a, b) => (GRAVITE[b] > GRAVITE[a] ? b : a));
    return `<details class="component-group" open><summary><strong>${proteger(g.nom)}</strong>${icone("chevron")}<span class="meta">${t.count(membres.length)}</span>${pastille(resume)}</summary>${g.description ? `<p class="meta group-description">${proteger(g.description)}</p>` : ""}${membres.map(ligne).join("")}</details>`;
  });

  const [ton, dessin] = ETATS[global];
  const debut = new Date(MAINTENANT.getTime() - (etroit ? 44 : 89) * 86400000);
  const { clair, sombre: accentSombre } = contrasteAccent(page.accent);
  const accent = `${clair ? `--page-accent-light:${page.accent};` : ""}${accentSombre ? `--page-accent-dark:${page.accent};` : ""}`;
  const nuit = page.theme === "auto" ? sombre : page.theme === "sombre";
  // La feuille du produit sert la police depuis son serveur ; la maquette la porte avec elle.
  const feuille = (tokens + styles).replace('url("/public-status/hanken-grotesk-latin.woff2")', `url("${police}")`);
  const bouton = page.theme === "auto" ? `<button type="button" class="button button-outline theme-toggle">${icone(nuit ? "sun" : "moon")}</button>` : "";
  return `<!doctype html><html lang="${page.langue}" data-theme="${nuit ? "dark" : "light"}" style="${accent}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width"><style>${feuille}</style><style>${AJOUTS_MAQUETTE}</style><style>html{overflow:hidden}a,button,summary{pointer-events:none}</style></head><body>
<header class="site-header"><div class="wrap site-header-inner"><a class="brand"><span class="brand-mark">${page.logo ? `<img alt="" src="${page.logo}">` : proteger([...page.titre.trim()][0]?.toUpperCase() ?? "")}</span><span>${proteger(page.titre)}</span></a><nav class="site-actions"><a class="button button-outline">${t.subscribe}</a><a class="button button-primary">${t.history}</a>${bouton}</nav></div></header>
<main class="wrap"><div>
<div class="card status-banner" data-tone="${ton}"><p class="status-line">${icone(dessin)}<span>${global === "operational" ? t.ok : t.etat[global]}</span></p><p class="meta">${t.updated} <time>${complete.format(MAINTENANT)}&nbsp;UTC</time></p></div>
${section(t.incidents, enCours.map((i) => evenement(i.titre, `${complete.format(new Date(i.mises.at(-1)?.iso ?? MAINTENANT))}&nbsp;UTC`, i.composants.map((x) => page.composants.find((c) => c.id === x.id)?.nom ?? "").filter(Boolean), i.etat, i.mises[0]?.texte ?? "")))}
${section(t.maintenances, annonces.filter((m) => m.annonce?.page === page.id).map((m) => evenement(m.annonce?.titre ?? m.nom, creneau(m, longue, page.langue), (m.annonce?.composants ?? []).map((x) => page.composants.find((c) => c.id === x)?.nom ?? "").filter(Boolean), "scheduled", m.annonce?.message ?? "")))}
<section class="system-panel" data-bars="${BATONS[page.batons]}" data-layout="${disposition}"><div class="${disposition === "cards" ? "component-cards" : "card"}"><div class="system-heading"><h2>${t.system}</h2><p class="period">${courte.format(debut)} – ${longue.format(MAINTENANT)}</p></div>${visibles.filter((c) => c.groupe === null).map(ligne).join("")}${groupes.join("")}</div>
<ul class="legend" role="list">${(Object.keys(ETATS) as EtatComposant[]).map((e) => `<li data-tone="${ETATS[e][0]}"><i></i>${t.etat[e]}</li>`).join("")}</ul></section>
</div></main>
<footer class="site-footer wrap"><div class="footer-inner"><span>status.example.com</span><nav class="footer-feeds"><span>${t.updates}</span><a>RSS</a><a>Atom</a></nav>${page.liens.some((l) => l.libelle) ? `<nav class="footer-links">${page.liens.filter((l) => l.libelle).map((l) => `<a>${proteger(l.libelle)}</a>`).join("")}</nav>` : ""}</div>${page.mention ? `<p class="powered-by">${t.mention} · <a>TWT Cloud</a></p>` : ""}</footer>
</body></html>`;
}

/** Ce qui n'est pas encore enregistré, pour montrer l'effet d'une saisie en cours. */
export interface Essai { incidents?: Incident[]; maintenances?: Maintenance[] }
export type Largeur = "ordinateur" | "telephone";
const LARGEURS: Record<Largeur, number> = { ordinateur: 1080, telephone: 390 };

/** Le cadre : la page à sa vraie largeur, réduite pour tenir. Ses points de rupture restent les bons. */
export function CadrePublic({ page, largeur, sombre, pleine, essai }: { page: PageStatut; largeur: Largeur; sombre: boolean; pleine?: boolean; essai?: Essai | undefined }) {
  const e = useMaquette();
  const incidents = essai?.incidents ?? e.incidents;
  const maintenances = essai?.maintenances ?? e.maintenances;
  const html = useMemo(() => composer(page, incidents, maintenances, sombre, largeur === "telephone"), [page, incidents, maintenances, sombre, largeur]);
  const [taille, setTaille] = useState({ hauteur: 900, echelle: 1, marge: 0 });
  const cadre = useRef<HTMLIFrameElement>(null);
  const mesurer = (zone: HTMLElement | null) => {
    if (!zone || pleine) return undefined;
    // La largeur disponible et la hauteur du document ne sont connues que du navigateur.
    const lire = () => {
      const doc = cadre.current?.contentDocument;
      const hauteur = doc?.body ? Math.max(doc.body.scrollHeight, 300) : 900;
      const echelle = Math.min(1, zone.clientWidth / LARGEURS[largeur]);
      const marge = Math.max(0, Math.round((zone.clientWidth - LARGEURS[largeur]) / 2));
      setTaille((t) => (t.hauteur === hauteur && t.echelle === echelle && t.marge === marge ? t : { hauteur, echelle, marge }));
    };
    const suivi = new ResizeObserver(lire);
    suivi.observe(zone);
    const c = cadre.current;
    c?.addEventListener("load", lire);
    return () => { suivi.disconnect(); c?.removeEventListener("load", lire); };
  };
  if (pleine) return <iframe title={`Page publique « ${page.titre} »`} srcDoc={html.replace("html{overflow:hidden}", "")} className="block h-full w-full border-0" />;
  return (
    <div key={largeur} ref={mesurer} className="relative overflow-hidden" style={{ height: taille.hauteur * taille.echelle }}>
      <iframe ref={cadre} title={`Aperçu de la page publique « ${page.titre} »`} srcDoc={html} tabIndex={-1} className="absolute top-0 origin-top-left border-0" style={{ left: taille.marge, width: LARGEURS[largeur], height: taille.hauteur, transform: taille.echelle < 1 ? `scale(${taille.echelle})` : undefined }} />
    </div>
  );
}

/** L'aperçu et ses deux réglages de vue, qui ne changent rien à la page. */
export function ApercuPublic({ page, depart = "ordinateur", fixe, essai }: { page: PageStatut; depart?: Largeur; fixe?: boolean; essai?: Essai }) {
  const { theme } = useMaquette();
  const { isMobile } = useSidebar();
  const [largeur, setLargeur] = useState<Largeur>(isMobile ? "telephone" : depart);
  const [mode, setMode] = useState(theme === "sombre" ? "sombre" : "clair");
  // Un thème imposé par la page l'emporte sur le navigateur simulé.
  const vu = page.theme === "auto" ? mode : page.theme;
  return (
    <section aria-label="Aperçu de la page publique" className="min-w-0 overflow-hidden rounded-lg bg-kumo-elevated ring ring-kumo-line">
      <div className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
        <h2 className="m-0 text-sm font-medium text-kumo-default">Aperçu</h2>
        <div className="flex items-center gap-2">
          {!fixe && <Tabs size="sm" value={largeur} onValueChange={(v) => setLargeur(v as Largeur)} tabs={[{ value: "ordinateur", label: <Vue icone={<DesktopIcon size={14} />} nom="Ordinateur" /> }, { value: "telephone", label: <Vue icone={<DeviceMobileIcon size={14} />} nom="Téléphone" /> }]} />}
          {page.theme === "auto" ? <Tabs size="sm" value={mode} onValueChange={setMode} tabs={[{ value: "clair", label: <Vue icone={<SunIcon size={14} />} nom="Clair" /> }, { value: "sombre", label: <Vue icone={<MoonIcon size={14} />} nom="Sombre" /> }]} /> : <span className="text-sm text-kumo-subtle">Thème imposé : {page.theme}</span>}
        </div>
      </div>
      <div className={cn("max-h-[760px] overflow-y-auto border-t border-kumo-line", vu === "sombre" ? "bg-[#161616]" : "bg-[#fafafa]")} tabIndex={0} role="region" aria-label="Page publique, défilement">
        <CadrePublic key={vu} page={page} largeur={largeur} sombre={vu === "sombre"} essai={essai} />
      </div>
    </section>
  );
}

const Vue = ({ icone: dessin, nom }: { icone: React.ReactNode; nom: string }) => <span className="inline-flex items-center gap-1.5">{dessin}<span className="max-sm:sr-only">{nom}</span></span>;
