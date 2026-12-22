import { Badge, Button, DropdownMenu, InputGroup, LayerCard, LinkButton, Select, Table, Toolbar, cn, useSidebar } from "@cloudflare/kumo";
import {
  ArrowSquareOutIcon, CaretRightIcon, CheckCircleIcon, CopySimpleIcon, DotsThreeIcon, EyeIcon, FunnelSimpleIcon, LightningIcon, MagnifyingGlassIcon, PauseIcon, PencilSimpleIcon, PlayIcon, PlusIcon, PulseIcon, TagIcon, TrashIcon, WarningOctagonIcon, XIcon,
} from "@phosphor-icons/react";
import { Fragment, useMemo, useState } from "react";
import {
  BadgeMoniteur, Barres, Cadre, Carte, Confirmation, Copiable, Details, ETATS_MONITEUR, EnTete, Introuvable, Lecture, Onglets, Page, Vide, pourcent,
} from "../composants.tsx";
import { PERIODES, mesures, type EtatMoniteur, type Moniteur, type Periode } from "../donnees.ts";
import { CourbeReponse, duree } from "../graphique.tsx";
import { annoncer, modifier, nomCollecteur, nouvelId, pauser, retirer, useDroits, useMaquette } from "../magasin.ts";
import { aller, lien, useRoute } from "../route.ts";
import { ORDRE_TYPES, TYPES } from "../types-moniteur.ts";
import { FormulaireMoniteur } from "./moniteur-formulaire.tsx";

const simplifier = (t: string) => t.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "");
const RANG: Record<EtatMoniteur, number> = { down: 0, unknown: 1, pending: 2, maintenance: 3, up: 4, paused: 5 };

/* ------------------------------------------------------------------------- Liste */

