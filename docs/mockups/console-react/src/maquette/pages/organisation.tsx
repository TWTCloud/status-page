import { Badge, Banner, Button, Collapsible, Combobox, Input, LinkButton, Radio, Select, cn } from "@cloudflare/kumo";
import { CaretRightIcon, ClockCounterClockwiseIcon, KeyIcon, PlusIcon, WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { Carte, Confirmation, CopierTexte, Depliable, Details, EnTete, Fenetre, Lecture, Page, SansDroit, Vide, erreur } from "../composants.tsx";
import { ouvrirOrganisation } from "../coquille.tsx";
import { PORTEES, type Evenement, type Jeton, type Portee } from "../donnees.ts";
import { annoncer, avecIdentite, modifier, nomRole, nouvelId, retirer, useDroits, useMaquette } from "../magasin.ts";
import { aller, lien, useRoute } from "../route.ts";

/* -------------------------------------------------------------------- Jetons d'API */

export function Jetons() {
  const e = useMaquette();
  const { peut } = useDroits();
  const { parametres } = useRoute();
  const [creer, setCreer] = useState(parametres.get("nouveau") !== null);
  const [secret, setSecret] = useState<{ nom: string; valeur: string } | null>(null);
  const [revoquer, setRevoquer] = useState<Jeton | null>(null);
  if (!peut("read_tokens") && !peut("issue_tokens")) return <SansDroit titre="Vous ne gérez pas les jetons d’API" />;
  return (
    <Page>
      <EnTete titre="Jetons d’API" texte="Un jeton laisse un script ou un autre logiciel agir dans cette organisation, sans mot de passe." actions={peut("issue_tokens") && e.jetons.length > 0 && <Button variant="primary" icon={PlusIcon} onClick={() => setCreer(true)}>Créer un jeton</Button>} />
      <Lecture quoi="les jetons" lignes={3}>
        {e.jetons.length === 0 ? <Vide icone={<KeyIcon size={40} className="text-kumo-subtle" />} titre="Aucun jeton" texte="Créez-en un quand un script ou un moniteur Push doit parler à Status Page.">{peut("issue_tokens") && <Button variant="primary" onClick={() => setCreer(true)}>Créer un jeton</Button>}</Vide> : (
          <Carte titre={e.jetons.length === 1 ? "1 jeton" : `${e.jetons.length} jetons`} corps="p-0">
            <ul className="m-0 list-none p-0">
              {e.jetons.map((j) => (
                <li key={j.id} className="flex flex-wrap items-center gap-x-6 gap-y-2 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
                  <div className="min-w-0 flex-1 basis-56">
                    <div className="flex flex-wrap items-center gap-2 text-base font-medium">{j.nom}<Badge variant="outline">{PORTEES[j.portee].nom}</Badge></div>
                    <div className="mt-0.5 text-sm text-kumo-subtle">{j.moniteur ? `Pour « ${e.moniteurs.find((m) => m.id === j.moniteur)?.nom ?? "moniteur supprimé"} »` : PORTEES[j.portee].texte}</div>
                  </div>
                  <div className="text-sm text-kumo-subtle max-sm:w-full"><span className="block">Utilisé : {j.utilise.toLowerCase()}</span><span className="block">{j.expire === "Jamais" ? "N’expire pas" : `Expire le ${j.expire}`}</span></div>
                  {peut("revoke_tokens") && <Button size="sm" variant="secondary" aria-label={`Révoquer ${j.nom}`} onClick={() => setRevoquer(j)}>Révoquer…</Button>}
                </li>
              ))}
            </ul>
          </Carte>
        )}
      </Lecture>
      <NouveauJeton key={parametres.toString()} ouvert={creer} fermer={() => setCreer(false)} fait={setSecret} />
      <Fenetre ouvert={secret !== null} fermer={() => setSecret(null)} titre={`Copiez le jeton « ${secret?.nom ?? ""} »`} texte="Il n’est affiché qu’une fois. Gardez-le comme un mot de passe.">
        <div className="rounded-lg bg-kumo-canvas p-4 ring ring-kumo-line"><code className="donnee block break-all">{secret?.valeur}</code></div>
        <div className="flex justify-end gap-2"><Button variant="secondary" size="sm" onClick={() => setSecret(null)}>J’ai terminé</Button><CopierTexte principal texte={secret?.valeur ?? ""} libelle="Copier le jeton" /></div>
      </Fenetre>
      <Confirmation ouvert={revoquer !== null} fermer={() => setRevoquer(null)} danger titre={`Révoquer « ${revoquer?.nom ?? ""} » ?`} action="Révoquer le jeton" texte="Ce qui utilise ce jeton perd l’accès tout de suite. C’est définitif."
        surAction={() => { if (revoquer) { retirer("jetons", revoquer.id); annoncer("Jeton révoqué", revoquer.nom); } }} />
    </Page>
  );
}

function NouveauJeton({ ouvert, fermer, fait }: { ouvert: boolean; fermer: () => void; fait: (s: { nom: string; valeur: string }) => void }) {
  const e = useMaquette();
  const { parametres } = useRoute();
  const vise = parametres.get("moniteur") ?? "";
  const pushs = e.moniteurs.filter((m) => m.type === "push");
  const [nom, setNom] = useState(vise ? `Signal de ${pushs.find((m) => String(m.id) === vise)?.nom ?? "mon script"}` : "");
  const [portee, setPortee] = useState<string>(parametres.get("nouveau") === "push" ? "push" : "read");
  const [moniteur, setMoniteur] = useState(vise || String(pushs[0]?.id ?? ""));
  const [expire, setExpire] = useState("");
  const [essaye, setEssaye] = useState(false);
  const dejaPush = portee === "push" && e.jetons.find((j) => j.portee === "push" && String(j.moniteur) === moniteur);
  const passe = expire !== "" && expire <= "2026-12-22";
  return (
    <Fenetre ouvert={ouvert} fermer={() => { fermer(); setEssaye(false); }} titre="Créer un jeton" action="Créer le jeton"
      valider={() => {
        setEssaye(true);
        if (!nom.trim() || passe || (portee === "push" && (!moniteur || dejaPush))) return false;
        const id = nouvelId();
        const jeton: Jeton = { id, nom: nom.trim(), portee: portee as Portee, ...(portee === "push" ? { moniteur: Number(moniteur) } : {}), expire: expire ? new Intl.DateTimeFormat("fr-FR", { dateStyle: "long", timeZone: "UTC" }).format(new Date(expire)) : "Jamais", utilise: "Jamais" };
        window.setTimeout(() => avecIdentite(() => { modifier((x) => ({ jetons: [jeton, ...x.jetons] })); window.setTimeout(() => fait({ nom: jeton.nom, valeur: `sp_exemple_non_valide_${id}_0000000000000000` }), 200); }), 200);
        return true;
      }}>
      <Input label="Nom" placeholder="Rapport de disponibilité" value={nom} onChange={(x) => setNom(x.target.value)} {...(essaye && !nom.trim() ? erreur("Donnez un nom : ce qui utilisera ce jeton.") : { description: "Ce qui l’utilisera." })} />
      <Radio.Group legend="Ce qu’il permet" value={portee} onValueChange={(v) => setPortee(String(v))}>
        {(["read", "write", "push", "admin"] as Portee[]).filter((p) => p !== "push" || pushs.length > 0).map((p) => <Radio.Item key={p} value={p} label={<><span className="font-medium">{PORTEES[p].nom}</span><span className="block text-sm font-normal text-kumo-subtle">{PORTEES[p].texte}</span></>} />)}
      </Radio.Group>
      {portee === "push" && <Select label="Moniteur Push" className="w-full" value={moniteur} onValueChange={(v) => setMoniteur(String(v))} items={Object.fromEntries(pushs.map((m) => [String(m.id), m.nom]))} {...(dejaPush ? { error: `Il a déjà le jeton « ${dejaPush.nom} ». Révoquez-le avant d’en créer un autre.` } : {})} />}
      <Input type="date" label="Expire le" required={false} value={expire} onChange={(x) => setExpire(x.target.value)} {...(passe ? erreur("Choisissez une date à venir.") : { description: "À la fin de la journée, heure UTC. Vide : il n’expire pas." })} />
    </Fenetre>
  );
}

/* ------------------------------------------------------------------------ Journal */

export function Journal() {
  const e = useMaquette();
  const { peut } = useDroits();
  const [plus, setPlus] = useState(false);
  if (!peut("read_audit")) return <SansDroit titre="Vous ne consultez pas le journal" />;
  const liste = plus ? [...e.journal, ...ANCIENS] : e.journal;
  return (
    <Page>
      <EnTete titre="Journal" texte="Qui a changé quoi dans cette organisation. Gardé 365 jours." />
      <Lecture quoi="le journal" lignes={6}>
        {liste.length === 0 ? <Vide icone={<ClockCounterClockwiseIcon size={40} className="text-kumo-subtle" />} titre="Rien pour le moment" texte="Les changements apparaîtront ici." /> : (
          <Carte titre="Changements" corps="p-0" {...(e.journal.length > 5 && !plus ? { pied: <Button size="sm" variant="secondary" onClick={() => setPlus(true)}>Voir les plus anciens</Button> } : {})}>
            <ul className="m-0 list-none p-0">{liste.map((x) => <LigneJournal key={x.id} x={x} />)}</ul>
          </Carte>
        )}
      </Lecture>
    </Page>
  );
}

const ANCIENS: Evenement[] = [
  { id: -1, quand: "28 novembre à 17:20", auteur: "admin@example.com", action: "Canal créé", objet: "Téléphone d’astreinte", genre: "Canal" },
  { id: -2, quand: "24 novembre à 09:41", auteur: "admin@example.com", action: "Membre retiré", objet: "ancien@example.com", genre: "Membre" },
];

function LigneJournal({ x }: { x: Evenement }) {
  const [ouvert, setOuvert] = useState(false);
  return (
    <li className="border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
      <Collapsible.Root open={ouvert} onOpenChange={setOuvert}>
        <div className="flex flex-wrap items-baseline gap-x-5 gap-y-1">
          <div className="min-w-0 flex-1 basis-72 text-base"><span className="font-medium">{x.action}</span> <span className="break-words text-kumo-subtle">{x.genre === "Invitation" ? x.objet : `« ${x.objet} »`}</span></div>
          <span className="text-sm break-all text-kumo-subtle sm:w-56">{x.auteur}</span>
          <span className="chiffres text-sm text-kumo-subtle sm:w-40 sm:text-right">{x.quand}</span>
        </div>
        {x.apres && (
          <>
            <Collapsible.Trigger render={<Button variant="ghost" size="sm" className="mt-1 -ml-2.5"><CaretRightIcon size={12} className={cn("transition-transform duration-200", ouvert && "rotate-90")} />Voir le changement</Button>} />
            <Collapsible.Panel><Details className="pt-2 pb-1 sm:max-w-[640px]" lignes={[{ libelle: "Avant", valeur: x.avant }, { libelle: "Après", valeur: x.apres }]} /></Collapsible.Panel>
          </>
        )}
      </Collapsible.Root>
    </li>
  );
}

/* --------------------------------------------------------- Réglages d'organisation */

const fuseaux = [...new Set(["Europe/Paris", ...Intl.supportedValuesOf("timeZone"), "UTC"])];

export function ChampFuseau({ libelle, aide, valeur, changer }: { libelle: string; aide?: string; valeur: string; changer: (v: string) => void }) {
  return (
    <Combobox items={fuseaux} value={valeur} onValueChange={(v) => v && changer(String(v))} label={libelle} {...(aide ? { description: aide } : {})}>
      <Combobox.TriggerValue className="w-full" />
      <Combobox.Content>
        <Combobox.Input placeholder="Chercher une ville" aria-label="Chercher un fuseau horaire" />
        <Combobox.Empty>Aucun fuseau de ce nom.</Combobox.Empty>
        <Combobox.List>{(f: string) => <Combobox.Item key={f} value={f}>{f}</Combobox.Item>}</Combobox.List>
      </Combobox.Content>
    </Combobox>
  );
}

const enSlug = (x: string) => x.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "").replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 64);
const slugValide = (s: string) => /^[a-z0-9]+(-[a-z0-9]+)*$/.test(s);

