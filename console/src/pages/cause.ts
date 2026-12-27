/** Why a check failed: the server's code, in words. */
import { t } from "../i18n.ts";

export type Cause =
  | {
      code:
        | "timeout" | "name_not_found" | "dns_error" | "dns_no_record" | "connection_refused" | "connection_failed" | "tls"
        | "redirect" | "response_too_large" | "text_missing" | "text_found" | "invalid_json" | "value_mismatch" | "query_too_costly" | "unexpected_reply"
        | "authentication_failed" | "invalid_configuration" | "target_not_allowed" | "ping_unavailable" | "probe_unavailable"
        | "container_missing" | "container_down" | "no_signal" | "reported_down" | "member_down" | "member_pending"
        | "check_failed" | "answered";
    }
  | { code: "http_status"; status: number }
  /** Text the server does not know, for instance written by the script behind a Push monitor. */
  | { code: "other"; text: string };

export function causeText(cause: Cause): string {
  switch (cause.code) {
    case "timeout":
      return t("Pas de réponse dans le délai prévu", "No answer within the time limit");
    case "name_not_found":
      return t("Nom de domaine introuvable", "Domain name not found");
    case "dns_error":
      return t("La requête DNS a échoué", "The DNS query failed");
    case "dns_no_record":
      return t("Aucun enregistrement DNS de ce type", "No DNS record of this type");
    case "connection_refused":
      return t("Connexion refusée par la cible", "The target refused the connection");
    case "connection_failed":
      return t("Connexion à la cible impossible", "Could not connect to the target");
    case "tls":
      return t("Connexion sécurisée (TLS) impossible : vérifiez le certificat", "The secure connection (TLS) failed: check the certificate");
    case "http_status":
      return t(`Réponse HTTP ${cause.status} inattendue`, `Unexpected HTTP ${cause.status} response`);
    case "redirect":
      return t("Redirection invalide ou trop de redirections", "Invalid redirect or too many redirects");
    case "response_too_large":
      return t("Réponse trop volumineuse pour être vérifiée", "The response is too large to check");
    case "text_missing":
      return t("Le texte attendu est absent de la réponse", "The expected text is missing from the response");
    case "text_found":
      return t("Un texte qui devait être absent figure dans la réponse", "The response holds a text that should be absent");
    case "invalid_json":
      return t("La réponse n’est pas un JSON valide", "The response is not valid JSON");
    case "value_mismatch":
      return t("La réponse ne correspond pas à ce qui est attendu", "The response does not match what is expected");
    case "query_too_costly":
      return t("L’expression JSONPath demande trop de calculs sur cette réponse : précisez le chemin", "The JSONPath expression takes too much work on this response: use a more precise path");
    case "unexpected_reply":
      return t("Réponse incomplète ou incomprise", "The reply was incomplete or not understood");
    case "authentication_failed":
      return t("Identifiants refusés par la cible", "The target refused the credentials");
    case "invalid_configuration":
      return t("Un réglage du moniteur est à corriger", "A setting of the monitor needs correcting");
    case "target_not_allowed":
      return t("Cette plateforme n’autorise pas cette cible", "This platform does not allow this target");
    case "ping_unavailable":
      return t("Le collecteur ne peut pas envoyer de ping", "The collector cannot send pings");
    case "probe_unavailable":
      return t("Le collecteur ne prend pas en charge ce contrôle", "The collector does not support this check");
    case "container_missing":
      return t("Conteneur introuvable", "Container not found");
    case "container_down":
      return t("Conteneur arrêté ou en mauvaise santé", "Container stopped or unhealthy");
    case "no_signal":
      return t("Aucun signal reçu dans le délai prévu", "No signal received in time");
    case "reported_down":
      return t("Panne signalée par votre script", "Outage reported by your script");
    case "member_down":
      return t("Un moniteur du groupe est en panne", "A monitor in the group is down");
    case "member_pending":
      return t("Un moniteur du groupe est en attente", "A monitor in the group is pending");
    case "check_failed":
      return t("Le contrôle a échoué, sans autre précision", "The check failed, with no further detail");
    case "answered":
      return t("Réponse reçue alors qu’une panne est attendue", "An answer came while an outage is expected");
    case "other":
      return cause.text;
  }
}
