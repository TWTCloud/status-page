import { Button, Checkbox, InputArea, Switch } from "@cloudflare/kumo";
import { useRef, useState } from "react";
import { ApiError, post, put } from "../api.ts";
import { useResource } from "../data.ts";
import { dateTime } from "../format.ts";
import { t } from "../i18n.ts";
import { useAction } from "../toast.ts";
import { Card, DetailList, Expandable, FormDialog, Read, fieldError } from "../ui.tsx";

type Records = Record<string, string[]>;
type Config = { selectors: string[]; include_addresses: boolean };
type Change = { id: number; before: Records; after: Records };
type Settings = {
  config: Config;
  reference: Records | null;
  change: Change | null;
  last_checked_at: number | null;
  dns_read: boolean | null;
};

function recordLabel(key: string) {
  if (key === "NS") return t("Serveurs de noms (NS)", "Name servers (NS)");
  if (key === "MX") return t("Serveurs de messagerie (MX)", "Mail servers (MX)");
  return key;
}

function recordValues(records: string[]) {
  return records.length === 0
    ? t("Aucune valeur", "No value")
    : <ul className="m-0 list-none space-y-1 p-0">{records.map((record, index) => <li key={index} className="wrap-anywhere">{record}</li>)}</ul>;
}

export function DomainSettings({ id }: { id: number }) {
  const path = `/api/v1/monitors/${id}/domain-settings`;
  const resource = useResource<{ settings: Settings | null; can_configure: boolean }>(path, 30_000);
  const [editing, setEditing] = useState(false);
  const [busy, run] = useAction();
  const details = useRef<HTMLDivElement>(null);
  const accept = async (change: Change) => {
    const saved = await run(() => post(`${path}/accept`, { change_id: change.id }), t("Nouvelle référence acceptée", "New reference accepted"));
    if (saved && details.current?.contains(document.activeElement)) details.current.focus();
    resource.reload();
  };

  return (
    <Read resource={resource} what={t("les réglages DNS", "DNS settings")} rows={1}>
      {({ settings, can_configure }) => {
        const change = settings?.change;
        return (
          <Card title={t("Réglages DNS", "DNS settings")} control={can_configure && (
            <Button size="sm" variant="secondary" disabled={busy} onClick={() => setEditing(true)}>
              {settings ? t("Configurer", "Configure") : t("Activer…", "Enable…")}
            </Button>
          )}>
            <div ref={details} tabIndex={-1} role="group" aria-label={t("Suivi des réglages DNS", "DNS settings tracking")} className="flex min-w-0 flex-col gap-4 rounded focus-visible:ring-2 focus-visible:ring-kumo-brand">
              {settings ? (
                <>
                  <DetailList rows={[
                    { label: t("Sélecteurs DKIM", "DKIM selectors"), value: recordValues(settings.config.selectors) },
                    { label: t("Adresses du site", "Website addresses"), value: settings.config.include_addresses ? t("Suivies", "Tracked") : t("Non suivies", "Untracked") },
                    {
                      label: t("Dernière vérification", "Last check"),
                      value: settings.last_checked_at === null ? t("En attente", "Pending") : (
                        <>
                          <time dateTime={new Date(settings.last_checked_at * 1000).toISOString()}>{dateTime(settings.last_checked_at)}</time>
                          {settings.dns_read === false && <span className="block text-kumo-subtle">{t("Lecture non confirmée", "Reading unconfirmed")}</span>}
                        </>
                      ),
                    },
                  ]} />
                  {change && (
                    <div className="flex min-w-0 flex-col gap-3 border-t border-kumo-hairline pt-4">
                      <h3 className="m-0 text-base font-medium text-kumo-default">{t("Changement confirmé", "Confirmed change")}</h3>
                      {can_configure && <p className="m-0 text-sm text-kumo-subtle">{t("Acceptez les nouvelles valeurs ou corrigez votre domaine.", "Accept the new values or correct your domain settings.")}</p>}
                      {Object.entries(change.before).map(([key, before]) => (
                        <div key={key} className="min-w-0">
                          <h4 className="mt-0 mb-1 text-sm font-medium wrap-anywhere text-kumo-default">{recordLabel(key)}</h4>
                          <DetailList rows={[
                            { label: t("Avant", "Before"), value: recordValues(before) },
                            { label: t("Après", "After"), value: recordValues(change.after[key] ?? []) },
                          ]} />
                        </div>
                      ))}
                      {can_configure && (
                        <div>
                          <Button variant="primary" loading={busy} onClick={() => void accept(change)}>
                            {t("Accepter comme référence", "Accept as reference")}
                          </Button>
                        </div>
                      )}
                    </div>
                  )}
                  {settings.reference ? (
                    <Expandable title={t("Référence enregistrée", "Saved reference")}>
                      <DetailList rows={Object.entries(settings.reference).map(([key, records]) => ({
                        label: <span className="wrap-anywhere">{recordLabel(key)}</span>,
                        value: recordValues(records),
                      }))} />
                    </Expandable>
                  ) : <p className="m-0 text-sm text-kumo-subtle">{t("La référence sera enregistrée après deux lectures concordantes.", "The reference will be saved after two matching reads.")}</p>}
                </>
              ) : <p className="m-0 text-sm text-kumo-subtle">{t("Le suivi des réglages DNS est désactivé.", "DNS settings tracking is off.")}</p>}
            </div>
            {editing && can_configure && (
              <DnsConfigForm config={settings?.config} path={path} close={() => setEditing(false)} reload={resource.reload} />
            )}
          </Card>
        );
      }}
    </Read>
  );
}