export function Reglages() {
  const e = useMaquette();
  const { peut } = useDroits();
  const org = e.organisations.find((o) => o.id === e.org)!;
  const [f, setF] = useState({ nom: org.nom, slug: org.slug, fuseau: "Europe/Paris", canal: String(e.canaux.find((c) => c.defaut)?.id ?? "aucun"), jours: "365" });
  const [supprimer, setSupprimer] = useState(false);
  const [confirme, setConfirme] = useState("");
  if (!peut("manage_organisation")) return <SansDroit titre="Vous ne modifiez pas les réglages de l’organisation" />;
  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  const fautes = { nom: !f.nom.trim() && "Donnez un nom.", slug: !slugValide(f.slug) && "Des lettres minuscules, des chiffres et des tirets.", jours: !/^[1-9]\d*$/.test(f.jours) && "Un nombre entier de jours, 1 au moins." };
  return (
    <Page etroite>
      <EnTete titre="Réglages" texte={`Ils s’appliquent à toute l’organisation « ${org.nom} ».`} />
      <Lecture quoi="les réglages" lignes={4}>
        <form noValidate className="flex flex-col gap-6" onSubmit={(x) => {
          x.preventDefault();
          if (Object.values(fautes).some(Boolean)) return;
          modifier((y) => ({ organisations: y.organisations.map((o) => (o.id === org.id ? { ...o, nom: f.nom.trim(), slug: f.slug } : o)), canaux: y.canaux.map((c) => ({ ...c, defaut: String(c.id) === f.canal })) }));
          annoncer("Réglages enregistrés");
        }}>
          <Carte titre="Organisation" corps="p-5">
            <div className="flex flex-col gap-5">
              <Input label="Nom" value={f.nom} onChange={(x) => mettre({ nom: x.target.value })} {...erreur(fautes.nom)} />
              <ChampFuseau libelle="Fuseau horaire des maintenances" aide="Une maintenance prévue à 22:00 commence à 22:00 dans ce fuseau, été comme hiver." valeur={f.fuseau} changer={(v) => mettre({ fuseau: v })} />
              {e.canaux.length > 0 && <Select label="Canal coché d’office" className="w-full" value={f.canal} onValueChange={(v) => mettre({ canal: String(v) })} items={{ aucun: "Aucun", ...Object.fromEntries(e.canaux.map((c) => [String(c.id), c.nom])) }} description="Pour les prochains moniteurs. Vous pourrez le décocher à chaque fois." />}
              <Depliable titre="Adresse et journal">
                <Input label="Identifiant dans l’adresse" className="font-mono" value={f.slug} onChange={(x) => mettre({ slug: x.target.value })} {...(fautes.slug ? erreur(fautes.slug) : { description: f.slug !== org.slug ? "Les liens enregistrés vers cette administration ne fonctionneront plus." : "Il figure dans les adresses de l’administration et de l’API." })} />
                <Input label="Garder le journal, en jours" inputMode="numeric" className="sm:w-40" value={f.jours} onChange={(x) => mettre({ jours: x.target.value })} {...erreur(fautes.jours)} />
              </Depliable>
            </div>
          </Carte>
          <div className="flex justify-end"><Button type="submit" variant="primary">Enregistrer</Button></div>
        </form>
        {peut("delete_organisation") && (
          <Carte titre="Supprimer l’organisation" className="mt-8" corps="flex-row flex-wrap items-center justify-between gap-4 p-5">
            <p className="m-0 min-w-0 flex-1 basis-72 text-base text-pretty text-kumo-subtle">Ses moniteurs, son historique, ses pages, ses canaux et ses jetons sont effacés.</p>
            <Button variant="secondary-destructive" onClick={() => setSupprimer(true)}>Supprimer…</Button>
          </Carte>
        )}
      </Lecture>
      <Confirmation ouvert={supprimer} fermer={() => { setSupprimer(false); setConfirme(""); }} danger titre={`Supprimer « ${org.nom} » ?`} action="Supprimer l’organisation" bloque={confirme !== org.nom}
        texte={`${e.moniteurs.length} moniteurs, ${e.pages.length} pages de statut, ${e.canaux.length} canaux et ${e.jetons.length} jetons sont effacés, avec tout l’historique. Rien ne peut être récupéré.`}
        surAction={() => window.setTimeout(() => avecIdentite(() => { modifier((x) => ({ organisations: x.organisations.filter((o) => o.id !== org.id) })); annoncer("Organisation supprimée", org.nom); aller("/organisations"); }), 200)}>
        <Input label={<>Écrivez <span className="font-semibold">{org.nom}</span> pour confirmer</>} aria-label={`Écrivez ${org.nom} pour confirmer`} autoComplete="off" value={confirme} onChange={(x) => setConfirme(x.target.value)} />
      </Confirmation>
    </Page>
  );
}

