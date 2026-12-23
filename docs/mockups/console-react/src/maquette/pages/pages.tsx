import { Badge, Banner, Button, Checkbox, DropdownMenu, Input, InputArea, LinkButton, Radio, Select, Switch } from "@cloudflare/kumo";
import {
  ArrowDownIcon, ArrowSquareOutIcon, ArrowUpIcon, BroadcastIcon, CheckCircleIcon, CodeIcon, DotsThreeIcon, EyeIcon, EyeSlashIcon, FolderPlusIcon, HandIcon, ImageIcon, PencilSimpleIcon, PlusIcon, TrashIcon, WarningIcon, XIcon,
} from "@phosphor-icons/react";
import { useRef, useState, type FormEvent, type ReactNode } from "react";
import { ApercuPublic, CadrePublic, contrasteAccent, etatAffiche } from "../apercu-public.tsx";
import { BadgeComposant, BadgePage, Cadre, Carte, Confirmation, Depliable, EnTete, Fenetre, Introuvable, Lecture, Marque, Onglets, Page, SansDroit, Vide, erreur } from "../composants.tsx";
import { ETATS_COMPOSANT, type Composant, type EtatComposant, type GroupePage, type PageStatut } from "../donnees.ts";
import { annoncer, changer, modifier, noter, nouvelId, retirer, useDroits, useMaquette } from "../magasin.ts";
import { aller, lien, useRoute } from "../route.ts";

const adresse = (p: PageStatut) => `status.example.com/p/${p.slug}/`;

/** La mention demandée : cette page reste hors de React. */
export function MentionServeur() {
  return (
    <Banner
      variant="secondary" className="text-kumo-default" icon={<CodeIcon size={18} />}
      title="La page publique n’est pas en React"
      description={<>Le moteur Status Page la sert lui-même : elle s’affiche sans l’administration. La commande <code className="donnee">status-page export-shell</code> l’exporte en fichiers statiques, à héberger ailleurs. Cet aperçu utilise ses vraies feuilles de style.</>}
    />
  );
}

/* ------------------------------------------------------------------------- Liste */

export function Pages() {
  const e = useMaquette();
  const { peut } = useDroits();
  return (
    <Page>
      <EnTete titre="Pages de statut" texte="Ce que vos utilisateurs consultent pour savoir si vos services fonctionnent." actions={peut("manage_pages") && e.pages.length > 0 && <LinkButton href={lien("/pages/nouvelle")} variant="primary" icon={PlusIcon}>Créer une page</LinkButton>} />
      <Lecture quoi="les pages de statut" lignes={3}>
        {e.pages.length === 0 ? (
          <Vide icone={<BroadcastIcon size={40} className="text-kumo-subtle" />} titre="Aucune page de statut" texte="Créez une page, choisissez les moniteurs à montrer, puis publiez-la. Elle reste invisible jusque-là.">
            {peut("manage_pages") && <LinkButton href={lien("/pages/nouvelle")} variant="primary">Créer une page</LinkButton>}
          </Vide>
        ) : (
          <Carte titre={`${e.pages.length} page${e.pages.length > 1 ? "s" : ""}`} corps="p-0">
            <ul className="m-0 list-none p-0">
              {e.pages.map((p) => {
                const dernier = e.incidents.find((i) => i.page === p.id && i.publie);
                return (
                  <li key={p.id} className="relative flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-4 first:border-t-0 hover:bg-kumo-tint">
                    <Cadre><BroadcastIcon size={18} /></Cadre>
                    <div className="min-w-0 flex-1 basis-60">
                      <a href={lien(`/pages/${p.id}`)} className="text-base font-medium text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{p.titre}</a>
                      <div className="mt-0.5 text-sm text-kumo-subtle">{p.publiee ? <span className="donnee">{adresse(p)}</span> : "Adresse disponible à la publication"}</div>
                    </div>
                    <div className="w-56 text-sm text-kumo-subtle max-lg:hidden">{dernier ? <>Dernier incident {dernier.debut.replace(/ à .*/, "")}</> : "Aucun incident publié"}</div>
                    <span className="flex items-center gap-2">{p.visibilite === "unlisted" && <Badge variant="outline">Non répertoriée</Badge>}<BadgePage publiee={p.publiee} /></span>
                  </li>
                );
              })}
            </ul>
          </Carte>
        )}
      </Lecture>
    </Page>
  );
}

/* ---------------------------------------------------------------------- Création */

const enSlug = (t: string) => t.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "").replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 63);

