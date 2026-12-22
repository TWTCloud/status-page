import { Button, Checkbox, Input, InputArea, LinkButton, Select, Switch, cn } from "@cloudflare/kumo";
import { CaretRightIcon } from "@phosphor-icons/react";
import { useRef, useState, type FormEvent } from "react";
import { Cadre, Carte, Depliable, EnTete, Page, SansDroit, erreur, ChampSecret } from "../composants.tsx";
import type { Moniteur, TypeMoniteur } from "../donnees.ts";
import { annoncer, changer, modifier, nomCollecteur, noter, nouvelId, useDroits, useMaquette } from "../magasin.ts";
import { aller, lien, useRoute } from "../route.ts";
import { ORDRE_TYPES, TYPES, type Champ } from "../types-moniteur.ts";

/* ------------------------------------------------------------------ Choix du type */

export function NouveauMoniteur() {
  const { parametres } = useRoute();
  const { peut } = useDroits();
  const type = parametres.get("type");
  if (!peut("manage_monitors")) return <SansDroit titre="Vous ne pouvez pas ajouter de moniteur" />;
  if (type && type in TYPES) {
    const t = TYPES[type as TypeMoniteur];
    return (
      <Page>
        <EnTete titre="Ajouter un moniteur" texte={<>{t.nom}. <a className="text-kumo-link" href={lien("/moniteurs/nouveau")}>Changer de type</a></>} />
        <FormulaireMoniteur key={type} type={type as TypeMoniteur} />
      </Page>
    );
  }
  const courants = ORDRE_TYPES.filter((x) => TYPES[x].courant);
  const autres = ORDRE_TYPES.filter((x) => !TYPES[x].courant);
  return (
    <Page etroite>
      <EnTete titre="Que voulez-vous surveiller ?" texte="Pour un site web, prenez le premier. Le certificat est suivi en même temps." />
      <div className="flex flex-col gap-6">
        <ListeTypes types={courants} />
        <Depliable titre="Bases de données et autres services" resume={`${autres.length} types`}><ListeTypes types={autres} /></Depliable>
      </div>
    </Page>
  );
}

function ListeTypes({ types }: { types: TypeMoniteur[] }) {
  return (
    <ul className="m-0 grid list-none gap-2.5 p-0 sm:grid-cols-2">
      {types.map((x) => {
        const t = TYPES[x];
        return (
          <li key={x}>
            <a href={lien(`/moniteurs/nouveau?type=${x}`)} className="group flex h-full items-center gap-3.5 rounded-xl bg-kumo-base px-3.5 py-3 no-underline ring ring-kumo-line transition-colors hover:bg-kumo-tint focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
              <Cadre><t.icone size={18} /></Cadre>
              <span className="min-w-0 flex-1">
                <span className="block text-base font-medium text-kumo-default">{t.nom}</span>
                <span className="mt-0.5 block text-sm text-pretty text-kumo-subtle">{t.texte}</span>
              </span>
              <CaretRightIcon size={14} className="shrink-0 text-kumo-subtle transition-transform group-hover:translate-x-0.5" />
            </a>
          </li>
        );
      })}
    </ul>
  );
}

/* --------------------------------------------------------------------- Formulaire */

type Valeurs = Record<string, string>;

