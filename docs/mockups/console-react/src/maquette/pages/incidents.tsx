import { Badge, Banner, Button, Checkbox, Input, InputArea, LinkButton, Radio, Select, Tabs, cn, useSidebar } from "@cloudflare/kumo";
import { ArrowSquareOutIcon, CheckIcon, FileTextIcon, PencilSimpleIcon, PlusIcon, WarningDiamondIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { ApercuPublic } from "../apercu-public.tsx";
import { BadgeComposant, BadgeIncident, Cadre, Carte, Confirmation, Details, EnTete, Fenetre, Introuvable, Lecture, Ligne, Page, SansDroit, Vide, erreur } from "../composants.tsx";
import { ETATS_COMPOSANT, ETATS_INCIDENT, IMPACTS, type EtatComposant, type EtatIncident, type Gabarit, type Impact, type Incident, type PageStatut } from "../donnees.ts";
import { annoncer, changer, modifier, nouvelId, useDroits, useMaquette } from "../magasin.ts";
import { aller, lien, remplacer, useRoute } from "../route.ts";

const EN_COURS: Partial<Record<EtatIncident, string>> = { investigating: ETATS_INCIDENT.investigating, identified: ETATS_INCIDENT.identified, monitoring: ETATS_INCIDENT.monitoring };

/* ------------------------------------------------------------------------- Liste */

type Vue = "encours" | "brouillons" | "resolus";
const VUES: Record<Vue, { titre: string; vide: string; garder: (i: Incident) => boolean }> = {
  encours: { titre: "En cours", vide: "Aucun incident en cours sur vos pages.", garder: (i) => i.publie && i.etat !== "resolved" },
  brouillons: { titre: "Brouillons", vide: "Aucun brouillon.", garder: (i) => !i.publie },
  resolus: { titre: "Résolus", vide: "Aucun incident résolu.", garder: (i) => i.publie && i.etat === "resolved" },
};

export function Incidents() {
  const e = useMaquette();
  const { peut } = useDroits();
  const { parametres } = useRoute();
  const demandee = parametres.get("vue");
  const vue: Vue = demandee && demandee in VUES ? (demandee as Vue) : VUES.encours.garder && e.incidents.some(VUES.encours.garder) ? "encours" : e.incidents.some(VUES.brouillons.garder) ? "brouillons" : "encours";
  const [page, setPage] = useState("toutes");
  const liste = e.incidents.filter((i) => VUES[vue].garder(i) && (page === "toutes" || String(i.page) === page));
  const gerer = peut("manage_incidents");
  return (
    <Page>
      <EnTete
        titre="Incidents" texte="Ce que vous écrivez sur une page de statut quand quelque chose ne fonctionne pas."
        actions={
          <>
            <LinkButton href={lien("/incidents/gabarits")} variant="secondary" icon={FileTextIcon}>Gabarits</LinkButton>
            {gerer && e.pages.length > 0 && <LinkButton href={lien("/incidents/nouveau")} variant="primary" icon={PlusIcon}><span className="whitespace-nowrap">Déclarer un incident</span></LinkButton>}
          </>
        }
      />
      <Lecture quoi="les incidents" lignes={4}>
        {e.pages.length === 0 ? (
          <Vide icone={<WarningDiamondIcon size={40} className="text-kumo-subtle" />} titre="Il faut d’abord une page de statut" texte="Un incident se publie sur une page de statut, et cette organisation n’en a pas encore.">
            {peut("manage_pages") && <LinkButton href={lien("/pages/nouvelle")} variant="primary">Créer une page</LinkButton>}
          </Vide>
        ) : (
          <>
            <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
              <Tabs className="w-fit" value={vue} onValueChange={(v) => remplacer(`/incidents?vue=${v}`)} tabs={(Object.keys(VUES) as Vue[]).map((v) => { const n = e.incidents.filter(VUES[v].garder).length; return { value: v, label: v === "resolus" || n === 0 ? VUES[v].titre : <>{VUES[v].titre} <span className="chiffres ml-1 text-kumo-subtle">{n}</span></> }; })} />
              {e.pages.length > 1 && <Select aria-label="Page de statut" value={page} onValueChange={(v) => setPage(String(v))} items={{ toutes: "Toutes les pages", ...Object.fromEntries(e.pages.map((p) => [String(p.id), p.titre])) }} />}
            </div>
            <Carte titre={liste.length === 0 ? "Aucun incident" : liste.length === 1 ? "1 incident" : `${liste.length} incidents`} corps="p-0">
              {liste.length === 0 ? <p className="m-0 px-4 py-6 text-base text-kumo-subtle">{VUES[vue].vide}</p> : (
                <ul className="m-0 list-none p-0">{liste.map((i) => <LigneIncident key={i.id} i={i} />)}</ul>
              )}
            </Carte>
          </>
        )}
      </Lecture>
    </Page>
  );
}

function LigneIncident({ i }: { i: Incident }) {
  const e = useMaquette();
  const p = e.pages.find((x) => x.id === i.page);
  return (
    <li className="relative flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-4 first:border-t-0 hover:bg-kumo-tint">
      <Cadre><WarningDiamondIcon size={18} /></Cadre>
      <div className="min-w-0 flex-1 basis-60">
        <a href={lien(`/incidents/${i.id}`)} className="text-base font-medium text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{i.titre}</a>
        <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{p?.titre}, {i.fin ? `${i.debut.split(" à ")[0]}, de ${i.debut.split(" à ")[1]} à ${i.fin.split(" à ")[1]}` : i.debut}{i.automatique && ", préparé par Status Page"}</div>
      </div>
      <span className="flex items-center gap-2"><span className="text-sm text-kumo-subtle max-sm:hidden">{IMPACTS[i.impact]}</span><BadgeIncident etat={i.etat} publie={i.publie} /></span>
    </li>
  );
}

/* ---------------------------------------------------------------------- Création */

type Choix = Record<number, string>;
const SUIVRE = "moniteur";

/** Les composants touchés, et l'état à leur donner pendant l'incident. */
function ChoixComposants({ p, choix, changer: ecrire }: { p: PageStatut; choix: Choix; changer: (c: Choix) => void }) {
  if (p.composants.length === 0) return <p className="m-0 text-sm text-kumo-subtle">La page « {p.titre} » n’a encore aucun composant.</p>;
  return (
    <fieldset className="m-0 min-w-0 border-0 p-0">
      <legend className="mb-1 p-0 text-base font-medium text-kumo-default">Composants touchés</legend>
      <p className="mt-0 mb-2 text-sm text-pretty text-kumo-subtle">L’état choisi remplace celui du moniteur jusqu’à la résolution.</p>
      <ul className="m-0 list-none divide-y divide-kumo-hairline rounded-lg p-0 ring ring-kumo-line">
        {p.composants.map((c) => {
          const choisi = c.id in choix;
          return (
            <li key={c.id} className="flex min-h-13 flex-wrap items-center justify-between gap-x-3 gap-y-2 px-3.5 py-2">
              <Checkbox label={c.publie ? c.nom : `${c.nom} (masqué sur la page)`} checked={choisi} onCheckedChange={(v) => { const suite = { ...choix }; if (v) suite[c.id] = SUIVRE; else delete suite[c.id]; ecrire(suite); }} />
              {choisi && <Select aria-label={`État de ${c.nom} pendant l’incident`} size="sm" value={choix[c.id] ?? SUIVRE} onValueChange={(v) => ecrire({ ...choix, [c.id]: String(v) })} items={{ [SUIVRE]: "D’après le moniteur", ...ETATS_COMPOSANT }} />}
            </li>
          );
        })}
      </ul>
    </fieldset>
  );
}

const enListe = (choix: Choix) => Object.entries(choix).map(([id, force]) => ({ id: Number(id), ...(force !== SUIVRE ? { force: force as EtatComposant } : {}) }));

export function NouvelIncident() {
  const e = useMaquette();
  const { peut } = useDroits();
  const { parametres } = useRoute();
  const moniteur = Number(parametres.get("moniteur"));
  const premiere = e.pages.find((p) => p.composants.some((c) => c.moniteur === moniteur)) ?? e.pages.find((p) => p.publiee) ?? e.pages[0];
  const gabarit = e.gabarits.find((g) => String(g.id) === parametres.get("gabarit"));
  const vise = premiere?.composants.find((c) => c.moniteur === moniteur);
  const [f, setF] = useState({ page: String(premiere?.id ?? ""), gabarit: gabarit ? String(gabarit.id) : "aucun", titre: gabarit?.titre ?? "", impact: (gabarit?.impact ?? "minor") as string, etat: "investigating" as string, message: gabarit?.message ?? "" });
  const [choix, setChoix] = useState<Choix>(vise ? { [vise.id]: SUIVRE } : {});
  const [essaye, setEssaye] = useState(false);
  const p = e.pages.find((x) => String(x.id) === f.page);
  if (!peut("manage_incidents")) return <SansDroit titre="Vous ne pouvez pas déclarer d’incident" />;
  if (!p) return <Page><Vide icone={<WarningDiamondIcon size={40} className="text-kumo-subtle" />} titre="Il faut d’abord une page de statut" texte="Un incident se publie sur une page de statut."><LinkButton href={lien("/pages/nouvelle")} variant="primary">Créer une page</LinkButton></Vide></Page>;

  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  const prendre = (id: string) => {
    const g = e.gabarits.find((x) => String(x.id) === id);
    mettre(g ? { gabarit: id, titre: g.titre, impact: g.impact, message: g.message } : { gabarit: id });
  };
  const masques = p.composants.filter((c) => c.id in choix && !c.publie);
  const blocage = !p.publiee ? `La page « ${p.titre} » n’est pas publiée. Enregistrez un brouillon, puis publiez d’abord la page.` : masques.length > 0 ? `« ${masques[0]!.nom} » est masqué sur la page. Affichez-le ou retirez-le de l’incident.` : undefined;
  const complet = f.titre.trim() !== "" && f.message.trim() !== "";
  const enregistrer = (publie: boolean) => {
    setEssaye(true);
    if (!complet || (publie && blocage)) return;
    const id = nouvelId();
    modifier((x) => ({
      incidents: [{ id, titre: f.titre.trim(), page: p.id, etat: f.etat as EtatIncident, impact: f.impact as Impact, publie, debut: "aujourd’hui à 10:14", composants: enListe(choix), mises: [{ etat: f.etat as EtatIncident, texte: f.message.trim(), quand: "aujourd’hui à 10:14", iso: "2026-12-22T09:14:00Z" }] }, ...x.incidents],
    }));
    annoncer(publie ? "Incident publié" : "Brouillon enregistré", f.titre.trim());
    aller(`/incidents/${id}`);
  };
  const essai: Incident = { id: -1, titre: f.titre || "Titre de l’incident", page: p.id, etat: f.etat as EtatIncident, impact: f.impact as Impact, publie: true, debut: "", composants: enListe(choix), mises: [{ etat: f.etat as EtatIncident, texte: f.message || "Votre premier message.", quand: "", iso: "2026-12-22T09:14:00Z" }] };

  return (
    <Page>
      <EnTete titre="Déclarer un incident" texte="Dites ce qui ne fonctionne pas et ce que vous faites. Vous pourrez donner des nouvelles ensuite." />
      <form noValidate onSubmit={(x: FormEvent) => { x.preventDefault(); enregistrer(true); }} className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_392px]">
        <div className="flex min-w-0 flex-col gap-6">
          <Carte titre="Incident" corps="p-5">
            <div className="flex flex-col gap-5">
              <div className="grid items-start gap-5 sm:grid-cols-2">
                <Select label="Page de statut" className="w-full" value={f.page} onValueChange={(v) => { mettre({ page: String(v) }); setChoix({}); }} items={Object.fromEntries(e.pages.map((x) => [String(x.id), x.publiee ? x.titre : `${x.titre} (brouillon)`]))} />
                {e.gabarits.length > 0 && <Select label="Partir d’un gabarit" className="w-full" value={f.gabarit} onValueChange={(v) => prendre(String(v))} items={{ aucun: "Aucun", ...Object.fromEntries(e.gabarits.map((g) => [String(g.id), g.nom])) }} />}
              </div>
              <Input label="Titre" placeholder="Connexion impossible" value={f.titre} onChange={(x) => mettre({ titre: x.target.value })} {...erreur(essaye && !f.titre.trim() && "Donnez un titre : vos visiteurs le liront en premier.")} />
              <InputArea label="Premier message" rows={4} placeholder="Nous cherchons la cause et donnerons des nouvelles dans 30 minutes." value={f.message} onChange={(x) => mettre({ message: x.target.value })} {...(essaye && !f.message.trim() ? erreur("Écrivez une phrase sur ce qui se passe.") : { description: "Publié en texte simple, sans mise en forme." })} />
              <div className="grid items-start gap-5 sm:grid-cols-2">
                <Select label="Impact" className="w-full" value={f.impact} onValueChange={(v) => mettre({ impact: String(v) })} items={IMPACTS} />
                <Select label="Où en êtes-vous ?" className="w-full" value={f.etat} onValueChange={(v) => mettre({ etat: String(v) })} items={EN_COURS as Record<string, string>} />
              </div>
              <ChoixComposants p={p} choix={choix} changer={setChoix} />
            </div>
          </Carte>
          {blocage && <Banner variant="alert" size="sm" icon={<WarningIcon size={16} weight="fill" />} description={blocage} />}
          <div className="flex flex-wrap justify-end gap-2 max-sm:[&>*]:flex-1 max-sm:[&>*]:justify-center">
            <LinkButton href={lien("/incidents")} variant="ghost" className="max-sm:hidden">Annuler</LinkButton>
            <Button variant={blocage ? "primary" : "secondary"} onClick={() => enregistrer(false)}>Enregistrer un brouillon</Button>
            <Button type="submit" variant={blocage ? "secondary" : "primary"} disabled={blocage !== undefined}>Publier maintenant</Button>
          </div>
        </div>
        <div className="min-w-0 lg:sticky lg:top-6"><ApercuPublic page={p} depart="telephone" fixe essai={{ incidents: [essai, ...e.incidents.filter((i) => i.publie)] }} /></div>
      </form>
    </Page>
  );
}