export function NouvellePage() {
  const e = useMaquette();
  const { peut } = useDroits();
  const [titre, setTitre] = useState("");
  const [slug, setSlug] = useState<string | null>(null);
  const [visibilite, setVisibilite] = useState("public");
  const [langue, setLangue] = useState("fr");
  const [description, setDescription] = useState("");
  const [essaye, setEssaye] = useState(false);
  if (!peut("manage_pages")) return <SansDroit titre="Vous ne pouvez pas créer de page" />;
  const identifiant = slug ?? enSlug(titre);
  const erreurSlug = !/^[a-z0-9]([a-z0-9-]*[a-z0-9])?$/.test(identifiant) ? "Des lettres minuscules, des chiffres et des tirets." : e.pages.some((p) => p.slug === identifiant) ? "Une autre page utilise déjà cette adresse." : undefined;
  const creer = (ev: FormEvent) => {
    ev.preventDefault();
    setEssaye(true);
    if (!titre.trim() || erreurSlug) return;
    const id = nouvelId();
    modifier((x) => ({ pages: [...x.pages, { id, titre: titre.trim(), slug: identifiant, description, langue: langue as "fr", visibilite: visibilite as "public", publiee: false, accent: "", logo: null, favicon: null, liens: [], mention: true, batons: "pleins", disposition: "legende", theme: "auto", groupes: [], composants: [] }] }));
    annoncer("Brouillon créé", "Ajoutez maintenant ce que la page doit montrer.");
    aller(`/pages/${id}`);
  };
  return (
    <Page etroite>
      <EnTete titre="Créer une page de statut" texte="Elle commence en brouillon : personne ne la voit avant sa publication." />
      <form noValidate onSubmit={creer} className="flex flex-col gap-6">
        <Carte titre="Page" corps="p-5">
          <div className="flex flex-col gap-5">
            <Input label="Titre" placeholder="Exemple Services" value={titre} onChange={(x) => setTitre(x.target.value)} description="Affiché en haut de la page." {...erreur(essaye && !titre.trim() && "Donnez un titre à la page.")} />
            <Input label="Adresse" className="font-mono" value={identifiant} onChange={(x) => setSlug(x.target.value.toLowerCase())} description={<>La page sera sur <span className="donnee">status.example.com/p/{identifiant || "…"}/</span></>} {...erreur(essaye && titre.trim() !== "" && erreurSlug)} />
            <Radio.Group legend="Qui peut la trouver une fois publiée ?" value={visibilite} onValueChange={(v) => setVisibilite(String(v))}>
              <Radio.Item value="public" label="Tout le monde" />
              <Radio.Item value="unlisted" label="Seulement ceux qui ont l’adresse (non répertoriée)" />
            </Radio.Group>
            <Depliable titre="Langue et description">
              <Select label="Langue de la page" className="w-full sm:w-64" value={langue} onValueChange={(v) => setLangue(String(v))} items={{ fr: "Français", en: "Anglais" }} />
              <InputArea label="Description" rows={2} value={description} onChange={(x) => setDescription(x.target.value)} description="Utilisée par les moteurs de recherche et les aperçus de lien." />
            </Depliable>
          </div>
        </Carte>
        <div className="flex justify-end gap-2"><LinkButton href={lien("/pages")} variant="secondary">Annuler</LinkButton><Button type="submit" variant="primary">Créer le brouillon</Button></div>
      </form>
    </Page>
  );
}

/* ------------------------------------------------------------------------- Fiche */

