/** The public announcements of one maintenance rule: what status pages say about its next occurrences. */
import { Button, Checkbox, Input, InputArea, LinkButton, Select, Switch } from "@cloudflare/kumo";
import { MegaphoneIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { ApiError, post, remove } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useList, useResource, type Resource } from "../data.ts";
import { fieldErrors } from "../errors.ts";
import { locale, t } from "../i18n.ts";
import { go, href, useRoute } from "../route.ts";
import { useCan } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, ConfirmDialog, Header, NotFound, Page, Read, Row, StatusBadge, fieldError, type Tone } from "../ui.tsx";

interface Composition {
  name: string;
  time_zone: string;
  announcement: number | null;
  pages: { id: number; title: string; slug: string }[];
  page_id: number | null;
  components: { id: number; name: string }[];
  occurrences: { key: string; starts_at: number; ends_at: number | null }[];
  occurrence: string;
  more: boolean;
  title: string;
  body_markdown: string;
  component_ids: number[];
  email_subscriptions: boolean;
  notify_subscribers: boolean;
  reminder_hours: number | null;
  preview: string | null;
  blocker: "edit_unavailable" | "no_occurrences" | "no_pages" | "no_components" | null;
  editable: boolean;
}

interface Announced {
  id: number;
  page_id: number;
  page_title: string;
  title: string;
  starts_at: number | null;
  ends_at: number | null;
  status: "scheduled" | "in_progress" | "completed" | "unavailable";
}

interface Review {
  preview: string;
  review: string;
  starts_at: number;
  ends_at: number | null;
}

const inZone = (seconds: number, zone: string, options: Intl.DateTimeFormatOptions) =>
  new Intl.DateTimeFormat(locale() === "fr" ? "fr-FR" : "en-GB", { timeZone: zone, ...options }).format(new Date(seconds * 1000));

/** A window in the time zone the maintenance schedule is written in. */
export function zonedWindow(starts: number, ends: number | null, zone: string): string {
  const full = (seconds: number) => inZone(seconds, zone, { dateStyle: "medium", timeStyle: "short" });
  if (ends === null) return t(`à partir du ${full(starts)}`, `from ${full(starts)}`);
  const sameDay = inZone(starts, zone, { dateStyle: "short" }) === inZone(ends, zone, { dateStyle: "short" });
  return `${full(starts)}${t(" à ", " to ")}${sameDay ? inZone(ends, zone, { timeStyle: "short" }) : full(ends)}`;
}

const standings = (): Record<Announced["status"], { label: string; tone: Tone }> => ({
  scheduled: { label: t("Programmée", "Scheduled"), tone: "neutral" },
  in_progress: { label: t("En cours", "In progress"), tone: "warning" },
  completed: { label: t("Terminée", "Completed"), tone: "success" },
  unavailable: { label: t("Indisponible", "Unavailable"), tone: "neutral" },
});

const blockers = (): Record<NonNullable<Composition["blocker"]>, string> => ({
  edit_unavailable: t("Cette occurrence n’est plus ouverte à la publication.", "This occurrence is no longer open to publication."),
  no_occurrences: t("Cette maintenance n’a aucune occurrence à venir.", "This maintenance has no future occurrence."),
  no_pages: t("Aucune page publiée n’a de composant couvert par cette maintenance.", "No published status page has a component covered by this maintenance."),
  no_components: t("Cette page n’a aucun composant publié couvert par cette maintenance.", "This page has no published component covered by this maintenance."),
});