/* ------------------------------------------------------------------ Organisations */

export function Organisations() {
  const e = useMaquette();
  const creer = e.adminPlateforme;
  return (
    <Page etroite>
      <EnTete titre="Vos organisations" texte="Chacune a ses moniteurs, ses pages et ses membres." actions={creer && <LinkButton href={lien("/organisations/nouvelle")} variant="primary" icon={PlusIcon}>Créer une organisation</LinkButton>} />
      {e.organisations.length === 0 ? <Vide icone={<KeyIcon size={40} className="text-kumo-subtle" />} titre="Vous n’avez pas d’organisation" texte="Demandez une invitation à un membre, ou créez votre organisation." /> : (
        <Carte titre={e.organisations.length === 1 ? "1 organisation" : `${e.organisations.length} organisations`} corps="p-0">
          <ul className="m-0 list-none p-0">
            {e.organisations.map((o) => (
              <li key={o.id} className="flex flex-wrap items-center justify-between gap-3 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
                <div className="min-w-0"><div className="text-base font-medium">{o.nom}</div><div className="mt-0.5 text-sm text-kumo-subtle">{nomRole(e, o.role)}</div></div>
                {o.id === e.org ? <Badge variant="outline">Ouverte</Badge> : <Button size="sm" variant="secondary" aria-label={`Ouvrir ${o.nom}`} onClick={() => ouvrirOrganisation(o.id)}>Ouvrir</Button>}
              </li>
            ))}
          </ul>
        </Carte>
      )}
      {!creer && <p className="mt-4 mb-0 text-sm text-kumo-subtle">Pour créer une organisation, adressez-vous à un administrateur de la plateforme.</p>}
    </Page>
  );
}

