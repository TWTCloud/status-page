import { Badge, Banner, Button, DropdownMenu, Input, LayerCard, LinkButton, Loader } from "@cloudflare/kumo";
import { ArrowsClockwiseIcon, CheckCircleIcon, DotsThreeIcon, HardDrivesIcon, PlusIcon, ProhibitIcon, TrashIcon, WarningIcon } from "@phosphor-icons/react";
import { useEffect, useState, type FormEvent } from "react";
import { BadgeCollecteur, BadgeMoniteur, Cadre, Carte, Commande, Confirmation, Copiable, Depliable, Details, EnTete, Introuvable, Lecture, Page, SansDroit, Vide, erreur } from "../composants.tsx";
import type { Collecteur } from "../donnees.ts";
import { annoncer, avecIdentite, changer, lireEtat, modifier, noter, nouvelId, retirer, useDroits, useMaquette } from "../magasin.ts";
import { aller, lien, useRoute } from "../route.ts";
import { TYPES } from "../types-moniteur.ts";

const GENRES: Record<Collecteur["genre"], string> = { local: "Intégré au serveur", prive: "Installé par votre organisation", partage: "Partagé par la plateforme" };

/** Les codes ne sont montrés qu'une fois : quitter l'écran les oublie, comme dans le moteur. */
const codes = new Map<number, string>();
const nouveauCode = (id: number) => codes.set(id, `sp_pair_${id}_exemple_non_valide_${String(id * 7919).slice(0, 4)}`);

/* ------------------------------------------------------------------------- Liste */

export function Collecteurs({ partages }: { partages?: boolean }) {
  const e = useMaquette();
  const { peut, plateforme } = useDroits();
  const base = partages ? "/plateforme/collecteurs" : "/collecteurs";
  if (partages && !plateforme) return <SansDroit titre="Réservé aux administrateurs de la plateforme" texte="Demandez à un administrateur de la plateforme." />;
  const liste = e.collecteurs.filter((c) => !partages || c.genre === "partage");
  const gerer = partages ? plateforme : peut("manage_organisation");
  return (
    <Page>
      <EnTete
        titre={partages ? "Collecteurs partagés" : "Collecteurs"}
        texte={partages ? "Installés par vous, proposés à toutes les organisations de ce serveur." : "Les machines qui font les vérifications. Installez-en une dans un réseau privé pour surveiller ce qui s’y trouve."}
        actions={gerer && <LinkButton href={lien(`${base}/nouveau`)} variant="primary" icon={PlusIcon}>Ajouter un collecteur</LinkButton>}
      />
      <Lecture quoi="les collecteurs" lignes={4}>
        {liste.length === 0 ? (
          <Vide icone={<HardDrivesIcon size={40} className="text-kumo-subtle" />} titre="Aucun collecteur partagé" texte="Chaque organisation utilise le collecteur du serveur et les siens. Un collecteur partagé leur offre un autre point de vérification.">{gerer && <LinkButton href={lien(`${base}/nouveau`)} variant="primary">Ajouter un collecteur</LinkButton>}</Vide>
        ) : (
          <div className="flex flex-col gap-6">
            <Carte titre={liste.length === 1 ? "1 collecteur" : `${liste.length} collecteurs`} corps="p-0">
              <ul className="m-0 list-none p-0">
                {liste.map((c) => {
                  const n = e.moniteurs.filter((m) => m.collecteur === c.id && m.type !== "group").length;
                  return (
                    <li key={c.id} className="relative flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-4 first:border-t-0 hover:bg-kumo-tint">
                      <Cadre><HardDrivesIcon size={18} /></Cadre>
                      <div className="min-w-0 flex-1 basis-52">
                        <a href={lien(`${base}/${c.id}`)} className="text-base font-medium text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{c.nom}</a>
                        <div className="mt-0.5 text-sm text-kumo-subtle">{GENRES[c.genre]}</div>
                      </div>
                      <span className="w-32 text-sm text-kumo-subtle max-md:hidden">{n === 0 ? "Aucun moniteur" : n === 1 ? "1 moniteur" : `${n} moniteurs`}</span>
                      <span className="flex w-44 flex-col items-end gap-0.5 max-sm:w-full max-sm:items-start"><BadgeCollecteur etat={c.etat} />{c.genre !== "local" && c.etat !== "attente" && <span className="text-sm text-kumo-subtle">Contact {c.contact}</span>}</span>
                    </li>
                  );
                })}
              </ul>
            </Carte>
            {!partages && <Evenements />}
          </div>
        )}
      </Lecture>
    </Page>
  );
}

