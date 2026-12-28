/** What the server refused, in words. */
import { ApiError } from "./api.ts";
import { t } from "./i18n.ts";

const messages = (): Record<string, string> => ({
  invalid_credentials: t("Mot de passe ou code refusé.", "Password or code refused."),
  authentication_required: t("Votre session a expiré. Reconnectez-vous.", "Your session has ended. Sign in again."),
  reauthentication_required: t("Confirmez votre identité pour continuer.", "Confirm your identity to continue."),
  permission_required: t("Votre rôle ne permet pas cette action.", "Your role does not allow this."),
  forbidden: t("Votre rôle ne permet pas cette action.", "Your role does not allow this."),
  not_found: t("L’élément n’existe plus.", "This item no longer exists."),
  resource_unavailable: t("L’élément n’existe plus.", "This item no longer exists."),
  invalid_csrf: t("La page est périmée. Rechargez-la.", "This page is out of date. Reload it."),
  rate_limit_exceeded: t("Trop de demandes. Patientez une minute.", "Too many requests. Wait a minute."),
  monitor_test_rate_limited: t("Un test vient d’être fait. Patientez avant le suivant.", "Just tested. Wait before testing again."),
  remote_test_unavailable: t("Le test immédiat n’existe que pour le collecteur intégré.", "Testing now works only on the built-in collector."),
  role_in_use: t("Ce rôle est encore attribué.", "This role is still assigned."),
  last_owner: t("Une organisation garde au moins un propriétaire.", "An organisation keeps at least one owner."),
  last_platform_admin: t("La plateforme garde au moins un administrateur.", "The platform keeps at least one administrator."),
  cannot_disable_self: t("Vous ne pouvez pas désactiver votre propre compte.", "You cannot disable your own account."),
  collector_https_required: t("Configurez l’adresse publique HTTPS du serveur dans les réglages de la plateforme.", "Set the server’s public HTTPS address in the platform settings."),
  collector_remote_origin_required: t("Utilisez une adresse HTTPS joignable depuis la machine du collecteur.", "Use an HTTPS address the collector machine can reach."),
  already_issued: t("Cette demande a déjà été utilisée. Demandez une nouvelle commande.", "This request has already been used. Get a new command."),
  idempotency_conflict: t("Cette demande a déjà été utilisée. Demandez une nouvelle commande.", "This request has already been used. Get a new command."),
  collector_already_paired: t("Ce collecteur est déjà relié.", "This collector is already paired."),
  settings_changed: t("Les réglages ont changé entre-temps. Vérifiez puis enregistrez à nouveau.", "The settings changed in the meantime. Check them and save again."),
  setting_read_only: t("Ce réglage se modifie dans sa source de configuration.", "Change this setting in its configured source."),
  smtp_test_failed: t("L’e-mail d’essai n’est pas parti. Vérifiez le relais, ses identifiants et le destinataire.", "The test email could not be sent. Check the relay, its credentials and the recipient."),
  update_confirmation_required: t("Confirmez la mise à jour.", "Confirm the update."),
  update_release_changed: t("La version disponible a changé. Vérifiez-la avant de confirmer à nouveau.", "The available version has changed. Check it before confirming again."),
  update_unsupported_configuration: t("Cette configuration Docker ne permet pas la mise à jour depuis l’interface.", "This Docker configuration does not support updates from the interface."),
  update_start_failed: t("Impossible de démarrer la mise à jour.", "Unable to start the update."),
  no_collector_to_update: t("Aucun collecteur à mettre à jour.", "No collector to update."),
  sign_up_needs_mail: t("L’inscription envoie un code à chaque adresse. Réglez d’abord le relais dans Réglages du serveur → E-mails.", "Sign-up sends a code to each address. Set the relay first in Server settings → Email."),
  sign_up_needs_local_sign_in: t("La connexion par mot de passe est désactivée. Les nouveaux comptes ne pourraient pas entrer.", "Password sign-in is turned off. New accounts could not get in."),
  collector_assigned: t("Des moniteurs utilisent encore ce collecteur.", "Monitors still use this collector."),
  location_probe_unavailable: t("Ce collecteur ne prend pas en charge le moniteur enregistré.", "This collector does not support the saved monitor."),
  channel_name_exists: t("Un canal porte déjà ce nom.", "A channel already has this name."),
  channel_disabled: t("Ce canal est désactivé.", "This channel is turned off."),
  manual_only: t("Seule une maintenance manuelle se termine ainsi.", "Only a manual maintenance ends this way."),
  maintenance_disabled: t("Cette maintenance est désactivée.", "This maintenance is turned off."),
  invalid_name: t("Le nom est refusé.", "The name is refused."),
  invalid_cron: t("L’expression cron est refusée.", "The cron expression is refused."),
  invalid_days: t("Les jours choisis sont refusés.", "The chosen days are refused."),
  invalid_start: t("L’heure de début est refusée.", "The start time is refused."),
  invalid_duration: t("La durée est refusée.", "The duration is refused."),
  invalid_now_duration: t("La durée est refusée.", "The duration is refused."),
  invalid_interval: t("L’intervalle est refusé.", "The interval is refused."),
  invalid_targets: t("Choisissez au moins un moniteur.", "Choose at least one monitor."),
  invalid_time: t("La date ou l’heure est refusée.", "The date or time is refused."),
});