/* ------------------------------------------------------------------------- Fiche */

export function FicheIncident() {
  const { segments } = useRoute();
  const e = useMaquette();
  const { peut } = useDroits();
  const [fenetre, setFenetre] = useState<"publier" | "resoudre" | "modifier" | null>(null);
  const i = e.incidents.find((x) => x.id === Number(segments[1]));
  const p = e.pages.find((x) => x.id === i?.page);
  if (!i || !p) return <Introuvable titre="Cet incident n’existe pas" retour="/incidents" libelle="Voir les incidents" />;
  const gerer = peut("manage_incidents");
  const resolu = i.etat === "resolved";
  const composants = i.composants.flatMap((x) => { const c = p.composants.find((y) => y.id === x.id); return c ? [{ ...x, c }] : []; });
  const masque = composants.find((x) => !x.c.publie);
  const blocage = !p.publiee ? <>La page « {p.titre} » n’est pas publiée. <a className="text-kumo-link" href={lien(`/pages/${p.id}`)}>Publier la page</a></> : masque ? <>« {masque.c.nom} » est masqué sur la page. <a className="text-kumo-link" href={lien(`/pages/${p.id}`)}>Voir les composants</a></> : null;
  return (
    <Page>
      <EnTete
        titre={i.titre} etiquette={<BadgeIncident etat={i.etat} publie={i.publie} />}
        texte={<>{IMPACTS[i.impact]}, sur la page <a className="text-kumo-link" href={lien(`/pages/${p.id}`)}>{p.titre}</a></>}
        actions={
          <>
            {i.publie && <LinkButton href={lien(`/apercu/${p.id}`)} variant="secondary" icon={ArrowSquareOutIcon}>Voir la page</LinkButton>}
            {gerer && i.publie && !resolu && <Button variant="secondary" icon={CheckIcon} onClick={() => setFenetre("resoudre")}>Résoudre</Button>}
            {gerer && !i.publie && <Button variant="primary" disabled={blocage !== null} onClick={() => setFenetre("publier")}>Publier</Button>}
          </>
        }
      />
      <Lecture quoi="cet incident" lignes={3}>
        <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_330px]">
          <div className="flex min-w-0 flex-col gap-6">
            {!i.publie && <Banner variant={blocage ? "alert" : "secondary"} icon={<WarningIcon size={18} />} title={i.automatique ? "Status Page a préparé ce brouillon après la panne d’un moniteur" : "Vos visiteurs ne voient pas ce brouillon"} description={blocage ?? (i.automatique ? "Relisez le message, puis publiez-le. Il reste privé jusque-là." : "Relisez-le, puis publiez-le.")} />}
            {gerer && i.publie && !resolu && <Nouvelles i={i} />}
            <Carte titre="Chronologie" corps="p-5"><Chronologie i={i} /></Carte>
          </div>
          <div className="flex min-w-0 flex-col gap-6">
            <Carte titre="Détails" commande={gerer && <Button size="sm" variant="ghost" icon={PencilSimpleIcon} onClick={() => setFenetre("modifier")}>Modifier</Button>}>
              <Details lignes={[{ libelle: "Début", valeur: i.debut }, ...(i.fin ? [{ libelle: "Fin", valeur: i.fin }] : []), { libelle: "Impact", valeur: IMPACTS[i.impact] }]} />
            </Carte>
            <Carte titre="Composants touchés" corps="p-0">
              {composants.length === 0 ? <p className="m-0 px-4 py-4 text-sm text-kumo-subtle">Aucun.</p> : (
                <ul className="m-0 list-none p-0">
                  {composants.map((x) => <li key={x.id} className="flex flex-wrap items-center justify-between gap-2 border-t border-kumo-hairline px-4 py-3 text-base first:border-t-0">{x.c.nom}{x.force && !resolu ? <BadgeComposant etat={x.force} /> : <span className="text-sm text-kumo-subtle">{resolu ? "Rétabli" : "D’après le moniteur"}</span>}</li>)}
                </ul>
              )}
            </Carte>
          </div>
        </div>
      </Lecture>
      <Confirmation ouvert={fenetre === "publier"} fermer={() => setFenetre(null)} titre={`Publier « ${i.titre} » ?`} action="Publier" texte={<>Le premier message sera visible sur la page « {p.titre} » et dans ses flux RSS et Atom.</>}
        surAction={() => { changer("incidents", i.id, { publie: true, automatique: false }); annoncer("Incident publié", i.titre); }} />
      <Resolution i={i} ouvert={fenetre === "resoudre"} fermer={() => setFenetre(null)} />
      <Modification i={i} p={p} ouvert={fenetre === "modifier"} fermer={() => setFenetre(null)} />
    </Page>
  );
}