export function FichePage() {
  const { segments } = useRoute();
  const e = useMaquette();
  const { peut } = useDroits();
  const [fenetre, setFenetre] = useState<"publier" | "depublier" | "supprimer" | null>(null);
  const p = e.pages.find((x) => x.id === Number(segments[1]));
  if (!p) return <Introuvable titre="Cette page de statut n’existe pas" retour="/pages" libelle="Voir les pages" />;
  const gerer = peut("manage_pages");
  const onglet = segments[2] ?? "";
  const visibles = p.composants.filter((c) => c.publie).length;
  return (
    <Page>
      <EnTete
        titre={p.titre} etiquette={<BadgePage publiee={p.publiee} />}
        texte={p.publiee ? <><span className="donnee">{adresse(p)}</span>{p.visibilite === "unlisted" && ", non répertoriée"}</> : "Personne ne la voit encore."}
        actions={
          <>
            <LinkButton href={lien(`/apercu/${p.id}`)} variant="secondary" icon={ArrowSquareOutIcon}>{p.publiee ? "Voir la page" : "Prévisualiser"}</LinkButton>
            {gerer && !p.publiee && <Button variant="primary" onClick={() => setFenetre("publier")}>Publier</Button>}
            {gerer && (
              <DropdownMenu>
                <DropdownMenu.Trigger render={<Button data-petit variant="secondary" shape="square" aria-label={`Autres actions pour ${p.titre}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                <DropdownMenu.Content align="end" className="min-w-52">
                  {p.publiee && <><DropdownMenu.Item icon={EyeSlashIcon} onClick={() => setFenetre("depublier")}>Dépublier…</DropdownMenu.Item><DropdownMenu.Separator /></>}
                  <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setFenetre("supprimer")}>Supprimer…</DropdownMenu.Item>
                </DropdownMenu.Content>
              </DropdownMenu>
            )}
          </>
        }
      />
      <div className="mb-6"><Onglets base={`/pages/${p.id}`} onglets={[{ id: "", titre: "Composants" }, { id: "apparence", titre: "Apparence" }, ...(gerer ? [{ id: "reglages", titre: "Réglages" }] : [])]} /></div>
      <Lecture quoi="cette page" lignes={4}>
        {onglet === "apparence" ? <Apparence key={p.id} p={p} /> : onglet === "reglages" && gerer ? <ReglagesPage key={p.id} p={p} /> : <Composants p={p} />}
      </Lecture>

      <Confirmation ouvert={fenetre === "publier"} fermer={() => setFenetre(null)} titre={`Publier « ${p.titre} » ?`} action="Publier" bloque={visibles === 0}
        texte={visibles === 0 ? "Cette page n’a encore aucun composant à montrer. Ajoutez-en un d’abord." : <>{p.visibilite === "public" ? "Tout le monde" : "Toute personne qui a l’adresse"} pourra voir {visibles === 1 ? "1 composant" : `${visibles} composants`} sur <span className="donnee">{adresse(p)}</span></>}
        surAction={() => { changer("pages", p.id, { publiee: true }); noter("page"); annoncer("Page publiée", adresse(p)); }} />
      <Confirmation ouvert={fenetre === "depublier"} fermer={() => setFenetre(null)} titre={`Dépublier « ${p.titre} » ?`} action="Dépublier"
        texte={<>Vos visiteurs ne pourront plus ouvrir <span className="donnee">{adresse(p)}</span> ni son fichier JSON. Le contenu est conservé en brouillon.</>}
        surAction={() => { changer("pages", p.id, { publiee: false }); annoncer("Page dépubliée", p.titre); }} />
      <Suppression p={fenetre === "supprimer" ? p : null} fermer={() => setFenetre(null)} />
    </Page>
  );
}

function Suppression({ p, fermer }: { p: PageStatut | null; fermer: () => void }) {
  const e = useMaquette();
  const [garde, setGarde] = useState(p);
  const [saisie, setSaisie] = useState("");
  if (p && p !== garde) setGarde(p);
  const incidents = e.incidents.filter((i) => i.page === garde?.id).length;
  return (
    <Confirmation ouvert={p !== null} fermer={() => { fermer(); setSaisie(""); }} danger titre={`Supprimer « ${garde?.titre ?? ""} » ?`} action="Supprimer la page" bloque={saisie.trim() !== garde?.titre}
      texte={`La page, ses ${garde?.composants.length ?? 0} composants${incidents > 0 ? `, ses ${incidents} incidents` : ""} et ses annonces de maintenance sont effacés, sans retour possible. Les moniteurs restent.`}
      surAction={() => { if (!garde) return; retirer("pages", garde.id); modifier((x) => ({ incidents: x.incidents.filter((i) => i.page !== garde.id) })); annoncer("Page supprimée", garde.titre); aller("/pages"); }}>
      <Input label={`Saisissez « ${garde?.titre ?? ""} » pour confirmer`} autoComplete="off" value={saisie} onChange={(x) => setSaisie(x.target.value)} />
    </Confirmation>
  );
}

/* -------------------------------------------------------------------- Composants */

type Edition = { genre: "composant"; c?: Composant } | { genre: "force"; c: Composant } | { genre: "groupe"; g?: GroupePage } | { genre: "retirer"; c: Composant } | { genre: "retirer-groupe"; g: GroupePage } | null;

const echanger = <T,>(liste: T[], a: T, b: T | undefined): T[] => (b ? liste.map((x) => (x === a ? b : x === b ? a : x)) : liste);

function Composants({ p }: { p: PageStatut }) {
  const { peut } = useDroits();
  const [edition, setEdition] = useState<Edition>(null);
  const gerer = peut("manage_pages");
  const ecrire = (x: Partial<PageStatut>) => changer("pages", p.id, x);
  const blocs: { g: GroupePage | null; liste: Composant[] }[] = [{ g: null, liste: p.composants.filter((c) => c.groupe === null) }, ...p.groupes.map((g) => ({ g, liste: p.composants.filter((c) => c.groupe === g.id) }))];
  return (
    <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_392px]">
      <div className="flex min-w-0 flex-col gap-6">
        {gerer && (
          <div className="flex flex-wrap items-center gap-2">
            <Button variant={p.composants.length === 0 ? "primary" : "secondary"} icon={PlusIcon} onClick={() => setEdition({ genre: "composant" })}>Ajouter un composant</Button>
            <Button variant="secondary" icon={FolderPlusIcon} onClick={() => setEdition({ genre: "groupe" })}>Créer un groupe</Button>
          </div>
        )}
        {p.composants.length === 0 && p.groupes.length === 0 ? (
          <Vide icone={<BroadcastIcon size={40} className="text-kumo-subtle" />} titre="Cette page est vide" texte="Un composant montre l’état d’un moniteur sous un nom que vos visiteurs comprennent, « Paiement » plutôt que « srv-02 »." />
        ) : (
          blocs.filter((b) => b.g || b.liste.length > 0).map(({ g, liste }) => (
            <Carte
              key={g?.id ?? "sans"} titre={g?.nom ?? "Sans groupe"} {...(g?.description ? { texte: g.description } : {})} corps="p-0"
              commande={g && gerer && (
                <>
                  <Ordre nom={`le groupe ${g.nom}`} monter={p.groupes[0] === g ? undefined : () => ecrire({ groupes: echanger(p.groupes, g, p.groupes[p.groupes.indexOf(g) - 1]) })} descendre={p.groupes.at(-1) === g ? undefined : () => ecrire({ groupes: echanger(p.groupes, g, p.groupes[p.groupes.indexOf(g) + 1]) })} />
                  <DropdownMenu>
                    <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={`Actions pour le groupe ${g.nom}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                    <DropdownMenu.Content align="end" className="min-w-48">
                      <DropdownMenu.Item icon={PencilSimpleIcon} onClick={() => setEdition({ genre: "groupe", g })}>Modifier…</DropdownMenu.Item>
                      <DropdownMenu.Separator />
                      <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setEdition({ genre: "retirer-groupe", g })}>Supprimer le groupe…</DropdownMenu.Item>
                    </DropdownMenu.Content>
                  </DropdownMenu>
                </>
              )}
            >
              {liste.length === 0 ? <p className="m-0 px-4 py-5 text-sm text-kumo-subtle">Groupe vide : il n’apparaît pas sur la page.</p> : (
                <ul className="m-0 list-none p-0">
                  {liste.map((c, i) => (
                    <LigneComposant key={c.id} c={c} gerer={gerer} surEdition={setEdition} basculer={() => { ecrire({ composants: p.composants.map((x) => (x === c ? { ...c, publie: !c.publie } : x)) }); annoncer(c.publie ? `« ${c.nom} » est masqué` : `« ${c.nom} » est affiché`); }}
                      monter={i === 0 ? undefined : () => ecrire({ composants: echanger(p.composants, c, liste[i - 1]) })} descendre={i === liste.length - 1 ? undefined : () => ecrire({ composants: echanger(p.composants, c, liste[i + 1]) })} />
                  ))}
                </ul>
              )}
            </Carte>
          ))
        )}
      </div>
      <div className="min-w-0 lg:sticky lg:top-6"><ApercuPublic page={p} depart="telephone" fixe /></div>
      <FenetreComposant p={p} edition={edition} fermer={() => setEdition(null)} />
      <FenetreForce p={p} edition={edition} fermer={() => setEdition(null)} />
      <FenetreGroupe p={p} edition={edition} fermer={() => setEdition(null)} />
      <FenetreRetrait p={p} edition={edition} fermer={() => setEdition(null)} />
    </div>
  );
}

