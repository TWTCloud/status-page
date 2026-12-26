/** Email and password, then the second factor. Other ways in stay on the previous screens. */
import { Button, Input, LayerCard } from "@cloudflare/kumo";
import { useState, type FormEvent } from "react";
import { get, request } from "../api.ts";
import { describe } from "../errors.ts";
import { t } from "../i18n.ts";
import { Brand, SecretField, Signature } from "../ui.tsx";

const preSession = () => get<{ csrf_token: string }>("/api/v1/auth/pre-session");

export function SignIn({ done }: { done: () => void }) {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [recovery, setRecovery] = useState(false);
  const [factor, setFactor] = useState(false);
  const [failure, setFailure] = useState<string>();
  const [busy, setBusy] = useState(false);

  const send = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setFailure(undefined);
    try {
      // The pre-session is renewed between the two steps: its token is read again each time.
      const { csrf_token: csrf } = await preSession();
      if (factor) {
        await request("POST", "/api/v1/auth/second-factor", recovery ? { recovery_code: code.trim() } : { totp: code.trim() }, { csrf });
        done();
        return;
      }
      const answer = await request<{ next: "authenticated" | "second_factor" }>("POST", "/api/v1/auth/sign-in", { email: email.trim(), password }, { csrf });
      if (answer.next === "second_factor") setFactor(true);
      else done();
    } catch (error) {
      setFailure(describe(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex min-h-full flex-col items-center px-4 py-10">
      <div className="my-auto w-full max-w-[400px]">
        <div className="mb-6 flex items-center justify-center gap-2.5 text-kumo-default">
          <Brand size={28} />
          <span className="text-lg font-semibold tracking-[-0.01em]">Status Page</span>
        </div>
        <LayerCard>
          <LayerCard.Secondary className="py-4">
            <h1 className="m-0 text-base font-medium text-kumo-default">{factor ? t("Vérification en deux étapes", "Two-step verification") : t("Connexion", "Sign in")}</h1>
          </LayerCard.Secondary>
          <LayerCard.Primary className="p-5">
            <form className="flex flex-col gap-5" onSubmit={send}>
              {factor ? (
                <>
                  <Input autoFocus label={recovery ? t("Code de secours", "Recovery code") : t("Code à 6 chiffres", "6-digit code")} value={code} onChange={(event) => setCode(event.target.value)} inputMode={recovery ? "text" : "numeric"} autoComplete="one-time-code" />
                  <button type="button" className="w-fit cursor-pointer border-0 bg-transparent p-0 text-sm text-kumo-link underline" onClick={() => { setRecovery(!recovery); setCode(""); }}>
                    {recovery ? t("Utiliser l’application", "Use the application") : t("Utiliser un code de secours", "Use a recovery code")}
                  </button>
                </>
              ) : (
                <>
                  <Input type="email" autoFocus label={t("Adresse e-mail", "Email address")} value={email} onChange={(event) => setEmail(event.target.value)} autoComplete="username" />
                  <SecretField label={t("Mot de passe", "Password")} value={password} onValueChange={setPassword} autoComplete="current-password" />
                </>
              )}
              {failure && <p role="alert" className="m-0 text-sm text-kumo-danger">{failure}</p>}
              <Button type="submit" variant="primary" loading={busy} className="justify-center">{factor ? t("Vérifier", "Verify") : t("Se connecter", "Sign in")}</Button>
            </form>
          </LayerCard.Primary>
        </LayerCard>
        <p className="mt-4 text-center text-sm">
          <a className="text-kumo-link" href="/app/sign-in">{t("Autres moyens de connexion, mot de passe oublié", "Other ways to sign in, forgotten password")}</a>
        </p>
      </div>
      <footer className="mt-8 text-sm text-kumo-subtle"><Signature /></footer>
    </div>
  );
}
