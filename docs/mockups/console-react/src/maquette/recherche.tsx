import { CommandPalette } from "@cloudflare/kumo";
import { BroadcastIcon, HardDrivesIcon, PlusIcon, WarningDiamondIcon, type Icon } from "@phosphor-icons/react";
import { useEffect, useMemo, useState } from "react";
import { ETATS_COLLECTEUR, ETATS_MONITEUR, Touche } from "./composants.tsx";
import { ETATS_INCIDENT } from "./donnees.ts";
import { modifier, useDroits, useMaquette } from "./magasin.ts";
import { menuVisible } from "./menu.ts";
import { aller } from "./route.ts";
import { TYPES } from "./types-moniteur.ts";

interface Resultat { id: string; titre: string; precision?: string; mots: string; vers: string; icone: Icon }
interface Groupe { id: string; titre: string; items: Resultat[] }

const simplifier = (texte: string) => texte.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "").replaceAll("’", "'");

export function RechercheRapide() {
  const e = useMaquette();
  const { peut, droits, plateforme } = useDroits();
  const [texte, setTexte] = useState("");

  // Raccourci clavier global : un écouteur sur la fenêtre est le seul moyen.
  useEffect(() => {
    const surTouche = (ev: KeyboardEvent) => {
      if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === "k") {
        ev.preventDefault();
        modifier((etat) => ({ rechercheOuverte: !etat.rechercheOuverte }));
      }
    };
    window.addEventListener("keydown", surTouche);
    return () => window.removeEventListener("keydown", surTouche);
  }, []);

  const groupes = useMemo<Groupe[]>(() => {
    const actions: Resultat[] = [
      ...(peut("manage_monitors") ? [{ id: "a-moniteur", titre: "Ajouter un moniteur", mots: "creer surveiller nouveau", vers: "/moniteurs/nouveau", icone: PlusIcon }] : []),
      ...(peut("manage_incidents") ? [{ id: "a-incident", titre: "Déclarer un incident", mots: "creer panne nouveau", vers: "/incidents/nouveau", icone: PlusIcon }] : []),
      ...(peut("manage_maintenance") ? [{ id: "a-maintenance", titre: "Planifier une maintenance", mots: "creer intervention", vers: "/maintenances/nouvelle", icone: PlusIcon }] : []),
      ...(peut("manage_organisation") ? [{ id: "a-collecteur", titre: "Ajouter un collecteur", mots: "appairer installer", vers: "/collecteurs/nouveau", icone: PlusIcon }] : []),
    ];
    const cherche = simplifier(texte.trim());
    const tous: Groupe[] = [
      { id: "actions", titre: "Actions", items: actions },
      { id: "moniteurs", titre: "Moniteurs", items: e.moniteurs.map((m) => ({ id: `m-${m.id}`, titre: m.nom, precision: ETATS_MONITEUR[m.etat].libelle, mots: `${m.cible} ${TYPES[m.type].nom} ${m.etiquettes.join(" ")}`, vers: `/moniteurs/${m.id}`, icone: TYPES[m.type].icone })) },
      { id: "incidents", titre: "Incidents", items: e.incidents.map((i) => ({ id: `i-${i.id}`, titre: i.titre, precision: i.publie ? ETATS_INCIDENT[i.etat] : "Brouillon", mots: "", vers: `/incidents/${i.id}`, icone: WarningDiamondIcon })) },
      { id: "pages", titre: "Pages de statut", items: e.pages.map((p) => ({ id: `p-${p.id}`, titre: p.titre, precision: p.publiee ? "Publiée" : "Brouillon", mots: p.slug, vers: `/pages/${p.id}`, icone: BroadcastIcon })) },
      { id: "collecteurs", titre: "Collecteurs", items: e.collecteurs.map((c) => ({ id: `c-${c.id}`, titre: c.nom, precision: ETATS_COLLECTEUR[c.etat].libelle, mots: "", vers: `/collecteurs/${c.id}`, icone: HardDrivesIcon })) },
      { id: "menu", titre: "Aller à", items: menuVisible(droits, plateforme).flatMap((g) => g.entrees.map((x) => ({ id: `n-${x.id}`, titre: x.titre, ...(g.titre ? { precision: g.titre } : {}), mots: x.mots ?? "", vers: x.chemin, icone: x.icone }))) },
    ];
    if (!cherche) return tous.map((g) => (g.id === "moniteurs" ? { ...g, items: g.items.slice(0, 4) } : g)).filter((g) => ["actions", "moniteurs", "menu"].includes(g.id) && g.items.length > 0);
    return tous.map((g) => ({ ...g, items: g.items.filter((i) => cherche.split(/\s+/).every((mot) => simplifier(`${i.titre} ${i.mots} ${g.titre} ${i.precision ?? ""}`).includes(mot))) })).filter((g) => g.items.length > 0);
  }, [texte, e, peut, droits, plateforme]);

  const fermer = () => { modifier({ rechercheOuverte: false }); setTexte(""); };
  const choisir = (r: Resultat) => { fermer(); aller(r.vers); };

  return (
    <CommandPalette.Root
      open={e.rechercheOuverte}
      onOpenChange={(o) => (o ? modifier({ rechercheOuverte: true }) : fermer())}
      items={groupes}
      value={texte}
      onValueChange={setTexte}
      itemToStringValue={(g: Groupe) => g.titre}
      onSelect={(r: Resultat) => choisir(r)}
      getSelectableItems={(gs: Groupe[]) => gs.flatMap((g) => g.items)}
    >
      <CommandPalette.Input placeholder="Moniteur, incident, page, réglage…" aria-label="Recherche rapide" />
      <CommandPalette.List>
        <CommandPalette.Results>
          {(g: Groupe) => (
            <CommandPalette.Group key={g.id} items={g.items}>
              <CommandPalette.GroupLabel>{g.titre}</CommandPalette.GroupLabel>
              <CommandPalette.Items>
                {(r: Resultat) => (
                  <CommandPalette.Item key={r.id} value={r} onClick={() => choisir(r)}>
                    <span className="flex w-full items-center gap-3">
                      <r.icone size={16} className="shrink-0 text-kumo-subtle" />
                      <span className="min-w-0 flex-1 truncate">{r.titre}</span>
                      {r.precision && <span className="shrink-0 text-sm text-kumo-subtle">{r.precision}</span>}
                    </span>
                  </CommandPalette.Item>
                )}
              </CommandPalette.Items>
            </CommandPalette.Group>
          )}
        </CommandPalette.Results>
        <CommandPalette.Empty>Aucun résultat pour « {texte} »</CommandPalette.Empty>
      </CommandPalette.List>
      <CommandPalette.Footer>
        <span className="flex items-center gap-2"><Touche>↑↓</Touche> Parcourir</span>
        <span className="flex items-center gap-2"><Touche>↵</Touche> Ouvrir</span>
      </CommandPalette.Footer>
    </CommandPalette.Root>
  );
}