function Nouvelles({ i }: { i: Incident }) {
  const { isMobile } = useSidebar();
  const [etat, setEtat] = useState<string>(i.etat);
  const [texte, setTexte] = useState("");
  const [essaye, setEssaye] = useState(false);
  const publier = (x: FormEvent) => {
    x.preventDefault();
    setEssaye(true);
    if (!texte.trim()) return;
    changer("incidents", i.id, { etat: etat as EtatIncident, mises: [{ etat: etat as EtatIncident, texte: texte.trim(), quand: "aujourd’hui à 10:14", iso: "2026-12-22T09:14:00Z" }, ...i.mises] });
    annoncer("Mise à jour publiée", i.titre);
    setTexte("");
    setEssaye(false);
  };
  return (
    <Carte titre="Donner des nouvelles" corps="p-5">
      <form noValidate onSubmit={publier} className="flex flex-col gap-5">
        {isMobile ? <Select label="Où en êtes-vous ?" className="w-full" value={etat} onValueChange={(v) => setEtat(String(v))} items={EN_COURS as Record<string, string>} /> : (
          <Radio.Group legend="Où en êtes-vous ?" appearance="segmented" value={etat} onValueChange={(v) => setEtat(String(v))}>
            {Object.entries(EN_COURS).map(([k, v]) => <Radio.Item key={k} value={k} label={v} />)}
          </Radio.Group>
        )}
        <InputArea label="Message" rows={3} value={texte} onChange={(x) => setTexte(x.target.value)} {...(essaye && !texte.trim() ? erreur("Écrivez une phrase avant de publier.") : { description: "Visible tout de suite sur la page de statut." })} />
        <div className="flex justify-end"><Button type="submit" variant="primary">Publier la mise à jour</Button></div>
      </form>
    </Carte>
  );
}

