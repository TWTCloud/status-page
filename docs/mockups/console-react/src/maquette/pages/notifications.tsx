import { Badge, Banner, Button, DropdownMenu, Input, LinkButton, Switch, cn } from "@cloudflare/kumo";
import { BellRingingIcon, CaretRightIcon, ChatCircleTextIcon, DeviceMobileIcon, DotsThreeIcon, EnvelopeSimpleIcon, PaperPlaneTiltIcon, PencilSimpleIcon, PlugIcon, PlusIcon, TrashIcon, WarningIcon, type Icon } from "@phosphor-icons/react";
import { useState } from "react";
import { Cadre, Carte, Confirmation, EnTete, Introuvable, Lecture, Page, Pastille, SansDroit, Vide, erreur, ChampSecret } from "../composants.tsx";
import { TYPES_CANAL, type Canal, type TypeCanal } from "../donnees.ts";
import { annoncer, changer, modifier, noter, nouvelId, retirer, useDroits, useMaquette } from "../magasin.ts";
import { aller, lien, useRoute } from "../route.ts";

const ICONES: Record<TypeCanal, Icon> = { email: EnvelopeSimpleIcon, slack: ChatCircleTextIcon, teams: ChatCircleTextIcon, discord: ChatCircleTextIcon, telegram: PaperPlaneTiltIcon, ntfy: DeviceMobileIcon, webhook: PlugIcon };

function Livraison({ c }: { c: Canal }) {
  if (c.livraison === "aucune") return <span className="text-sm text-kumo-subtle">Aucun envoi</span>;
  const [ton, mot] = ({ livre: ["success", "Livré"], echec: ["error", "Échec"], reessai: ["warning", "Nouvel essai"] } as const)[c.livraison];
  return <Pastille ton={ton}>{mot}</Pastille>;
}

const tester = (c: Canal) => {
  annoncer("Message de test envoyé", c.nom, "info");
  window.setTimeout(() => { changer("canaux", c.id, { livraison: "livre", quand: "à l’instant" }); annoncer("Message de test livré", c.nom); }, 1800);
};

export function Notifications() {
  const e = useMaquette();
  const { peut } = useDroits();
  const [supprimer, setSupprimer] = useState<Canal | null>(null);
  const gerer = peut("manage_channels");
  return (
    <Page>
      <EnTete titre="Notifications" texte="Où Status Page vous prévient quand un moniteur tombe en panne, puis quand il revient." actions={gerer && e.canaux.length > 0 && <LinkButton href={lien("/notifications/nouveau")} variant="primary" icon={PlusIcon}>Ajouter un canal</LinkButton>} />
      <Lecture quoi="les canaux de notification" lignes={4}>
        {e.canaux.length === 0 ? (
          <Vide icone={<BellRingingIcon size={40} className="text-kumo-subtle" />} titre="Personne n’est prévenu" texte="Ajoutez un canal, un e-mail ou un salon de discussion par exemple, pour savoir quand un moniteur tombe en panne.">{gerer && <LinkButton href={lien("/notifications/nouveau")} variant="primary">Ajouter un canal</LinkButton>}</Vide>
        ) : (
          <Carte titre={`${e.canaux.length} canaux`} corps="p-0">
            <ul className="m-0 list-none p-0">
              {e.canaux.map((c) => {
                const Icone = ICONES[c.type];
                const n = e.moniteurs.filter((m) => m.canaux.includes(c.id)).length;
                return (
                  <li key={c.id} className="flex flex-wrap items-center gap-x-4 gap-y-2 border-t border-kumo-hairline px-4 py-4 first:border-t-0">
                    <Cadre><Icone size={18} /></Cadre>
                    <div className="min-w-0 flex-1 basis-52">
                      <div className="flex flex-wrap items-center gap-2 text-base font-medium">{gerer ? <a href={lien(`/notifications/${c.id}`)} className="text-kumo-default no-underline hover:underline">{c.nom}</a> : c.nom}{c.defaut && <Badge variant="outline">Par défaut</Badge>}{!c.actif && <Badge variant="outline">Désactivé</Badge>}</div>
                      <div className="mt-0.5 text-sm text-kumo-subtle">{TYPES_CANAL[c.type].nom}, {n === 0 ? "aucun moniteur" : n === 1 ? "1 moniteur" : `${n} moniteurs`}</div>
                    </div>
                    <div className="flex flex-col items-end gap-0.5 max-sm:items-start"><Livraison c={c} />{c.quand && <span className="text-sm text-kumo-subtle">{c.quand}</span>}</div>
                    {gerer && (
                      <span className="flex items-center gap-1">
                        <Button size="sm" variant="secondary" disabled={!c.actif} aria-label={`Tester ${c.nom}`} onClick={() => tester(c)}>Tester</Button>
                        <DropdownMenu>
                          <DropdownMenu.Trigger render={<Button variant="ghost" size="sm" shape="square" aria-label={`Actions pour ${c.nom}`}><DotsThreeIcon size={18} weight="bold" /></Button>} />
                          <DropdownMenu.Content align="end" className="min-w-52">
                            <DropdownMenu.LinkItem href={lien(`/notifications/${c.id}`)} icon={PencilSimpleIcon}>Modifier</DropdownMenu.LinkItem>
                            <DropdownMenu.Separator />
                            <DropdownMenu.Item icon={TrashIcon} variant="danger" onClick={() => setSupprimer(c)}>Supprimer…</DropdownMenu.Item>
                          </DropdownMenu.Content>
                        </DropdownMenu>
                      </span>
                    )}
                  </li>
                );
              })}
            </ul>
          </Carte>
        )}
      </Lecture>
      <Suppression c={supprimer} fermer={() => setSupprimer(null)} />
    </Page>
  );
}

