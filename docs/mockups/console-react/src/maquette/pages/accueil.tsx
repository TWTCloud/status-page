import { Button, LinkButton, cn } from "@cloudflare/kumo";
import { ArrowsClockwiseIcon, BroadcastIcon, CheckCircleIcon, CheckIcon, CircleDashedIcon, HardDrivesIcon, PlusIcon, WarningDiamondIcon, WarningOctagonIcon, type Icon } from "@phosphor-icons/react";
import type { ReactNode } from "react";
import { BadgeIncident, BadgeMoniteur, BadgePage, Barres, Cadre, Carte, EnTete, Lecture, Page, pourcent } from "../composants.tsx";
import type { Permission } from "../donnees.ts";
import { annoncer, modifier, useDroits, useMaquette, type EtapeDepart } from "../magasin.ts";
import { lien } from "../route.ts";
import { TYPES } from "../types-moniteur.ts";

export function Accueil() {
  const e = useMaquette();
  const { peut } = useDroits();
  const simples = e.moniteurs.filter((m) => m.type !== "group");
  const enPanne = simples.filter((m) => m.etat === "down");
  const sansDonnees = simples.filter((m) => m.etat === "unknown");
  const lisible = !e.situations.includes("echec") && !e.situations.includes("chargement");
  const titre = !lisible ? "Accueil"
    : simples.length === 0 ? "Rien n’est surveillé pour le moment"
      : enPanne.length === 1 ? `« ${enPanne[0]!.nom} » est en panne`
        : enPanne.length > 1 ? `${enPanne.length} moniteurs sont en panne`
          : sansDonnees.length > 0 ? `${sansDonnees.length === 1 ? "1 moniteur ne donne" : `${sansDonnees.length} moniteurs ne donnent`} plus de nouvelles`
            : "Tous les moniteurs répondent";
  const actifs = simples.filter((m) => m.etat !== "paused").length;
  const texte = !lisible ? undefined
    : simples.length === 0 ? "Ajoutez un moniteur : Status Page vérifie qu’un site, une machine ou un service répond, et vous prévient sinon."
      : `${actifs} moniteurs actifs, ${simples.length - actifs} en pause. Dernière vérification il y a 8 s.`;
  return (
    <Page>
      <EnTete
        titre={titre}
        texte={texte}
        actions={
          <>
            {peut("manage_incidents") && simples.length > 0 && <LinkButton href={lien("/incidents/nouveau")} variant="secondary">Déclarer un incident</LinkButton>}
            {peut("manage_monitors") && !(e.premiersPas.visible && e.moniteurs.length === 0) && <LinkButton href={lien("/moniteurs/nouveau")} variant="primary" icon={PlusIcon}>Ajouter un moniteur</LinkButton>}
          </>
        }
      />
      <Lecture quoi="l’état de vos moniteurs">
        <div className="flex flex-col gap-6">
          <ATraiter />
          <PremiersPas />
          {simples.length > 0 && (
            <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
              <ListeMoniteurs />
              <div className="flex min-w-0 flex-col gap-6"><PagesPubliques /><Prochaines /></div>
            </div>
          )}
        </div>
      </Lecture>
    </Page>
  );
}

/* --------------------------------------------------------------------- À traiter */

