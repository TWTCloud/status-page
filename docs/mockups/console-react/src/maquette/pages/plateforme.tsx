import { Badge, Banner, Button, Checkbox, DropdownMenu, Input, InputArea, Loader, Meter, Select, Switch, cn } from "@cloudflare/kumo";
import { ArrowsClockwiseIcon, CheckCircleIcon, CheckIcon, DotsThreeIcon, PlusIcon, ProhibitIcon, SlidersHorizontalIcon, WarningCircleIcon, WarningIcon } from "@phosphor-icons/react";
import { useState, type FormEvent, type ReactNode } from "react";
import { Carte, Commande, Confirmation, Copiable, Depliable, Details, EnTete, Fenetre, Lecture, Onglets, Page, SansDroit, erreur, ChampSecret } from "../composants.tsx";
import type { Compte } from "../donnees.ts";
import { annoncer, avecIdentite, changer, mettreAJour, modifier, noter, useDroits, useMaquette, type PhaseMaj } from "../magasin.ts";
import { useRoute } from "../route.ts";

const Reserve = () => <SansDroit titre="Réservé aux administrateurs de la plateforme" texte="Cet écran concerne tout le serveur, pas seulement votre organisation. Demandez à un administrateur de la plateforme." />;

/* ------------------------------------------------------------------ Utilisateurs */

const droitsPlateforme = (c: Compte) => (c.admin ? "Administrateur de la plateforme" : c.cree ? "Peut créer des organisations" : null);

