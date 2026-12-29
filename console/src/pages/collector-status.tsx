/** What a collector shows about itself, as its `/collector` page: no account, no menu. */
import { Banner } from "@cloudflare/kumo";
import { WarningIcon } from "@phosphor-icons/react";
import { useResource } from "../data.ts";
import { number } from "../format.ts";
import { setLocale, t, type Locale } from "../i18n.ts";
import { Brand, Card, DetailList, Read, Signature } from "../ui.tsx";

export const COLLECTOR_PATH = "/api/v1/collector";

export interface CollectorReport {
  locale: Locale;
  server: string | null;
  /** Written by the server, in UTC. */
  last_contact: string | null;
  monitors: number;
  error: string | null;
}

export function CollectorStatus() {
  const report = useResource<CollectorReport>(COLLECTOR_PATH, 10_000);
  // The language chosen when the collector was set up, or else the browser's.
  if (report.data) setLocale(report.data.locale);
  return (
    <div className="flex min-h-full flex-col bg-kumo-canvas">
      <header className="flex h-[58px] shrink-0 items-center gap-2.5 px-4 text-kumo-default md:px-7">
        <Brand size={24} />
        <span className="font-heading text-[15px] font-semibold tracking-[-0.01em]">TWT Status</span>
      </header>
      <main className="mx-auto w-full max-w-[572px] flex-1 px-4 pt-4 pb-10">
        <Read resource={report} what={t("l’état du collecteur", "the collector status")} rows={3}>
          {(data) => (
            <>
              <h1 className="mt-0 mb-4 font-heading text-[28px] leading-9 font-semibold tracking-[-0.02em] text-kumo-default">{t("État du collecteur", "Collector status")}</h1>
              {data.error && <div role="alert" className="mb-4"><Banner variant="error" size="sm" icon={<WarningIcon size={16} weight="fill" />} description={data.error} /></div>}
              <Card title={t("Collecteur", "Collector")}>
                <DetailList
                  rows={[
                    { label: t("Serveur", "Server"), value: data.server ?? t("Inconnu", "Unknown") },
                    { label: t("Dernier contact", "Last contact"), value: data.last_contact ?? t("En attente d’un premier contact", "Waiting for first contact") },
                    { label: t("Moniteurs attribués", "Assigned monitors"), value: number(data.monitors) },
                  ]}
                />
              </Card>
            </>
          )}
        </Read>
      </main>
      <footer className="shrink-0 px-4 pb-4 text-center text-sm text-kumo-subtle"><Signature /></footer>
    </div>
  );
}
