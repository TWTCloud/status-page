/** The window that asks for what the platform requires before a sensitive action, then resumes it. */
import { Input, LayerDialog, Link } from "@cloudflare/kumo";
import { useEffect, useState } from "react";
import { onIdentityRequired, post } from "./api.ts";
import { describe } from "./errors.ts";
import { t } from "./i18n.ts";
import { useSession } from "./session.ts";
import { SecretField } from "./ui.tsx";

export function IdentityDialog() {
  const { me, account } = useSession();
  const [pending, setPending] = useState<((confirmed: boolean) => void) | null>(null);
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [failure, setFailure] = useState<string>();
  const [busy, setBusy] = useState(false);

  // Registers this window with the API client, which lives outside React.
  useEffect(() => {
    onIdentityRequired(() => new Promise<boolean>((resolve) => setPending(() => resolve)));
    return () => onIdentityRequired(async () => false);
  }, []);

  const asksPassword = me.confirmation === "password" || me.confirmation === "password_and_code";
  const asksCode = me.confirmation === "code" || me.confirmation === "password_and_code";
  const missingFactor = asksCode && !account.two_factor_enabled;

  const finish = (confirmed: boolean) => {
    pending?.(confirmed);
    setPending(null);
    setPassword("");
    setCode("");
    setFailure(undefined);
  };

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
            {missingFactor ? (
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
          <p className="mt-4 mb-0 text-sm text-kumo-subtle">
            <Link href="/app/account/reauthenticate">{t("Confirmer avec un compte externe", "Confirm with an external account")}</Link>
          </p>
        </LayerDialog.Body>
        <LayerDialog.Actions dismissLabel={t("Annuler", "Cancel")}>
          <LayerDialog.Action disabled={busy || missingFactor} onClick={() => void submit()}>{t("Confirmer", "Confirm")}</LayerDialog.Action>
        </LayerDialog.Actions>
      </LayerDialog.Content>
    </LayerDialog.Root>
  );
}