export function Utilisateurs() {
  const e = useMaquette();
  const { plateforme } = useDroits();
  const [inviter, setInviter] = useState(false);
  const [email, setEmail] = useState("");
  const [essaye, setEssaye] = useState(false);
  const [droits, setDroits] = useState<Compte | null>(null);
  const [desactiver, setDesactiver] = useState<Compte | null>(null);
  if (!plateforme) return <Reserve />;
  const probleme = !/^\S+@\S+\.\S+$/.test(email.trim()) ? "Saisissez une adresse e-mail complète." : e.comptes.some((c) => c.email === email.trim()) ? "Un compte utilise déjà cette adresse." : undefined;
  return (
    <Page>
      <EnTete titre="Utilisateurs" texte="Tous les comptes de ce serveur. Les rôles se donnent dans chaque organisation." actions={<Button variant="primary" icon={PlusIcon} onClick={() => setInviter(true)}>Inviter sur la plateforme</Button>} />
      <Lecture quoi="les utilisateurs" lignes={5}>
        <Carte titre={e.comptes.length === 1 ? "1 compte" : `${e.comptes.length} comptes`} corps="p-0">
          <ul className="m-0 list-none p-0">
            {e.comptes.map((c) => (
              <li key={c.id} className="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-3.5 first:border-t-0">
                <div className="min-w-0 flex-1 basis-60">
                  <div className="flex flex-wrap items-center gap-2 text-base font-medium"><span className="break-all">{c.email}{c.vous && <span className="ml-1.5 font-normal text-kumo-subtle">(vous)</span>}</span>{!c.actif && <Badge variant="outline">Désactivé</Badge>}</div>
                  <div className="mt-0.5 text-sm text-pretty text-kumo-subtle">{c.organisations.length === 0 ? "Aucune organisation" : c.organisations.map((o) => `${o.nom} (${o.role})`).join(", ")}</div>
                </div>
                {droitsPlateforme(c) && <span className="text-sm text-kumo-subtle">{droitsPlateforme(c)}</span>}
                <DropdownMenu>
                  <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={`Actions pour ${c.email}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                  <DropdownMenu.Content align="end" className="min-w-56">
                    <DropdownMenu.Item icon={SlidersHorizontalIcon} onClick={() => setDroits(c)}>Droits sur la plateforme…</DropdownMenu.Item>
                    {!c.vous && <DropdownMenu.Separator />}
                    {!c.vous && (c.actif ? <DropdownMenu.Item icon={ProhibitIcon} variant="danger" onClick={() => setDesactiver(c)}>Désactiver…</DropdownMenu.Item> : <DropdownMenu.Item icon={CheckIcon} onClick={() => avecIdentite(() => { changer("comptes", c.id, { actif: true }); annoncer("Compte réactivé", c.email); })}>Réactiver</DropdownMenu.Item>)}
                  </DropdownMenu.Content>
                </DropdownMenu>
              </li>
            ))}
          </ul>
        </Carte>
      </Lecture>
      <Fenetre ouvert={inviter} fermer={() => { setInviter(false); setEssaye(false); }} titre="Inviter sur la plateforme" texte="La personne crée son compte avec le code reçu, valable 7 jours. Vous réglerez ensuite ses droits." action="Envoyer l’invitation"
        valider={() => { setEssaye(true); if (probleme) return false; annoncer("Invitation envoyée", email.trim()); setEmail(""); setEssaye(false); return true; }}>
        <Input type="email" label="Adresse e-mail" placeholder="prenom@example.com" value={email} onChange={(x) => setEmail(x.target.value)} {...(essaye && probleme ? erreur(probleme) : { description: "Pour donner accès à une seule organisation, invitez plutôt depuis « Membres et rôles »." })} />
      </Fenetre>
      <DroitsCompte c={droits} fermer={() => setDroits(null)} />
      <Confirmation ouvert={desactiver !== null} fermer={() => setDesactiver(null)} danger titre="Désactiver ce compte ?" action="Désactiver le compte"
        texte={<><span className="font-medium break-all">{desactiver?.email}</span> est déconnecté partout et ses jetons d’API sont révoqués. Vous pourrez réactiver le compte, pas les jetons.</>}
        surAction={() => { const c = desactiver; if (c) window.setTimeout(() => avecIdentite(() => { changer("comptes", c.id, { actif: false }); annoncer("Compte désactivé", c.email); }), 200); }} />
    </Page>
  );
}

function DroitsCompte({ c, fermer }: { c: Compte | null; fermer: () => void }) {
  const e = useMaquette();
  const [garde, setGarde] = useState(c);
  const [admin, setAdmin] = useState(false);
  const [cree, setCree] = useState(false);
  if (c && c !== garde) { setGarde(c); setAdmin(c.admin); setCree(c.cree); }
  const dernier = garde?.admin === true && e.comptes.filter((x) => x.admin && x.actif).length === 1;
  return (
    <Fenetre ouvert={c !== null} fermer={() => { fermer(); setGarde(null); }} titre="Droits sur la plateforme" texte={<span className="break-all">{garde?.email}</span>} action="Enregistrer"
      valider={() => { const x = garde; if (x) window.setTimeout(() => avecIdentite(() => { changer("comptes", x.id, { admin, cree }); annoncer("Droits enregistrés", x.email); }), 200); }}>
      <div className="flex flex-col gap-4">
        <div><Checkbox label="Administrateur de la plateforme" checked={admin} disabled={dernier} onCheckedChange={(v) => setAdmin(v === true)} /><p className="mt-1 mb-0 ml-6 text-sm text-pretty text-kumo-subtle">{dernier ? "Seul administrateur actif : nommez-en un autre avant de retirer ce droit." : "Voit la rubrique « Plateforme » : comptes, réglages du serveur et mises à jour."}</p></div>
        <div><Checkbox label="Créer des organisations" checked={admin || cree} disabled={admin} onCheckedChange={(v) => setCree(v === true)} /><p className="mt-1 mb-0 ml-6 text-sm text-pretty text-kumo-subtle">{admin ? "Compris dans le droit d’administrateur." : "Devient propriétaire de celles qu’il crée."}</p></div>
      </div>
    </Fenetre>
  );
}

/* ----------------------------------------------------------- Réglages du serveur */

const ONGLETS = [{ id: "", titre: "Adresse" }, { id: "e-mails", titre: "E-mails" }, { id: "connexion", titre: "Connexion d’entreprise" }];

export function ReglagesServeur() {
  const { segments } = useRoute();
  const { plateforme } = useDroits();
  if (!plateforme) return <Reserve />;
  return (
    <Page etroite>
      <EnTete titre="Réglages du serveur" texte="Ils valent pour toutes les organisations. Ils s’appliquent dès l’enregistrement, sans redémarrage." />
      <div className="mb-5"><Onglets base="/plateforme/reglages" onglets={ONGLETS} /></div>
      <Lecture quoi="les réglages du serveur" lignes={3}>{segments[2] === "e-mails" ? <Emails /> : segments[2] === "connexion" ? <Entreprise /> : <Adresse />}</Lecture>
    </Page>
  );
}

const Bas = ({ children }: { children: ReactNode }) => <div className="flex flex-wrap justify-end gap-2">{children}</div>;

function Adresse() {
  const e = useMaquette();
  const [adresse, setAdresse] = useState(e.plateforme.adresse);
  const [proxys, setProxys] = useState(e.plateforme.adresse ? "192.0.2.0/28" : "");
  const [telegram, setTelegram] = useState(e.plateforme.telegram ? "https://api.telegram.org" : "");
  const [essaye, setEssaye] = useState(false);
  const bonne = /^https:\/\/[^\s/]+(:\d+)?\/?$/.test(adresse.trim());
  const bons = proxys.split(/[\s,]+/).filter(Boolean).every((p) => /^[0-9a-f.:]+\/\d{1,3}$/i.test(p));
  const enregistrer = (x: FormEvent) => {
    x.preventDefault();
    setEssaye(true);
    if (!bonne || !bons) return;
    modifier((y) => ({ plateforme: { ...y.plateforme, adresse: adresse.trim().replace(/\/$/, ""), telegram: telegram.trim() !== "" } }));
    if (telegram.trim()) noter("telegram");
    annoncer("Réglages enregistrés");
  };
  return (
    <form noValidate onSubmit={enregistrer} className="flex flex-col gap-6">
      <Carte titre="Adresse publique" corps="p-5">
        <div className="flex flex-col gap-5">
          <Input label="Adresse de ce serveur" className="font-mono" placeholder="https://status.example.com" spellCheck={false} value={adresse} onChange={(x) => setAdresse(x.target.value)} {...(essaye && !bonne ? erreur("Une adresse complète qui commence par https://, sans chemin.") : { description: "Les e-mails et les collecteurs l’utilisent. Si vous la changez, il faudra peut-être vous reconnecter." })} />
          <Depliable titre="Proxys de confiance" resume={proxys ? proxys.split(/[\s,]+/).filter(Boolean).join(", ") : "aucun"} ouvert={essaye && !bons}>
            <InputArea label="Plages d’adresses" required={false} rows={2} className="font-mono" placeholder="192.0.2.0/24" value={proxys} onChange={(x) => setProxys(x.target.value)} {...(!bons ? erreur("Des plages comme 192.0.2.0/24, séparées par des virgules.") : { description: "Les serveurs placés devant Status Page. Une plage trop large laisserait n’importe qui se faire passer pour une autre adresse." })} />
          </Depliable>
        </div>
      </Carte>
      <Carte titre="Telegram" corps="p-5">
        <div className="flex flex-col gap-4">
          <Switch label="Permettre les notifications Telegram" checked={telegram !== ""} onCheckedChange={(v) => setTelegram(v ? "https://api.telegram.org" : "")} />
          {telegram !== "" && <Depliable titre="Adresse de l’API" resume={telegram}><Input label="Adresse de l’API" className="font-mono" value={telegram} onChange={(x) => setTelegram(x.target.value)} description="À changer seulement si vous hébergez votre propre serveur Telegram Bot API." /></Depliable>}
        </div>
      </Carte>
      <Bas><Button type="submit" variant="primary">Enregistrer</Button></Bas>
    </form>
  );
}

function Emails() {
  const e = useMaquette();
  const regle = e.plateforme.smtp;
  const [f, setF] = useState(regle ? { hote: "smtp.example.com", port: "587", tls: "starttls", de: "status@example.com", utilisateur: "status", mdp: "" } : { hote: "", port: "587", tls: "starttls", de: "", utilisateur: "", mdp: "" });
  const [essaye, setEssaye] = useState(false);
  const [vers, setVers] = useState("admin@example.com");
  const [test, setTest] = useState<"non" | "cours" | "ok">("non");
  const [arret, setArret] = useState(false);
  const mettre = (x: Partial<typeof f>) => { setF({ ...f, ...x }); setTest("non"); };
  const fautes = { hote: !f.hote.trim() && "Indiquez le serveur d’envoi.", de: !/^\S+@\S+\.\S+$/.test(f.de) && "Une adresse e-mail complète.", port: !/^\d{1,5}$/.test(f.port) && "Un numéro de port.", mdp: !regle && f.utilisateur !== "" && !f.mdp && "Le nom d’utilisateur demande un mot de passe." };
  const complet = !Object.values(fautes).some(Boolean);
  return (
    <form noValidate className="flex flex-col gap-6" onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (!complet) return; modifier((y) => ({ plateforme: { ...y.plateforme, smtp: true } })); noter("smtp"); annoncer("Relais enregistré"); }}>
      {!regle && <Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title="Ce serveur n’envoie pas encore d’e-mails" description="Les invitations, les codes de connexion et les notifications par e-mail attendent ce réglage." />}
      <Carte titre="Relais d’envoi" corps="p-5" commande={regle && <Button size="sm" variant="ghost" onClick={() => setArret(true)}>Désactiver…</Button>}>
        <div className="flex flex-col gap-5">
          <div className="grid items-start gap-5 sm:grid-cols-[minmax(0,1fr)_110px] [&_input]:w-full [&_input]:min-w-0">
            <Input label="Serveur SMTP" className="font-mono" placeholder="smtp.example.com" value={f.hote} onChange={(x) => mettre({ hote: x.target.value })} {...erreur(essaye && fautes.hote)} />
            <Input label="Port" inputMode="numeric" className="font-mono" value={f.port} onChange={(x) => mettre({ port: x.target.value })} {...erreur(essaye && fautes.port)} />
          </div>
          <Select label="Chiffrement" className="w-full" value={f.tls} onValueChange={(v) => mettre({ tls: String(v), port: v === "tls" ? "465" : "587" })} items={{ starttls: "STARTTLS (port 587)", tls: "TLS (port 465)" }} />
          <Input type="email" label="Expéditeur" placeholder="status@example.com" value={f.de} onChange={(x) => mettre({ de: x.target.value })} {...erreur(essaye && fautes.de)} />
          <div className="grid items-start gap-5 sm:grid-cols-2">
            <Input label="Nom d’utilisateur" required={false} autoComplete="off" value={f.utilisateur} onChange={(x) => mettre({ utilisateur: x.target.value })} />
            <ChampSecret label="Mot de passe" autoComplete="new-password" value={f.mdp} onValueChange={(v) => mettre({ mdp: v })} {...(regle ? { placeholder: "Enregistré" } : {})} {...(essaye && fautes.mdp ? { error: fautes.mdp } : regle ? { description: "Laissez vide pour le garder." } : {})} />
          </div>
        </div>
      </Carte>
      <Carte titre="Essai" corps="p-5">
        <div className="flex flex-col gap-4">
          <div className="flex items-end gap-2 max-sm:flex-col max-sm:items-stretch">
            <Input type="email" label="Envoyer un e-mail d’essai à" className="w-full" value={vers} onChange={(x) => setVers(x.target.value)} />
            <Button variant="secondary" className="shrink-0 max-sm:justify-center" loading={test === "cours"} onClick={() => { setEssaye(true); if (!complet) return; setTest("cours"); window.setTimeout(() => setTest("ok"), 1500); }}>Envoyer un essai</Button>
          </div>
          <div role="status" className="text-sm text-kumo-subtle">{test === "ok" ? <span className="flex items-center gap-2 text-kumo-default"><CheckCircleIcon size={16} weight="fill" className="shrink-0 text-kumo-success" />Le relais a accepté l’e-mail. Vérifiez qu’il arrive, puis enregistrez.</span> : test === "cours" ? "Envoi…" : "L’essai utilise les valeurs ci-dessus, même si elles ne sont pas enregistrées."}</div>
        </div>
      </Carte>
      <Bas><Button type="submit" variant="primary">Enregistrer</Button></Bas>
      <Confirmation ouvert={arret} fermer={() => setArret(false)} danger titre="Désactiver le relais « smtp.example.com » ?" texte="Ce serveur n’enverra plus aucun e-mail : ni notification, ni invitation, ni code de connexion. L’adresse et le mot de passe du relais sont effacés." action="Désactiver le relais"
        surAction={() => { modifier((y) => ({ plateforme: { ...y.plateforme, smtp: false } })); setF({ hote: "", port: "587", tls: "starttls", de: "", utilisateur: "", mdp: "" }); annoncer("Relais désactivé"); }} />
    </form>
  );
}

function Entreprise() {
  const e = useMaquette();
  const regle = e.plateforme.oidc;
  const [f, setF] = useState(regle ? { libelle: "Compte Exemple Services", emetteur: "https://connexion.example.com", client: "status-page", secret: "", id: "entreprise" } : { libelle: "", emetteur: "", client: "", secret: "", id: "entreprise" });
  const [essaye, setEssaye] = useState(false);
  const [arret, setArret] = useState(false);
  const mettre = (x: Partial<typeof f>) => setF({ ...f, ...x });
  const fautes = { libelle: !f.libelle.trim() && "Écrivez le texte du bouton.", emetteur: !/^https:\/\/\S+$/.test(f.emetteur) && "Une adresse qui commence par https://.", client: !f.client.trim() && "Le fournisseur vous donne cet identifiant.", secret: !regle && !f.secret && "Le fournisseur vous donne ce secret.", id: !/^[a-z0-9-]{1,32}$/.test(f.id) && "32 lettres minuscules, chiffres ou tirets au plus." };
  const rappel = `${e.plateforme.adresse || "https://status.example.com"}/app/sign-in/oidc/${f.id || "entreprise"}/callback`;
  return (
    <form noValidate className="flex flex-col gap-6" onSubmit={(x) => { x.preventDefault(); setEssaye(true); if (Object.values(fautes).some(Boolean)) return; modifier((y) => ({ plateforme: { ...y.plateforme, oidc: true } })); noter("oidc"); annoncer("Connexion d’entreprise enregistrée", `Le bouton « ${f.libelle} » apparaît sur la page de connexion.`); }}>
      <Carte titre="OpenID Connect" texte="Facultatif. Vos collègues se connectent avec le compte qu’ils ont déjà." corps="p-5" commande={regle && <Button size="sm" variant="ghost" onClick={() => setArret(true)}>Désactiver…</Button>}>
        <div className="flex flex-col gap-5">
          <div><div className="mb-1.5 text-base font-medium">1. Donnez cette adresse de retour à votre fournisseur</div><Copiable valeur={rappel} /></div>
          <div className="text-base font-medium">2. Recopiez ce qu’il vous donne</div>
          <Input label="Adresse de l’émetteur" className="font-mono" placeholder="https://connexion.example.com" value={f.emetteur} onChange={(x) => mettre({ emetteur: x.target.value })} {...erreur(essaye && fautes.emetteur)} />
          <div className="grid items-start gap-5 sm:grid-cols-2">
            <Input label="Identifiant du client" className="font-mono" autoComplete="off" value={f.client} onChange={(x) => mettre({ client: x.target.value })} {...erreur(essaye && fautes.client)} />
            <ChampSecret label="Secret du client" autoComplete="off" value={f.secret} onValueChange={(v) => mettre({ secret: v })} {...(regle ? { placeholder: "Enregistré" } : {})} {...(essaye && fautes.secret ? { error: fautes.secret } : {})} />
          </div>
          <Input label="Texte du bouton de connexion" placeholder="Compte Exemple Services" value={f.libelle} onChange={(x) => mettre({ libelle: x.target.value })} {...erreur(essaye && fautes.libelle)} />
          <Depliable titre="Identifiant du fournisseur" resume={f.id}><Input label="Identifiant" className="font-mono" value={f.id} onChange={(x) => mettre({ id: x.target.value })} {...(fautes.id ? erreur(fautes.id) : { description: "Il fait partie de l’adresse de retour. Changez-le avant de la donner." })} /></Depliable>
        </div>
      </Carte>
      <Bas><Button type="submit" variant="primary">Enregistrer</Button></Bas>
      <Confirmation ouvert={arret} fermer={() => setArret(false)} danger titre={`Désactiver « ${f.libelle} » ?`} texte="Le bouton disparaît de la page de connexion. Les comptes sans mot de passe ne pourront plus entrer." action="Désactiver" surAction={() => { modifier((y) => ({ plateforme: { ...y.plateforme, oidc: false } })); annoncer("Connexion d’entreprise désactivée"); }} />
    </form>
  );
}

/* ------------------------------------------------------------------ Mises à jour */

const ETAPES: [PhaseMaj, string][] = [["preparing", "Préparation"], ["pulling", "Téléchargement de la nouvelle version"], ["stopping", "Arrêt du serveur"], ["backing_up", "Sauvegarde de la base"], ["recreating", "Démarrage de la nouvelle version"], ["checking_health", "Vérification"]];

/** Les commandes que le moteur affiche déjà (`src/admin/updates/mod.rs`), avec une empreinte d'exemple. */
const SOCKET = "docker run --rm --user 0:0 \\\n  --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \\\n ";
const CIBLE = "'ghcr.io/twtcloud/status-page@sha256:0000000000000000000000000000000000000000000000000000000000000000'";
const commandeServeur = `${SOCKET} ${CIBLE} \\\n  docker-update-container 'status-page' \\\n  ${CIBLE} \\\n  '/var/lib/status-page'`;
const commandeCollecteur = (id: number, version: string) => `docker pull 'ghcr.io/twtcloud/status-page:${version}' &&
ref=$(docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' 'ghcr.io/twtcloud/status-page:${version}' |
  sed -n '/^ghcr\\.io\\/twtcloud\\/status-page@sha256:/{p;q;}') &&
test -n "$ref" &&
${SOCKET} "$ref" docker-update-container status-page-collector-${id} "$ref" /var/lib/status-page`;

export function MisesAJour() {
  const e = useMaquette();
  const { plateforme } = useDroits();
  const [confirmer, setConfirmer] = useState(false);
  const [recherche, setRecherche] = useState(false);
  const [quotidien, setQuotidien] = useState(true);
  const [verifie, setVerifie] = useState("aujourd’hui à 06:00");
  if (!plateforme) return <Reserve />;
  const bloquee = e.situations.includes("maj-bloquee");
  const rang = ETAPES.findIndex(([p]) => p === e.maj);
  const enCours = rang >= 0;
  const retard = e.collecteurs.filter((c) => c.genre !== "local" && c.version && c.version !== e.version);
  const verifier = () => { setRecherche(true); window.setTimeout(() => { setRecherche(false); setVerifie("à l’instant"); }, 1500); };
  return (
    <Page etroite>
      <EnTete titre="Mises à jour" texte="Le serveur se met à jour d’ici. Vos données sont sauvegardées avant." actions={!enCours && <Button variant="secondary" icon={ArrowsClockwiseIcon} loading={recherche} onClick={verifier}>Vérifier maintenant</Button>} />
      <Lecture quoi="les mises à jour" lignes={2}>
        <div className="flex flex-col gap-6">
          {e.maj === "rolled_back" && <Banner variant="error" icon={<WarningCircleIcon size={18} weight="fill" />} title="La version 1.4.0 n’a pas démarré correctement" description="Elle n’a pas répondu au contrôle de santé. L’ancienne version et sa base ont été remises en place : rien n’est perdu. Vous pouvez réessayer, ou attendre la version suivante." />}
          {e.maj === "succeeded" && <Banner variant="secondary" icon={<CheckCircleIcon size={18} weight="fill" className="text-kumo-success" />} title={`Status Page est à jour, en version ${e.version}`} description="Les moniteurs ont repris pendant le redémarrage." />}

          {enCours ? (
            <Carte titre={`Mise à jour vers ${e.majDisponible}`} corps="p-5">
              <div className="flex flex-col gap-5">
                <Meter label="Avancement" value={Math.round(((rang + 0.5) / ETAPES.length) * 100)} customValue={`Étape ${rang + 1} sur ${ETAPES.length}`} />
                <ol role="status" aria-live="polite" className="m-0 flex list-none flex-col gap-3 p-0">
                  {ETAPES.map(([p, mot], i) => <li key={p} className={cn("flex items-center gap-3 text-base", i > rang && "text-kumo-subtle")}><span className="inline-flex size-5 shrink-0 items-center justify-center">{i < rang ? <CheckIcon size={16} weight="bold" className="text-kumo-success" /> : i === rang ? <Loader size={16} aria-hidden="true" /> : <span className="size-1.5 rounded-full bg-kumo-fill" />}</span><span className={cn(i === rang && "font-medium")}>{mot}{i === rang && "…"}</span></li>)}
                </ol>
                <p className="m-0 text-sm text-pretty text-kumo-subtle">Le serveur sera injoignable quelques instants. Cette page reprend toute seule. Si la nouvelle version échoue, l’ancienne revient avec sa base.</p>
              </div>
            </Carte>
          ) : e.majDisponible ? (
            <Carte titre={<>Version {e.majDisponible} disponible</>} corps="p-5" commande={!bloquee && <Button size="sm" variant="primary" onClick={() => setConfirmer(true)}>{e.maj === "rolled_back" ? "Réessayer" : "Mettre à jour"}</Button>}>
              <div className="flex flex-col gap-5">
                <div><h3 className="m-0 mb-2 text-base font-medium">Nouveautés</h3><ul className="m-0 flex list-disc flex-col gap-1.5 pl-5 text-base text-pretty"><li>Les notes de cette version s’affichent ici, telles que le canal de mise à jour les fournit.</li><li>Elles sont montrées en texte simple.</li></ul></div>
                {bloquee && <Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title="Le serveur n’a pas accès à Docker" description="Il ne peut pas se remplacer lui-même. Lancez la commande ci-dessous sur la machine, ou relancez une fois le conteneur avec STATUS_PAGE_DOCKER_UPDATES=1 et l’accès à Docker pour mettre à jour d’ici la prochaine fois." />}
                {bloquee ? <Commande principal texte={commandeServeur} /> : <Depliable titre="Mettre à jour depuis un terminal"><Commande texte={commandeServeur} /></Depliable>}
              </div>
            </Carte>
          ) : null}

          <Carte titre="Version installée">
            <Details lignes={[
              { libelle: "Serveur", valeur: <span className="chiffres">{e.version}{!e.majDisponible && !enCours && <span className="ml-2 text-kumo-subtle">à jour</span>}</span> },
              { libelle: "Canal", valeur: "Stable" },
              { libelle: "Dernière vérification", valeur: recherche ? "en cours…" : quotidien || verifie === "à l’instant" ? verifie : "désactivée" },
            ]} />
          </Carte>

          {retard.length > 0 && (
            <Carte titre="Collecteurs à mettre à jour" texte={`Ils ne sont pas dans la même version que le serveur (${e.version}). Lancez chaque commande sur la machine du collecteur.`} corps="px-4 py-3">
              <div className="flex flex-col gap-1.5">{retard.map((c) => <Depliable key={c.id} titre={c.nom} resume={`version ${c.version}`}><Commande texte={commandeCollecteur(c.id, e.version)} /></Depliable>)}</div>
            </Carte>
          )}

          <Carte titre="Vérification automatique" corps="p-5">
            <div className="flex flex-col gap-4">
              <Switch label="Chercher une nouvelle version chaque jour" checked={quotidien} onCheckedChange={(v) => { setQuotidien(v); annoncer(v ? "Vérification activée" : "Vérification désactivée"); }} />
              <p className="m-0 text-sm text-pretty text-kumo-subtle">Le serveur lit une page publique, sans envoyer d’identifiant. Rien ne s’installe sans votre accord.</p>
              <Depliable titre="Changer de canal" resume="stable"><p className="m-0 text-sm text-pretty text-kumo-subtle">Le canal vient de l’étiquette de l’image Docker, <span className="donnee">stable</span> ou <span className="donnee">test</span>. Pour en changer, recréez le conteneur avec l’autre étiquette, en gardant ses volumes.</p></Depliable>
            </div>
          </Carte>
        </div>
      </Lecture>
      <Confirmation ouvert={confirmer} fermer={() => setConfirmer(false)} titre={`Mettre à jour vers ${e.majDisponible} ?`} action="Mettre à jour" retour="Plus tard"
        texte="Le serveur sauvegarde sa base, puis redémarre. Les vérifications et les pages de statut s’arrêtent quelques instants. Si la nouvelle version échoue, l’ancienne revient avec sa base." surAction={mettreAJour} />
    </Page>
  );
}