function Chronologie({ i }: { i: Incident }) {
  return (
    <ol className="m-0 flex list-none flex-col p-0">
      {i.mises.map((m, n) => (
        <li key={`${m.iso}-${n}`} className="relative flex gap-3.5 pb-6 last:pb-0">
          {n < i.mises.length - 1 && <span aria-hidden="true" className="absolute top-4 bottom-0 left-[4px] w-px bg-kumo-line" />}
          <span aria-hidden="true" className={cn("mt-1.5 size-2.25 shrink-0 rounded-full", n === 0 ? "bg-kumo-contrast" : "bg-kumo-fill")} />
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-baseline justify-between gap-x-4"><span className="text-base font-medium text-kumo-default">{ETATS_INCIDENT[m.etat]}</span><span className="chiffres text-sm text-kumo-subtle">{m.quand}</span></div>
            <p className="m-0 mt-1 text-base text-pretty whitespace-pre-line text-kumo-default">{m.texte}</p>
          </div>
        </li>
      ))}
    </ol>
  );
}

function Resolution({ i, ouvert, fermer }: { i: Incident; ouvert: boolean; fermer: () => void }) {
  const [texte, setTexte] = useState("");
  const [essaye, setEssaye] = useState(false);
  const forces = i.composants.filter((c) => c.force).length;
  return (
    <Fenetre ouvert={ouvert} fermer={() => { fermer(); setEssaye(false); }} titre={`Résoudre « ${i.titre} »`} texte={`Un dernier message est publié${forces > 0 ? ", et les composants suivent de nouveau leur moniteur" : ""}.`} action="Publier la résolution"
      valider={() => {
        setEssaye(true);
        if (!texte.trim()) return false;
        changer("incidents", i.id, { etat: "resolved", fin: "aujourd’hui à 10:14", mises: [{ etat: "resolved", texte: texte.trim(), quand: "aujourd’hui à 10:14", iso: "2026-12-22T09:14:00Z" }, ...i.mises] });
        annoncer("Incident résolu", i.titre);
        return true;
      }}>
      <InputArea label="Message" rows={3} placeholder="Le service fonctionne de nouveau." value={texte} onChange={(x) => setTexte(x.target.value)} {...erreur(essaye && !texte.trim() && "Dites en une phrase que c’est terminé.")} />
    </Fenetre>
  );
}