export function Moniteurs() {
  const e = useMaquette();
  const { peut } = useDroits();
  const { isMobile } = useSidebar();
  const [texte, setTexte] = useState("");
  const [etat, setEtat] = useState("tous");
  const [type, setType] = useState("tous");
  const [etiquette, setEtiquette] = useState("toutes");
  const [choisis, setChoisis] = useState<number[]>([]);
  const [replies, setReplies] = useState<number[]>([]);
  const [supprimer, setSupprimer] = useState<Moniteur | null>(null);

  const filtre = texte.trim() !== "" || etat !== "tous" || type !== "tous" || etiquette !== "toutes";
  const etiquettes = [...new Set(e.moniteurs.flatMap((m) => m.etiquettes))].sort();
  const visibles = useMemo(() => {
    const cherche = simplifier(texte.trim());
    return e.moniteurs
      .filter((m) => (etat === "tous" || m.etat === etat) && (type === "tous" || m.type === type) && (etiquette === "toutes" || m.etiquettes.includes(etiquette)) && (!cherche || simplifier(`${m.nom} ${m.cible}`).includes(cherche)))
      .sort((a, b) => RANG[a.etat] - RANG[b.etat]);
  }, [e.moniteurs, texte, etat, type, etiquette]);
  // Avec un filtre, les groupes n'aident plus : chaque résultat est montré à plat.
  const racines = filtre ? visibles : visibles.filter((m) => m.groupe === undefined);
  const enfants = (id: number) => (filtre ? [] : visibles.filter((m) => m.groupe === id));
  const selection = e.moniteurs.filter((m) => choisis.includes(m.id));
  const basculer = (id: number) => setChoisis((c) => (c.includes(id) ? c.filter((x) => x !== id) : [...c, id]));
  const agir = peut("operate_monitors");
  const effacer = () => { setTexte(""); setEtat("tous"); setType("tous"); setEtiquette("toutes"); };
  const enPause = (pause: boolean) => {
    pauser(choisis, pause);
    annoncer(pause ? "Moniteurs en pause" : "Moniteurs repris", `${selection.length} moniteur${selection.length > 1 ? "s" : ""}`);
    setChoisis([]);
  };
  const simples = e.moniteurs.filter((m) => m.type !== "group");
  const compte = (x: EtatMoniteur) => simples.filter((m) => m.etat === x).length;

  return (
    <Page>
      <EnTete
        titre="Moniteurs"
        texte="Un moniteur contrôle un site, un serveur ou un service à intervalles réguliers."
        actions={peut("manage_monitors") && e.moniteurs.length > 0 && <LinkButton href={lien("/moniteurs/nouveau")} variant="primary" icon={PlusIcon}>Ajouter un moniteur</LinkButton>}
      />
      <Lecture quoi="les moniteurs">
        {e.moniteurs.length === 0 ? (
          <Vide icone={<PulseIcon size={40} className="text-kumo-subtle" />} titre="Aucun moniteur" texte={peut("manage_monitors") ? "Commencez par l’adresse de votre site : Status Page la vérifie chaque minute et vous prévient si elle ne répond plus." : "Personne n’a encore ajouté de moniteur dans cette organisation."}>
            {peut("manage_monitors") && <LinkButton href={lien("/moniteurs/nouveau")} variant="primary">Ajouter un moniteur</LinkButton>}
          </Vide>
        ) : (
          <>
            <Toolbar className="mb-4 w-full">
              <Toolbar.InputGroup aria-label="Rechercher un moniteur" className="min-w-0 flex-1">
                <InputGroup.Addon><MagnifyingGlassIcon /></InputGroup.Addon>
                <InputGroup.Input placeholder="Nom ou adresse" value={texte} onChange={(ev) => setTexte(ev.target.value)} />
              </Toolbar.InputGroup>
              <Select aria-label="Filtrer par état" value={etat} onValueChange={(v) => setEtat(String(v))} render={<Toolbar.Button icon={FunnelSimpleIcon} className="max-sm:[&>span]:hidden" />}
                items={{ tous: "Tous les états", ...Object.fromEntries(Object.entries(ETATS_MONITEUR).map(([k, x]) => [k, x.libelle])) }} />
              {!isMobile && <Select aria-label="Filtrer par type" value={type} onValueChange={(v) => setType(String(v))} render={<Toolbar.Button icon={PulseIcon} />}
                items={{ tous: "Tous les types", ...Object.fromEntries(ORDRE_TYPES.filter((t) => e.moniteurs.some((m) => m.type === t)).map((t) => [t, TYPES[t].nom])) }} />}
              {!isMobile && <Select aria-label="Filtrer par étiquette" value={etiquette} onValueChange={(v) => setEtiquette(String(v))} render={<Toolbar.Button icon={TagIcon} />}
                items={{ toutes: "Toutes les étiquettes", ...Object.fromEntries(etiquettes.map((x) => [x, x])) }} />}
            </Toolbar>
            <LayerCard>
              <LayerCard.Secondary className="flex min-h-[56px] flex-wrap items-center justify-between gap-x-4 gap-y-2 py-3 font-normal">
                {selection.length > 0 ? (
                  <>
                    <span className="flex items-center gap-2 text-sm text-kumo-default">
                      <Button variant="ghost" size="xs" shape="square" icon={XIcon} aria-label="Annuler la sélection" onClick={() => setChoisis([])} />
                      {selection.length} {selection.length > 1 ? "moniteurs sélectionnés" : "moniteur sélectionné"}
                    </span>
                    <span className="flex gap-2">
                      <Button size="sm" variant="secondary" icon={PauseIcon} onClick={() => enPause(true)}>Mettre en pause</Button>
                      <Button size="sm" variant="secondary" icon={PlayIcon} onClick={() => enPause(false)}>Reprendre</Button>
                    </span>
                  </>
                ) : (
                  <span className="chiffres text-sm text-kumo-subtle">
                    {(["down", "unknown", "pending", "up", "maintenance", "paused"] as const).filter((x) => compte(x) > 0).map((x, i) => (
                      <Fragment key={x}>
                        {i > 0 && ", "}
                        <button type="button" aria-pressed={etat === x} onClick={() => setEtat(etat === x ? "tous" : x)} className={cn("cursor-pointer rounded hover:text-kumo-default hover:underline focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none", etat === x && "font-medium text-kumo-default underline")}>
                          {compte(x)} {ETATS_MONITEUR[x].libelle.toLowerCase()}{x === "up" && compte(x) > 1 ? "s" : ""}
                        </button>
                      </Fragment>
                    ))}
                  </span>
                )}
              </LayerCard.Secondary>
              <LayerCard.Primary className="@container overflow-hidden p-0">
                {visibles.length === 0 ? (
                  <div className="flex flex-col items-center gap-3 px-6 py-14 text-center">
                    <p className="m-0 text-base text-kumo-subtle">Aucun moniteur ne correspond à cette recherche.</p>
                    <Button size="sm" onClick={effacer}>Tout afficher</Button>
                  </div>
                ) : (
                  <>
                    <div className="@max-[820px]:hidden">
                      <Table className="tableau">
                        <Table.Header variant="compact">
                          <Table.Row>
                            {agir && <Table.CheckHead aria-label="Tout sélectionner" checked={visibles.every((m) => choisis.includes(m.id))} indeterminate={choisis.length > 0 && !visibles.every((m) => choisis.includes(m.id))} onCheckedChange={(v) => setChoisis(v ? visibles.map((m) => m.id) : [])} />}
                            <Table.Head>Moniteur</Table.Head>
                            <Table.Head>État</Table.Head>
                            <Table.Head>30 dernières vérifications</Table.Head>
                            <Table.Head>Sur 24 h</Table.Head>
                            <Table.Head className="@max-[980px]:hidden">Vérifié depuis</Table.Head>
                            <Table.Head><span className="sr-only">Actions</span></Table.Head>
                          </Table.Row>
                        </Table.Header>
                        <Table.Body>
                          {racines.map((m) => (
                            <Fragment key={m.id}>
                              <Rangee m={m} choix={agir ? { actif: choisis.includes(m.id), basculer: () => basculer(m.id) } : undefined} supprimer={() => setSupprimer(m)}
                                pli={m.type === "group" && !filtre ? { ouvert: !replies.includes(m.id), basculer: () => setReplies((r) => (r.includes(m.id) ? r.filter((x) => x !== m.id) : [...r, m.id])) } : undefined} />
                              {!replies.includes(m.id) && enfants(m.id).map((x) => <Rangee key={x.id} m={x} enfant choix={agir ? { actif: choisis.includes(x.id), basculer: () => basculer(x.id) } : undefined} supprimer={() => setSupprimer(x)} />)}
                            </Fragment>
                          ))}
                        </Table.Body>
                      </Table>
                    </div>
                    <ul className="m-0 list-none p-0 @min-[820px]:hidden">
                      {racines.flatMap((m) => [m, ...enfants(m.id)]).map((m) => <RangeeMobile key={m.id} m={m} enfant={m.groupe !== undefined && !filtre} supprimer={() => setSupprimer(m)} />)}
                    </ul>
                  </>
                )}
              </LayerCard.Primary>
            </LayerCard>
          </>
        )}
      </Lecture>
      <SupprimerMoniteur m={supprimer} fermer={() => setSupprimer(null)} />
    </Page>
  );
}