function Suppression({ c, fermer, apres }: { c: Canal | null; fermer: () => void; apres?: () => void }) {
  const e = useMaquette();
  const [garde, setGarde] = useState(c);
  if (c && c !== garde) setGarde(c);
  const seuls = e.moniteurs.filter((m) => garde && m.canaux.length === 1 && m.canaux[0] === garde.id).length;
  return (
    <Confirmation ouvert={c !== null} fermer={fermer} danger titre={`Supprimer le canal « ${garde?.nom ?? ""} » ?`} action="Supprimer le canal"
      texte={seuls > 0 ? `${seuls === 1 ? "1 moniteur ne préviendra" : `${seuls} moniteurs ne préviendront`} plus personne. Les messages en attente sont annulés.` : "Les moniteurs associés ne l’utiliseront plus. Les messages en attente sont annulés."}
      surAction={() => { if (!garde) return; retirer("canaux", garde.id); modifier((x) => ({ moniteurs: x.moniteurs.map((m) => ({ ...m, canaux: m.canaux.filter((y) => y !== garde.id) })) })); annoncer("Canal supprimé", garde.nom); apres?.(); }} />
  );
}

export function FicheCanal() {
  const { segments, parametres } = useRoute();
  const e = useMaquette();
  const { peut } = useDroits();
  const neuf = segments[1] === "nouveau";
  const c = e.canaux.find((x) => x.id === Number(segments[1]));
  const type = c?.type ?? (parametres.get("type") as TypeCanal | null);
  if (!peut("manage_channels")) return <SansDroit titre="Vous ne pouvez pas gérer les notifications" />;
  if (!neuf && !c) return <Introuvable titre="Ce canal n’existe pas" retour="/notifications" libelle="Voir les notifications" />;
  if (!type || !(type in TYPES_CANAL))
    return (
      <Page etroite>
        <EnTete titre="Où voulez-vous être prévenu ?" texte="Vous pourrez envoyer un message de test avant de vous y fier." />
        <ul className="m-0 grid list-none gap-2.5 p-0 sm:grid-cols-2">
          {(Object.keys(TYPES_CANAL) as TypeCanal[]).map((t) => {
            const Icone = ICONES[t];
            return (
              <li key={t}>
                <a href={lien(`/notifications/nouveau?type=${t}`)} className="group flex h-full items-center gap-3.5 rounded-xl bg-kumo-base px-3.5 py-3 no-underline ring ring-kumo-line transition-colors hover:bg-kumo-tint focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
                  <Cadre><Icone size={18} /></Cadre>
                  <span className="min-w-0 flex-1"><span className="block text-base font-medium text-kumo-default">{TYPES_CANAL[t].nom}</span><span className="mt-0.5 block text-sm text-kumo-subtle">{TYPES_CANAL[t].aide}</span></span>
                  <CaretRightIcon size={14} className="shrink-0 text-kumo-subtle transition-transform group-hover:translate-x-0.5" />
                </a>
              </li>
            );
          })}
        </ul>
      </Page>
    );
  return <Formulaire key={c?.id ?? type} c={c} type={type} />;
}

