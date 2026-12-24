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
  location_probe_unavailable: t("Ce collecteur ne prend pas en charge le moniteur enregistré.", "This collector does not support the saved monitor."),
  channel_name_exists: t("Un canal porte déjà ce nom.", "A channel already has this name."),
  channel_disabled: t("Ce canal est désactivé.", "This channel is turned off."),
});

export function describe(error: unknown): string {
  if (!(error instanceof ApiError)) return t("Le serveur ne répond pas.", "The server does not answer.");
  const known = messages()[error.code];
  if (known) return known;
  if (error.status === 429) return messages()["rate_limit_exceeded"] as string;
  if (error.status === 403) return messages()["forbidden"] as string;
  if (error.status === 404) return messages()["not_found"] as string;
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