const lireHote = (v: Valeurs) => (v.url ?? v.websocket_url ?? v.host ?? v.sip_uri ?? "").replace(/^[a-z]+:\/\//, "").replace(/^sip:/, "").split(/[/?]/)[0] ?? "";

function cible(type: TypeMoniteur, v: Valeurs): string {
  if (type === "push") return "Signal attendu toutes les minutes";
  if (type === "group") return "Aucun moniteur";
  if (type === "dns") return `${v.host}, type ${v.record_type}`;
  if (v.url) return /^https?:\/\//.test(v.url) ? v.url : `https://${v.url}`;
  if (v.websocket_url) return /^wss?:\/\//.test(v.websocket_url) ? v.websocket_url : `wss://${v.websocket_url}`;
  if (v.sip_uri) return v.sip_uri;
  return v.port ? `${v.host ?? v.bootstrap}:${v.port}` : (v.host ?? v.bootstrap ?? "");
}

function verifier(c: Champ, valeur: string): string | undefined {
  if (c.requis && !valeur.trim()) return c.exemple ? `À remplir. Exemple : ${c.exemple}` : "À remplir.";
  if (/\s/.test(valeur.trim()) && ["url", "websocket_url", "host"].includes(c.cle)) return `Une adresse ne contient pas d’espace. Exemple : ${c.exemple}`;
  if (c.genre === "nombre" && valeur && !/^\d+$/.test(valeur)) return "Un nombre entier.";
  if (c.cle === "port" && valeur && (Number(valeur) < 1 || Number(valeur) > 65535)) return "Entre 1 et 65535.";
  return undefined;
}

const FREQUENCES: Record<string, string> = { "30": "Toutes les 30 secondes", "60": "Toutes les minutes", "300": "Toutes les 5 minutes", "900": "Tous les quarts d’heure", "3600": "Toutes les heures", "86400": "Tous les jours" };

export function FormulaireMoniteur({ type: neuf, moniteur }: { type?: TypeMoniteur; moniteur?: Moniteur }) {
  const e = useMaquette();
  const type = moniteur?.type ?? neuf ?? "http";
  const t = TYPES[type];
  const champs = [...t.essentiels, ...t.avances.flatMap((a) => a.champs)];
  const [depart] = useState(() => ({
    v: Object.fromEntries(champs.map((c) => [c.cle, moniteur?.valeurs[c.cle] ?? c.defaut ?? ""])) as Valeurs,
    nom: moniteur?.nom ?? "",
    collecteur: String(moniteur?.collecteur ?? 1),
    canaux: moniteur ? moniteur.canaux.map(String) : e.canaux.filter((c) => c.defaut && c.actif).map((c) => String(c.id)),
    intervalle: String(moniteur?.intervalle ?? 60),
    delai: String(Math.min(48, Math.floor((moniteur?.intervalle ?? 60) * 0.8))),
    reprise: "60",
    tentatives: "0",
    rappel: "0",
    inverse: false,
    certificat: true,
    groupe: String(moniteur?.groupe ?? "aucun"),
    etiquettes: moniteur?.etiquettes.join(", ") ?? "",
    description: moniteur?.description ?? "",
  }));
  const [f, setF] = useState(depart);
  const [essaye, setEssaye] = useState(false);
  const [envoi, setEnvoi] = useState(false);
  const forme = useRef<HTMLFormElement>(null);
  const change = JSON.stringify(f) !== JSON.stringify(depart);
  const mettre = (x: Partial<typeof f>) => setF((g) => ({ ...g, ...x }));

  const erreurs = Object.fromEntries(champs.map((c) => [c.cle, verifier(c, f.v[c.cle] ?? "")]));
  const nomFinal = f.nom.trim() || lireHote(f.v);
  const champsValides = Object.values(erreurs).every((x) => !x);
  // Sans adresse, le nom qui en découle manque aussi : une seule erreur suffit.
  const erreurNom = nomFinal || !champsValides ? undefined : "Donnez un nom à ce moniteur.";
  const erreurDelai = Number(f.delai) > Number(f.intervalle) * 0.8 ? `Au plus ${Math.floor(Number(f.intervalle) * 0.8)} s : les quatre cinquièmes de la fréquence.` : undefined;
  const valide = champsValides && !erreurNom && !erreurDelai;
  const groupes = e.moniteurs.filter((m) => m.type === "group" && m.id !== moniteur?.id);

  const envoyer = (ev: FormEvent) => {
    ev.preventDefault();
    setEssaye(true);
    if (!valide) {
      window.setTimeout(() => forme.current?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus(), 0);
      return;
    }
    setEnvoi(true);
    window.setTimeout(() => {
      const communs = {
        nom: nomFinal, type, cible: cible(type, f.v), collecteur: Number(f.collecteur), etiquettes: f.etiquettes.split(",").map((x) => x.trim()).filter(Boolean),
        description: f.description, canaux: f.canaux.map(Number), intervalle: Number(f.intervalle), valeurs: f.v,
      };
      if (moniteur) {
        const { groupe: _, ...reste } = moniteur;
        modifier((x) => ({ moniteurs: x.moniteurs.map((m) => (m.id === moniteur.id ? { ...reste, ...communs, ...(f.groupe !== "aucun" ? { groupe: Number(f.groupe) } : {}) } : m)) }));
        annoncer("Réglages enregistrés", nomFinal);
        aller(`/moniteurs/${moniteur.id}`);
        return;
      }
      const id = nouvelId();
      modifier((x) => ({
        moniteurs: [...x.moniteurs, { ...communs, id, ...(f.groupe !== "aucun" ? { groupe: Number(f.groupe) } : {}), etat: "pending", depuis: "première vérification en cours", dispo: { j1: null, j7: null, j30: null, an: null }, latence: null, recents: Array.from({ length: 30 }, () => "unknown" as const) }],
      }));
      noter("moniteur");
      if (type !== "push" && type !== "group")
        window.setTimeout(() => {
          changer("moniteurs", id, { etat: "up", depuis: "à l’instant", latence: 118, dispo: { j1: 100, j7: 100, j30: 100, an: 100 }, recents: [...Array.from({ length: 29 }, () => "unknown" as const), "up"] });
          annoncer(`${nomFinal} répond`, "Première vérification réussie en 118 ms.");
        }, 2600);
      aller(`/moniteurs/${id}`);
    }, 500);
  };

  const local = t.local === true;
  const champ = (c: Champ) => <ChampMoniteur key={c.cle} c={c} valeur={f.v[c.cle] ?? ""} changer={(x) => mettre({ v: { ...f.v, [c.cle]: x } })} erreur={essaye ? erreurs[c.cle] : undefined} />;
  const prevenus = e.canaux.filter((c) => f.canaux.includes(String(c.id)));

  return (
    <form ref={forme} noValidate onSubmit={envoyer} className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_300px]">
      <div className="flex min-w-0 flex-col gap-6">
        <Carte titre={type === "group" ? "Groupe" : "Ce qui est vérifié"} corps="p-5">
          <div className="grid items-start gap-5 sm:grid-cols-2">
            {t.essentiels.map(champ)}
            <div className="sm:col-span-2">
              <Input label="Nom" placeholder={lireHote(f.v) || (type === "push" ? "Sauvegarde de nuit" : "Site public")} value={f.nom} onChange={(x) => mettre({ nom: x.target.value })} description={type === "push" || type === "group" ? undefined : "Laissez vide pour prendre l’adresse."} {...erreur(essaye && erreurNom)} />
            </div>
          </div>
        </Carte>

        {type !== "group" && (
          <Carte titre="Vérification et alertes" corps="p-5">
            <div className="flex flex-col gap-5">
              <div className="grid items-start gap-5 sm:grid-cols-2">
                <Select label="Vérifier depuis" className="w-full" value={f.collecteur} disabled={local} onValueChange={(x) => mettre({ collecteur: String(x) })} description={local ? "Toujours le serveur pour ce type." : "Pour un réseau privé, prenez le collecteur installé sur place."}
                  items={Object.fromEntries((local ? e.collecteurs.slice(0, 1) : e.collecteurs.filter((c) => c.etat !== "attente")).map((c) => [String(c.id), c.genre === "partage" ? `${c.nom} (partagé)` : c.nom]))} />
                <Select label={type === "push" ? "Signal attendu" : "Fréquence"} className="w-full" value={f.intervalle} onValueChange={(x) => mettre({ intervalle: String(x), delai: String(Math.min(48, Math.floor(Number(x) * 0.8))) })} items={f.intervalle in FREQUENCES ? FREQUENCES : { ...FREQUENCES, [f.intervalle]: `Toutes les ${f.intervalle} secondes` }} />
              </div>
              {e.canaux.length === 0 ? (
                <div>
                  <p className="m-0 text-base font-medium text-kumo-default">Prévenir en cas de panne</p>
                  <p className="m-0 mt-1 text-sm text-pretty text-kumo-subtle">Aucun canal de notification pour le moment. Vous pourrez en associer un plus tard, dans <a className="text-kumo-link" href={lien("/notifications")}>Notifications</a>.</p>
                </div>
              ) : (
                <Checkbox.Group legend="Prévenir en cas de panne" value={f.canaux} allValues={e.canaux.map((c) => String(c.id))} onValueChange={(x) => mettre({ canaux: x })}>
                  {e.canaux.map((c) => <Checkbox.Item key={c.id} value={String(c.id)} label={c.actif ? c.nom : `${c.nom} (désactivé)`} />)}
                </Checkbox.Group>
              )}
              {t.certificat && <Switch label="Prévenir avant l’expiration du certificat" checked={f.certificat} onCheckedChange={(x) => mettre({ certificat: x })} />}
            </div>
          </Carte>
        )}

        <Carte titre="Réglages avancés" texte="Les valeurs d’origine conviennent presque toujours." corps="px-5 py-3">
          <div className="flex flex-col gap-1.5">
            {type !== "group" && (
              <Depliable titre="Délais et nouvelles tentatives">
                <div className="grid items-start gap-5 pb-3 sm:grid-cols-2">
                  <Input label="Délai de réponse au plus, en secondes" inputMode="numeric" value={f.delai} onChange={(x) => mettre({ delai: x.target.value })} {...erreur(erreurDelai)} />
                  <Input label="Échecs tolérés avant l’alerte" inputMode="numeric" value={f.tentatives} onChange={(x) => mettre({ tentatives: x.target.value })} description="0 : l’alerte part au premier échec." />
                  <Input label="Attente entre deux tentatives, en secondes" inputMode="numeric" value={f.reprise} onChange={(x) => mettre({ reprise: x.target.value })} />
                  <Input label="Rappel après ce nombre d’échecs" inputMode="numeric" value={f.rappel} onChange={(x) => mettre({ rappel: x.target.value })} description="0 : un seul message par panne." />
                  <div className="sm:col-span-2"><Switch label="Inverser le résultat : une réponse compte comme une panne" checked={f.inverse} onCheckedChange={(x) => mettre({ inverse: x })} /></div>
                </div>
              </Depliable>
            )}
            {t.avances.map((a) => <Depliable key={a.titre} titre={a.titre}><div className="grid items-start gap-5 pb-3 sm:grid-cols-2">{a.champs.map(champ)}</div></Depliable>)}
            <Depliable titre="Classement">
              <div className="grid items-start gap-5 pb-3 sm:grid-cols-2">
                <Select label="Groupe" className="w-full" value={f.groupe} onValueChange={(x) => mettre({ groupe: String(x) })} items={{ aucun: "Aucun", ...Object.fromEntries(groupes.map((g) => [String(g.id), g.nom])) }} />
                <Input label="Étiquettes" placeholder="public, application" value={f.etiquettes} onChange={(x) => mettre({ etiquettes: x.target.value })} description="Séparées par des virgules." />
                <div className="sm:col-span-2"><InputArea label="Description" rows={2} value={f.description} onChange={(x) => mettre({ description: x.target.value })} description="Visible seulement dans l’administration." /></div>
              </div>
            </Depliable>
          </div>
        </Carte>
      </div>

      <aside className="flex min-w-0 flex-col gap-4 lg:sticky lg:top-6">
        <Carte titre={moniteur ? "Résumé" : "Ce qui va se passer"}>
          <ul className="m-0 flex list-none flex-col gap-3 p-0 text-sm text-pretty text-kumo-default">
            {type === "group" ? <li>Le groupe résume l’état des moniteurs que vous y rangerez.</li> : (
              <>
                <li>{type === "push" ? "Status Page attend un signal" : <><strong className="font-medium">{nomCollecteur(e, Number(f.collecteur))}</strong> vérifie{lireHote(f.v) ? <> <span className="donnee whitespace-normal! break-all">{lireHote(f.v)}</span></> : " cette adresse"}</>} {(FREQUENCES[f.intervalle] ?? `toutes les ${f.intervalle} secondes`).toLowerCase()}.</li>
                <li>{prevenus.length === 0 ? "En cas de panne, personne n’est prévenu." : <>En cas de panne, message à <strong className="font-medium">{prevenus.map((c) => c.nom).join(", ")}</strong>{f.tentatives !== "0" && ` après ${f.tentatives} échec${Number(f.tentatives) > 1 ? "s" : ""} toléré${Number(f.tentatives) > 1 ? "s" : ""}`}. Un autre message annonce le retour.</>}</li>
                {!moniteur && <li className="text-kumo-subtle">Rien n’apparaît sur vos pages de statut tant que vous ne l’y ajoutez pas.</li>}
              </>
            )}
          </ul>
        </Carte>
        <div className={cn("flex flex-wrap gap-2 [&>*]:flex-1 [&>*]:justify-center")}>
          <LinkButton href={lien(moniteur ? `/moniteurs/${moniteur.id}` : "/moniteurs/nouveau")} variant="secondary">{moniteur ? "Annuler" : "Retour"}</LinkButton>
          <Button type="submit" variant="primary" loading={envoi} disabled={moniteur !== undefined && !change}>{moniteur ? "Enregistrer" : type === "group" ? "Créer le groupe" : "Ajouter"}</Button>
        </div>
      </aside>
    </form>
  );
}