function Formulaire({ c, type }: { c: Canal | undefined; type: TypeCanal }) {
  const e = useMaquette();
  const { plateforme } = useDroits();
  const t = TYPES_CANAL[type];
  const [nom, setNom] = useState(c?.nom ?? "");
  const [v, setV] = useState<Record<string, string>>({});
  const [actif, setActif] = useState(c?.actif ?? true);
  const [defaut, setDefaut] = useState(c?.defaut ?? e.canaux.length === 0);
  const [essaye, setEssaye] = useState(false);
  const [supprimer, setSupprimer] = useState(false);
  const manque = (x: (typeof t.champs)[number]) => (!c && !x.facultatif && !v[x.cle]?.trim() ? "À remplir." : x.cle === "recipient" && v[x.cle] && !/^\S+@\S+\.\S+$/.test(v[x.cle]!) ? "Une adresse e-mail complète." : ["url", "server"].includes(x.cle) && v[x.cle] && !/^https?:\/\//.test(v[x.cle]!) ? "L’adresse commence par https://." : undefined);
  const doublon = e.canaux.some((x) => x.id !== c?.id && x.nom === nom.trim());
  const erreurNom = !nom.trim() ? "Donnez un nom à ce canal." : doublon ? "Un canal porte déjà ce nom." : undefined;
  const envoyer = () => {
    setEssaye(true);
    if (erreurNom || t.champs.some(manque)) return;
    const suite = { nom: nom.trim(), type, actif, defaut };
    if (c) changer("canaux", c.id, suite);
    else modifier((x) => ({ canaux: [...x.canaux, { id: nouvelId(), ...suite, livraison: "aucune" as const }] }));
    if (type === "telegram") noter("telegram");
    annoncer(c ? "Canal enregistré" : "Canal ajouté", c ? suite.nom : "Envoyez un message de test pour vérifier.");
    aller("/notifications");
  };
  return (
    <Page etroite>
      <EnTete titre={c?.nom ?? `Ajouter un canal ${t.nom === "E-mail" || t.nom === "Webhook" ? t.nom.toLowerCase() : t.nom}`} texte={c ? t.nom : <>{t.aide} <a className="text-kumo-link" href={lien("/notifications/nouveau")}>Changer de type</a></>} actions={c && <Button variant="secondary-destructive" onClick={() => setSupprimer(true)}>Supprimer…</Button>} />
      {type === "email" && !e.plateforme.smtp && <div className="mb-6"><Banner variant="alert" icon={<WarningIcon size={18} weight="fill" />} title="Ce serveur ne sait pas encore envoyer d’e-mails" description={plateforme ? <>Réglez d’abord le relais d’envoi, dans <a className="text-kumo-link" href={lien("/plateforme/reglages/e-mails")}>Réglages du serveur</a>.</> : "Demandez à un administrateur de la plateforme de régler le relais d’envoi."} /></div>}
      <form noValidate onSubmit={(x) => { x.preventDefault(); envoyer(); }} className="flex flex-col gap-6">
        <Carte titre="Canal" corps="p-5">
          <div className="flex flex-col gap-5">
            <Input label="Nom" placeholder="Équipe technique" value={nom} onChange={(x) => setNom(x.target.value)} {...erreur(essaye && erreurNom)} />
            {t.champs.map((x) => {
              const commun = { ...(c ? { placeholder: "Enregistré. Laissez vide pour le garder." } : x.exemple ? { placeholder: x.exemple } : {}), ...(x.facultatif ? { required: false } : {}), ...(essaye ? erreur(manque(x)) : {}) };
              return x.secret ? <ChampSecret key={x.cle} label={x.libelle} autoComplete="off" value={v[x.cle] ?? ""} onValueChange={(y) => setV({ ...v, [x.cle]: y })} {...commun} /> : <Input key={x.cle} label={x.libelle} autoComplete="off" spellCheck={false} className={cn(x.cle === "server" && "font-mono")} value={v[x.cle] ?? ""} onChange={(y) => setV({ ...v, [x.cle]: y.target.value })} {...commun} />;
            })}
          </div>
        </Carte>
        <Carte titre="Utilisation" corps="p-5">
          <div className="flex flex-col gap-4">
            <Switch label="Cocher ce canal d’office pour les prochains moniteurs" checked={defaut} onCheckedChange={setDefaut} />
            <Switch label="Canal actif" checked={actif} onCheckedChange={setActif} />
          </div>
        </Carte>
        <div className="flex justify-end gap-2"><LinkButton href={lien("/notifications")} variant="secondary">Annuler</LinkButton><Button type="submit" variant="primary">{c ? "Enregistrer" : "Ajouter le canal"}</Button></div>
      </form>
      <Suppression c={supprimer && c ? c : null} fermer={() => setSupprimer(false)} apres={() => aller("/notifications")} />
    </Page>
  );
}
