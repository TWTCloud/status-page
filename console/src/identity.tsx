/** The window that asks for what the platform requires before a sensitive action, then resumes it. */
import { Button, Input, LayerDialog, Link } from "@cloudflare/kumo";
import { useEffect, useState } from "react";
import { onIdentityRequired, post } from "./api.ts";
import { useResource } from "./data.ts";
import { describe } from "./errors.ts";
import { t } from "./i18n.ts";
import type { Identities } from "./pages/account.tsx";
import { useSubmit } from "./pages/sign-in.tsx";
import { useRoute } from "./route.ts";
import { useSession } from "./session.ts";
import { SecretField } from "./ui.tsx";

export function IdentityDialog() {
  const { me, account } = useSession();
  const [pending, setPending] = useState<((confirmed: boolean) => void) | null>(null);
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [failure, setFailure] = useState<string>();
  const [busy, setBusy] = useState(false);
  const identities = useResource<Identities>(pending ? "/api/v1/account/identities" : null);
  const external = useSubmit();
  const { path } = useRoute();

  // Registers this window with the API client, which lives outside React.
  useEffect(() => {
    onIdentityRequired(() => new Promise<boolean>((resolve) => setPending(() => resolve)));
    return () => onIdentityRequired(async () => false);
  }, []);

  const asksPassword = me.confirmation === "password" || me.confirmation === "password_and_code";
  const asksCode = me.confirmation === "code" || me.confirmation === "password_and_code";
  const missingFactor = asksCode && !account.two_factor_enabled;
  const passwordless = asksPassword && identities.data?.password === false;
  const providers = identities.data?.reauthenticate ?? [];

  const finish = (confirmed: boolean) => {
    pending?.(confirmed);
    setPending(null);
    setPassword("");
    setCode("");
    setFailure(undefined);
    external.clear();
  };

  // The provider brings the browser back to this screen, where the action is asked for again.
  const confirmWith = (provider: string) =>
    void external.submit(async () => {
      const { url } = await post<{ url: string }>(`/api/v1/account/reauthenticate/oidc/${provider}`, { return_to: path });
      window.location.assign(url);
    });

  const submit = async () => {
    setBusy(true);
    try {
      await post("/api/v1/account/reauthenticate", {
        ...(asksPassword ? { password } : {}),
        ...(asksCode ? { totp: code.trim() } : {}),
      });
      finish(true);
    } catch (error) {
      setFailure(describe(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <LayerDialog.Root open={pending !== null} onOpenChange={(open) => !open && finish(false)}>
      <LayerDialog.Content closeLabel={t("Fermer", "Close")}>
        <LayerDialog.Title>{t("Confirmez votre identité", "Confirm your identity")}</LayerDialog.Title>
        <LayerDialog.Description>{t("Cette action est sensible. La confirmation vaut cinq minutes.", "This action is sensitive. The confirmation lasts five minutes.")}</LayerDialog.Description>
        <LayerDialog.Body>
          <form className="flex flex-col gap-5" onSubmit={(event) => { event.preventDefault(); void submit(); }}>
            {passwordless ? (
              <p className="m-0 text-base text-pretty text-kumo-default">
                {providers.length > 0
                  ? t("Ce compte n’a pas de mot de passe : confirmez avec un compte relié.", "This account has no password: confirm with a linked account.")
                  : t("Cette confirmation demande un mot de passe, et ce compte n’en a pas. Définissez-en un depuis « Mon compte ».", "This confirmation takes a password, and this account has none. Set one from “My account”.")}
              </p>
            ) : missingFactor ? (
              <p className="m-0 text-base text-kumo-default">
                {t("Cette instance demande un code à usage unique. ", "This instance asks for a one-time code. ")}
                <Link href="#/account" onClick={() => finish(false)}>{t("Activez la vérification en deux étapes", "Turn on two-step verification")}</Link>.
              </p>
            ) : (
              <>
                {asksPassword && <SecretField label={t("Mot de passe", "Password")} value={password} onValueChange={setPassword} autoComplete="current-password" />}
                {asksCode && <Input label={t("Code à 6 chiffres", "6-digit code")} value={code} onChange={(event) => setCode(event.target.value)} inputMode="numeric" autoComplete="one-time-code" />}
              </>
            )}
            {failure && <p role="alert" className="m-0 text-sm text-kumo-danger">{failure}</p>}
            <button type="submit" hidden />
          </form>
          {providers.length > 0 && (
            <div className="mt-4 flex flex-wrap gap-2">
              {providers.map((provider) => <Button key={provider.name} size="sm" variant="secondary" disabled={external.busy} onClick={() => confirmWith(provider.name)}>{t(`Confirmer avec ${provider.label}`, `Confirm with ${provider.label}`)}</Button>)}
            </div>
          )}
          {external.failure && <p role="alert" className="mt-2 mb-0 text-sm text-kumo-danger">{external.failure}</p>}
        </LayerDialog.Body>
        <LayerDialog.Actions dismissLabel={t("Annuler", "Cancel")}>
          <LayerDialog.Action disabled={busy || missingFactor || passwordless} onClick={() => void submit()}>{t("Confirmer", "Confirm")}</LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Root>
  );
}