function DnsConfigForm({ config, path, close, reload }: { config: Config | undefined; path: string; close: () => void; reload: () => void }) {
  const [draft, setDraft] = useState<{ enabled?: boolean; selectors?: string; includeAddresses?: boolean }>({});
  const [selectorError, setSelectorError] = useState(false);
  const [busy, run] = useAction();
  const input = useRef<HTMLTextAreaElement>(null);
  const enabled = draft.enabled ?? true;
  const selectors = draft.selectors ?? config?.selectors.join("\n") ?? "";
  const includeAddresses = draft.includeAddresses ?? config?.include_addresses ?? false;
  const save = async () => {
    const saved = await run(
      () => put(path, { enabled, selectors: enabled ? selectors.split(/[\s,]+/).filter(Boolean) : [], include_addresses: enabled && includeAddresses }),
      t("Suivi DNS enregistré", "DNS tracking saved"),
      (error) => {
        if (error instanceof ApiError && error.fields.some(({ field }) => field === "selectors")) {
          setSelectorError(true);
          input.current?.focus();
        }
      },
    );
    if (saved) reload();
    return saved;
  };

  return (
    <FormDialog open close={close} title={t("Suivi des réglages DNS", "DNS settings tracking")} action={t("Enregistrer", "Save")} submit={save} busy={busy}>
      <p className="m-0 text-sm text-kumo-subtle">
        {t("Les réglages sont lus chaque jour auprès de Cloudflare. Un changement est confirmé auprès de Quad9 avant toute alerte.", "The settings are read from Cloudflare every day. A change is confirmed with Quad9 before any alert.")}
      </p>
      {config && <Switch
        label={t("Suivre les réglages DNS", "Track DNS settings")}
        checked={enabled}
        onCheckedChange={(on) => setDraft((old) => ({ ...old, enabled: on }))}
      />}
      {enabled && (
        <>
          <InputArea
            ref={input}
            label={t("Sélecteurs DKIM", "DKIM selectors")}
            description={t("Saisissez jusqu’à dix noms fournis par votre service de messagerie, séparés par des espaces ou des virgules.", "Enter up to ten names from your mail provider, separated by spaces or commas.")}
            rows={3}
            spellCheck={false}
            value={selectors}
            onChange={(event) => {
              const next = event.target.value;
              setDraft((old) => ({ ...old, selectors: next }));
              setSelectorError(false);
            }}
            {...fieldError(selectorError && t("Vérifiez le nombre et l’orthographe des sélecteurs.", "Check the number and spelling of the selectors."))}
          />
          <Checkbox
            label={t("Suivre les adresses du site (A et AAAA)", "Track website addresses (A and AAAA)")}
            checked={includeAddresses}
            onCheckedChange={(on) => setDraft((old) => ({ ...old, includeAddresses: on }))}
          />
        </>
      )}
      {config && <p className="m-0 text-sm text-kumo-subtle">
        {enabled
          ? t("Si vous modifiez les éléments suivis, une nouvelle référence sera enregistrée.", "If you change what is tracked, a new reference will be saved.")
          : t("Désactiver le suivi efface la référence et le changement en attente.", "Turning off tracking clears the reference and the pending change.")}
      </p>}
    </FormDialog>
  );
}