/** The server only says which field it refused: the sentence comes from here. */
function refusals(error: unknown): Record<string, string> {
  const messages: Record<string, string> = {
    occurrence: t("Cette occurrence n’est plus disponible. Choisissez-en une autre.", "This occurrence is no longer available. Choose another one."),
    component_ids: t("Cochez au moins un composant.", "Check at least one component."),
    name: t("1 à 200 octets, sur une seule ligne.", "1 to 200 bytes, on a single line."),
    body_markdown: t("Écrivez un message de 16 Ko au maximum, avec du texte visible.", "Write a message of at most 16 KB, with visible text."),
    notify_subscribers: t("Activez les abonnements par e-mail pour cette page et choisissez une occurrence à venir.", "Enable email subscriptions for this page and choose an upcoming occurrence."),
    reminder_hours: t("Saisissez un nombre entier d’heures supérieur à zéro.", "Enter a whole number of hours greater than zero."),
    review: t("Prévisualisez cette annonce à nouveau avant de la publier.", "Preview this announcement again before publishing it."),
  };
  return Object.fromEntries(Object.entries(fieldErrors(error)).map(([field, message]) => [field, messages[field] ?? message]));
}

export function Announcements({ ruleId }: { ruleId: number }) {
  const announcement = useRoute().params.get("announcement");
  // Opening another announcement starts the composer again.
  return <Composer key={announcement ?? "new"} ruleId={ruleId} announcement={announcement} />;
}

