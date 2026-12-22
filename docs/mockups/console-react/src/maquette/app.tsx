import { useEffect } from "react";
import { FenetreIdentite } from "./aide.tsx";
import { Introuvable } from "./composants.tsx";
import { Coquille, useTheme } from "./coquille.tsx";
import { lireEtat, montrerSituations, useMaquette, type Situation } from "./magasin.ts";
import { FicheRole, Membres, Roles } from "./pages/acces.tsx";
import { Accueil } from "./pages/accueil.tsx";
import { Appairage, Collecteurs, FicheCollecteur, NouveauCollecteur } from "./pages/collecteurs.tsx";
import { Assistant } from "./pages/assistant.tsx";
import { Connexion } from "./pages/connexion.tsx";
import { FicheIncident, Gabarits, Incidents, NouvelIncident } from "./pages/incidents.tsx";
import { FicheMaintenance, Maintenances } from "./pages/maintenances.tsx";
import { NouveauMoniteur } from "./pages/moniteur-formulaire.tsx";
import { FicheMoniteur, Moniteurs } from "./pages/moniteurs.tsx";
import { FicheCanal, Notifications } from "./pages/notifications.tsx";
import { Jetons, Journal, MonCompte, NouvelleOrganisation, Organisations, Reglages } from "./pages/organisation.tsx";
import { FichePage, NouvellePage, PagePublique, Pages } from "./pages/pages.tsx";
import { MisesAJour, ReglagesServeur, Utilisateurs } from "./pages/plateforme.tsx";
import { RechercheRapide } from "./recherche.tsx";
import { useRoute } from "./route.ts";

const lireSituations = (montrer: string) => montrer.split(",").filter(Boolean) as Situation[];

// La situation demandée dans l'adresse est appliquée avant le premier affichage.
const auDepart = new URLSearchParams(window.location.hash.split("?")[1] ?? "").get("montrer");
if (auDepart) montrerSituations(lireSituations(auDepart));

export function App() {
  useTheme();
  const { segments, parametres } = useRoute();
  const [a, b, c] = segments;
  const { org } = useMaquette();
  const montrer = parametres.get("montrer");

  // Suit l'adresse, un système externe : on peut y changer la situation à la main.
  useEffect(() => {
    if (montrer !== null && montrer !== lireEtat().situations.join(",")) montrerSituations(lireSituations(montrer));
  }, [montrer]);

  let ecran = <Introuvable />;
  if (!a) ecran = <Accueil />;
  else if (a === "moniteurs") ecran = !b ? <Moniteurs /> : b === "nouveau" ? <NouveauMoniteur /> : <FicheMoniteur />;
  else if (a === "pages") ecran = !b ? <Pages /> : b === "nouvelle" ? <NouvellePage /> : <FichePage />;
  else if (a === "incidents") ecran = !b ? <Incidents /> : b === "nouveau" ? <NouvelIncident /> : b === "gabarits" ? <Gabarits /> : <FicheIncident />;
  else if (a === "maintenances") ecran = b ? <FicheMaintenance key={b} /> : <Maintenances />;
  else if (a === "notifications") ecran = b ? <FicheCanal /> : <Notifications />;
  else if (a === "collecteurs") ecran = !b ? <Collecteurs /> : b === "nouveau" ? <NouveauCollecteur /> : c === "appairage" ? <Appairage key={b} /> : <FicheCollecteur key={b} />;
  else if (a === "membres") ecran = b !== "roles" ? <Membres /> : c ? <FicheRole key={`${c}-${parametres.get("depuis")}`} /> : <Roles />;
  else if (a === "jetons") ecran = <Jetons />;
  else if (a === "journal") ecran = <Journal />;
  else if (a === "reglages") ecran = <Reglages key={org} />;
  else if (a === "organisations") ecran = b ? <NouvelleOrganisation /> : <Organisations />;
  else if (a === "compte") ecran = <MonCompte />;
  else if (a === "plateforme") ecran = b === "utilisateurs" ? <Utilisateurs /> : b === "reglages" ? <ReglagesServeur /> : b === "mises-a-jour" ? <MisesAJour /> : b === "collecteurs" ? (!c ? <Collecteurs partages /> : c === "nouveau" ? <NouveauCollecteur partage /> : segments[3] === "appairage" ? <Appairage key={c} partage /> : <FicheCollecteur key={c} partage />) : <Introuvable />;
  if (a === "apercu") return <PagePublique />;
  if (a === "assistant") return <Assistant />;
  if (a === "connexion") return <Connexion />;
  return (
    <>
      <Coquille>{ecran}</Coquille>
      <RechercheRapide />
      <FenetreIdentite />
    </>
  );
}
