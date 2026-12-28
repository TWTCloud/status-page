/** Visitors who asked to be told about the incidents of a page: the offer, and who took it. */
import { Banner, Button, Switch } from "@cloudflare/kumo";
import { WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { getAll, put, remove } from "../api.ts";
import { useList, useResource } from "../data.ts";
import { count, date } from "../format.ts";
import { t } from "../i18n.ts";
import { useCan } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ConfirmDialog, DetailList, Expandable, Read } from "../ui.tsx";
import { subscribersCsv, type Subscriber } from "./subscribers-csv.ts";

export interface Subscriptions {
  email: boolean;
  /** Whether the instance can send email. */
  email_available: boolean;
  email_subscribers: number;
  browser: boolean;
  browser_subscribers: number;
  email_limit_reached: boolean;
  /** No visitor can subscribe before tomorrow. */
  confirmation_limit_reached: boolean;
  /** Some messages wait for another attempt. */
  email_delayed: boolean;
}

interface Component {
  id: number;
  name: string;
}

export function PageSubscribers({ pageId }: { pageId: number }) {
  const path = `/api/v1/pages/${pageId}`;
  const manage = useCan("manage_pages");
  const settings = useResource<Subscriptions>(`${path}/subscriptions`);
  const [busy, run] = useAction();

  const offer = async (channel: "email" | "browser", checked: boolean) => {
    if (await run(() => put(`${path}/subscriptions`, { [channel]: checked }), checked ? t("Abonnement proposé aux visiteurs", "Subscription offered to visitors") : t("Abonnement arrêté", "Subscription stopped"))) settings.reload();
  };

  return (
    <Card
      title={t("Abonnements des visiteurs", "Visitor subscriptions")}
      text={t("Vos visiteurs peuvent recevoir un message au début et à la fin de chaque incident.", "Your visitors can receive a message when each incident starts and ends.")}
      bodyClassName="p-0"
      className="max-w-[760px]"
    >
      <Read resource={settings} what={t("les abonnements", "the subscriptions")} rows={1}>
        {(current) => (
          <>
            <div className="flex flex-col gap-4 p-5">
              {manage ? (
                <Switch
                  label={t("Proposer les abonnements par e-mail", "Offer email subscriptions")}
                  checked={current.email}
                  disabled={busy || (!current.email && !current.email_available)}
                  onCheckedChange={(checked) => void offer("email", checked)}
                />
              ) : (
                <DetailList
                  rows={[
                    { label: t("Abonnement par e-mail", "Email subscription"), value: current.email ? t("Proposé", "Offered") : t("Non proposé", "Not offered") },
                    { label: t("Abonnés par e-mail", "Email subscribers"), value: current.email_subscribers },
                    { label: t("Notifications du navigateur", "Browser notifications"), value: current.browser ? t("Proposées", "Offered") : t("Non proposées", "Not offered") },
                    { label: t("Navigateurs abonnés", "Subscribed browsers"), value: current.browser_subscribers },
                  ]}
                />
              )}
              {!current.email_available && <p className="m-0 text-sm text-kumo-subtle">{t("Ce serveur n’envoie pas encore d’e-mails. Son administrateur doit d’abord régler l’envoi.", "This server does not send email yet. Its administrator must set up sending first.")}</p>}
              {!current.email && current.email_subscribers > 0 && <p className="m-0 text-sm text-kumo-subtle">{t("Les adresses sont conservées, mais plus aucun message ne part.", "The addresses are kept, but no message is sent any more.")}</p>}
              {current.email && current.email_limit_reached && (
                <Banner
                  variant="alert"
                  size="sm"
                  icon={<WarningIcon size={16} weight="fill" />}
                  description={t("La limite d’e-mails du jour est atteinte. Vos alertes d’équipe ne sont pas concernées.", "The email limit of the day is reached. The alerts of your team are not affected.")}
                />
              )}
              {current.email && current.confirmation_limit_reached && (
                <Banner
                  variant="alert"
                  size="sm"
                  icon={<WarningIcon size={16} weight="fill" />}
                  description={t("La limite de confirmations du jour est atteinte. Vos visiteurs pourront de nouveau s’abonner demain.", "The confirmation limit of the day is reached. Your visitors can subscribe again tomorrow.")}
                />
              )}
              {current.email && current.email_delayed && (
                <Banner
                  variant="alert"
                  size="sm"
                  icon={<WarningIcon size={16} weight="fill" />}
                  description={t("Des messages attendent : le serveur d’e-mails ne les a pas encore acceptés. L’envoi reprend tout seul.", "Some messages are waiting: the mail server has not accepted them yet. Sending resumes by itself.")}
                />
              )}
            </div>
            {manage && (
              <div className="flex flex-col gap-4 border-t border-kumo-hairline p-5">
                <Switch
                  label={t("Proposer les notifications du navigateur", "Offer browser notifications")}
                  checked={current.browser}
                  disabled={busy}
                  onCheckedChange={(checked) => void offer("browser", checked)}
                />
                <p className="m-0 text-sm text-kumo-subtle">
                  {count(current.browser_subscribers, t("navigateur abonné", "subscribed browser"), t("navigateurs abonnés", "subscribed browsers"))}
                </p>
              </div>
            )}
            {manage && current.email_subscribers > 0 && (
              <div className="border-t border-kumo-hairline p-5">
                <Expandable title={count(current.email_subscribers, t("abonné", "subscriber"), t("abonnés", "subscribers"))}>
                  <Subscribers path={path} reload={settings.reload} />
                </Expandable>
              </div>
            )}
          </>
        )}
      </Read>
    </Card>
  );
}