/** A limit of the organisation, which no field of a form stands for. */
export const quotaRefusal = (code: string | undefined): string | undefined =>
  ({
    monitors_reached: t("Cette organisation a atteint sa limite de moniteurs.", "This organisation has reached its monitor limit."),
    pages_reached: t("Cette organisation a atteint sa limite de pages de statut.", "This organisation has reached its status page limit."),
    collectors_reached: t("Cette organisation a atteint sa limite de collecteurs privés.", "This organisation has reached its private collector limit."),
    suppliers_reached: t("Cette organisation suit déjà 20 pages de fournisseurs, le maximum.", "This organisation already follows 20 supplier pages, the maximum."),
    emails_reached: t("Cette organisation a envoyé tous les e-mails permis aujourd’hui. Réessayez demain.", "This organisation has sent every email allowed today. Try again tomorrow."),
  })[code ?? ""];

export function describe(error: unknown): string {
  if (!(error instanceof ApiError)) return t("Le serveur ne répond pas.", "The server does not answer.");
  const known = messages()[error.code];
  if (known) return known;
  if (error.status === 401 && error.code === "unknown") return t("Le proxy placé devant le serveur a refusé la demande. Identifiez-vous auprès de lui, puis réessayez.", "The proxy in front of the server refused the request. Sign in to it, then try again.");
  if (error.status === 429) return messages()["rate_limit_exceeded"] as string;
  if (error.status === 403) return messages()["forbidden"] as string;
  if (error.status === 404) return messages()["not_found"] as string;
  const quota = quotaRefusal(error.fields.find(({ field }) => field === "quota")?.code);
  if (quota) return quota;
  if (error.status === 422 && error.fields.length > 0) return t("Un champ est à corriger.", "A field needs correcting.");
  if (error.status >= 500) return t("Le serveur a rencontré une erreur.", "The server met an error.");
  return t("Demande refusée", "Request refused") + ` (${error.code}).`;
}

const fieldMessages = (): Record<string, string> => ({
  required: t("Ce champ est requis.", "This field is required."),
  too_long: t("Ce texte est trop long.", "This text is too long."),
  duplicate: t("Cette valeur est déjà prise.", "This value is already taken."),
  taken: t("Cette valeur est déjà prise.", "This value is already taken."),
});

/** Field errors by name, ready to show under each input. */
export function fieldErrors(error: unknown): Record<string, string> {
  if (!(error instanceof ApiError)) return {};
  return Object.fromEntries(
    error.fields.map(({ field, code }) => [field, fieldMessages()[code] ?? t("Valeur refusée.", "Value refused.")]),
  );
}