function Evenements() {
  const { situations } = useMaquette();
  const liste = [
    ...(situations.includes("collecteur") ? [{ nom: "Agence de Lyon", quoi: "Ne donne plus de nouvelles", quand: "aujourd’hui à 09:48" }] : []),
    { nom: "Agence de Lyon", quoi: "De retour : 214 résultats gardés pendant la coupure ont été reçus", quand: "20 décembre à 07:31" },
    { nom: "Agence de Lyon", quoi: "Ne donne plus de nouvelles", quand: "20 décembre à 03:57" },
  ];
  if (situations.includes("vide")) return null;
  return (
    <Carte titre="Événements récents" corps="p-0">
      <ul className="m-0 list-none p-0">
        {liste.map((x) => <li key={x.quand} className="flex flex-wrap items-baseline gap-x-4 gap-y-0.5 border-t border-kumo-hairline px-4 py-3 first:border-t-0"><span className="text-base font-medium">{x.nom}</span><span className="min-w-0 flex-1 basis-60 text-base text-kumo-subtle">{x.quoi}</span><span className="chiffres text-sm text-kumo-subtle">{x.quand}</span></li>)}
      </ul>
    </Carte>
  );
}

/* ------------------------------------------------------------------------- Ajout */

export function NouveauCollecteur({ partage }: { partage?: boolean }) {
  const e = useMaquette();
  const { peut, plateforme } = useDroits();
  const [nom, setNom] = useState("");
  const [region, setRegion] = useState("");
  const [essaye, setEssaye] = useState(false);
  const base = partage ? "/plateforme/collecteurs" : "/collecteurs";
  if (partage ? !plateforme : !(peut("manage_organisation") && peut("issue_tokens"))) return <SansDroit titre="Vous ne pouvez pas ajouter de collecteur" />;
  const erreurNom = !nom.trim() ? "Donnez un nom : le lieu ou la machine." : e.collecteurs.some((c) => c.nom === nom.trim()) ? "Un collecteur porte déjà ce nom." : undefined;
  const creer = (x: FormEvent) => {
    x.preventDefault();
    setEssaye(true);
    if (erreurNom || (partage && !region.trim())) return;
    avecIdentite(() => {
      const id = nouvelId();
      nouveauCode(id);
      modifier((y) => ({ collecteurs: [...y.collecteurs, { id, nom: nom.trim(), genre: partage ? "partage" : "prive", ...(partage ? { region: region.trim() } : {}), etat: "attente", contact: "jamais", version: "", file: 0 }] }));
      aller(`${base}/${id}/appairage`);
    });
  };
  return (
    <Page etroite>
      <EnTete titre={partage ? "Ajouter un collecteur partagé" : "Ajouter un collecteur"} texte="Il vous faut une machine avec Docker, allumée en permanence, qui peut sortir sur Internet. Aucun port à ouvrir." />
      {!e.plateforme.adresse ? (
        <Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title="Le serveur n’a pas encore d’adresse publique"
          description={plateforme ? "Le collecteur doit savoir où joindre ce serveur, en HTTPS." : "Le collecteur doit savoir où joindre ce serveur, en HTTPS. Demandez à un administrateur de la plateforme de régler cette adresse."}
          {...(plateforme ? { action: <LinkButton href={lien("/plateforme/reglages/adresse")} size="sm" variant="primary">Régler l’adresse</LinkButton> } : {})} />
      ) : (
        <form noValidate onSubmit={creer} className="flex flex-col gap-6">
          <Carte titre="Collecteur" corps="p-5">
            <div className="flex flex-col gap-5">
              <Input label="Nom" placeholder="Agence de Lyon" value={nom} onChange={(x) => setNom(x.target.value)} {...(essaye && erreurNom ? erreur(erreurNom) : { description: "Le lieu ou la machine, pour le reconnaître dans la liste." })} />
              {partage && <Input label="Région" placeholder="Europe de l’Ouest" value={region} onChange={(x) => setRegion(x.target.value)} {...(essaye && !region.trim() ? erreur("Indiquez la région montrée aux organisations.") : { description: "Montrée aux organisations." })} />}
            </div>
          </Carte>
          <div className="flex justify-end gap-2"><LinkButton href={lien(base)} variant="secondary">Annuler</LinkButton><Button type="submit" variant="primary">Obtenir la commande</Button></div>
        </form>
      )}
    </Page>
  );
}