function Subscribers({ path, reload }: { path: string; reload: () => void }) {
  const [busy, run] = useAction();
  const subscribers = useList<Subscriber>(`${path}/subscribers`);
  const components = useList<Component>(`${path}/components`);
  const [erasing, setErasing] = useState<Subscriber>();
  const names = new Map((components.data ?? []).map((component) => [component.id, component.name]));

  const save = () =>
    run(async () => {
      // The list on screen may be older than the file someone keeps.
      const csv = subscribersCsv(await getAll<Subscriber>(`${path}/subscribers`), names);
      const link = document.createElement("a");
      link.href = URL.createObjectURL(new Blob([csv], { type: "text/csv;charset=utf-8" }));
      link.download = "subscribers.csv";
      link.click();
      URL.revokeObjectURL(link.href);
    });
  const erase = async (subscriber: Subscriber) => {
    if (await run(() => remove(`${path}/subscribers/${subscriber.id}`), t("Abonné supprimé", "Subscriber deleted"))) {
      subscribers.reload();
      reload();
    }
  };
  const choice = ({ component_ids: ids, every_update }: Subscriber) =>
    [
      ids === null ? t("Toute la page", "Whole page") : ids.map((id) => names.get(id) ?? t(`Composant ${id}`, `Component ${id}`)).join(", ") || t("Aucun service restant", "No service left"),
      ...(every_update ? [t("chaque message", "every message")] : []),
    ].join(" · ");

  return (
    <Read resource={subscribers} what={t("les abonnés", "the subscribers")} rows={2}>
      {(items) => (
        <div className="flex flex-col gap-4">
          <ul className="m-0 flex list-none flex-col gap-3 p-0">
            {items.map((subscriber) => (
              <li key={subscriber.id} className="flex flex-wrap items-center gap-3">
                <span className="min-w-0 flex-1 basis-52">
                  <span className="donnee block break-all">{subscriber.email}</span>
                  <span className="block text-sm break-words text-kumo-subtle">{choice(subscriber)} · {date(subscriber.created_at)}</span>
                </span>
                <Button size="sm" variant="ghost" disabled={busy} aria-label={t(`Supprimer ${subscriber.email}`, `Delete ${subscriber.email}`)} onClick={() => setErasing(subscriber)}>{t("Supprimer", "Delete")}</Button>
              </li>
            ))}
          </ul>
          <div><Button size="sm" variant="secondary" disabled={busy} onClick={() => void save()}>{t("Exporter en CSV", "Export as CSV")}</Button></div>
          <ConfirmDialog
            open={erasing !== undefined}
            close={() => setErasing(undefined)}
            danger
            title={t("Supprimer cet abonné ?", "Delete this subscriber?")}
            action={t("Supprimer", "Delete")}
            onConfirm={() => erasing && void erase(erasing)}
            text={t(`${erasing?.email ?? ""} ne recevra plus de message et son adresse sera effacée.`, `${erasing?.email ?? ""} will receive no more messages and the address will be erased.`)}
          />
        </div>
      )}
    </Read>
  );
}