function Composer({ ruleId, announcement }: { ruleId: number; announcement: string | null }) {
  const announce = useCan("manage_incidents");
  const [busy, run] = useAction();
  // Until one is chosen, the server picks the page and the occurrence.
  const [pageId, setPageId] = useState<string>();
  const [occurrence, setOccurrence] = useState<string>();
  const [after, setAfter] = useState<number>();
  // What was typed, over what the server proposes or has saved.
  const [title, setTitle] = useState<string>();
  const [body, setBody] = useState<string>();
  const [chosen, setChosen] = useState<number[]>();
  const [sendEmail, setSendEmail] = useState(false);
  const [reminder, setReminder] = useState<string | null>();
  const [reviewed, setReviewed] = useState<{ input: string; result: Review }>();
  const [errors, setErrors] = useState<Record<string, string>>({});

  const valid = Number.isInteger(ruleId);
  const base = `/api/v1/maintenances/${ruleId}/announcements`;
  const screen = `/maintenances/${ruleId}/announcements`;
  const query = new URLSearchParams();
  if (announcement !== null) query.set("announcement", announcement);
  if (pageId !== undefined) query.set("page_id", pageId);
  if (occurrence !== undefined) query.set("occurrence", occurrence);
  if (after !== undefined) query.set("after", String(after));
  const search = query.toString();
  const composition = useResource<Composition>(valid ? `${base}/composer${search && `?${search}`}` : null);
  const history = useList<Announced>(valid ? `${base}/history` : null);
  useCrumb(composition.data?.name);

  if (!valid || (composition.error instanceof ApiError && composition.error.status === 404))
    return <NotFound title={t("Cette annonce n’existe pas", "This announcement does not exist")} back="/maintenances" label={t("Voir les maintenances", "See maintenance")} />;

  const refused = (error: unknown) => setErrors(refusals(error));

  return (
    <Page>
      <Read resource={composition} what={t("l’annonce", "the announcement")} rows={4}>
        {(data) => {
          const values = {
            name: title ?? data.title,
            body_markdown: body ?? data.body_markdown,
            component_ids: (chosen ?? data.component_ids).filter((id) => data.components.some((component) => component.id === id)),
          };
          const notify = data.notify_subscribers || (data.email_subscriptions && sendEmail);
          const lead = reminder === undefined ? data.reminder_hours?.toString() ?? null : reminder;
          const hours = lead === null ? null : Number(lead);
          const validReminder = !notify || hours === null || (Number.isInteger(hours) && hours > 0 && hours <= 4_294_967_295);
          const draft = {
            announcement: data.announcement, page_id: data.page_id, occurrence: data.occurrence, ...values,
            ...(notify && { notify_subscribers: true, reminder_hours: hours }),
          };
          const signature = JSON.stringify(draft);
          // The review holds only for exactly what was reviewed; the saved text holds until retyped.
          const review = reviewed?.input === signature ? reviewed : undefined;
          const checked = review !== undefined;
          const shownText = review?.result.preview ?? (body === undefined ? data.preview : null);
          const selecting = announce && data.announcement === null && data.occurrences.length > 0 && data.pages.length > 0;
          const occurrenceLabel = data.occurrences.find((item) => item.key === data.occurrence);
          const previewWindow = review?.result ?? occurrenceLabel;
          const affected = data.components.filter((component) => values.component_ids.includes(component.id));

          const preview = async () => {
            setErrors({});
            setReviewed(undefined);
            await run(
              async () => {
                const result = await post<Review>(`${base}/preview`, draft);
                setReviewed({ input: signature, result });
              },
              undefined,
              refused,
            );
          };
          const publish = async () => {
            if (!review) return;
            setErrors({});
            const done = await run(
              () => post(`${base}/publish`, { draft, review: review.result.review }),
              data.announcement === null ? t("Annonce publiée", "Announcement published") : t("Annonce enregistrée", "Announcement saved"),
              (error) => {
                const fields = refusals(error);
                if (fields["review"] || fields["occurrence"]) {
                  setReviewed(undefined);
                  composition.reload();
                }
                setErrors(fields);
              },
            );
            if (!done) return;
            setReviewed(undefined);
            if (data.announcement === null) {
              setTitle(undefined);
              setBody(undefined);
              setChosen(undefined);
              setSendEmail(false);
              setReminder(undefined);
            }
            composition.reload();
            history.reload();
          };

          return (
            <>
              <Header
                title={data.announcement === null ? t("Annoncer la maintenance", "Announce maintenance") : t("Annonce de maintenance", "Maintenance announcement")}
                text={<>{data.name}{t(`. Horaires en ${data.time_zone}.`, `. Times in ${data.time_zone}.`)}</>}
                actions={
                  <>
                    <LinkButton href={href(`/maintenances/${ruleId}`)} variant="secondary">{t("Voir la maintenance", "See the maintenance")}</LinkButton>
                    {announce && data.announcement !== null && <LinkButton href={href(screen)} variant="secondary" icon={MegaphoneIcon}>{t("Nouvelle annonce", "New announcement")}</LinkButton>}
                  </>
                }
              />
              <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_392px]">
                <div className="flex min-w-0 flex-col gap-6">
                  {(announce || data.announcement !== null) && (
                    <Card title={t("Annonce", "Announcement")} bodyClassName="p-5">
                      <div className="flex flex-col gap-5">
                        {selecting ? (
                          <div className="flex flex-col gap-3">
                            <div className="grid items-start gap-5 sm:grid-cols-2">
                              <Select
                                label={t("Page de statut", "Status page")}
                                className="w-full"
                                value={String(data.page_id ?? "")}
                                onValueChange={(value) => { setPageId(String(value)); setChosen(undefined); setErrors({}); }}
                                items={Object.fromEntries(data.pages.map((page) => [String(page.id), page.title || page.slug]))}
                              />
                              <Select
                                label={t("Occurrence", "Occurrence")}
                                className="w-full"
                                value={data.occurrence}
                                onValueChange={(value) => { setOccurrence(String(value)); setErrors({}); }}
                                items={Object.fromEntries(data.occurrences.map((item) => [item.key, zonedWindow(item.starts_at, item.ends_at, data.time_zone)]))}
                                {...fieldError(errors["occurrence"])}
                              />
                            </div>
                            {(data.more || after !== undefined) && (
                              <div className="flex flex-wrap gap-2">
                                {after !== undefined && <Button size="sm" variant="ghost" onClick={() => { setAfter(undefined); setOccurrence(undefined); }}>{t("Premières occurrences", "First occurrences")}</Button>}
                                {data.more && <Button size="sm" variant="ghost" onClick={() => { setAfter(data.occurrences.at(-1)?.starts_at); setOccurrence(undefined); }}>{t("Occurrences suivantes", "Later occurrences")}</Button>}
                              </div>
                            )}
                          </div>
                        ) : (
                          occurrenceLabel && <p className="m-0 text-sm text-kumo-subtle">{zonedWindow(occurrenceLabel.starts_at, occurrenceLabel.ends_at, data.time_zone)}</p>
                        )}
                        {data.blocker && (
                          <p className="m-0 text-base text-pretty text-kumo-default">
                            {blockers()[data.blocker]}
                            {data.blocker === "no_pages" && <> <a className="text-kumo-link" href={href("/pages")}>{t("Voir les pages de statut", "See the status pages")}</a></>}
                          </p>
                        )}
                        {data.editable ? (
                          <>
                            <fieldset className="m-0 min-w-0 border-0 p-0">
                              <legend className="mb-2 p-0 text-base font-medium text-kumo-default">{t("Composants concernés", "Affected components")}</legend>
                              <ul className="m-0 list-none divide-y divide-kumo-hairline rounded-lg p-0 ring ring-kumo-line">
                                {data.components.map((component) => (
                                  <li key={component.id} className="flex min-h-13 items-center px-3.5 py-2">
                                    <Checkbox
                                      label={component.name || t(`Composant ${component.id}`, `Component ${component.id}`)}
                                      checked={values.component_ids.includes(component.id)}
                                      onCheckedChange={(value) => setChosen(value ? [...values.component_ids, component.id] : values.component_ids.filter((id) => id !== component.id))}
                                    />
                                  </li>
                                ))}
                              </ul>
                              {errors["component_ids"] && <p role="alert" className="mt-1.5 mb-0 text-sm text-kumo-danger">{errors["component_ids"]}</p>}
                            </fieldset>
                            <Input label={t("Titre public", "Public title")} value={values.name} onChange={(event) => setTitle(event.target.value)} {...fieldError(errors["name"])} />
                            <InputArea
                              label={t("Message", "Message")}
                              rows={5}
                              value={values.body_markdown}
                              onChange={(event) => setBody(event.target.value)}
                              {...(errors["body_markdown"] ? fieldError(errors["body_markdown"]) : { description: t("Markdown accepté, publié en texte simple.", "Markdown accepted, published as plain text.") })}
                            />
                            {(data.email_subscriptions || data.notify_subscribers) && (
                              <>
                                {data.notify_subscribers ? (
                                  <p className="m-0 text-sm text-kumo-subtle">{t("L’envoi de l’annonce aux abonnés est activé.", "The announcement is enabled for subscribers.")}</p>
                                ) : <Switch label={t("Envoyer l’annonce aux abonnés par e-mail", "Email the announcement to subscribers")} checked={notify} onCheckedChange={setSendEmail} />}
                                {errors["notify_subscribers"] && <p role="alert" className="m-0 text-sm">{errors["notify_subscribers"]}</p>}
                                {notify && (
                                  <>
                                    <Switch label={t("Envoyer un rappel avant la maintenance", "Send a reminder before maintenance")} checked={lead !== null} onCheckedChange={(checked) => setReminder(checked ? "24" : null)} />
                                    {lead !== null && (
                                      <Input type="number" min={1} step={1} label={t("Heures avant le début", "Hours before the start")} value={lead} onChange={(event) => setReminder(event.target.value)} {...fieldError(errors["reminder_hours"] ?? (!validReminder ? t("Saisissez un nombre entier d’heures supérieur à zéro.", "Enter a whole number of hours greater than zero.") : undefined))} />
                                    )}
                                  </>
                                )}
                              </>
                            )}
                            {(errors["review"] || errors["occurrence"]) && <p role="alert" className="m-0 text-sm text-kumo-danger">{errors["review"] ?? errors["occurrence"]}</p>}
                            <div className="flex flex-wrap justify-end gap-2 max-sm:[&>*]:flex-1 max-sm:[&>*]:justify-center">
                              <Button variant={checked ? "secondary" : "primary"} disabled={busy || !validReminder} onClick={() => void preview()}>{t("Prévisualiser", "Preview")}</Button>
                              <Button variant={checked ? "primary" : "secondary"} disabled={busy || !checked || !validReminder} onClick={() => void publish()}>
                                {data.announcement === null ? t("Publier l’annonce", "Publish the announcement") : t("Enregistrer", "Save")}
                              </Button>
                            </div>
                          </>
                        ) : (
                          data.announcement !== null && (
                            <div>
                              <p className="m-0 text-base font-medium break-words text-kumo-default">{data.title}</p>
                              {affected.length > 0 && <p className="m-0 mt-1 text-sm text-kumo-subtle">{affected.map((component) => component.name).join(", ")}</p>}
                            </div>
                          )
                        )}
                      </div>
                    </Card>
                  )}
                  <History resource={history} zone={data.time_zone} screen={screen} base={base} editing={data.announcement} />
                </div>
                {(announce || data.announcement !== null) && (
                  <div className="min-w-0 lg:sticky lg:top-6">
                    <Card title={t("Aperçu", "Preview")} bodyClassName="p-5">
                      <p className="m-0 text-base font-medium break-words text-kumo-default">{values.name.trim() || t("Titre de l’annonce", "Announcement title")}</p>
                      {previewWindow && <p className="m-0 mt-1 text-sm text-kumo-subtle">{zonedWindow(previewWindow.starts_at, previewWindow.ends_at, data.time_zone)}</p>}
                      <p className="m-0 mt-3 text-base break-words whitespace-pre-line text-kumo-default">{shownText ?? t("Prévisualisez l’annonce pour relire le texte public.", "Preview the announcement to read the public text.")}</p>
                      {affected.length > 0 && <p className="m-0 mt-3 text-sm text-kumo-subtle">{affected.map((component) => component.name).join(", ")}</p>}
                    </Card>
                  </div>
                )}
              </div>
            </>
          );
        }}
      </Read>
    </Page>
  );
}