function Modification({ i, p, ouvert, fermer }: { i: Incident; p: PageStatut; ouvert: boolean; fermer: () => void }) {
  const [titre, setTitre] = useState(i.titre);
  const [impact, setImpact] = useState<string>(i.impact);
  const [choix, setChoix] = useState<Choix>({});
  const [vu, setVu] = useState(false);
  if (ouvert !== vu) {
    setVu(ouvert);
    if (ouvert) { setTitre(i.titre); setImpact(i.impact); setChoix(Object.fromEntries(i.composants.map((c) => [c.id, c.force ?? SUIVRE]))); }
  }
  return (
    <Fenetre ouvert={ouvert} fermer={fermer} titre="Modifier l’incident" action="Enregistrer"
      valider={() => { if (!titre.trim()) return false; changer("incidents", i.id, { titre: titre.trim(), impact: impact as Impact, composants: enListe(choix) }); annoncer("Incident enregistré", titre.trim()); return true; }}>
      <Input label="Titre" value={titre} onChange={(x) => setTitre(x.target.value)} {...erreur(!titre.trim() && "Donnez un titre.")} />
      <Select label="Impact" className="w-full" value={impact} onValueChange={(v) => setImpact(String(v))} items={IMPACTS} />
      <ChoixComposants p={p} choix={choix} changer={setChoix} />
    </Fenetre>
  );
}

