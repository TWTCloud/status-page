import { Badge, Banner, Button, Checkbox, DropdownMenu, Input, InputArea, LinkButton, Select, Switch, cn } from "@cloudflare/kumo";
import { CalendarBlankIcon, CaretLeftIcon, CaretRightIcon, DotsThreeIcon, MegaphoneIcon, PencilSimpleIcon, PlayIcon, PlusIcon, StopIcon, TrashIcon, WrenchIcon } from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { ApercuPublic } from "../apercu-public.tsx";
import { Carte, Confirmation, Depliable, EnTete, Fenetre, Introuvable, Lecture, Ligne, Page, Pastille, SansDroit, Vide, erreur } from "../composants.tsx";
import { STRATEGIES, type Maintenance, type Strategie } from "../donnees.ts";
import { annoncer, changer, modifier, nouvelId, retirer, useDroits, useMaquette, type Etat } from "../magasin.ts";
import { aller, lien, useRoute } from "../route.ts";

const JOURS = ["Lundi", "Mardi", "Mercredi", "Jeudi", "Vendredi", "Samedi", "Dimanche"];
const LUNDI = new Date("2026-12-21T12:00:00Z");
const AUJOURDHUI = 1;
const jourMois = new Intl.DateTimeFormat("fr-FR", { day: "numeric", month: "long", timeZone: "UTC" });
const jourDe = (semaine: number, jour: number) => new Date(LUNDI.getTime() + (semaine * 7 + jour) * 86400000);
const nomsCibles = (e: Etat, m: Maintenance) => m.cibles.map((c) => e.moniteurs.find((x) => x.id === c)?.nom).filter(Boolean).join(", ") || "Aucun moniteur";

function EtatMaintenance({ m }: { m: Maintenance }) {
  if (m.encours) return <Pastille ton="warning">En cours</Pastille>;
  if (!m.active) return <Badge variant="outline">Désactivée</Badge>;
  return <Pastille ton="neutral">{m.strategie === "manual" ? "Prête" : "Prévue"}</Pastille>;
}

/* -------------------------------------------------------------------- Calendrier */