/** Seulement ce qui demande une décision. Quand il n'y a rien, le bloc n'existe pas. */
function ATraiter() {
  const e = useMaquette();
  const { peut, plateforme } = useDroits();
  const lignes: { cle: string; icone: Icon; grave?: boolean; titre: string; texte: string; actions: ReactNode }[] = [];
  for (const m of e.moniteurs.filter((x) => x.etat === "down" && x.type !== "group"))
    lignes.push({
      cle: `m${m.id}`, icone: WarningOctagonIcon, grave: true, titre: `${m.nom} : en panne ${m.depuis}`, texte: m.message ?? "Le moniteur ne répond plus.",
      actions: <LinkButton href={lien(`/moniteurs/${m.id}`)} size="sm" variant="secondary">Voir le moniteur</LinkButton>,
    });
  for (const c of e.collecteurs.filter((x) => x.etat === "horsligne")) {
    const touches = e.moniteurs.filter((m) => m.collecteur === c.id).length;
    lignes.push({ cle: `c${c.id}`, icone: HardDrivesIcon, grave: true, titre: `Collecteur « ${c.nom} » hors ligne`, texte: `Dernier contact ${c.contact}. ${touches === 1 ? "1 moniteur n’est" : `${touches} moniteurs ne sont`} plus vérifié${touches === 1 ? "" : "s"}.`, actions: <LinkButton href={lien(`/collecteurs/${c.id}`)} size="sm" variant="secondary">Voir le collecteur</LinkButton> });
  }
  for (const i of e.incidents.filter((x) => x.etat !== "resolved"))
    lignes.push({
      cle: `i${i.id}`, icone: WarningDiamondIcon, titre: i.titre,
      texte: i.publie ? `Publié ${i.debut}. Dernière mise à jour ${i.mises[0]?.quand}.` : i.automatique ? "Brouillon préparé par Status Page. Vos visiteurs ne le voient pas encore." : `Brouillon commencé ${i.debut}. Vos visiteurs ne le voient pas.`,
      actions: <LinkButton href={lien(`/incidents/${i.id}`)} size="sm" variant="secondary">{!peut("manage_incidents") ? "Lire" : i.publie ? "Donner des nouvelles" : "Relire et publier"}</LinkButton>,
    });
  if (plateforme && e.majDisponible)
    lignes.push({ cle: "maj", icone: ArrowsClockwiseIcon, titre: `Status Page ${e.majDisponible} est disponible`, texte: `Version installée : ${e.version}.`, actions: <LinkButton href={lien("/plateforme/mises-a-jour")} size="sm" variant="secondary">Voir les nouveautés</LinkButton> });
  if (lignes.length === 0) return null;
  return (
    <Carte titre="À traiter" corps="p-0">
      {lignes.map((l) => (
        <div key={l.cle} className="flex flex-wrap items-center gap-x-3.5 gap-y-3 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
          <l.icone size={20} weight={l.grave ? "fill" : "regular"} className={cn("shrink-0", l.grave ? "text-kumo-danger" : "text-kumo-subtle")} />
          <div className="min-w-0 flex-1 basis-56">
            <div className="text-base font-medium break-words text-kumo-default">{l.titre}</div>
            <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{l.texte}</div>
          </div>
          <div className="max-sm:pl-8.5">{l.actions}</div>
        </div>
      ))}
    </Carte>
  );
}

/* ------------------------------------------------------------------ Premiers pas */

const ETAPES: { id: EtapeDepart; titre: string; texte: string; vers: string; droit?: Permission }[] = [
  { id: "moniteur", titre: "Créer un premier moniteur", texte: "Un site, une machine ou un service à vérifier.", vers: "/moniteurs/nouveau" },
  { id: "smtp", titre: "Configurer l’envoi d’e-mails", texte: "Pour les alertes, les invitations et les mots de passe oubliés.", vers: "/plateforme/reglages/e-mails" },
  { id: "page", titre: "Publier une page de statut", texte: "Ce que vos utilisateurs consultent pendant une panne.", vers: "/pages" },
  { id: "collecteur", titre: "Installer un collecteur sur une autre machine", texte: "Pour surveiller un réseau privé ou un autre site.", vers: "/collecteurs/nouveau" },
  { id: "telegram", titre: "Ajouter Telegram", texte: "Pour recevoir les alertes sur téléphone.", vers: "/notifications/nouveau?type=telegram" },
  { id: "oidc", titre: "Connecter un fournisseur OpenID Connect", texte: "Pour se connecter avec le compte de l’entreprise.", vers: "/plateforme/reglages/connexion" },
];

function PremiersPas() {
  const { premiersPas } = useMaquette();
  const { plateforme } = useDroits();
  if (!premiersPas.visible || !plateforme) return null;
  const { faits } = premiersPas;
  return (
    <Carte
      titre="Premiers pas"
      texte={faits.length === 0 ? "Commencez par le premier. Les autres peuvent attendre." : `${faits.length} sur ${ETAPES.length} terminé${faits.length > 1 ? "s" : ""}. Le reste est facultatif.`}
      commande={<Button size="sm" variant="ghost" onClick={() => { modifier({ premiersPas: { ...premiersPas, visible: false } }); annoncer("Premiers pas masqués", "Ces réglages restent accessibles par le menu."); }}>Masquer</Button>}
      corps="p-0"
    >
      <ul className="m-0 list-none p-0">
        {ETAPES.map((etape, i) => {
          const fait = faits.includes(etape.id);
          const suivante = !fait && ETAPES.findIndex((x) => !faits.includes(x.id)) === i;
          return (
            <li key={etape.id} className="flex items-center gap-3.5 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
              {fait ? <CheckCircleIcon size={20} weight="fill" className="shrink-0 text-kumo-success" /> : <CircleDashedIcon size={20} className="shrink-0 text-kumo-subtle" />}
              <div className="min-w-0 flex-1">
                <div className={cn("text-base font-medium", fait ? "text-kumo-subtle" : "text-kumo-default")}>{etape.titre}<span className="sr-only">{fait ? ", terminé" : ", à faire"}</span></div>
                <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{etape.texte}</div>
              </div>
              {fait ? <span className="inline-flex items-center gap-1.5 text-sm text-kumo-subtle"><CheckIcon size={13} />Terminé</span> : <LinkButton href={lien(etape.vers)} size="sm" variant={suivante ? "primary" : "secondary"} aria-label={`Commencer : ${etape.titre}`}>Commencer</LinkButton>}
            </li>
          );
        })}
      </ul>
    </Carte>
  );
}