/* ---------------------------------------------------------------------- Gabarits */

export function Gabarits() {
  const e = useMaquette();
  const { peut } = useDroits();
  const [edition, setEdition] = useState<Gabarit | "nouveau" | null>(null);
  const gerer = peut("manage_incidents");
  return (
    <Page etroite>
      <EnTete titre="Gabarits d’incident" texte="Un titre, un impact et un premier message tout prêts, pour écrire vite pendant une panne." actions={gerer && <Button variant="primary" icon={PlusIcon} onClick={() => setEdition("nouveau")}>Créer un gabarit</Button>} />
      <Lecture quoi="les gabarits" lignes={3}>
        {e.gabarits.length === 0 ? <Vide icone={<FileTextIcon size={40} className="text-kumo-subtle" />} titre="Aucun gabarit" texte="Préparez par exemple « Service inaccessible » : il remplira le titre, l’impact et le premier message.">{gerer && <Button variant="primary" onClick={() => setEdition("nouveau")}>Créer un gabarit</Button>}</Vide> : (
          <Carte titre={`${e.gabarits.length} gabarits`} corps="p-0">
            {e.gabarits.map((g) => (
              <Ligne key={g.id} titre={<span className="flex flex-wrap items-center gap-2">{g.nom}<Badge variant="outline">{IMPACTS[g.impact]}</Badge></span>} texte={g.message}>
                {gerer && <><Button size="sm" variant="ghost" aria-label={`Modifier le gabarit ${g.nom}`} onClick={() => setEdition(g)}>Modifier</Button><LinkButton size="sm" variant="secondary" aria-label={`Utiliser le gabarit ${g.nom}`} href={lien(`/incidents/nouveau?gabarit=${g.id}`)}>Utiliser</LinkButton></>}
              </Ligne>
            ))}
          </Carte>
        )}
      </Lecture>
      <FenetreGabarit edition={edition} fermer={() => setEdition(null)} />
    </Page>
  );
}