export function NouvelleOrganisation() {
  const e = useMaquette();
  const [nom, setNom] = useState("");
  const [slug, setSlug] = useState<string | null>(null);
  const [fuseau, setFuseau] = useState("Europe/Paris");
  const [essaye, setEssaye] = useState(false);
  if (!e.adminPlateforme) return <SansDroit titre="Vous ne pouvez pas créer d’organisation" texte="Demandez à un administrateur de la plateforme, ou faites-vous inviter dans une organisation existante." />;
  const s = slug ?? enSlug(nom);
  const pris = e.organisations.some((o) => o.slug === s);
  return (
    <Page etroite>
      <EnTete titre="Créer une organisation" texte="Vous en serez propriétaire. Vous inviterez les autres ensuite." />
      <form noValidate className="flex flex-col gap-6" onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (!nom.trim() || !slugValide(s) || pris) return; modifier((y) => ({ organisations: [...y.organisations, { id: s, nom: nom.trim(), slug: s, role: "owner" }] })); annoncer("Organisation créée", nom.trim()); aller("/organisations"); }}>
        <Carte titre="Organisation" corps="p-5">
          <div className="flex flex-col gap-5">
            <Input label="Nom" placeholder="Mon entreprise" value={nom} onChange={(x) => setNom(x.target.value)} {...erreur(essaye && !nom.trim() && "Donnez un nom.")} />
            <Input label="Identifiant dans l’adresse" className="font-mono" value={s} onChange={(x) => setSlug(x.target.value)} {...(pris ? erreur("Cet identifiant est déjà pris.") : essaye && nom && !slugValide(s) ? erreur("Des lettres minuscules, des chiffres et des tirets.") : { description: "Rempli d’après le nom. Il figure dans les adresses." })} />
            <ChampFuseau libelle="Fuseau horaire" valeur={fuseau} changer={setFuseau} />
          </div>
        </Carte>
        <div className="flex justify-end gap-2"><LinkButton href={lien("/organisations")} variant="secondary">Annuler</LinkButton><Button type="submit" variant="primary">Créer l’organisation</Button></div>
      </form>
    </Page>
  );
}