/* ------------------------------------------------------------------------ Listes */

const RANG = { down: 0, unknown: 1, pending: 2, maintenance: 3, up: 4, paused: 5 } as const;

function ListeMoniteurs() {
  const { moniteurs } = useMaquette();
  const simples = moniteurs.filter((m) => m.type !== "group").sort((a, b) => RANG[a.etat] - RANG[b.etat] || (a.dispo.j1 ?? 101) - (b.dispo.j1 ?? 101));
  return (
    <Carte titre="Moniteurs" commande={<LinkButton href={lien("/moniteurs")} size="sm" variant="ghost">Tout voir</LinkButton>} corps="p-0" {...(simples.length > 8 ? { pied: `${simples.length - 8} autres moniteurs` } : {})}>
      <ul className="m-0 list-none p-0">
        {simples.slice(0, 8).map((m) => {
          const Icone = TYPES[m.type].icone;
          return (
            <li key={m.id} className="relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
              <Cadre taille="sm"><Icone size={15} /></Cadre>
              <a href={lien(`/moniteurs/${m.id}`)} className="min-w-0 flex-1 truncate text-base text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{m.nom}</a>
              <Barres etats={m.recents} className="max-sm:hidden" />
              <span className="chiffres w-14 text-right text-sm text-kumo-subtle max-sm:hidden">{pourcent(m.dispo.j1)}</span>
              <span className="flex w-[104px] justify-end"><BadgeMoniteur etat={m.etat} /></span>
            </li>
          );
        })}
      </ul>
    </Carte>
  );
}

function PagesPubliques() {
  const e = useMaquette();
  const { peut } = useDroits();
  return (
    <Carte titre="Pages de statut" commande={<LinkButton href={lien("/pages")} size="sm" variant="ghost">Tout voir</LinkButton>} corps="p-0">
      {e.pages.length === 0 ? (
        <p className="m-0 px-4 py-5 text-sm text-kumo-subtle">Aucune page. {peut("manage_pages") && <a className="text-kumo-link" href={lien("/pages/nouvelle")}>Créer une page</a>}</p>
      ) : (
        <ul className="m-0 list-none p-0">
          {e.pages.map((p) => {
            const incident = e.incidents.find((i) => i.page === p.id && i.publie && i.etat !== "resolved");
            return (
              <li key={p.id} className="relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
                <Cadre taille="sm"><BroadcastIcon size={15} /></Cadre>
                <span className="min-w-0 flex-1">
                  <a href={lien(`/pages/${p.id}`)} className="block truncate text-base text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{p.titre}</a>
                  <span className="block truncate text-sm text-kumo-subtle">{!p.publiee ? "Pas encore visible" : incident ? "1 incident affiché" : "Aucun incident affiché"}</span>
                </span>
                {incident ? <BadgeIncident etat={incident.etat} /> : <BadgePage publiee={p.publiee} />}
              </li>
            );
          })}
        </ul>
      )}
    </Carte>
  );
}

function Prochaines() {
  const { maintenances } = useMaquette();
  const prochaines = maintenances.filter((m) => m.active && m.semaine.length > 0);
  if (prochaines.length === 0) return null;
  return (
    <Carte titre="Maintenances de la semaine" commande={<LinkButton href={lien("/maintenances")} size="sm" variant="ghost">Calendrier</LinkButton>} corps="p-0">
      <ul className="m-0 list-none p-0">
        {prochaines.map((m) => (
          <li key={m.id} className="relative border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
            <a href={lien(`/maintenances/${m.id}`)} className="block truncate text-base text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{m.nom}</a>
            <span className="block text-sm text-kumo-subtle">{m.resume}</span>
          </li>
        ))}
      </ul>
    </Carte>
  );
}