function ChampMoniteur({ c, valeur, changer: ecrire, erreur: message }: { c: Champ; valeur: string; changer: (v: string) => void; erreur: string | undefined }) {
  const large = c.genre === "zone" || ["url", "websocket_url", "bootstrap"].includes(c.cle) || c.genre === "case";
  const commun = { label: c.libelle, ...(c.aide ? { description: c.aide } : {}), ...(message ? erreur(message) : {}) };
  return (
    <div className={cn("min-w-0", large && "sm:col-span-2")}>
      {c.genre === "liste" ? <Select label={c.libelle} className="w-full" value={valeur} onValueChange={(v) => ecrire(String(v))} items={c.options ?? {}} {...(c.aide ? { description: c.aide } : {})} />
        : c.genre === "case" ? <Checkbox label={c.libelle} checked={valeur === "oui"} onCheckedChange={(v) => ecrire(v ? "oui" : "")} />
          : c.genre === "zone" ? <InputArea rows={3} placeholder={c.exemple} className={cn(c.code && "font-mono")} value={valeur} onChange={(e) => ecrire(e.target.value)} {...commun} />
            : c.genre === "secret" ? <ChampSecret value={valeur} onValueChange={ecrire} autoComplete="off" {...commun} />
              : <Input inputMode={c.genre === "nombre" ? "numeric" : undefined} placeholder={c.exemple} spellCheck={false} autoComplete="off" className={cn(c.code && "font-mono")} value={valeur} onChange={(e) => ecrire(e.target.value)} {...commun} />}
    </div>
  );
}