function Rangee({ m, enfant, choix, pli, supprimer }: { m: Moniteur; enfant?: boolean; choix?: { actif: boolean; basculer: () => void } | undefined; pli?: { ouvert: boolean; basculer: () => void } | undefined; supprimer: () => void }) {
  const e = useMaquette();
  const Icone = TYPES[m.type].icone;
  return (
    <Table.Row variant={choix?.actif ? "selected" : "default"} className="cursor-pointer" onClick={(ev) => { if (!(ev.target as HTMLElement).closest("a,button,input,label,[role=checkbox],[role=menu]")) aller(`/moniteurs/${m.id}`); }}>
      {choix && <Table.CheckCell aria-label={`Sélectionner ${m.nom}`} checked={choix.actif} onCheckedChange={choix.basculer} />}
      <Table.Cell>
        <span className={cn("flex items-center gap-3", enfant && "pl-8")}>
          <Cadre><Icone size={18} /></Cadre>
          <span className="min-w-0">
            <span className="flex items-center gap-1">
              <a href={lien(`/moniteurs/${m.id}`)} className="font-medium whitespace-nowrap text-kumo-default no-underline hover:underline">{m.nom}</a>
              {pli && <Button variant="ghost" size="xs" shape="square" aria-label={pli.ouvert ? `Replier ${m.nom}` : `Déplier ${m.nom}`} aria-expanded={pli.ouvert} onClick={pli.basculer}><CaretRightIcon size={12} className={cn("transition-transform duration-200", pli.ouvert && "rotate-90")} /></Button>}
            </span>
            <span className={cn("block max-w-72 truncate text-sm text-kumo-subtle", m.type !== "group" && m.type !== "push" && m.type !== "dns" && "donnee")} title={m.cible}>{m.cible}</span>
          </span>
        </span>
      </Table.Cell>
      <Table.Cell>
        <BadgeMoniteur etat={m.etat} />
        <span className="mt-1 block text-sm whitespace-nowrap text-kumo-subtle">{m.depuis}</span>
      </Table.Cell>
      <Table.Cell>
        <Barres etats={m.recents} />
      </Table.Cell>
      <Table.Cell><span className="chiffres whitespace-nowrap text-kumo-default">{pourcent(m.dispo.j1)}</span></Table.Cell>
      <Table.Cell className="@max-[980px]:hidden"><span className="whitespace-nowrap text-kumo-subtle">{m.type === "group" ? "–" : nomCollecteur(e, m.collecteur)}</span></Table.Cell>
      <Table.Cell><span className="flex justify-end"><MenuMoniteur m={m} supprimer={supprimer} /></span></Table.Cell>
    </Table.Row>
  );
}