/** Lignes de la commande réelle du moteur (`templates/admin/collectors/pair.html`). */
const commande = (id: number, code: string, version: string, adresse: string) => `docker run -d --restart unless-stopped \\
  --name status-page-collector-${id} \\
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \\
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \\
  -p 127.0.0.1::8788 -v status-page-collector-${id}:/var/lib/status-page \\
  -e 'STATUS_PAGE_AGENT_PAIRING_CODE=${code}' \\
  'ghcr.io/twtcloud/status-page:${version}' agent \\
  --server-url '${adresse}' --data-dir /var/lib/status-page`;

export function Appairage({ partage }: { partage?: boolean }) {
  const { segments } = useRoute();
  const e = useMaquette();
  const id = Number(segments[partage ? 2 : 1]);
  const c = e.collecteurs.find((x) => x.id === id);
  const base = partage ? "/plateforme/collecteurs" : "/collecteurs";
  const [code] = useState(() => codes.get(id));
  const enAttente = c?.etat === "attente" && code !== undefined;

  // Simule le premier contact : le moteur l'apprend en interrogeant `pairing-status`.
  useEffect(() => {
    if (!enAttente) return;
    const minuterie = window.setTimeout(() => {
      changer("collecteurs", id, { etat: "enligne", contact: "à l’instant", version: lireEtat().version });
      noter("collecteur");
      codes.delete(id);
    }, 9000);
    return () => window.clearTimeout(minuterie);
  }, [enAttente, id]);

  if (!c) return <Introuvable titre="Ce collecteur n’existe pas" retour={base} libelle="Voir les collecteurs" />;
  if (c.etat === "enligne")
    return (
      <Page etroite>
        <EnTete titre={`« ${c.nom} » est relié`} texte="Il peut maintenant faire des vérifications depuis son réseau." />
        <LayerCard>
          <LayerCard.Primary className="flex-row flex-wrap items-center gap-4 p-5">
            <CheckCircleIcon size={28} weight="fill" className="shrink-0 text-kumo-success" />
            <div className="min-w-0 flex-1 basis-60 text-base">Premier contact {c.contact}, version <span className="chiffres">{c.version}</span>.</div>
            <div className="flex flex-wrap gap-2"><LinkButton href={lien(`${base}/${c.id}`)} variant="secondary">Voir sa fiche</LinkButton>{!partage && <LinkButton href={lien("/moniteurs/nouveau")} variant="primary">Ajouter un moniteur</LinkButton>}</div>
          </LayerCard.Primary>
        </LayerCard>
      </Page>
    );
  if (!code)
    return (
      <Page etroite>
        <EnTete titre={`Relier « ${c.nom} »`} />
        <Vide icone={<HardDrivesIcon size={40} className="text-kumo-subtle" />} titre="La commande n’est affichée qu’une fois" texte="Elle contient un code secret. Obtenez-en une nouvelle si vous ne l’avez pas copiée.">
          <Button variant="primary" onClick={() => avecIdentite(() => { nouveauCode(c.id); changer("collecteurs", c.id, { etat: "attente" }); aller(`${base}/${c.id}`); window.setTimeout(() => aller(`${base}/${c.id}/appairage`), 0); })}>Obtenir une nouvelle commande</Button>
        </Vide>
      </Page>
    );
  return (
    <Page etroite>
      <EnTete titre={`Relier « ${c.nom} »`} texte="Collez cette commande dans un terminal de l’autre machine. Rien d’autre à régler." />
      <div className="flex flex-col gap-6">
        <Commande principal texte={commande(c.id, code, e.version, e.plateforme.adresse)} />
        <div role="status" className="flex items-center gap-3.5 rounded-lg bg-kumo-base px-4 py-3.5 ring ring-kumo-line">
          <Loader size={20} aria-hidden="true" />
          <div className="min-w-0"><div className="text-base font-medium">En attente du collecteur…</div><div className="mt-0.5 text-sm text-pretty text-kumo-subtle">Cette page se met à jour toute seule. Le code de la commande vaut une heure et ne sert qu’une fois.</div></div>
        </div>
        <Carte titre="Besoin d’autre chose ?" corps="px-4 py-3">
          <div className="flex flex-col gap-1.5">
            <Depliable titre="Rien ne se passe">
              <ul className="m-0 flex flex-col gap-2 pb-2 pl-5 text-base text-pretty">
                <li>Regardez ce que dit le collecteur : <Copiable valeur={`docker logs status-page-collector-${c.id}`} /></li>
                <li>L’autre machine doit pouvoir ouvrir <span className="donnee">{e.plateforme.adresse}</span>.</li>
                <li>Le certificat de cette adresse doit être reconnu. Un certificat créé par le serveur lui-même est refusé.</li>
              </ul>
            </Depliable>
            <Depliable titre="Passer par l’assistant de l’autre machine">
              <p className="m-0 text-sm text-pretty text-kumo-subtle">Si Status Page y est déjà lancé et attend sa première configuration, choisissez le rôle « Collecteur » et recopiez ces deux valeurs.</p>
              <Details className="pb-2" lignes={[{ libelle: "Adresse du serveur", valeur: <Copiable valeur={e.plateforme.adresse} /> }, { libelle: "Code d’appairage", valeur: <Copiable valeur={code} /> }]} />
            </Depliable>
            <Depliable titre="Un conteneur du même nom existe déjà">
              <p className="m-0 text-sm text-pretty text-kumo-subtle">Arrêtez-le et retirez-le, puis relancez la commande. Ses données restent dans le volume.</p>
              <Commande texte={`docker stop status-page-collector-${c.id}\ndocker rm status-page-collector-${c.id}`} />
            </Depliable>
          </div>
        </Carte>
        <div className="flex justify-end"><LinkButton href={lien(`${base}/${c.id}`)} variant="secondary">Continuer plus tard</LinkButton></div>
      </div>
    </Page>
  );
}