function FenetreGabarit({ edition, fermer }: { edition: Gabarit | "nouveau" | null; fermer: () => void }) {
  const [f, setF] = useState({ nom: "", titre: "", impact: "minor" as string, message: "" });
  const [vu, setVu] = useState(edition);
  const [essaye, setEssaye] = useState(false);
  if (edition && edition !== vu) {
    setVu(edition);
    setEssaye(false);
    setF(edition === "nouveau" ? { nom: "", titre: "", impact: "minor", message: "" } : { nom: edition.nom, titre: edition.titre, impact: edition.impact, message: edition.message });
  }
  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  return (
    <Fenetre ouvert={edition !== null} fermer={() => { fermer(); setVu(null); }} titre={vu && vu !== "nouveau" ? `Modifier « ${vu.nom} »` : "Créer un gabarit"} action="Enregistrer"
      valider={() => {
        setEssaye(true);
        if (!f.nom.trim() || !f.titre.trim() || !f.message.trim()) return false;
        const suite = { nom: f.nom.trim(), titre: f.titre.trim(), impact: f.impact as Impact, message: f.message.trim() };
        if (edition === "nouveau") modifier((x) => ({ gabarits: [...x.gabarits, { id: nouvelId(), ...suite }] }));
        else if (edition) changer("gabarits", edition.id, suite);
        annoncer("Gabarit enregistré", suite.nom);
        return true;
      }}>
      <Input label="Nom du gabarit" placeholder="Service inaccessible" value={f.nom} onChange={(x) => mettre({ nom: x.target.value })} {...(essaye && !f.nom.trim() ? erreur("Donnez un nom au gabarit.") : { description: "Pour le retrouver. Vos visiteurs ne le voient pas." })} />
      <Input label="Titre proposé" value={f.titre} onChange={(x) => mettre({ titre: x.target.value })} {...erreur(essaye && !f.titre.trim() && "Proposez un titre.")} />
      <Select label="Impact proposé" className="w-full" value={f.impact} onValueChange={(v) => mettre({ impact: String(v) })} items={IMPACTS} />
      <InputArea label="Premier message" rows={3} value={f.message} onChange={(x) => mettre({ message: x.target.value })} {...erreur(essaye && !f.message.trim() && "Proposez un message.")} />
    </Fenetre>
  );
}