function History({ resource, zone, screen, base, editing }: { resource: Resource<Announced[]>; zone: string; screen: string; base: string; editing: number | null }) {
  const announce = useCan("manage_incidents");
  const [, run] = useAction();
  const [removal, setRemoval] = useState<Announced | null>(null);
  const [removing, setRemoving] = useState(false);

  const withdraw = async (item: Announced) => {
    if (!(await run(() => remove(`${base}/${item.id}`), t("Annonce retirée", "Announcement withdrawn")))) return;
    if (item.id === editing) go(screen);
    else resource.reload();
  };

  return (
    <Card title={t("Annonces publiées", "Published announcements")} bodyClassName="p-0">
      <Read resource={resource} what={t("les annonces", "the announcements")} rows={2}>
        {(items) =>
          items.length === 0 ? (
            <p className="m-0 px-4 py-6 text-base text-kumo-subtle">{t("Aucune annonce pour cette maintenance.", "No announcement for this maintenance.")}</p>
          ) : (
            <>
              {items.map((item) => (
                <Row
                  key={item.id}
                  title={item.title}
                  to={`${screen}?announcement=${item.id}`}
                  text={[item.page_title, item.starts_at === null ? "" : zonedWindow(item.starts_at, item.ends_at, zone)].filter(Boolean).join(" · ")}
                >
                  <StatusBadge tone={standings()[item.status].tone}>{standings()[item.status].label}</StatusBadge>
                  {announce && <Button size="sm" variant="ghost" aria-label={t(`Retirer l’annonce « ${item.title} »`, `Withdraw the announcement “${item.title}”`)} onClick={() => { setRemoval(item); setRemoving(true); }}>{t("Retirer…", "Withdraw…")}</Button>}
                </Row>
              ))}
            </>
          )
        }
      </Read>
      {removal && (
        <ConfirmDialog
          open={removing}
          close={() => setRemoving(false)}
          danger
          title={t(`Retirer « ${removal.title} » ?`, `Withdraw “${removal.title}”?`)}
          action={t("Retirer l’annonce", "Withdraw the announcement")}
          text={t("Elle disparaît de la page publique. La maintenance reste prévue.", "It disappears from the public page. The maintenance stays scheduled.")}
          onConfirm={() => void withdraw(removal)}
        />
      )}
    </Card>
  );
}
