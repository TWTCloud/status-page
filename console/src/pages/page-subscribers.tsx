/** Visitors who asked to be told about the incidents of a page: the offer, and who took it. */
import { Banner, Button, Checkbox, Input, Switch } from "@cloudflare/kumo";
import { WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { getAll, post, put, remove } from "../api.ts";
import { useList, useResource } from "../data.ts";
import { count, date } from "../format.ts";
import { t } from "../i18n.ts";
import { href } from "../route.ts";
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
  sms: boolean;
  sms_available: boolean;
  sms_subscribers: number;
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

  const offer = async (channel: "email" | "browser" | "sms", checked: boolean) => {
    const message = channel === "sms"
      ? (checked ? t("Abonnements SMS activés", "SMS subscriptions enabled") : t("Abonnements SMS arrêtés", "SMS subscriptions stopped"))
      : (checked ? t("Abonnement proposé aux visiteurs", "Subscription offered to visitors") : t("Abonnement arrêté", "Subscription stopped"));
    if (await run(() => put(`${path}/subscriptions`, { [channel]: checked }), message)) settings.reload();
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
            {manage && (
              <div className="flex flex-col gap-4 border-t border-kumo-hairline p-5">
                <Switch
                  label={t("Activer les abonnements SMS gérés par votre organisation", "Enable SMS subscriptions managed by your organisation")}
                  checked={current.sms}
                  disabled={busy || (!current.sms && !current.sms_available)}
                  onCheckedChange={(checked) => void offer("sms", checked)}
                />
                {!current.sms_available && (
                  <p className="m-0 text-sm text-kumo-subtle">
                    {t("Configurez la passerelle SMS dans les réglages de notification.", "Set up the SMS gateway in notification settings.")}{" "}
                    <a className="text-kumo-link" href={href("/notifications")}>{t("Notifications", "Notifications")}</a>
                  </p>
                )}
                {(current.sms || current.sms_subscribers > 0) && <SmsContacts path={path} enabled={current.sms} reload={settings.reload} />}
              </div>
            )}
          </>
        )}
      </Read>
    </Card>
  );
}

interface SmsContact {
  id: number;
  phone_suffix: string;
  sms_purpose: "incidents" | "team";
  confirmed: boolean;
}

function SmsContacts({ path, enabled, reload }: { path: string; enabled: boolean; reload: () => void }) {
  const contacts = useList<SmsContact>(`${path}/subscribers?kind=sms`);
  const [busy, run] = useAction();
  const [number, setNumber] = useState("");
  const [team, setTeam] = useState(false);
  const [erasing, setErasing] = useState<SmsContact>();
  const invite = async (purpose: SmsContact["sms_purpose"] | "test") => {
    if (await run(() => post(`${path}/subscribers`, { number: number.trim(), purpose }),
      t("Confirmation SMS demandée", "SMS confirmation requested"))) {
      setNumber("");
      contacts.reload();
      reload();
    }
  };
  const erase = async (id: number) => {
    if (await run(() => remove(`${path}/subscribers/${id}`), t("Numéro supprimé", "Number deleted"))) {
      setErasing(undefined);
      contacts.reload();
      reload();
    }
  };
  const valid = /^\+[1-9][0-9]{3,14}$/.test(number.trim());
  return (
    <>
      {enabled && (
        <form className="flex flex-col gap-3" onSubmit={(event) => {
          event.preventDefault();
          if (valid && !busy) void invite(team ? "team" : "incidents");
        }}>
          <Input label={t("Numéro avec son indicatif international", "Number with international dialling code")}
            type="tel" value={number} maxLength={16} onChange={(event) => setNumber(event.target.value)} />
          <Checkbox label={t("Inviter aux alertes d’équipe", "Invite to team alerts")}
            checked={team} onCheckedChange={(checked) => setTeam(checked === true)} />
          <div className="flex flex-wrap gap-2">
            <Button type="submit" size="sm" disabled={busy || !valid}>{t("Inviter le numéro", "Invite number")}</Button>
            <Button type="button" size="sm" variant="secondary" disabled={busy || !valid} onClick={() => void invite("test")}>
              {t("Essayer par SMS", "Send an SMS test")}
            </Button>
          </div>
          <p className="m-0 text-sm text-kumo-subtle">
            {t("Saisissez votre propre numéro pour l’essai. Le SMS d’essai part après la confirmation du code reçu.", "Enter your own number for the test. The test SMS is sent after you confirm the code you receive.")}
          </p>
        </form>
      )}
      <Read resource={contacts} what={t("les numéros invités", "invited numbers")} rows={1}>
        {(items) => items.length > 0 && (
          <ul className="m-0 flex list-none flex-col gap-2 p-0">
            {items.map((contact) => (
              <li key={contact.id} className="flex flex-wrap items-center justify-between gap-2">
                <span>•••• {contact.phone_suffix} · {contact.confirmed ? t("Confirmé", "Confirmed") : t("En attente", "Pending")}
                  {contact.sms_purpose === "team" && ` · ${t("Équipe", "Team")} · ${t("Identifiant", "ID")} ${contact.id}`}
                </span>
                <Button type="button" size="sm" variant="ghost" disabled={busy}
                  aria-label={t(`Supprimer le numéro se terminant par ${contact.phone_suffix}`, `Delete number ending in ${contact.phone_suffix}`)}
                  onClick={() => setErasing(contact)}>{t("Supprimer", "Delete")}</Button>
              </li>
            ))}
          </ul>
        )}
      </Read>
      <ConfirmDialog open={erasing !== undefined} close={() => setErasing(undefined)} danger
        title={t("Supprimer ce numéro ?", "Delete this number?")}
        action={t("Supprimer", "Delete")}
        text={t("Ce numéro ne recevra plus de SMS pour cette invitation.", "This number will stop receiving SMS for this invitation.")}
        onConfirm={() => erasing && void erase(erasing.id)} />
    </>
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
