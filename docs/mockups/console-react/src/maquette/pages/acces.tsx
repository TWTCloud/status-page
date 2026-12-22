import { Badge, Banner, Button, Checkbox, DropdownMenu, Input, InputArea, LinkButton, Select, cn } from "@cloudflare/kumo";
import { CopyIcon, DotsThreeIcon, PencilSimpleIcon, PlusIcon, TrashIcon, UserMinusIcon, WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { Carte, Confirmation, EnTete, Fenetre, Introuvable, Lecture, Ligne, Onglets, Page, Pastille, SansDroit, erreur } from "../composants.tsx";
import { DROITS_DELEGABLES, GROUPES_DROITS, ROLES_FIXES, type Invitation, type Membre, type Permission, type Role } from "../donnees.ts";
import { annoncer, avecIdentite, changer, modifier, nomRole, nouvelId, retirer, tousLesRoles, trouverRole, useDroits, useMaquette, type Etat } from "../magasin.ts";
import { menuVisible } from "../menu.ts";
import { aller, lien, useRoute } from "../route.ts";

const ONGLETS = [{ id: "", titre: "Membres" }, { id: "roles", titre: "Rôles" }];

/** On ne donne que des droits qu'on a soi-même : le moteur refuse le reste. */
const attribuables = (e: Etat, droits: Permission[]) => tousLesRoles(e).filter((r) => r.droits.every((d) => droits.includes(d)));

function Entete({ actions }: { actions?: React.ReactNode }) {
  const e = useMaquette();
  return (
    <>
      <EnTete titre="Membres et rôles" texte={`Qui peut entrer dans ${e.organisations.find((o) => o.id === e.org)?.nom ?? "l’organisation"}, et ce que chacun peut y faire.`} actions={actions} />
      <div className="mb-5"><Onglets base="/membres" onglets={ONGLETS} /></div>
    </>
  );
}

/* ----------------------------------------------------------------------- Membres */

export function Membres() {
  const e = useMaquette();
  const { peut, droits } = useDroits();
  const [inviter, setInviter] = useState(false);
  const [retrait, setRetrait] = useState<Membre | null>(null);
  const [role, setRole] = useState<{ m: Membre; vers: string } | null>(null);
  const [revoquer, setRevoquer] = useState<Invitation | null>(null);
  if (!peut("manage_members") && !peut("manage_roles")) return <SansDroit titre="Vous ne gérez pas les membres" />;
  const gerer = peut("manage_members");
  const proprietaires = e.membres.filter((m) => m.role === "owner" && m.actif).length;
  const choix = attribuables(e, droits);
  return (
    <Page>
      <Entete actions={gerer && <Button variant="primary" icon={PlusIcon} onClick={() => setInviter(true)}>Inviter quelqu’un</Button>} />
      <Lecture quoi="les membres" lignes={4}>
        <div className="flex flex-col gap-6">
          <Carte titre={e.membres.length === 1 ? "1 membre" : `${e.membres.length} membres`} corps="p-0">
            <ul className="m-0 list-none p-0">
              {e.membres.map((m) => {
                const dernier = m.role === "owner" && proprietaires === 1;
                const modifiable = gerer && !dernier && (trouverRole(e, m.role)?.droits.every((d) => droits.includes(d)) ?? true);
                return (
                  <li key={m.id} className="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
                    <div className="min-w-0 flex-1 basis-60">
                      <div className="text-base font-medium break-all">{m.email}{m.vous && <span className="ml-1.5 font-normal text-kumo-subtle">(vous)</span>}</div>
                      <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{dernier && gerer ? "Seul propriétaire : nommez-en un autre avant de changer ce rôle." : trouverRole(e, m.role)?.description}</div>
                    </div>
                    {modifiable ? <Select className="w-40" aria-label={`Rôle de ${m.email}`} value={m.role} onValueChange={(v) => String(v) !== m.role && setRole({ m, vers: String(v) })} items={Object.fromEntries(choix.map((r) => [r.id, r.nom]))} /> : <Badge variant="outline">{nomRole(e, m.role)}</Badge>}
                    {gerer && <Button variant="ghost" shape="square" icon={UserMinusIcon} aria-label={`Retirer ${m.email}`} disabled={!modifiable} className={cn(!modifiable && "invisible max-sm:hidden")} onClick={() => setRetrait(m)} />}
                  </li>
                );
              })}
            </ul>
          </Carte>
          {e.invitations.length > 0 && (
            <Carte titre="Invitations" corps="p-0">
              {e.invitations.map((i) => (
                <Ligne key={i.id} titre={<span className="break-all">{i.email}</span>} texte={`${nomRole(e, i.role)}, ${i.quand}`}>
                  {i.etat === "attente" ? <Pastille ton="warning">En attente</Pastille> : <Badge variant="outline">Expirée</Badge>}
                  {gerer && <Button size="sm" variant="secondary" aria-label={`Renvoyer l’invitation à ${i.email}`} onClick={() => { changer("invitations", i.id, { etat: "attente", quand: "envoyée à l’instant, valable 7 jours" }); annoncer("Invitation renvoyée", i.email); }}>Renvoyer</Button>}
                  {gerer && <Button size="sm" variant="ghost" aria-label={`Annuler l’invitation de ${i.email}`} onClick={() => setRevoquer(i)}>Annuler</Button>}
                </Ligne>
              ))}
            </Carte>
          )}
        </div>
      </Lecture>
      <Inviter ouvert={inviter} fermer={() => setInviter(false)} choix={choix} />
      <Confirmation ouvert={role !== null} fermer={() => setRole(null)} titre={`Donner le rôle « ${role ? nomRole(e, role.vers) : ""} » ?`} action="Changer le rôle"
        texte={<><span className="font-medium break-all">{role?.m.email}</span> devra se reconnecter. {role && trouverRole(e, role.vers)?.description}</>}
        surAction={() => { if (role) { changer("membres", role.m.id, { role: role.vers }); annoncer("Rôle modifié", `${role.m.email} : ${nomRole(e, role.vers)}`); } }} />
      <Confirmation ouvert={retrait !== null} fermer={() => setRetrait(null)} danger titre="Retirer ce membre ?" action="Retirer de l’organisation"
        texte={<><span className="font-medium break-all">{retrait?.email}</span> perd l’accès tout de suite. Les jetons d’API créés par ce compte cessent de fonctionner.</>}
        surAction={() => { if (retrait) { retirer("membres", retrait.id); annoncer("Membre retiré", retrait.email); } }} />
      <Confirmation ouvert={revoquer !== null} fermer={() => setRevoquer(null)} danger titre="Annuler cette invitation ?" action="Annuler l’invitation" retour="Garder"
        texte={<>Le code déjà envoyé à <span className="font-medium break-all">{revoquer?.email}</span> ne fonctionnera plus.</>}
        surAction={() => { if (revoquer) { retirer("invitations", revoquer.id); annoncer("Invitation annulée", revoquer.email); } }} />
    </Page>
  );
}

function Inviter({ ouvert, fermer, choix }: { ouvert: boolean; fermer: () => void; choix: Role[] }) {
  const e = useMaquette();
  const [email, setEmail] = useState("");
  const [role, setRole] = useState("viewer");
  const [essaye, setEssaye] = useState(false);
  const probleme = !/^\S+@\S+\.\S+$/.test(email.trim()) ? "Saisissez une adresse e-mail complète." : e.membres.some((m) => m.email === email.trim()) ? "Cette adresse appartient déjà à un membre." : e.invitations.some((i) => i.email === email.trim()) ? "Une invitation est déjà en attente pour cette adresse." : undefined;
  return (
    <Fenetre ouvert={ouvert} fermer={() => { fermer(); setEssaye(false); }} titre="Inviter quelqu’un" texte="La personne reçoit un code par e-mail. Il est valable 7 jours." action="Envoyer l’invitation"
      valider={() => {
        setEssaye(true);
        if (probleme) return false;
        modifier((x) => ({ invitations: [{ id: nouvelId(), email: email.trim(), role, etat: "attente", quand: "envoyée à l’instant, valable 7 jours" }, ...x.invitations] }));
        annoncer("Invitation envoyée", email.trim());
        setEmail("");
        setEssaye(false);
        return true;
      }}>
      {!e.plateforme.smtp && <Banner variant="alert" size="sm" icon={<WarningIcon size={16} weight="fill" />} description="Ce serveur ne sait pas encore envoyer d’e-mails : l’invitation partira quand le relais d’envoi sera réglé." />}
      <Input type="email" label="Adresse e-mail" placeholder="prenom@example.com" value={email} onChange={(x) => setEmail(x.target.value)} {...erreur(essaye && probleme)} />
      <Select label="Rôle" className="w-full" value={role} onValueChange={(v) => setRole(String(v))} items={Object.fromEntries(choix.map((r) => [r.id, r.nom]))} description={trouverRole(e, role)?.description ?? ""} />
    </Fenetre>
  );
}

/* ------------------------------------------------------------------------- Rôles */

const resume = (r: Role) => {
  const n = r.droits.filter((d) => d !== "read").length;
  return n === 0 ? "Lecture seule" : r.id === "owner" ? "Tous les droits" : n === 1 ? "Lecture et 1 droit" : `Lecture et ${n} droits`;
};

export function Roles() {
  const e = useMaquette();
  const { peut } = useDroits();
  const [supprimer, setSupprimer] = useState<Role | null>(null);
  if (!peut("manage_members") && !peut("manage_roles")) return <SansDroit titre="Vous ne gérez pas les rôles" />;
  const gerer = peut("manage_roles");
  const utilises = (r: Role) => e.membres.filter((m) => m.role === r.id).length + e.invitations.filter((i) => i.role === r.id).length;
  const combien = (r: Role) => { const n = e.membres.filter((m) => m.role === r.id).length; return n === 0 ? "Aucun membre" : n === 1 ? "1 membre" : `${n} membres`; };
  return (
    <Page>
      <Entete actions={gerer && <LinkButton href={lien("/membres/roles/nouveau")} variant="primary" icon={PlusIcon}>Créer un rôle</LinkButton>} />
      <Lecture quoi="les rôles" lignes={5}>
        <div className="flex flex-col gap-6">
          <Carte titre="Rôles de cette organisation" texte="Vous les avez créés. Les autres organisations ne les voient pas." corps="p-0">
            {e.roles.length === 0 ? <p className="m-0 px-4 py-6 text-base text-pretty text-kumo-subtle">Aucun pour le moment. Créez-en un si les quatre rôles fournis ne conviennent pas.</p>
              : e.roles.map((r) => (
                <Ligne key={r.id} titre={r.nom} {...(gerer ? { vers: `/membres/roles/${r.id}` } : {})} texte={<>{r.description}<span className="mt-0.5 block">{resume(r)}, {combien(r)}</span></>}>
                  {gerer && (
                    <DropdownMenu>
                      <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={`Actions pour le rôle ${r.nom}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                      <DropdownMenu.Content align="end" className="min-w-48">
                        <DropdownMenu.LinkItem href={lien(`/membres/roles/${r.id}`)} icon={PencilSimpleIcon}>Modifier</DropdownMenu.LinkItem>
                        <DropdownMenu.LinkItem href={lien(`/membres/roles/nouveau?depuis=${r.id}`)} icon={CopyIcon}>Dupliquer</DropdownMenu.LinkItem>
                        <DropdownMenu.Separator />
                        <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setSupprimer(r)}>Supprimer…</DropdownMenu.Item>
                      </DropdownMenu.Content>
                    </DropdownMenu>
                  )}
                </Ligne>
              ))}
          </Carte>
          <Carte titre="Rôles fournis" texte="Les mêmes dans toutes les organisations. Ils ne se modifient pas, mais se dupliquent." corps="p-0">
            {ROLES_FIXES.map((r) => (
              <Ligne key={r.id} titre={r.nom} texte={<>{r.description}<span className="mt-0.5 block">{combien(r)}</span></>}>
                {gerer && r.id !== "owner" && <LinkButton size="sm" variant="secondary" aria-label={`Dupliquer le rôle ${r.nom}`} href={lien(`/membres/roles/nouveau?depuis=${r.id}`)}>Dupliquer</LinkButton>}
              </Ligne>
            ))}
          </Carte>
        </div>
      </Lecture>
      <SupprimerRole r={supprimer} n={supprimer ? utilises(supprimer) : 0} fermer={() => setSupprimer(null)} />
    </Page>
  );
}

function SupprimerRole({ r, n, fermer }: { r: Role | null; n: number; fermer: () => void }) {
  const [garde, setGarde] = useState({ r, n });
  if (r && (r !== garde.r || n !== garde.n)) setGarde({ r, n });
  return (
    <Confirmation ouvert={r !== null} fermer={fermer} danger titre={`Supprimer le rôle « ${garde.r?.nom ?? ""} » ?`} action="Supprimer le rôle" bloque={garde.n > 0}
      texte={garde.n > 0 ? <>Impossible pour le moment : {garde.n === 1 ? "une personne l’a" : `${garde.n} personnes l’ont`}, membre ou invitée. <a className="text-kumo-link" href={lien("/membres")}>Donnez-lui d’abord un autre rôle</a>.</> : "Cette suppression est définitive."}
      surAction={() => { const x = garde.r; if (x) window.setTimeout(() => avecIdentite(() => { modifier((e) => ({ roles: e.roles.filter((y) => y.id !== x.id) })); annoncer("Rôle supprimé", x.nom); }), 200); }} />
  );
}

export function FicheRole() {
  const { segments, parametres } = useRoute();
  const e = useMaquette();
  const { peut, droits: miens } = useDroits();
  const r = e.roles.find((x) => x.id === segments[2]);
  const modele = trouverRole(e, parametres.get("depuis") ?? "");
  const neuf = segments[2] === "nouveau";
  const [nom, setNom] = useState(r?.nom ?? (modele ? `${modele.nom} (copie)` : ""));
  const [description, setDescription] = useState(r?.description ?? modele?.description ?? "");
  const [droits, setDroits] = useState<string[]>((r ?? modele)?.droits.filter((d) => DROITS_DELEGABLES.includes(d)) ?? []);
  const [essaye, setEssaye] = useState(false);
  if (!peut("manage_roles")) return <SansDroit titre="Vous ne gérez pas les rôles" />;
  if (!r && !neuf) return <Introuvable titre="Ce rôle n’existe pas" retour="/membres/roles" libelle="Voir les rôles" />;
  const problemeNom = !nom.trim() ? "Donnez un nom au rôle." : nom.trim().length > 64 ? "64 caractères au plus." : tousLesRoles(e).some((x) => x.id !== r?.id && x.nom.toLowerCase() === nom.trim().toLowerCase()) ? "Un rôle porte déjà ce nom." : undefined;
  const concernes = r ? e.membres.filter((m) => m.role === r.id).length : 0;
  const menu = menuVisible(["read", ...(droits as Permission[])], false).flatMap((g) => g.entrees.map((x) => x.titre));
  const enregistrer = () => {
    setEssaye(true);
    if (problemeNom || description.length > 240) return;
    const suite: Role = { id: r?.id ?? `r-${nouvelId()}`, nom: nom.trim(), description: description.trim(), droits: ["read", ...(droits as Permission[])] };
    const ecrire = () => {
      modifier((x) => ({ roles: r ? x.roles.map((y) => (y.id === r.id ? suite : y)) : [...x.roles, suite] }));
      annoncer(r ? "Rôle enregistré" : "Rôle créé", suite.nom);
      aller("/membres/roles");
    };
    // Créer un rôle ne change les droits de personne : le moteur ne demande l'identité que pour modifier ou supprimer.
    if (r) avecIdentite(ecrire);
    else ecrire();
  };
  return (
    <Page>
      <EnTete titre={r?.nom ?? "Créer un rôle"} texte="Cochez ce que ce rôle peut faire. Consulter est toujours permis." />
      <form noValidate onSubmit={(x) => { x.preventDefault(); enregistrer(); }} className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_300px]">
        <div className="flex min-w-0 flex-col gap-6">
          <Carte titre="Rôle" corps="p-5">
            <div className="flex flex-col gap-5">
              <Input label="Nom" placeholder="Astreinte" value={nom} onChange={(x) => setNom(x.target.value)} {...erreur(essaye && problemeNom)} />
              <InputArea label="Description" required={false} rows={2} value={description} onChange={(x) => setDescription(x.target.value)} {...(description.length > 240 ? erreur("240 caractères au plus.") : { description: "Aide à choisir le bon rôle au moment d’inviter." })} />
            </div>
          </Carte>
          <Carte titre="Droits" corps="p-0">
            {GROUPES_DROITS.map((g) => (
              <fieldset key={g.titre} className="m-0 grid min-w-0 gap-x-6 gap-y-3 border-0 border-t border-solid border-kumo-hairline px-5 py-4 first:border-t-0 sm:grid-cols-[180px_minmax(0,1fr)]">
                <legend className="sr-only">{g.titre}</legend>
                <span aria-hidden="true" className="text-base font-medium">{g.titre}</span>
                <div className="flex flex-col gap-3">
                  {g.droits.map((d) => <Checkbox key={d.id} label={d.libelle} checked={droits.includes(d.id)} disabled={!miens.includes(d.id)} onCheckedChange={(v) => setDroits(v ? [...droits, d.id] : droits.filter((x) => x !== d.id))} />)}
                </div>
              </fieldset>
            ))}
          </Carte>
          {concernes > 0 && <p className="m-0 text-sm text-kumo-subtle">Le changement s’applique tout de suite {concernes === 1 ? "au membre qui a ce rôle" : `aux ${concernes} membres qui ont ce rôle`}.</p>}
          <div className="flex justify-end gap-2"><LinkButton href={lien("/membres/roles")} variant="secondary">Annuler</LinkButton><Button type="submit" variant="primary">{r ? "Enregistrer" : "Créer le rôle"}</Button></div>
        </div>
        <Carte titre="Menu vu avec ce rôle" className="lg:sticky lg:top-6">
          <ul className="m-0 flex list-none flex-col gap-2 p-0 text-base" aria-live="polite">{menu.map((x, i) => <li key={`${x}-${i}`}>{x}</li>)}</ul>
        </Carte>
      </form>
    </Page>
  );
}