/* ------------------------------------------------------------------------- Fiche */

export function FicheCollecteur({ partage }: { partage?: boolean }) {
  const { segments } = useRoute();
  const e = useMaquette();
  const { peut, plateforme } = useDroits();
  const [fenetre, setFenetre] = useState<"code" | "revoquer" | "supprimer" | null>(null);
  const c = e.collecteurs.find((x) => x.id === Number(segments[partage ? 2 : 1]));
  const base = partage ? "/plateforme/collecteurs" : "/collecteurs";
  if (!c) return <Introuvable titre="Ce collecteur n’existe pas" retour={base} libelle="Voir les collecteurs" />;
  const gerer = c.genre === "prive" ? peut("manage_organisation") : c.genre === "partage" && plateforme;
  const moniteurs = e.moniteurs.filter((m) => m.collecteur === c.id && m.type !== "group");
  const demander = () => avecIdentite(() => { nouveauCode(c.id); changer("collecteurs", c.id, { etat: "attente" }); aller(`${base}/${c.id}/appairage`); });
  return (
    <Page>
      <EnTete
        titre={c.nom} etiquette={<BadgeCollecteur etat={c.etat} />} texte={`${GENRES[c.genre]}.`}
        actions={
          <>
            {gerer && c.etat === "attente" && <Button variant="primary" onClick={demander}>Obtenir la commande</Button>}
            {gerer && (
              <DropdownMenu>
                <DropdownMenu.Trigger render={<Button data-petit variant="secondary" shape="square" aria-label={`Autres actions pour ${c.nom}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                <DropdownMenu.Content align="end" className="min-w-60">
                  {c.etat !== "attente" && <DropdownMenu.Item icon={ArrowsClockwiseIcon} onClick={() => setFenetre("code")}>Le relier de nouveau…</DropdownMenu.Item>}
                  {(c.etat === "enligne" || c.etat === "horsligne") && <DropdownMenu.Item icon={ProhibitIcon} onClick={() => setFenetre("revoquer")}>Couper sa liaison…</DropdownMenu.Item>}
                  <DropdownMenu.Separator />
                  <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setFenetre("supprimer")}>Supprimer…</DropdownMenu.Item>
                </DropdownMenu.Content>
              </DropdownMenu>
            )}
          </>
        }
      />
      <Lecture quoi="ce collecteur" lignes={3}>
        <div className="flex flex-col gap-6">
          {c.etat === "horsligne" && (
            <Banner variant="error" icon={<WarningIcon size={18} weight="fill" />} title={`Aucune nouvelle ${c.contact.replace("il y a", "depuis")}`}
              description={<>Vérifiez que la machine est allumée et qu’elle sort sur Internet, puis relancez le collecteur : <Copiable valeur={`docker restart status-page-collector-${c.id}`} /> Il enverra les résultats gardés pendant la coupure.</>} />
          )}
          {c.etat === "suspendu" && <Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title="Sa liaison a été coupée" description="Il ne reçoit plus de vérifications. Reliez-le de nouveau pour le remettre en service." {...(gerer ? { action: <Button size="sm" variant="primary" onClick={demander}>Obtenir une commande</Button> } : {})} />}
          <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_330px]">
            <Carte titre="Moniteurs vérifiés depuis ici" corps="p-0" commande={peut("manage_monitors") && !partage && c.etat !== "attente" && <LinkButton href={lien("/moniteurs/nouveau")} size="sm" variant="secondary" icon={PlusIcon}>Ajouter</LinkButton>}>
              {partage ? <p className="m-0 px-4 py-5 text-base text-pretty text-kumo-subtle">Les organisations choisissent ce collecteur dans les réglages de leurs moniteurs.</p>
                : moniteurs.length === 0 ? <p className="m-0 px-4 py-5 text-base text-kumo-subtle">Aucun moniteur pour le moment.</p> : (
                  <ul className="m-0 list-none p-0">
                    {moniteurs.map((m) => {
                      const Icone = TYPES[m.type].icone;
                      return (
                        <li key={m.id} className="relative flex items-center gap-3 border-t border-kumo-hairline px-4 py-3 first:border-t-0 hover:bg-kumo-tint">
                          <Cadre taille="sm"><Icone size={15} /></Cadre>
                          <a href={lien(`/moniteurs/${m.id}`)} className="min-w-0 flex-1 truncate text-base text-kumo-default no-underline after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:ring-2 focus-visible:after:ring-kumo-brand focus-visible:after:ring-inset">{m.nom}</a>
                          <BadgeMoniteur etat={m.etat} />
                        </li>
                      );
                    })}
                  </ul>
                )}
            </Carte>
            <Carte titre="Détails">
              <Details lignes={[
                ...(c.region ? [{ libelle: "Région", valeur: c.region }] : []),
                { libelle: "Dernier contact", valeur: c.contact },
                { libelle: "Version", valeur: c.version ? <span className="chiffres">{c.version}{c.version !== e.version && <Badge variant="outline" className="ml-2">Serveur : {e.version}</Badge>}</span> : <span className="text-kumo-subtle">Inconnue</span> },
                ...(c.genre === "prive" || partage ? [{ libelle: "Résultats en attente", valeur: c.etat === "horsligne" ? "Inconnu tant qu’il est hors ligne" : String(c.file) }] : []),
              ]} />
            </Carte>
          </div>
        </div>
      </Lecture>
      <Confirmation ouvert={fenetre === "code"} fermer={() => setFenetre(null)} titre={`Relier « ${c.nom} » de nouveau ?`} texte="Vous obtenez une nouvelle commande, pour changer de machine par exemple. La liaison actuelle reste valable tant que la commande n’a pas servi." action="Obtenir la commande" surAction={() => window.setTimeout(demander, 200)} />
      <Confirmation ouvert={fenetre === "revoquer"} fermer={() => setFenetre(null)} danger titre={`Couper la liaison de « ${c.nom} » ?`} action="Couper la liaison" texte={moniteurs.length ? `Ses ${moniteurs.length} moniteurs ne seront plus vérifiés jusqu’à ce que vous le reliiez de nouveau.` : "Il ne pourra plus rien envoyer au serveur jusqu’à ce que vous le reliiez de nouveau."}
        surAction={() => window.setTimeout(() => avecIdentite(() => { changer("collecteurs", c.id, { etat: "suspendu" }); annoncer("Liaison coupée", c.nom); }), 200)} />
      <Confirmation ouvert={fenetre === "supprimer"} fermer={() => setFenetre(null)} danger titre={`Supprimer « ${c.nom} » ?`} action="Supprimer le collecteur" bloque={moniteurs.length > 0}
        texte={moniteurs.length > 0 ? <>Impossible pour le moment : {moniteurs.length === 1 ? `le moniteur « ${moniteurs[0]!.nom} » l’utilise` : `${moniteurs.length} moniteurs l’utilisent`}. Changez d’abord « Vérifier depuis » dans {moniteurs.length === 1 ? "ses réglages" : "leurs réglages"}.</> : <>Pensez aussi à retirer le conteneur sur sa machine : <Copiable valeur={`docker rm -f status-page-collector-${c.id}`} /></>}
        surAction={() => { retirer("collecteurs", c.id); annoncer("Collecteur supprimé", c.nom); aller(base); }} />
    </Page>
  );
}