function RangeeMobile({ m, enfant, supprimer }: { m: Moniteur; enfant: boolean; supprimer: () => void }) {
  const Icone = TYPES[m.type].icone;
  return (
    <li className={cn("relative flex items-start gap-3 border-t border-kumo-hairline py-3.5 pr-2 pl-4 first:border-t-0", enfant && "pl-10")}>
      <Cadre><Icone size={18} /></Cadre>
      <div className="min-w-0 flex-1">
        <a href={lien(`/moniteurs/${m.id}`)} className="block font-medium text-kumo-default no-underline after:absolute after:inset-0">{m.nom}</a>
        <div className="mt-0.5 truncate text-sm text-kumo-subtle">{m.cible}</div>
        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1.5"><BadgeMoniteur etat={m.etat} /><span className="text-sm text-kumo-subtle">{m.depuis}</span></div>
      </div>
      <div className="relative z-1"><MenuMoniteur m={m} supprimer={supprimer} /></div>
    </li>
  );
}

/** Teste et annonce le résultat. Le moteur ne teste à la demande que depuis le collecteur local. */
function tester(m: Moniteur) {
  annoncer(`Test de ${m.nom}`, "Réponse attendue dans quelques secondes.", "info");
  window.setTimeout(() => (m.etat === "down" ? annoncer(`${m.nom} ne répond pas`, m.message, "error") : annoncer(`${m.nom} répond`, m.latence ? `En ${duree(m.latence)}.` : undefined)), 1600);
}
const testable = (m: Moniteur) => m.collecteur === 1 && m.type !== "push" && m.type !== "group";

function cloner(m: Moniteur) {
  const id = nouvelId();
  modifier((e) => ({ moniteurs: [...e.moniteurs, { ...m, id, nom: `${m.nom} (copie)`, etat: "paused", depuis: "à l’instant", latence: null, dispo: { j1: null, j7: null, j30: null, an: null }, recents: m.recents.map(() => "paused" as const) }] }));
  annoncer("Copie créée, en pause", "Les mots de passe ne sont pas copiés. Vérifiez les réglages, puis reprenez-la.");
  aller(`/moniteurs/${id}/reglages`);
}