function Ordre({ nom, monter, descendre }: { nom: string; monter: (() => void) | undefined; descendre: (() => void) | undefined }) {
  return (
    <span className="flex">
      <Button variant="ghost" size="sm" shape="square" icon={ArrowUpIcon} aria-label={`Monter ${nom}`} disabled={!monter} onClick={monter} />
      <Button variant="ghost" size="sm" shape="square" icon={ArrowDownIcon} aria-label={`Descendre ${nom}`} disabled={!descendre} onClick={descendre} />
    </span>
  );
}

function LigneComposant({ c, gerer, surEdition, basculer, monter, descendre }: { c: Composant; gerer: boolean; surEdition: (e: Edition) => void; basculer: () => void; monter: (() => void) | undefined; descendre: (() => void) | undefined }) {
  const e = useMaquette();
  const source = e.moniteurs.find((m) => m.id === c.moniteur);
  return (
    <li className="flex flex-wrap items-center gap-x-3 gap-y-2 border-t border-kumo-hairline px-4 py-3 first:border-t-0">
      <div className="min-w-0 flex-1 basis-44">
        <div className="flex flex-wrap items-center gap-2 text-base font-medium text-kumo-default">{c.nom}{!c.publie && <Badge variant="outline">Masqué</Badge>}{c.force && <Badge variant="outline">État forcé</Badge>}</div>
        <div className="mt-0.5 truncate text-sm text-kumo-subtle">Moniteur : {source ? <a className="text-kumo-subtle hover:text-kumo-default" href={lien(`/moniteurs/${source.id}`)}>{source.nom}</a> : "supprimé"}</div>
      </div>
      <span className="max-sm:order-last max-sm:basis-full"><BadgeComposant etat={etatAffiche(c, e.incidents)} /></span>
      {gerer && (
        <span className="flex items-center">
          <Ordre nom={c.nom} monter={monter} descendre={descendre} />
          <DropdownMenu>
            <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={`Actions pour ${c.nom}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
            <DropdownMenu.Content align="end" className="min-w-52">
              <DropdownMenu.Item icon={PencilSimpleIcon} onClick={() => surEdition({ genre: "composant", c })}>Modifier…</DropdownMenu.Item>
              <DropdownMenu.Item icon={HandIcon} onClick={() => surEdition({ genre: "force", c })}>{c.force ? "Changer l’état forcé…" : "Forcer un état…"}</DropdownMenu.Item>
              <DropdownMenu.Item icon={c.publie ? EyeSlashIcon : EyeIcon} onClick={basculer}>{c.publie ? "Masquer" : "Afficher"}</DropdownMenu.Item>
              <DropdownMenu.Separator />
              <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => surEdition({ genre: "retirer", c })}>Retirer de la page…</DropdownMenu.Item>
            </DropdownMenu.Content>
          </DropdownMenu>
        </span>
      )}
    </li>
  );
}

function FenetreComposant({ p, edition, fermer }: { p: PageStatut; edition: Edition; fermer: () => void }) {
  const e = useMaquette();
  const ouvert = edition?.genre === "composant";
  const c = ouvert ? edition.c : undefined;
  const vide = { moniteur: "", nom: "", description: "", groupe: "aucun", publie: true, seuil: "" };
  const [f, setF] = useState(vide);
  const [vu, setVu] = useState<Edition>(null);
  const [essaye, setEssaye] = useState(false);
  if (ouvert && edition !== vu) {
    setVu(edition);
    setEssaye(false);
    setF(c ? { moniteur: String(c.moniteur), nom: c.nom, description: c.description, groupe: String(c.groupe ?? "aucun"), publie: c.publie, seuil: String(c.seuil ?? "") } : vide);
  }
  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  const libres = e.moniteurs.filter((m) => String(m.id) === f.moniteur || !p.composants.some((x) => x.moniteur === m.id));
  const source = e.moniteurs.find((m) => String(m.id) === f.moniteur);
  const nom = f.nom.trim() || source?.nom || "";
  const seuilFaux = f.seuil !== "" && !/^[1-9]\d*$/.test(f.seuil);
  const valider = () => {
    setEssaye(true);
    if (!source || seuilFaux) return false;
    const suite: Composant = { id: c?.id ?? nouvelId(), moniteur: source.id, nom, description: f.description, groupe: f.groupe !== "aucun" ? Number(f.groupe) : null, publie: f.publie, etat: c?.etat ?? (source.etat === "down" ? "major_outage" : source.etat === "unknown" || source.etat === "paused" ? "unknown" : "operational"), ...(f.seuil ? { seuil: Number(f.seuil) } : {}), ...(c?.force ? { force: c.force } : {}) };
    changer("pages", p.id, { composants: c ? p.composants.map((x) => (x.id === c.id ? suite : x)) : [...p.composants, suite] });
    annoncer(c ? "Composant enregistré" : "Composant ajouté", nom);
    return true;
  };
  return (
    <Fenetre ouvert={ouvert} fermer={fermer} titre={c ? `Modifier « ${c.nom} »` : "Ajouter un composant"} action={c ? "Enregistrer" : "Ajouter"} valider={valider}>
      <Select label="Moniteur" className="w-full" placeholder="Choisir un moniteur" value={f.moniteur || null} onValueChange={(v) => mettre({ moniteur: String(v) })} items={Object.fromEntries(libres.map((m) => [String(m.id), m.nom]))} {...(essaye && !source ? { error: "Choisissez le moniteur à montrer." } : { description: "Ce composant prend l’état de ce moniteur ou de ce groupe de moniteurs." })} />
      <Input label="Nom affiché" placeholder={source?.nom ?? "Paiement"} value={f.nom} onChange={(x) => mettre({ nom: x.target.value })} description="Le nom que vos visiteurs connaissent." />
      {p.groupes.length > 0 && <Select label="Groupe" className="w-full" value={f.groupe} onValueChange={(v) => mettre({ groupe: String(v) })} items={{ aucun: "Sans groupe", ...Object.fromEntries(p.groupes.map((g) => [String(g.id), g.nom])) }} />}
      <Checkbox label={p.publiee ? "Afficher tout de suite sur la page publique" : "Afficher sur la page une fois publiée"} checked={f.publie} onCheckedChange={(v) => mettre({ publie: Boolean(v) })} />
      <Depliable titre="Description et lenteur">
        <Input label="Description" value={f.description} onChange={(x) => mettre({ description: x.target.value })} description="Une phrase, visible sur la page publique." />
        <Input label="Performances dégradées au-delà de (ms)" inputMode="numeric" placeholder="800" value={f.seuil} onChange={(x) => mettre({ seuil: x.target.value })} {...(essaye && seuilFaux ? erreur("Un nombre entier de millisecondes.") : { description: "Laissez vide pour ne pas tenir compte du temps de réponse." })} />
      </Depliable>
    </Fenetre>
  );
}

function FenetreForce({ p, edition, fermer }: { p: PageStatut; edition: Edition; fermer: () => void }) {
  const ouvert = edition?.genre === "force";
  const [c, setC] = useState<Composant | null>(null);
  const [etat, setEtat] = useState("auto");
  const [motif, setMotif] = useState("");
  const [vu, setVu] = useState<Edition>(null);
  if (ouvert && edition !== vu) {
    setVu(edition);
    setC(edition.c);
    setEtat(edition.c.force?.etat ?? "auto");
    setMotif(edition.c.force?.motif ?? "");
  }
  return (
    <Fenetre ouvert={ouvert} fermer={fermer} titre={`État de « ${c?.nom ?? ""} »`} texte="Un état forcé remplace celui du moniteur sur la page, jusqu’à ce que vous reveniez à l’automatique." action="Appliquer"
      valider={() => {
        if (!c) return;
        const { force: _, ...reste } = c;
        changer("pages", p.id, { composants: p.composants.map((x) => (x.id === c.id ? (etat === "auto" ? reste : { ...reste, force: { etat: etat as EtatComposant, motif } }) : x)) });
        annoncer(etat === "auto" ? `« ${c.nom} » suit de nouveau son moniteur` : `« ${c.nom} » : ${ETATS_COMPOSANT[etat as EtatComposant].toLowerCase()}`);
      }}>
      <Radio.Group legend="État affiché" value={etat} onValueChange={(v) => setEtat(String(v))}>
        <Radio.Item value="auto" label="Automatique, d’après le moniteur" />
        {(Object.keys(ETATS_COMPOSANT) as EtatComposant[]).map((x) => <Radio.Item key={x} value={x} label={ETATS_COMPOSANT[x]} />)}
      </Radio.Group>
      {etat !== "auto" && <Input label="Motif" required={false} maxLength={240} value={motif} onChange={(x) => setMotif(x.target.value)} description="Pour votre équipe. Il n’est pas montré aux visiteurs." />}
    </Fenetre>
  );
}

function FenetreGroupe({ p, edition, fermer }: { p: PageStatut; edition: Edition; fermer: () => void }) {
  const ouvert = edition?.genre === "groupe";
  const g = ouvert ? edition.g : undefined;
  const [nom, setNom] = useState("");
  const [description, setDescription] = useState("");
  const [essaye, setEssaye] = useState(false);
  const [vu, setVu] = useState<Edition>(null);
  if (ouvert && edition !== vu) {
    setVu(edition);
    setNom(g?.nom ?? "");
    setDescription(g?.description ?? "");
    setEssaye(false);
  }
  return (
    <Fenetre ouvert={ouvert} fermer={fermer} titre={g ? `Modifier « ${g.nom} »` : "Créer un groupe"} texte="Un groupe rassemble des composants sous un titre que l’on peut replier." action={g ? "Enregistrer" : "Créer"}
      valider={() => {
        setEssaye(true);
        if (!nom.trim()) return false;
        changer("pages", p.id, { groupes: g ? p.groupes.map((x) => (x.id === g.id ? { ...x, nom: nom.trim(), description } : x)) : [...p.groupes, { id: nouvelId(), nom: nom.trim(), description }] });
        annoncer(g ? "Groupe enregistré" : "Groupe créé", nom.trim());
        return true;
      }}>
      <Input label="Nom du groupe" value={nom} onChange={(x) => setNom(x.target.value)} {...erreur(essaye && !nom.trim() && "Donnez un nom au groupe.")} />
      <Input label="Description" required={false} value={description} onChange={(x) => setDescription(x.target.value)} />
    </Fenetre>
  );
}

function FenetreRetrait({ p, edition, fermer }: { p: PageStatut; edition: Edition; fermer: () => void }) {
  const ouvert = edition?.genre === "retirer" || edition?.genre === "retirer-groupe";
  const [vu, setVu] = useState<Edition>(null);
  if (ouvert && edition !== vu) setVu(edition);
  const nom = vu?.genre === "retirer" ? vu.c.nom : vu?.genre === "retirer-groupe" ? vu.g.nom : "";
  const groupe = vu?.genre === "retirer-groupe";
  return (
    <Confirmation ouvert={ouvert} fermer={fermer} danger titre={groupe ? `Supprimer le groupe « ${nom} » ?` : `Retirer « ${nom} » de la page ?`} action={groupe ? "Supprimer le groupe" : "Retirer"}
      texte={groupe ? "Ses composants restent sur la page, dans « Sans groupe »." : `${p.publiee ? "Vos visiteurs ne le verront plus. " : ""}Le moniteur continue de fonctionner.`}
      surAction={() => {
        if (vu?.genre === "retirer") changer("pages", p.id, { composants: p.composants.filter((x) => x.id !== vu.c.id) });
        if (vu?.genre === "retirer-groupe") changer("pages", p.id, { groupes: p.groupes.filter((x) => x.id !== vu.g.id), composants: p.composants.map((x) => (x.groupe === vu.g.id ? { ...x, groupe: null } : x)) });
        annoncer(groupe ? "Groupe supprimé" : "Composant retiré", nom);
      }} />
  );
}

/* --------------------------------------------------------------------- Apparence */

function Apparence({ p }: { p: PageStatut }) {
  const { peut } = useDroits();
  const gerer = peut("manage_pages");
  const [f, setF] = useState({ accent: p.accent, logo: p.logo, favicon: p.favicon, liens: p.liens, batons: p.batons, disposition: p.disposition, theme: p.theme });
  const [essaye, setEssaye] = useState(false);
  const change = JSON.stringify(f) !== JSON.stringify({ accent: p.accent, logo: p.logo, favicon: p.favicon, liens: p.liens, batons: p.batons, disposition: p.disposition, theme: p.theme });
  const valide = f.accent === "" || /^#[a-f0-9]{6}$/i.test(f.accent);
  const contraste = contrasteAccent(f.accent);
  const lienFaux = (l: { libelle: string; url: string }) => (!l.libelle.trim() ? "Donnez un nom à ce lien." : !/^https?:\/\/\S+\.\S+/.test(l.url) ? "L’adresse commence par https://." : undefined);
  const enregistrer = () => {
    setEssaye(true);
    if (!valide || f.liens.some(lienFaux)) return;
    changer("pages", p.id, f);
    annoncer("Apparence enregistrée", p.publiee ? "Visible sur la page publique dans la minute." : "Visible à la publication.");
  };
  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  return (
    <div className="flex flex-col gap-6">
      <MentionServeur />
      <div className="grid items-start gap-6 lg:grid-cols-[360px_minmax(0,1fr)]">
        {gerer && (
          <div className="flex min-w-0 flex-col gap-6">
            <Carte titre="Affichage" corps="p-5">
              <div className="flex flex-col gap-4">
                <Select label="Mise en page" className="w-full" value={f.disposition} onValueChange={(v) => mettre({ disposition: v as PageStatut["disposition"] })} items={{ legende: "Légende sous les bâtons", liste: "Liste", cartes: "Cartes" }} />
                <Select label="Bâtons de disponibilité" className="w-full" value={f.batons} onValueChange={(v) => mettre({ batons: v as PageStatut["batons"] })} items={{ pleins: "Pleins", arrondis: "Arrondis", reperes: "Avec repères aux jours d’incident" }} />
                <Select label="Thème" className="w-full" value={f.theme} onValueChange={(v) => mettre({ theme: v as PageStatut["theme"] })} items={{ auto: "Automatique, avec bouton pour le visiteur", clair: "Toujours clair", sombre: "Toujours sombre" }} />
              </div>
            </Carte>
            <Carte titre="Couleur d’accent" corps="p-5">
              <div className="flex items-end gap-3">
                <label className="relative size-9 shrink-0 cursor-pointer overflow-hidden rounded-lg ring ring-kumo-line focus-within:ring-2 focus-within:ring-kumo-brand">
                  <span className="sr-only">Choisir la couleur</span>
                  <input type="color" value={valide && f.accent ? f.accent : "#28664d"} onChange={(x) => mettre({ accent: x.target.value })} className="absolute -inset-2 size-14 cursor-pointer border-0 p-0" />
                </label>
                <div className="min-w-0 flex-1"><Input label="Code de la couleur" className="font-mono" placeholder="#28664d" value={f.accent} onChange={(x) => mettre({ accent: x.target.value.trim() })} aria-invalid={!valide || undefined} /></div>
                {f.accent && <Button variant="ghost" onClick={() => mettre({ accent: "" })}>Rétablir</Button>}
              </div>
              <div className="mt-3 text-sm text-pretty text-kumo-subtle" role="status">
                {!valide ? <span className="text-kumo-danger">Écrivez un code comme #28664d.</span> : f.accent === "" ? "Vert d’origine. Utilisée pour les boutons et les liens."
                  : <Lisibilite {...contraste} />}
              </div>
            </Carte>
            <Carte titre="Images" corps="p-0">
              <ChoixImage nom="Logo" aide="PNG, JPEG ou WebP, 512 Kio et 2048 × 2048 px au plus." max={512} valeur={f.logo} changer={(logo) => mettre({ logo })} />
              <ChoixImage nom="Icône d’onglet" aide="PNG, JPEG ou WebP, 128 Kio au plus." max={128} valeur={f.favicon} changer={(favicon) => mettre({ favicon })} />
            </Carte>
            <Carte titre="Liens de bas de page" corps={f.liens.length ? "p-5" : "p-4"} commande={<Button size="sm" variant="secondary" icon={PlusIcon} onClick={() => mettre({ liens: [...f.liens, { libelle: "", url: "" }] })}>Ajouter</Button>}>
              {f.liens.length === 0 ? <p className="m-0 text-sm text-kumo-subtle">Aucun lien. Ajoutez par exemple votre site ou une page de contact.</p> : (
                <ul className="m-0 flex list-none flex-col gap-4 p-0">
                  {f.liens.map((l, i) => (
                    <li key={i} className="flex items-start gap-2">
                      <div className="flex min-w-0 flex-1 flex-col gap-2">
                        <Input aria-label={`Nom du lien ${i + 1}`} placeholder="Contact" value={l.libelle} onChange={(x) => mettre({ liens: f.liens.map((y, j) => (j === i ? { ...y, libelle: x.target.value } : y)) })} />
                        <Input aria-label={`Adresse du lien ${i + 1}`} placeholder="https://www.example.com/contact" className="font-mono" value={l.url} onChange={(x) => mettre({ liens: f.liens.map((y, j) => (j === i ? { ...y, url: x.target.value } : y)) })} {...erreur(essaye && lienFaux(l))} />
                      </div>
                      <Button variant="ghost" shape="square" icon={XIcon} aria-label={`Retirer le lien ${l.libelle || i + 1}`} onClick={() => mettre({ liens: f.liens.filter((_, j) => j !== i) })} />
                    </li>
                  ))}
                </ul>
              )}
            </Carte>
            <div className="flex flex-wrap items-center justify-end gap-2">
              {change && <Button variant="secondary" onClick={() => { setEssaye(false); setF({ accent: p.accent, logo: p.logo, favicon: p.favicon, liens: p.liens, batons: p.batons, disposition: p.disposition, theme: p.theme }); }}>Annuler</Button>}
              <Button variant="primary" disabled={!change} onClick={enregistrer}>Enregistrer</Button>
            </div>
          </div>
        )}
        <ApercuPublic page={{ ...p, ...f, accent: valide ? f.accent : p.accent }} />
      </div>
    </div>
  );
}

function Lisibilite({ clair, sombre }: { clair: boolean; sombre: boolean }) {
  if (clair && sombre) return <span className="flex gap-1.5"><CheckCircleIcon size={16} className="mt-0.5 shrink-0" />Lisible en thème clair et en thème sombre.</span>;
  return (
    <span className="flex gap-1.5">
      <WarningIcon size={16} className="mt-0.5 shrink-0 text-kumo-warning" />
      <span>{clair ? "Lisible en thème clair. En thème sombre, elle manque de contraste : la page y garde son vert d’origine." : sombre ? "Lisible en thème sombre. En thème clair, elle manque de contraste : la page y garde son vert d’origine." : "Pas assez contrastée pour être lue. La page garde son vert d’origine dans les deux thèmes."}</span>
    </span>
  );
}

function ChoixImage({ nom, aide, max, valeur, changer: ecrire }: { nom: string; aide: string; max: number; valeur: string | null; changer: (v: string | null) => void }) {
  const champ = useRef<HTMLInputElement>(null);
  const [probleme, setProbleme] = useState<string>();
  const lire = (fichier: File | undefined) => {
    if (!fichier) return;
    if (!["image/png", "image/jpeg", "image/webp"].includes(fichier.type)) return setProbleme(`« ${fichier.name} » n’est pas une image PNG, JPEG ou WebP.`);
    if (fichier.size > max * 1024) return setProbleme(`« ${fichier.name} » pèse ${Math.ceil(fichier.size / 1024)} Kio. Le maximum est ${max} Kio.`);
    setProbleme(undefined);
    const lecteur = new FileReader();
    lecteur.onload = () => ecrire(String(lecteur.result));
    lecteur.readAsDataURL(fichier);
  };
  return (
    <div className="flex items-start gap-3.5 border-t border-kumo-hairline px-4 py-4 first:border-t-0">
      <span className="flex size-11 shrink-0 items-center justify-center overflow-hidden rounded-lg bg-kumo-canvas text-kumo-subtle ring ring-kumo-line">{valeur ? <img src={valeur} alt="" className="size-full object-contain" /> : <ImageIcon size={18} />}</span>
      <div className="min-w-0 flex-1">
        <div className="text-base font-medium text-kumo-default">{nom}</div>
        <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{aide}</div>
        {probleme && <div role="alert" className="mt-1 text-sm text-kumo-danger">{probleme}</div>}
        <div className="mt-3 flex gap-2">
          <Button size="sm" variant="secondary" aria-label={`Choisir : ${nom}`} onClick={() => champ.current?.click()}>{valeur ? "Remplacer" : "Choisir un fichier"}</Button>
          {valeur && <Button size="sm" variant="ghost" aria-label={`Retirer : ${nom}`} onClick={() => ecrire(null)}>Retirer</Button>}
        </div>
        <input ref={champ} type="file" accept="image/png,image/jpeg,image/webp" hidden onChange={(e) => { lire(e.target.files?.[0]); e.target.value = ""; }} />
      </div>
    </div>
  );
}

/* ---------------------------------------------------------------------- Réglages */

function ReglagesPage({ p }: { p: PageStatut }) {
  const e = useMaquette();
  const depart = { titre: p.titre, slug: p.slug, description: p.description, langue: p.langue as string, visibilite: p.visibilite as string, mention: p.mention };
  const [f, setF] = useState(depart);
  const [essaye, setEssaye] = useState(false);
  const change = JSON.stringify(f) !== JSON.stringify(depart);
  const erreurSlug = !/^[a-z0-9]([a-z0-9-]*[a-z0-9])?$/.test(f.slug) ? "Des lettres minuscules, des chiffres et des tirets." : e.pages.some((x) => x.id !== p.id && x.slug === f.slug) ? "Une autre page utilise déjà cette adresse." : undefined;
  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  return (
    <form noValidate className="flex max-w-[760px] flex-col gap-6" onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (!f.titre.trim() || erreurSlug) return; changer("pages", p.id, { ...f, langue: f.langue as "fr", visibilite: f.visibilite as "public" }); annoncer("Réglages enregistrés", f.titre); }}>
      <Carte titre="Page" corps="p-5">
        <div className="flex flex-col gap-5">
          <Input label="Titre" value={f.titre} onChange={(x) => mettre({ titre: x.target.value })} {...erreur(essaye && !f.titre.trim() && "Donnez un titre à la page.")} />
          <Input label="Adresse" className="font-mono" value={f.slug} onChange={(x) => mettre({ slug: x.target.value.toLowerCase() })} description={<>status.example.com/p/{f.slug || "…"}/</>} {...erreur(essaye && erreurSlug)} />
          {p.publiee && f.slug !== p.slug && <Banner variant="alert" size="sm" icon={<WarningIcon size={16} weight="fill" />} description="L’ancienne adresse ne fonctionnera plus. Prévenez les personnes qui l’ont enregistrée." />}
          <InputArea label="Description" rows={2} required={false} value={f.description} onChange={(x) => mettre({ description: x.target.value })} />
          <Select label="Langue" className="w-full sm:w-64" value={f.langue} onValueChange={(v) => mettre({ langue: String(v) })} items={{ fr: "Français", en: "Anglais" }} />
          <Radio.Group legend="Qui peut la trouver une fois publiée ?" value={f.visibilite} onValueChange={(v) => mettre({ visibilite: String(v) })}>
            <Radio.Item value="public" label="Tout le monde" />
            <Radio.Item value="unlisted" label="Seulement ceux qui ont l’adresse (non répertoriée)" />
          </Radio.Group>
          <Switch label="Afficher la mention TWT Cloud" checked={f.mention} onCheckedChange={(v) => mettre({ mention: v })} />
        </div>
      </Carte>
      <div className="flex justify-end"><Button type="submit" variant="primary" disabled={!change}>Enregistrer</Button></div>
    </form>
  );
}

/* --------------------------------------------------------------- Page en grandeur */

/** La page publique telle que la voit un visiteur, hors de l'administration. */
export function PagePublique(): ReactNode {
  const { segments, parametres } = useRoute();
  const e = useMaquette();
  const p = e.pages.find((x) => x.id === Number(segments[1]));
  if (!p) return <Introuvable titre="Cette page de statut n’existe pas" retour="/pages" libelle="Voir les pages" />;
  const sombre = document.documentElement.dataset.mode === "dark" || parametres.get("mode") === "sombre";
  return (
    <div className="flex h-dvh flex-col">
      <header className="flex min-h-12 shrink-0 flex-wrap items-center gap-x-4 gap-y-1 border-b border-kumo-line bg-kumo-base px-4 py-1.5 text-sm">
        <Marque taille={20} />
        <h1 className="m-0 min-w-0 flex-1 truncate text-sm font-normal text-kumo-subtle">Page publique « {p.titre} »{p.publiee ? "" : ", en brouillon"} : servie par le moteur, sans React</h1>
        <LinkButton href={lien(`/pages/${p.id}`)} size="sm" variant="secondary" >Revenir à l’administration</LinkButton>
      </header>
      <div className="min-h-0 flex-1"><CadrePublic page={p} largeur="ordinateur" sombre={sombre} pleine /></div>
    </div>
  );
}