/* --------------------------------------------------------------------- Mon compte */

export function MonCompte() {
  const e = useMaquette();
  const [langue, setLangue] = useState("fr");
  const [fuseau, setFuseau] = useState("Europe/Paris");
  const [desactiver, setDesactiver] = useState(false);
  const moi = e.membres.find((m) => m.vous)?.email ?? "admin@example.com";
  return (
    <Page etroite>
      <EnTete titre="Mon compte" texte={<>{moi}, adresse vérifiée</>} />
      <div className="flex flex-col gap-6">
        <Carte titre="Vérification en deux étapes" corps="flex-row flex-wrap items-center justify-between gap-4 p-5">
          <div className="min-w-0 flex-1 basis-72">
            <div className="text-base font-medium">{e.deuxFacteurs ? "Activée" : "Pas encore activée"}</div>
            <p className="m-0 mt-0.5 text-sm text-pretty text-kumo-subtle">{e.deuxFacteurs ? "Un code de votre téléphone est demandé à la connexion et avant les actions sensibles." : "Elle est nécessaire pour ajouter un collecteur, créer un jeton ou changer les droits de quelqu’un."}</p>
          </div>
          {e.deuxFacteurs ? (
            <div className="flex flex-wrap gap-2"><Button variant="secondary" onClick={() => modifier({ enrolement: true, apresIdentite: () => annoncer("Application remplacée") })}>Changer de téléphone</Button><Button variant="ghost" onClick={() => setDesactiver(true)}>Désactiver…</Button></div>
          ) : <Button variant="primary" onClick={() => modifier({ apresIdentite: () => annoncer("Vérification en deux étapes activée") })}>Activer</Button>}
        </Carte>
        <Carte titre="Langue et heure" corps="p-5">
          <form className="flex flex-col gap-5" onSubmit={(x) => { x.preventDefault(); annoncer("Préférences enregistrées"); }}>
            <div className="grid items-start gap-5 sm:grid-cols-2">
              <Select label="Langue" className="w-full" value={langue} onValueChange={(v) => setLangue(String(v))} items={{ fr: "Français", en: "English" }} />
              <ChampFuseau libelle="Fuseau horaire" valeur={fuseau} changer={setFuseau} />
            </div>
            <div className="flex justify-end"><Button type="submit" variant="primary">Enregistrer</Button></div>
          </form>
        </Carte>
        {e.plateforme.oidc && <Carte titre="Compte d’entreprise" corps="flex-row flex-wrap items-center justify-between gap-4 p-5"><p className="m-0 text-base text-kumo-subtle">Aucun compte relié.</p><Button variant="secondary" onClick={() => avecIdentite(() => annoncer("Compte relié"))}>Relier</Button></Carte>}
        <p className="m-0 text-sm text-kumo-subtle">Pour changer de mot de passe, déconnectez-vous puis choisissez <a className="text-kumo-link" href={lien("/connexion/oubli")}>« Mot de passe oublié »</a>.</p>
      </div>
      <Confirmation ouvert={desactiver} fermer={() => setDesactiver(false)} danger titre="Désactiver la vérification en deux étapes ?" action="Désactiver" texte="Votre mot de passe suffira pour entrer. Vous serez déconnecté de vos autres appareils, et les actions sensibles vous seront refusées."
        surAction={() => window.setTimeout(() => { modifier({ identiteConfirmee: false }); avecIdentite(() => { modifier({ deuxFacteurs: false, identiteConfirmee: false }); annoncer("Vérification désactivée"); }); }, 200)}><Banner variant="alert" size="sm" icon={<WarningIcon size={16} weight="fill" />} description="Une confirmation d’identité vous sera demandée." /></Confirmation>
    </Page>
  );
}