function MenuMoniteur({ m, supprimer, sansFiche }: { m: Moniteur; supprimer: () => void; sansFiche?: boolean }) {
  const { peut } = useDroits();
  if (sansFiche && !peut("manage_monitors")) return null;
  return (
    <DropdownMenu>
      <DropdownMenu.Trigger render={<Button data-petit variant={sansFiche ? "secondary" : "ghost"} {...(sansFiche ? {} : { size: "sm" as const })} shape="square" aria-label={`Autres actions pour ${m.nom}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
      <DropdownMenu.Content align="end" className="min-w-56">
        {!sansFiche && <DropdownMenu.LinkItem href={lien(`/moniteurs/${m.id}`)} icon={EyeIcon}>Voir la fiche</DropdownMenu.LinkItem>}
        {!sansFiche && peut("operate_monitors") && testable(m) && m.etat !== "paused" && <DropdownMenu.Item icon={LightningIcon} onClick={() => tester(m)}>Tester maintenant</DropdownMenu.Item>}
        {!sansFiche && peut("operate_monitors") && <DropdownMenu.Item icon={m.etat === "paused" ? PlayIcon : PauseIcon} onClick={() => { pauser([m.id], m.etat !== "paused"); annoncer(m.etat === "paused" ? `${m.nom} reprend` : `${m.nom} est en pause`); }}>{m.etat === "paused" ? "Reprendre" : "Mettre en pause"}</DropdownMenu.Item>}
        {peut("manage_monitors") && (
          <>
            {!sansFiche && <DropdownMenu.Separator />}
            {!sansFiche && <DropdownMenu.LinkItem href={lien(`/moniteurs/${m.id}/reglages`)} icon={PencilSimpleIcon}>Modifier</DropdownMenu.LinkItem>}
            <DropdownMenu.Item icon={CopySimpleIcon} onClick={() => cloner(m)}>Dupliquer</DropdownMenu.Item>
            <DropdownMenu.Separator />
            <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={supprimer}>Supprimer…</DropdownMenu.Item>
          </>
        )}
      </DropdownMenu.Content>
    </DropdownMenu>
  );
}

function SupprimerMoniteur({ m, fermer, apres }: { m: Moniteur | null; fermer: () => void; apres?: () => void }) {
  const e = useMaquette();
  const [garde, setGarde] = useState(m);
  if (m && m !== garde) setGarde(m);
  const pages = e.pages.filter((p) => p.composants.some((c) => c.moniteur === garde?.id));
  const enfants = e.moniteurs.filter((x) => x.groupe === garde?.id).length;
  return (
    <Confirmation
      ouvert={m !== null} fermer={fermer} danger titre={`Supprimer « ${garde?.nom ?? ""} » ?`} action="Supprimer le moniteur"
      texte={
        <>
          Son historique de mesures est effacé, sans retour possible.
          {pages.length > 0 && <> Il disparaît aussi {pages.length === 1 ? "de la page de statut" : "des pages de statut"} {pages.map((p) => `« ${p.titre} »`).join(" et ")}.</>}
          {enfants > 0 && <> Les {enfants} moniteurs du groupe sont conservés.</>}
        </>
      }
      surAction={() => {
        if (!garde) return;
        retirer("moniteurs", garde.id);
        modifier((x) => ({ moniteurs: x.moniteurs.map((y) => { if (y.groupe !== garde.id) return y; const { groupe: _, ...reste } = y; return reste; }), pages: x.pages.map((p) => ({ ...p, composants: p.composants.filter((c) => c.moniteur !== garde.id) })) }));
        annoncer("Moniteur supprimé", garde.nom);
        apres?.();
      }}
    />
  );
}

/* ------------------------------------------------------------------------- Fiche */

export function FicheMoniteur() {
  const { segments } = useRoute();
  const e = useMaquette();
  const { peut } = useDroits();
  const [supprimer, setSupprimer] = useState(false);
  const m = e.moniteurs.find((x) => x.id === Number(segments[1]));
  if (!m) return <Introuvable titre="Ce moniteur n’existe pas" retour="/moniteurs" libelle="Voir les moniteurs" />;
  const onglet = segments[2] ?? "";
  const t = TYPES[m.type];
  const web = /^https?:/.test(m.cible);
  return (
    <Page>
      <EnTete
        titre={m.nom}
        etiquette={<BadgeMoniteur etat={m.etat} />}
        texte={
          <span className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <span>{t.nom}</span>
            {m.type !== "group" && <><span aria-hidden="true">·</span>{web ? <a href={m.cible} target="_blank" rel="noreferrer" className="donnee inline-flex items-center gap-1 text-kumo-subtle hover:text-kumo-default">{m.cible}<ArrowSquareOutIcon size={13} /></a> : <span className="donnee whitespace-normal!">{m.cible}</span>}</>}
          </span>
        }
        actions={
          <>
            {peut("operate_monitors") && testable(m) && m.etat !== "paused" && <BoutonTester m={m} />}
            {peut("operate_monitors") && <Button variant="secondary" icon={m.etat === "paused" ? PlayIcon : PauseIcon} onClick={() => { pauser([m.id], m.etat !== "paused"); annoncer(m.etat === "paused" ? `${m.nom} reprend` : `${m.nom} est en pause`, m.etat === "paused" ? undefined : "Aucune vérification ni alerte jusqu’à la reprise."); }}><span className="whitespace-nowrap">{m.etat === "paused" ? "Reprendre" : "Mettre en pause"}</span></Button>}
            <MenuMoniteur m={m} supprimer={() => setSupprimer(true)} sansFiche />
          </>
        }
      />
      <div className="mb-6">
        <Onglets base={`/moniteurs/${m.id}`} onglets={[{ id: "", titre: "Aperçu" }, ...(m.type === "group" ? [] : [{ id: "verifications", titre: "Vérifications" }]), ...(peut("manage_monitors") ? [{ id: "reglages", titre: "Réglages" }] : [])]} />
      </div>
      <Lecture quoi="ce moniteur" lignes={3}>
        {onglet === "reglages" && peut("manage_monitors") ? <FormulaireMoniteur key={m.id} moniteur={m} /> : onglet === "verifications" ? <Verifications m={m} /> : m.type === "group" ? <ApercuGroupe m={m} /> : <Apercu m={m} />}
      </Lecture>
      <SupprimerMoniteur m={supprimer ? m : null} fermer={() => setSupprimer(false)} apres={() => aller("/moniteurs")} />
    </Page>
  );
}

function BoutonTester({ m }: { m: Moniteur }) {
  const [cours, setCours] = useState(false);
  return (
    <Button variant="secondary" loading={cours} icon={LightningIcon} onClick={() => { setCours(true); tester(m); window.setTimeout(() => setCours(false), 1700); }}>
      {cours ? "Test en cours…" : <span className="whitespace-nowrap">Tester<span className="max-sm:hidden"> maintenant</span></span>}
    </Button>
  );
}

const CONSEILS: Partial<Record<EtatMoniteur, string>> = {
  down: "Status Page revérifie toutes les 60 secondes et vous préviendra au retour.",
  unknown: "Le collecteur ne donne plus de nouvelles : l’état réel n’est pas connu.",
};

function Situation({ m }: { m: Moniteur }) {
  const e = useMaquette();
  const { peut } = useDroits();
  if (m.etat !== "down" && m.etat !== "unknown") return null;
  const pages = e.pages.filter((p) => p.publiee && p.composants.some((c) => c.moniteur === m.id && c.publie));
  return (
    <div className="flex flex-wrap items-center gap-x-3.5 gap-y-3 rounded-lg bg-kumo-base px-4 py-3.5 ring ring-kumo-danger/45">
      <WarningOctagonIcon size={20} weight="fill" className="shrink-0 text-kumo-danger" />
      <div className="min-w-0 flex-1 basis-60">
        <div className="text-base font-medium text-kumo-default">{m.message ?? (m.etat === "unknown" ? `Aucun résultat ${m.depuis}` : "Aucune réponse")}</div>
        <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{CONSEILS[m.etat]}{m.etat === "down" && pages.length > 0 && ` La page « ${pages[0]!.titre} » montre la panne.`}</div>
      </div>
      {m.etat === "unknown" ? <LinkButton href={lien(`/collecteurs/${m.collecteur}`)} size="sm" variant="secondary">Voir le collecteur</LinkButton> : peut("manage_incidents") && <LinkButton href={lien(`/incidents/nouveau?moniteur=${m.id}`)} size="sm" variant="secondary">Déclarer un incident</LinkButton>}
    </div>
  );
}

function Apercu({ m }: { m: Moniteur }) {
  const e = useMaquette();
  const { peut } = useDroits();
  const [periode, setPeriode] = useState<Periode>("24h");
  const dispo = { "24h": m.dispo.j1, "7d": m.dispo.j7, "30d": m.dispo.j30, "1y": m.dispo.an }[periode];
  const canaux = e.canaux.filter((c) => m.canaux.includes(c.id));
  const pages = e.pages.filter((p) => p.composants.some((c) => c.moniteur === m.id));
  const push = m.type === "push";
  return (
    <div className="flex flex-col gap-6">
      <Situation m={m} />
      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_330px]">
        <div className="flex min-w-0 flex-col gap-6">
          <Carte
            titre={push ? "Disponibilité" : "Temps de réponse"}
            commande={<Select aria-label="Période" size="sm" value={periode} onValueChange={(v) => setPeriode(v as Periode)} items={Object.fromEntries(Object.entries(PERIODES).map(([k, p]) => [k, p.libelle]))} />}
          >
            <p className="m-0 mb-4 text-base text-kumo-subtle">Disponible <span className="chiffres font-medium text-kumo-default">{pourcent(dispo)}</span> du temps sur {periode === "1y" ? "un an" : periode === "24h" ? "24 heures" : periode === "7d" ? "7 jours" : "30 jours"}</p>
            {push ? <Barres etats={m.recents} className="h-8 w-full justify-between [&>span]:w-full" /> : <CourbeReponse mesures={mesures(m, periode)} periode={periode} />}
          </Carte>
          <Evenements m={m} />
        </div>
        <div className="flex min-w-0 flex-col gap-6">
          <Carte titre="Détails">
            <Details
              lignes={[
                { libelle: "Vérifié depuis", valeur: <a className="text-kumo-link" href={lien(`/collecteurs/${m.collecteur}`)}>{nomCollecteur(e, m.collecteur)}</a> },
                { libelle: push ? "Signal attendu" : "Fréquence", valeur: push ? "Toutes les 24 h" : m.intervalle >= 120 ? `Toutes les ${m.intervalle / 60} min` : `Toutes les ${m.intervalle} s` },
                { libelle: "Prévient", valeur: canaux.length ? canaux.map((c) => c.nom).join(", ") : <span className="text-kumo-subtle">Personne</span> },
                { libelle: "Affiché sur", valeur: pages.length ? pages.map((p, i) => <Fragment key={p.id}>{i > 0 && ", "}<a className="text-kumo-link" href={lien(`/pages/${p.id}`)}>{p.titre}</a></Fragment>) : <span className="text-kumo-subtle">Aucune page</span> },
                ...(m.etiquettes.length ? [{ libelle: "Étiquettes", valeur: <span className="flex flex-wrap gap-1.5">{m.etiquettes.map((x) => <Badge key={x} variant="outline">{x}</Badge>)}</span> }] : []),
              ]}
            />
          </Carte>
          {m.certificat && (
            <Carte titre="Certificat TLS">
              <Details
                lignes={[
                  { libelle: "Expire", valeur: <><span className={cn(m.certificat.jours <= 21 && "font-medium text-kumo-warning")}>dans {m.certificat.jours} jours</span><span className="block text-kumo-subtle">{m.certificat.expiration}</span></> },
                  { libelle: "Titulaire", valeur: <span className="donnee whitespace-normal! break-all">{m.certificat.titulaire}</span> },
                  { libelle: "Émetteur", valeur: m.certificat.emetteur },
                ]}
              />
            </Carte>
          )}
          {push && (
            <Carte titre="Envoyer le signal">
              <p className="m-0 mb-3 text-sm text-pretty text-kumo-subtle">À la fin de son travail, votre script envoie <code className="donnee">{'{"status":"up"}'}</code> à cette adresse, avec un jeton d’API de portée « Push ».</p>
              <Copiable valeur={`/api/v1/monitors/${m.id}/heartbeats`} />
              {peut("issue_tokens") && <div className="mt-4"><LinkButton href={lien(`/jetons?nouveau=push&moniteur=${m.id}`)} size="sm" variant="secondary">Créer un jeton</LinkButton></div>}
            </Carte>
          )}
        </div>
      </div>
    </div>
  );
}

function evenements(m: Moniteur): { etat: EtatMoniteur; quand: string; texte: string }[] {
  const base: { etat: EtatMoniteur; quand: string; texte: string }[] = [];
  if (m.etat === "down") base.push({ etat: "down", quand: "aujourd’hui à 10:10", texte: m.message ?? "Aucune réponse" });
  if (m.id === 11) base.push({ etat: "up", quand: "aujourd’hui à 09:56", texte: "Répond de nouveau, après 32 minutes" }, { etat: "down", quand: "aujourd’hui à 09:24", texte: "Connexion refusée par smtp.example.com:587" });
  if (m.id === 4) base.push({ etat: "up", quand: "18 décembre à 14:41", texte: "Répond de nouveau, après 39 minutes" }, { etat: "down", quand: "18 décembre à 14:02", texte: "Code 503" });
  if (m.id === 3) base.push({ etat: "up", quand: "10 décembre à 08:50", texte: "Répond de nouveau, après 38 minutes" }, { etat: "down", quand: "10 décembre à 08:12", texte: "Code 500" });
  if (m.id === 12) base.push({ etat: "paused", quand: "14 décembre à 10:22", texte: "Mis en pause par exploitation@example.com" });
  return base;
}

function Evenements({ m }: { m: Moniteur }) {
  const liste = evenements(m);
  return (
    <Carte titre="Pannes et rétablissements" corps="p-0">
      {liste.length === 0 ? (
        <p className="m-0 flex items-center gap-2 px-4 py-5 text-base text-kumo-subtle"><CheckCircleIcon size={18} />Aucune panne sur les 30 derniers jours.</p>
      ) : (
        <ul className="m-0 list-none p-0">
          {liste.map((x) => (
            <li key={x.quand} className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-kumo-hairline px-4 py-3 first:border-t-0">
              <span className="w-28"><BadgeMoniteur etat={x.etat} /></span>
              <span className="min-w-0 flex-1 basis-52 text-base text-kumo-default">{x.texte}</span>
              <span className="chiffres text-sm text-kumo-subtle">{x.quand}</span>
            </li>
          ))}
        </ul>
      )}
    </Carte>
  );
}

const heureExacte = new Intl.DateTimeFormat("fr-FR", { hour: "2-digit", minute: "2-digit", second: "2-digit", timeZone: "Europe/Paris" });

function Verifications({ m }: { m: Moniteur }) {
  const [seulement, setSeulement] = useState("toutes");
  const [nombre, setNombre] = useState(15);
  const toutes = useMemo(() => {
    const serie = mesures(m, "24h").reverse();
    return serie.slice(0, 60).map((x, i) => {
      const etat = i < 30 ? (m.recents[29 - i] ?? "up") : "up";
      return { etat, t: serie[0]!.t - 8000 - i * m.intervalle * 1000, ms: etat === "up" || etat === "pending" ? x.ms : null };
    });
  }, [m]);
  const visibles = seulement === "toutes" ? toutes : toutes.filter((x) => x.etat !== "up");
  const message = (etat: EtatMoniteur) => ({ up: m.type === "ping" ? "3 paquets reçus sur 3" : m.type === "push" ? "Signal reçu" : m.type === "http" || m.type === "keyword" || m.type === "json-query" ? "Code 200" : "Connexion acceptée", down: m.message ?? "Connexion refusée", pending: "Nouvel essai avant l’alerte", paused: "En pause", maintenance: "En maintenance", unknown: "Aucun résultat reçu" })[etat];
  return (
    <Carte titre="Dernières vérifications" commande={<Select aria-label="Résultats à montrer" size="sm" value={seulement} onValueChange={(v) => setSeulement(String(v))} items={{ toutes: "Toutes", echecs: "Échecs seulement" }} />} corps="p-0"
      {...(visibles.length > nombre ? { pied: <Button size="sm" variant="ghost" className="-ml-2.5" onClick={() => setNombre(nombre + 15)}>Afficher les précédentes</Button> } : {})}>
      {visibles.length === 0 ? <p className="m-0 px-4 py-5 text-base text-kumo-subtle">Aucun échec parmi les {toutes.length} dernières vérifications.</p> : (
        <ul className="m-0 list-none p-0">
          {visibles.slice(0, nombre).map((x) => (
            <li key={x.t} className="flex items-center gap-x-4 border-t border-kumo-hairline px-4 py-2.5 first:border-t-0">
              <span className="chiffres w-20 text-sm text-kumo-subtle">{heureExacte.format(x.t)}</span>
              <span className="w-28"><BadgeMoniteur etat={x.etat} /></span>
              <span className="min-w-0 flex-1 truncate text-sm text-kumo-default max-sm:hidden">{message(x.etat)}</span>
              <span className="chiffres ml-auto text-sm text-kumo-subtle">{x.ms === null || m.type === "push" ? "–" : duree(x.ms)}</span>
            </li>
          ))}
        </ul>
      )}
    </Carte>
  );
}

function ApercuGroupe({ m }: { m: Moniteur }) {
  const e = useMaquette();
  const { peut } = useDroits();
  const enfants = e.moniteurs.filter((x) => x.groupe === m.id);
  return (
    <Carte titre="Moniteurs du groupe" texte="Le groupe est en panne dès que l’un d’eux l’est." corps="p-0"
      {...(peut("manage_monitors") ? { pied: "Pour ajouter un moniteur ici, choisissez ce groupe dans ses réglages." } : {})}>
      {enfants.length === 0 ? <p className="m-0 px-4 py-5 text-base text-kumo-subtle">Ce groupe est vide.</p> : (
        <ul className="m-0 list-none p-0">
          {enfants.map((x) => {
            const Icone = TYPES[x.type].icone;
            return (
              <li key={x.id} className="relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
                <Cadre taille="sm"><Icone size={15} /></Cadre>
                <a href={lien(`/moniteurs/${x.id}`)} className="min-w-0 flex-1 truncate text-base text-kumo-default no-underline after:absolute after:inset-0">{x.nom}</a>
                <Barres etats={x.recents} className="max-sm:hidden" />
                <BadgeMoniteur etat={x.etat} />
              </li>
            );
          })}
        </ul>
      )}
    </Carte>
  );
}