export function Maintenances() {
  const e = useMaquette();
  const { peut } = useDroits();
  const [semaine, setSemaine] = useState(0);
  const [immediate, setImmediate] = useState(false);
  const [supprimer, setSupprimer] = useState<Maintenance | null>(null);
  const gerer = peut("manage_maintenance");
  const prevues = e.maintenances.filter((m) => m.active && (semaine === 0 || m.strategie !== "single"));
  return (
    <Page>
      <EnTete
        titre="Maintenances" texte="Pendant une intervention prévue, les moniteurs choisis passent en maintenance : aucune alerte ne part."
        actions={gerer && e.moniteurs.length > 0 && <><Button variant="secondary" icon={PlayIcon} onClick={() => setImmediate(true)}>Commencer maintenant</Button><LinkButton href={lien("/maintenances/nouvelle")} variant="primary" icon={PlusIcon}>Planifier</LinkButton></>}
      />
      <Lecture quoi="les maintenances" lignes={4}>
        {e.moniteurs.length === 0 ? (
          <Vide icone={<WrenchIcon size={40} className="text-kumo-subtle" />} titre="Rien à mettre en maintenance" texte="Une maintenance porte sur des moniteurs. Ajoutez-en un d’abord.">{peut("manage_monitors") && <LinkButton href={lien("/moniteurs/nouveau")} variant="primary">Ajouter un moniteur</LinkButton>}</Vide>
        ) : (
          <div className="flex flex-col gap-6">
            <Carte
              titre={semaine === 0 ? "Cette semaine" : `Semaine du ${jourMois.format(jourDe(semaine, 0))}`} corps="p-0"
              commande={
                <>
                  {semaine !== 0 && <Button size="sm" variant="ghost" onClick={() => setSemaine(0)}>Cette semaine</Button>}
                  <span className="flex gap-1"><Button size="sm" variant="secondary" shape="square" icon={CaretLeftIcon} aria-label="Semaine précédente" onClick={() => setSemaine(semaine - 1)} /><Button size="sm" variant="secondary" shape="square" icon={CaretRightIcon} aria-label="Semaine suivante" onClick={() => setSemaine(semaine + 1)} /></span>
                </>
              }
              pied="Heures de Paris, le fuseau de l’organisation."
            >
              <ol className="m-0 grid list-none p-0 md:grid-cols-7">
                {JOURS.map((nom, j) => {
                  const duJour = prevues.flatMap((m) => m.semaine.filter((s) => s.jour === j).map((s) => ({ m, s })));
                  const ici = semaine === 0 && j === AUJOURDHUI;
                  return (
                    <li key={nom} className={cn("min-w-0 border-kumo-hairline p-3 max-md:border-t max-md:first:border-t-0 md:min-h-40 md:border-l md:first:border-l-0", duJour.length === 0 && !ici && "max-md:hidden")} aria-current={ici ? "date" : undefined}>
                      <div className={cn("text-sm", ici ? "font-medium text-kumo-default" : "text-kumo-subtle")}>{nom}<span className="chiffres block max-md:ml-1.5 max-md:inline">{jourMois.format(jourDe(semaine, j))}{ici && ", aujourd’hui"}</span></div>
                      <div className="mt-2.5 flex flex-col gap-2">
                        {duJour.map(({ m, s }) => (
                          <a key={m.id} href={lien(`/maintenances/${m.id}`)} className="block rounded-md bg-kumo-canvas px-2.5 py-2 text-sm text-kumo-default no-underline ring ring-kumo-line hover:bg-kumo-tint focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
                            <span className="chiffres block text-kumo-subtle">{s.debut} – {s.fin}</span>
                            <span className="block font-medium break-words">{m.nom}</span>
                          </a>
                        ))}
                        {duJour.length === 0 && ici && <span className="text-sm text-kumo-subtle md:hidden">Rien de prévu.</span>}
                      </div>
                    </li>
                  );
                })}
              </ol>
              {prevues.every((m) => m.semaine.length === 0) && <p className="m-0 border-t border-kumo-hairline px-4 py-4 text-sm text-kumo-subtle">Aucune maintenance prévue cette semaine.</p>}
            </Carte>

            {e.maintenances.length > 0 && (
              <Carte titre="Toutes les maintenances" corps="p-0">
                {e.maintenances.map((m) => (
                  <Ligne key={m.id} titre={m.nom} vers={`/maintenances/${m.id}`} texte={<>{m.resume}. {nomsCibles(e, m)}.{m.annonce && " Annoncée sur la page de statut."}</>}>
                    <EtatMaintenance m={m} />
                    {gerer && m.encours && <Button size="sm" variant="secondary" icon={StopIcon} aria-label={`Terminer ${m.nom}`} onClick={() => { changer("maintenances", m.id, { encours: false }); annoncer("Maintenance terminée", m.nom); }}>Terminer</Button>}
                    {gerer && !m.encours && m.strategie === "manual" && <Button size="sm" variant="secondary" icon={PlayIcon} aria-label={`Démarrer ${m.nom}`} onClick={() => { changer("maintenances", m.id, { encours: true }); annoncer("Maintenance démarrée", `${nomsCibles(e, m)} : aucune alerte jusqu’à la fin.`); }}>Démarrer</Button>}
                    {gerer && (
                      <DropdownMenu>
                        <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={`Actions pour ${m.nom}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                        <DropdownMenu.Content align="end" className="min-w-56">
                          <DropdownMenu.LinkItem href={lien(`/maintenances/${m.id}`)} icon={PencilSimpleIcon}>Modifier</DropdownMenu.LinkItem>
                          {m.strategie !== "manual" && <DropdownMenu.LinkItem href={lien(`/maintenances/${m.id}/annonce`)} icon={MegaphoneIcon}>{m.annonce ? "Voir l’annonce" : "Annoncer sur une page"}</DropdownMenu.LinkItem>}
                          <DropdownMenu.Separator />
                          <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setSupprimer(m)}>Supprimer…</DropdownMenu.Item>
                        </DropdownMenu.Content>
                      </DropdownMenu>
                    )}
                  </Ligne>
                ))}
              </Carte>
            )}
          </div>
        )}
      </Lecture>
      <Immediate ouvert={immediate} fermer={() => setImmediate(false)} />
      <SupprimerMaintenance m={supprimer} fermer={() => setSupprimer(null)} />
    </Page>
  );
}

function SupprimerMaintenance({ m, fermer, apres }: { m: Maintenance | null; fermer: () => void; apres?: () => void }) {
  const [garde, setGarde] = useState(m);
  if (m && m !== garde) setGarde(m);
  return (
    <Confirmation ouvert={m !== null} fermer={fermer} danger titre={`Supprimer « ${garde?.nom ?? ""} » ?`} action="Supprimer la maintenance"
      texte={<>Les alertes ne seront plus suspendues aux heures prévues.{garde?.annonce && " L’annonce est retirée de la page de statut."}</>}
      surAction={() => { if (garde) { retirer("maintenances", garde.id); annoncer("Maintenance supprimée", garde.nom); apres?.(); } }} />
  );
}

function ChoixMoniteurs({ valeur, changer: ecrire, message }: { valeur: string[]; changer: (v: string[]) => void; message?: string | undefined }) {
  const { moniteurs } = useMaquette();
  return (
    <Checkbox.Group legend="Moniteurs concernés" value={valeur} allValues={moniteurs.map((m) => String(m.id))} onValueChange={ecrire} {...(message ? { error: message } : {})}>
      <div className="grid max-h-64 gap-x-6 gap-y-2.5 overflow-y-auto rounded-lg p-3.5 ring ring-kumo-line sm:grid-cols-2">
        {moniteurs.map((m) => <Checkbox.Item key={m.id} value={String(m.id)} label={m.type === "group" ? `${m.nom} (groupe)` : m.nom} />)}
      </div>
    </Checkbox.Group>
  );
}

const DUREES: Record<string, string> = { "15": "15 minutes", "30": "30 minutes", "60": "1 heure", "120": "2 heures", "240": "4 heures", "480": "8 heures", "1440": "24 heures" };

function Immediate({ ouvert, fermer }: { ouvert: boolean; fermer: () => void }) {
  const [cibles, setCibles] = useState<string[]>([]);
  const [duree, setDuree] = useState("60");
  const [essaye, setEssaye] = useState(false);
  return (
    <Fenetre ouvert={ouvert} fermer={() => { fermer(); setEssaye(false); }} titre="Commencer une maintenance" texte="Les alertes de ces moniteurs s’arrêtent tout de suite, puis reprennent toutes seules." action="Commencer"
      valider={() => {
        setEssaye(true);
        if (cibles.length === 0) return false;
        modifier((e) => ({ maintenances: [{ id: nouvelId(), nom: "Maintenance immédiate", strategie: "single" as const, resume: `Commencée à 10:14, pour ${DUREES[duree]}`, semaine: [{ jour: AUJOURDHUI, debut: "10:14", fin: duree === "60" ? "11:14" : "plus tard" }], duree: Number(duree), cibles: cibles.map(Number), active: true, encours: true }, ...e.maintenances] }));
        annoncer("Maintenance commencée", `Fin prévue dans ${DUREES[duree]}.`);
        setCibles([]);
        return true;
      }}>
      <ChoixMoniteurs valeur={cibles} changer={setCibles} message={essaye && cibles.length === 0 ? "Choisissez au moins un moniteur." : undefined} />
      <Select label="Durée" className="w-full" value={duree} onValueChange={(v) => setDuree(String(v))} items={DUREES} />
    </Fenetre>
  );
}

/* ----------------------------------------------------------- Création et réglages */

function plusTard(heure: string, minutes: number) {
  const [h = 0, m = 0] = heure.split(":").map(Number);
  const t = h * 60 + m + minutes;
  return `${String(Math.floor(t / 60) % 24).padStart(2, "0")}:${String(t % 60).padStart(2, "0")}`;
}

export function FicheMaintenance() {
  const { segments } = useRoute();
  const e = useMaquette();
  const { peut } = useDroits();
  const [supprimer, setSupprimer] = useState(false);
  const neuve = segments[1] === "nouvelle";
  const m = e.maintenances.find((x) => x.id === Number(segments[1]));
  const gerer = peut("manage_maintenance");
  if (neuve && !gerer) return <SansDroit titre="Vous ne pouvez pas planifier de maintenance" />;
  if (!neuve && !m) return <Introuvable titre="Cette maintenance n’existe pas" retour="/maintenances" libelle="Voir les maintenances" />;
  if (m && segments[2] === "annonce") return <Annonce key={m.id} m={m} />;
  if (m && !gerer)
    return (
      <Page etroite>
        <EnTete titre={m.nom} etiquette={<EtatMaintenance m={m} />} texte={`${m.resume}.`} />
        <Carte titre="Moniteurs concernés"><p className="m-0 text-base">{nomsCibles(e, m)}</p></Carte>
      </Page>
    );
  return (
    <Page etroite>
      <EnTete titre={m?.nom ?? "Planifier une maintenance"} etiquette={m && <EtatMaintenance m={m} />} texte={m ? `${m.resume}.` : "Aucune alerte ne partira pendant l’intervention."}
        actions={m && <><LinkButton href={lien(`/maintenances/${m.id}/annonce`)} variant="secondary" icon={MegaphoneIcon} className={cn(m.strategie === "manual" && "hidden!")}>{m.annonce ? "Voir l’annonce" : "Annoncer"}</LinkButton><Button variant="secondary-destructive" onClick={() => setSupprimer(true)}>Supprimer…</Button></>} />
      <Formulaire key={m?.id ?? "neuve"} m={m} />
      <SupprimerMaintenance m={supprimer && m ? m : null} fermer={() => setSupprimer(false)} apres={() => aller("/maintenances")} />
    </Page>
  );
}

function Formulaire({ m }: { m: Maintenance | undefined }) {
  const debut = m?.semaine[0];
  const [f, setF] = useState({ nom: m?.nom ?? "", strategie: (m?.strategie ?? "single") as string, date: "2026-12-23", heure: debut?.debut ?? "22:00", duree: String(m?.duree || 60), jours: m?.strategie === "weekdays" ? m.semaine.map((s) => String(s.jour)) : ["6"], n: "7", mois: "1", cron: "0 2 * * 0", description: m?.description ?? "", active: m?.active ?? true });
  const [cibles, setCibles] = useState(m?.cibles.map(String) ?? []);
  const [essaye, setEssaye] = useState(false);
  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  const minutes = Number(f.duree);
  const manque = {
    nom: !f.nom.trim() && "Donnez un nom à cette maintenance.",
    cibles: cibles.length === 0 ? "Choisissez au moins un moniteur." : cibles.length > 50 ? "50 moniteurs au plus." : undefined,
    duree: f.strategie !== "manual" && !(Number.isInteger(minutes) && minutes >= 1 && minutes <= 10080) && "Entre 1 et 10 080 minutes (7 jours).",
    jours: f.strategie === "weekdays" && f.jours.length === 0 ? "Choisissez au moins un jour." : undefined,
    cron: f.strategie === "cron" && f.cron.trim().split(/\s+/).length !== 5 && "Cinq champs séparés par des espaces. Exemple : 0 2 * * 0",
    mois: f.strategie === "monthdays" && !/^\d{1,2}(\s*,\s*\d{1,2})*$/.test(f.mois) && "Des numéros de jour séparés par des virgules. Exemple : 1, 15",
  };
  const enregistrer = (x: FormEvent) => {
    x.preventDefault();
    setEssaye(true);
    if (Object.values(manque).some(Boolean)) return;
    const fin = plusTard(f.heure, minutes);
    const jourUnique = Math.round((new Date(`${f.date}T12:00:00Z`).getTime() - LUNDI.getTime()) / 86400000);
    const s = f.strategie as Strategie;
    const horaire = `de ${f.heure} à ${fin}`;
    const jours = f.jours.map(Number).sort();
    const suite = {
      nom: f.nom.trim(), strategie: s, duree: s === "manual" ? 0 : minutes, cibles: cibles.map(Number), active: f.active, description: f.description,
      semaine: s === "single" ? (jourUnique >= 0 && jourUnique < 7 ? [{ jour: jourUnique, debut: f.heure, fin }] : []) : s === "weekdays" ? jours.map((jour) => ({ jour, debut: f.heure, fin })) : [],
      resume: s === "single" ? `${new Intl.DateTimeFormat("fr-FR", { weekday: "long", day: "numeric", month: "long", timeZone: "UTC" }).format(new Date(`${f.date}T12:00:00Z`)).replace(/^./, (c) => c.toUpperCase())}, ${horaire}`
        : s === "weekdays" ? `Le ${jours.map((j) => JOURS[j]!.toLowerCase()).join(", le ")}, ${horaire}` : s === "interval" ? `Tous les ${f.n} jours, ${horaire}` : s === "monthdays" ? `Le ${f.mois} du mois, ${horaire}` : s === "cron" ? `Selon l’expression ${f.cron}` : "Démarrée et terminée à la main",
    };
    if (m) changer("maintenances", m.id, suite);
    else modifier((e) => ({ maintenances: [{ id: nouvelId(), ...suite }, ...e.maintenances] }));
    annoncer(m ? "Maintenance enregistrée" : "Maintenance planifiée", suite.resume);
    aller("/maintenances");
  };
  return (
    <form noValidate onSubmit={enregistrer} className="flex flex-col gap-6">
      <Carte titre="Quoi" corps="p-5">
        <div className="flex flex-col gap-5">
          <Input label="Nom" placeholder="Mise à jour du serveur" value={f.nom} onChange={(x) => mettre({ nom: x.target.value })} {...erreur(essaye && manque.nom)} />
          <ChoixMoniteurs valeur={cibles} changer={setCibles} message={essaye ? manque.cibles : undefined} />
        </div>
      </Carte>
      <Carte titre="Quand" corps="p-5">
        <div className="flex flex-col gap-5">
          <Select label="Répétition" className="w-full sm:w-80" value={f.strategie} onValueChange={(v) => mettre({ strategie: String(v) })} items={STRATEGIES} />
          {f.strategie === "manual" ? <p className="m-0 text-sm text-kumo-subtle">Vous la démarrez et la terminez depuis la liste des maintenances.</p> : (
            <>
              {f.strategie === "weekdays" && (
                <Checkbox.Group legend="Jours" value={f.jours} allValues={JOURS.map((_, i) => String(i))} onValueChange={(v) => mettre({ jours: v })} {...(essaye && manque.jours ? { error: manque.jours } : {})}>
                  <div className="flex flex-wrap gap-x-5 gap-y-2.5">{JOURS.map((j, i) => <Checkbox.Item key={j} value={String(i)} label={j} />)}</div>
                </Checkbox.Group>
              )}
              {f.strategie === "cron" && <Input label="Expression cron" className="font-mono" value={f.cron} onChange={(x) => mettre({ cron: x.target.value })} {...(essaye && manque.cron ? erreur(manque.cron) : { description: "Minute, heure, jour du mois, mois, jour de la semaine." })} />}
              {f.strategie === "monthdays" && <Input label="Jours du mois" className="w-full sm:w-80" value={f.mois} onChange={(x) => mettre({ mois: x.target.value })} {...(essaye && manque.mois ? erreur(manque.mois) : { description: "Séparés par des virgules." })} />}
              <div className="grid items-start gap-5 sm:grid-cols-3">
                {f.strategie === "single" && <Input type="date" label="Date" value={f.date} onChange={(x) => mettre({ date: x.target.value })} />}
                {f.strategie === "interval" && <Input label="Tous les (jours)" inputMode="numeric" value={f.n} onChange={(x) => mettre({ n: x.target.value })} />}
                {f.strategie !== "cron" && <Input type="time" label="Heure de début" value={f.heure} onChange={(x) => mettre({ heure: x.target.value })} />}
                <Input label="Durée, en minutes" inputMode="numeric" value={f.duree} onChange={(x) => mettre({ duree: x.target.value })} {...(essaye && manque.duree ? erreur(manque.duree) : f.strategie !== "cron" && minutes > 0 ? { description: `Fin à ${plusTard(f.heure, minutes)}.` } : {})} />
              </div>
            </>
          )}
        </div>
      </Carte>
      <Carte titre="Réglages supplémentaires" corps="px-5 py-3">
        <Depliable titre="Description et activation">
          <InputArea label="Description" rows={2} value={f.description} onChange={(x) => mettre({ description: x.target.value })} description="Visible seulement dans l’administration." />
          <Switch label="Maintenance active" checked={f.active} onCheckedChange={(v) => mettre({ active: v })} />
        </Depliable>
      </Carte>
      <div className="flex justify-end gap-2"><LinkButton href={lien("/maintenances")} variant="secondary">Annuler</LinkButton><Button type="submit" variant="primary">{m ? "Enregistrer" : "Planifier"}</Button></div>
    </form>
  );
}

/* ----------------------------------------------------------------------- Annonce */

function Annonce({ m }: { m: Maintenance }) {
  const e = useMaquette();
  const { peut } = useDroits();
  const pages = e.pages.filter((p) => p.publiee && p.composants.some((c) => c.publie && m.cibles.includes(c.moniteur)));
  const p = pages.find((x) => x.id === m.annonce?.page) ?? pages[0];
  const couverts = p?.composants.filter((c) => c.publie && m.cibles.includes(c.moniteur)) ?? [];
  const [titre, setTitre] = useState(m.annonce?.titre ?? m.nom);
  const [message, setMessage] = useState(m.annonce?.message ?? "");
  const [composants, setComposants] = useState((m.annonce?.composants ?? couverts.map((c) => c.id)).map(String));
  const [essaye, setEssaye] = useState(false);
  const [retrait, setRetrait] = useState(false);
  const gerer = peut("manage_maintenance") && peut("manage_pages");
  if (!p)
    return (
      <Page>
        <EnTete titre="Annoncer la maintenance" texte={`${m.nom}. ${m.resume}.`} />
        <Vide icone={<MegaphoneIcon size={40} className="text-kumo-subtle" />} titre="Aucune page ne peut l’annoncer" texte={`Aucune page publiée ne montre ${nomsCibles(e, m)}. Ajoutez ce moniteur à une page, puis revenez ici.`}><LinkButton href={lien("/pages")} variant="primary">Voir les pages de statut</LinkButton></Vide>
      </Page>
    );
  const annonce = { page: p.id, titre: titre.trim() || m.nom, message: message.trim() || "Votre message.", composants: composants.map(Number) };
  return (
    <Page>
      <EnTete titre="Annoncer la maintenance" etiquette={m.annonce && <Pastille ton="success">Annoncée</Pastille>} texte={`${m.nom}. ${m.resume}.`} actions={gerer && m.annonce && <Button variant="secondary-destructive" onClick={() => setRetrait(true)}>Retirer l’annonce…</Button>} />
      <form noValidate className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_392px]"
        onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (!titre.trim() || !message.trim() || composants.length === 0) return; changer("maintenances", m.id, { annonce }); annoncer("Annonce publiée", `Visible sur « ${p.titre} ».`); aller("/maintenances"); }}>
        <div className="flex min-w-0 flex-col gap-6">
          <Carte titre="Annonce" corps="p-5">
            <div className="flex flex-col gap-5">
              {pages.length > 1 && <Select label="Page de statut" className="w-full" value={String(p.id)} items={Object.fromEntries(pages.map((x) => [String(x.id), x.titre]))} />}
              <Input label="Titre" value={titre} onChange={(x) => setTitre(x.target.value)} disabled={!gerer} {...erreur(essaye && !titre.trim() && "Donnez un titre.")} />
              <InputArea label="Message" rows={3} placeholder="Le service sera coupé quelques minutes." value={message} disabled={!gerer} onChange={(x) => setMessage(x.target.value)} {...erreur(essaye && !message.trim() && "Dites ce que vos visiteurs vont remarquer.")} />
              <Checkbox.Group legend="Composants concernés" value={composants} allValues={couverts.map((c) => String(c.id))} onValueChange={setComposants} {...(essaye && composants.length === 0 ? { error: "Choisissez au moins un composant." } : {})}>
                {couverts.map((c) => <Checkbox.Item key={c.id} value={String(c.id)} label={c.nom} />)}
              </Checkbox.Group>
            </div>
          </Carte>
          {!gerer && <Banner variant="secondary" size="sm" icon={<CalendarBlankIcon size={16} />} description="Votre rôle ne permet pas de modifier cette annonce." />}
          {gerer && <div className="flex justify-end gap-2"><LinkButton href={lien("/maintenances")} variant="secondary">Annuler</LinkButton><Button type="submit" variant="primary">{m.annonce ? "Enregistrer" : "Publier l’annonce"}</Button></div>}
        </div>
        <div className="min-w-0"><ApercuPublic page={p} depart="telephone" fixe essai={{ incidents: [], maintenances: [{ ...m, annonce }] }} /></div>
      </form>
      <Confirmation ouvert={retrait} fermer={() => setRetrait(false)} danger titre={`Retirer l’annonce « ${m.annonce?.titre ?? ""} » ?`} texte="Elle disparaît de la page publique. La maintenance reste prévue." action="Retirer l’annonce"
        surAction={() => { modifier((x) => ({ maintenances: x.maintenances.map((y) => { if (y.id !== m.id) return y; const { annonce: _, ...reste } = y; return reste; }) })); annoncer("Annonce retirée", m.nom); aller("/maintenances"); }} />
    </Page>
  );
}
