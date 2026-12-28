/** The monitor form: choosing a type, then adding, editing or duplicating a monitor. */
import { Button, Checkbox, Input, InputArea, LinkButton, Select, Switch, cn } from "@cloudflare/kumo";
import {
  BracketsCurlyIcon, BroadcastIcon, BrowserIcon, CalendarIcon, CaretRightIcon, CubeIcon, DatabaseIcon, EnvelopeSimpleIcon, FolderIcon, GameControllerIcon, GlobeHemisphereWestIcon, GlobeSimpleIcon, HardDrivesIcon, KeyIcon, NetworkIcon, PhoneIcon,
  PlugIcon, PlugsConnectedIcon, QueueIcon, TextAaIcon, TreeStructureIcon, WaveformIcon, type Icon,
} from "@phosphor-icons/react";
import { useState, type FormEvent } from "react";
import { ApiError, get, getAll, post, put } from "../api.ts";
import { useCrumb } from "../crumbs.ts";
import { useCombined, useResource, type Resource } from "../data.ts";
import { t } from "../i18n.ts";
import { go, href, useRoute } from "../route.ts";
import { useCan } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, Expandable, Header, IconFrame, NoAccess, NotFound, Page, Read, SecretField, fieldError } from "../ui.tsx";
import {
  addressName, changeType, clearSecret, copyDraft, copyOf, editDraft, hasSecrets, isDirty, locationBlock, locationReason, needsSecrets, newDraft, restoreSecret, savedHeaders,
  secretState, serverErrors, serverMessage, setText, text, toggleHeader, toRequest, validate, visible, type Draft, type Json, type Refusal, type Unavailable,
} from "./monitor-spec.ts";
import { commonFields, isTypeId, LOCAL_TYPES, monitorType, TYPE_IDS, type Field, type TypeId } from "./monitor-types.ts";

interface MonitorItem {
  id: number;
  name: string;
  parent: number | null;
  kind: string;
}

interface Channel {
  id: number;
  name: string;
  default: boolean;
  enabled: boolean;
}

/** `GET /api/v1/collectors`. A shared collector has no name for an organisation, only a region. */
interface Location {
  id: number;
  kind: "local" | "shared" | "private";
  name?: string;
  region?: string | null;
  state?: string;
  unavailable: Unavailable;
}

interface Lists {
  monitors: MonitorItem[];
  channels: Channel[];
  locations: Location[];
}

/** `GET /api/v1/monitors/{id}`. */
type Saved = Json & { name: string; location_id: number; kind: { type: string } };

const ICONS: Record<TypeId, Icon> = {
  http: BrowserIcon, keyword: TextAaIcon, "json-query": BracketsCurlyIcon, dns: GlobeSimpleIcon, domain: CalendarIcon, port: PlugIcon, ping: WaveformIcon,
  "websocket-upgrade": PlugsConnectedIcon, push: BroadcastIcon, group: FolderIcon, postgres: DatabaseIcon, mysql: DatabaseIcon, sqlserver: DatabaseIcon,
  mongodb: DatabaseIcon, redis: DatabaseIcon, smtp: EnvelopeSimpleIcon, "grpc-keyword": TreeStructureIcon, mqtt: QueueIcon, rabbitmq: QueueIcon,
  "kafka-producer": QueueIcon, snmp: HardDrivesIcon, radius: KeyIcon, "sip-options": PhoneIcon, docker: CubeIcon, "game-server": GameControllerIcon, "tailscale-ping": NetworkIcon, globalping: GlobeHemisphereWestIcon,
};

const NOTHING: Refusal = { fields: {}, other: [] };

const frequencies = (): Record<string, string> => ({
  "30": t("Toutes les 30 secondes", "Every 30 seconds"),
  "60": t("Toutes les minutes", "Every minute"),
  "300": t("Toutes les 5 minutes", "Every 5 minutes"),
  "900": t("Tous les quarts d’heure", "Every 15 minutes"),
  "3600": t("Toutes les heures", "Every hour"),
  "86400": t("Tous les jours", "Every day"),
});

const commonField = (key: string): Field => commonFields().find((field) => field.key === key) as Field;

const localId = (lists: Lists): number => lists.locations.find((location) => location.kind === "local")?.id ?? 0;

const defaultChannels = (lists: Lists): number[] => lists.channels.filter((channel) => channel.default).map((channel) => channel.id).sort((a, b) => a - b);

const useLists = (): Resource<Lists> =>
  useCombined<Lists>("monitor-form", async () => {
    const [monitors, channels, collectors] = await Promise.all([
      getAll<MonitorItem>("/api/v1/monitors"),
      getAll<Channel>("/api/v1/notifications"),
      get<{ locations: Location[] }>("/api/v1/collectors"),
    ]);
    return { monitors, channels, locations: collectors.locations };
  });

const formSettings = () => t("les réglages du formulaire", "the form’s settings");

export function MonitorForm({ id, clone }: { id?: number; clone?: boolean }) {
  const allowed = useCan("manage_monitors");
  if (!allowed) {
    const title = id === undefined
      ? t("Vous ne pouvez pas ajouter de moniteur", "You cannot add a monitor")
      : clone ? t("Vous ne pouvez pas dupliquer de moniteur", "You cannot duplicate a monitor") : t("Vous ne pouvez pas modifier de moniteur", "You cannot edit a monitor");
    return <NoAccess title={title} />;
  }
  if (id === undefined) return <NewMonitor />;
  return clone ? <CloneMonitor id={id} /> : <EditMonitor id={id} />;
}

/* ------------------------------------------------------------------ Choosing a type */

const newPath = (type: TypeId | null, location: number | undefined): string => {
  const params = new URLSearchParams({ ...(type ? { type } : {}), ...(location ? { location_id: String(location) } : {}) }).toString();
  return params ? `/monitors/new?${params}` : "/monitors/new";
};

function NewMonitor() {
  const { params } = useRoute();
  const type = params.get("type");
  const location = Number(params.get("location_id")) || undefined;
  if (isTypeId(type)) return <AddMonitor key={type} type={type} location={location} />;

  const common = TYPE_IDS.filter((candidate) => monitorType(candidate).common);
  const others = TYPE_IDS.filter((candidate) => !monitorType(candidate).common);
  return (
    <Page narrow>
      <Header title={t("Que voulez-vous surveiller ?", "What do you want to watch?")} text={t("Pour un site web, prenez le premier. Le certificat est suivi en même temps.", "For a website, take the first one. The certificate is followed too.")} />
      <div className="flex flex-col gap-6">
        <TypeList types={common} location={location} />
        <Expandable title={t("Bases de données et autres services", "Databases and other services")} summary={t(`${others.length} types`, `${others.length} types`)}>
          <TypeList types={others} location={location} />
        </Expandable>
      </div>
    </Page>
  );
}

function TypeList({ types, location }: { types: TypeId[]; location: number | undefined }) {
  return (
    <ul className="m-0 grid list-none gap-2.5 p-0 sm:grid-cols-2">
      {types.map((id) => {
        const type = monitorType(id);
        const TypeIcon = ICONS[id];
        return (
          <li key={id}>
            <a href={href(newPath(id, location))} className="group flex h-full items-center gap-3.5 rounded-xl bg-kumo-base px-3.5 py-3 no-underline ring ring-kumo-line transition-colors hover:bg-kumo-tint focus-visible:ring-2 focus-visible:ring-kumo-brand focus-visible:outline-none">
              <IconFrame><TypeIcon size={18} /></IconFrame>
              <span className="min-w-0 flex-1">
                <span className="block text-base font-medium text-kumo-default">{type.name}</span>
                <span className="mt-0.5 block text-sm text-pretty text-kumo-subtle">{type.text}</span>
              </span>
              <CaretRightIcon size={14} className="shrink-0 text-kumo-subtle transition-transform group-hover:translate-x-0.5" />
            </a>
          </li>
        );
      })}
    </ul>
  );
}

/* ------------------------------------------------------- Adding, editing, copying */

function AddMonitor({ type, location }: { type: TypeId; location: number | undefined }) {
  const lists = useLists();
  return (
    <Page>
      <Header
        title={t("Ajouter un moniteur", "Add a monitor")}
        text={<>{monitorType(type).name}. <a className="text-kumo-link" href={href(newPath(null, location))}>{t("Changer de type", "Change type")}</a></>}
      />
      <Read resource={lists} what={formSettings()}>
        {(data) => (
          <Editor
            lists={data}
            back={newPath(null, location)}
            initial={() => newDraft(type, {
              local: localId(data),
              location: data.locations.some((candidate) => candidate.id === location) ? location : undefined,
              notifications: defaultChannels(data),
            })}
          />
        )}
      </Read>
    </Page>
  );
}

const isMissing = (error: unknown): boolean => error instanceof ApiError && error.status === 404;

const Missing = () => <NotFound title={t("Ce moniteur n’existe pas", "This monitor does not exist")} back="/monitors" label={t("Revenir aux moniteurs", "Back to monitors")} />;

const Unsupported = () => (
  <p role="alert" className="m-0 text-base text-kumo-danger">{t("Cette console ne connaît pas ce type de moniteur.", "This console does not know this monitor type.")}</p>
);

function EditMonitor({ id }: { id: number }) {
  const monitor = useResource<Saved>(`/api/v1/monitors/${id}`);
  const lists = useLists();
  useCrumb(monitor.data?.name);
  if (isMissing(monitor.error)) return <Missing />;
  return (
    <Page>
      <Read resource={monitor} what={t("le moniteur", "the monitor")}>
        {(saved) => (
          <>
            <Header title={saved.name} text={t("Réglages du moniteur", "Monitor settings")} />
            <Read resource={lists} what={formSettings()}>
              {(data) => isTypeId(saved.kind.type)
                ? <Editor id={id} saved={saved} lists={data} back={`/monitors/${id}`} initial={() => editDraft(saved) as Draft} />
                : <Unsupported />}
            </Read>
          </>
        )}
      </Read>
    </Page>
  );
}

function CloneMonitor({ id }: { id: number }) {
  const monitor = useResource<Saved>(`/api/v1/monitors/${id}`);
  const [refused, setRefused] = useState(false);
  useCrumb(monitor.data?.name);
  if (isMissing(monitor.error)) return <Missing />;
  return (
    <Page>
      <Read resource={monitor} what={t("le moniteur", "the monitor")}>
        {(saved) => {
          if (!isTypeId(saved.kind.type)) return <Unsupported />;
          return refused || needsSecrets(saved)
            ? <CopyByHand id={id} saved={saved} />
            : <CopyByName id={id} saved={saved} onRefused={() => setRefused(true)} />;
        }}
      </Read>
    </Page>
  );
}

const copyTitle = (saved: Saved) => t(`Dupliquer ${saved.name}`, `Duplicate ${saved.name}`);

/** The server makes the copy: paused, without any credential. */
function CopyByName({ id, saved, onRefused }: { id: number; saved: Saved; onRefused: () => void }) {
  const [name, setName] = useState(() => String(copyOf(saved)["name"]));
  const [error, setError] = useState<string>();
  const [busy, run] = useAction();
  const secrets = hasSecrets(saved);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!name.trim()) return setError(t("Donnez un nom à ce moniteur.", "Give this monitor a name."));
    void run(
      async () => {
        const copy = await post<{ id: number }>(`/api/v1/monitors/${id}/clone`, { name: name.trim() });
        go(secrets ? `/monitors/${copy.id}/edit` : `/monitors/${copy.id}`);
      },
      t("Moniteur dupliqué, en pause", "Monitor duplicated, paused"),
      (failure) => {
        if (!(failure instanceof ApiError)) return;
        const named = failure.fields.find((field) => field.field === "name");
        if (named) setError(serverMessage("name", named.code));
        else if (failure.fields.length > 0) onRefused();
      },
    );
  };

  return (
    <>
      <Header
        title={copyTitle(saved)}
        text={secrets
          ? t("La copie est créée en pause. Les identifiants et secrets ne sont pas recopiés : vous les saisirez ensuite.", "The copy is created paused. Credentials and secrets are not copied: you will type them next.")
          : t("La copie est créée en pause, avec les mêmes réglages.", "The copy is created paused, with the same settings.")}
      />
      <form noValidate onSubmit={submit} className="flex max-w-[560px] flex-col gap-4">
        <Card title={t("La copie", "The copy")} bodyClassName="p-5">
          <Input label={t("Nom de la copie", "Name of the copy")} value={name} onChange={(event) => { setName(event.target.value); setError(undefined); }} {...fieldError(error)} />
        </Card>
        <div className="flex flex-wrap gap-2">
          <LinkButton href={href(`/monitors/${id}`)} variant="secondary">{t("Annuler", "Cancel")}</LinkButton>
          <Button type="submit" variant="primary" loading={busy}>{t("Dupliquer", "Duplicate")}</Button>
        </div>
      </form>
    </>
  );
}

/** For the types the server cannot copy without credentials: the form, filled in, creates a paused monitor. */
function CopyByHand({ id, saved }: { id: number; saved: Saved }) {
  const lists = useLists();
  return (
    <>
      <Header
        title={copyTitle(saved)}
        text={t("Les identifiants et secrets ne sont pas recopiés, et ce moniteur en demande : saisissez-les. La copie est créée en pause.", "Credentials and secrets are not copied, and this monitor needs them: type them. The copy is created paused.")}
      />
      <Read resource={lists} what={formSettings()}>
        {(data) => <Editor saved={saved} lists={data} back={`/monitors/${id}`} initial={() => copyDraft(saved) as Draft} />}
      </Read>
    </>
  );
}

/* --------------------------------------------------------------------- The form */

interface EditorProps {
  lists: Lists;
  initial: () => Draft;
  back: string;
  /** Present for a change, absent for a creation. */
  id?: number | undefined;
  /** The monitor being changed or copied. */
  saved?: Saved | undefined;
}

type Edit = (next: (draft: Draft) => Draft) => void;

function Editor({ lists, initial, back, id, saved }: EditorProps) {
  const [draft, setDraft] = useState(initial);
  const [tried, setTried] = useState(false);
  const [refused, setRefused] = useState<Refusal>(NOTHING);
  const [forced, setForced] = useState<Record<string, number>>({});
  // Held as a choice: deriving it from the value would close the input while it is being typed.
  const [customInterval, setCustomInterval] = useState(() => !(text(draft, "interval") in frequencies()));
  const [busy, run] = useAction();

  const type = monitorType(draft.type);
  const group = draft.type === "group";
  const push = draft.type === "push";
  const domain = draft.type === "domain";
  const local = LOCAL_TYPES.includes(draft.type);
  const confirmation = "confirm_registered_domain";
  const confirmed = text(draft, confirmation) === "true";

  const selected = text(draft, "location_id");
  const location = lists.locations.find((candidate) => String(candidate.id) === selected);
  const blocked = location ? locationBlock(draft, location.unavailable) : null;

  const errors: Record<string, string> = { ...(tried ? validate(draft) : {}), ...refused.fields, ...(blocked ? { location_id: locationReason(blocked) } : {}) };
  if (confirmed) delete errors[confirmation];

  /** An edit also withdraws what the server said about the value it replaces. */
  const editField = (key: string): Edit => (next) => {
    setDraft(next);
    if (key !== confirmation)
      setRefused((old) => ({ ...old, fields: Object.fromEntries(Object.entries(old.fields).filter(([name]) => name !== key && !(domain && key === "host" && name === confirmation))) }));
  };
  const write = (key: string, value: string) => editField(key)((current) => setText(current, key, value));

  const control = (field: Field) => <FieldControl key={field.key} field={field} draft={draft} edit={editField(field.key)} error={errors[field.key]} />;
  const controls = (fields: Field[]) => fields.filter((field) => visible(draft, field)).map(control);

  const sections = [
    { id: "timing", keys: ["timeout", "max_retries", "retry_interval", "resend_interval", "upside_down"] },
    ...type.advanced.map((section) => ({ id: section.id, keys: section.fields.map((field) => field.key) })),
    { id: "sorting", keys: ["parent", "tags", "description", "active"] },
  ];

  /** Opens the folded sections that hold an error, then goes to the first one. */
  const reveal = (found: Record<string, string>, form: HTMLFormElement) => {
    setForced((old) => {
      const next = { ...old };
      for (const section of sections) if (section.keys.some((key) => found[key])) next[section.id] = (old[section.id] ?? 0) + 1;
      return next;
    });
    window.setTimeout(() => form.querySelector<HTMLElement>("[data-invalid] input, [data-invalid] textarea, [data-invalid] button")?.focus(), 0);
  };

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) return;
    const form = event.currentTarget;
    setTried(true);
    setRefused(NOTHING);
    // The server has the last word on the location: its collector may have changed since the form was opened.
    const found = validate(draft);
    if (Object.keys(found).length > 0) return reveal(found, form);
    const body = toRequest(draft);
    void run(
      async () => {
        if (id === undefined) {
          const created = await post<{ id: number }>("/api/v1/monitors", body);
          go(`/monitors/${created.id}`);
        } else {
          await put(`/api/v1/monitors/${id}`, body);
          go(`/monitors/${id}`);
        }
      },
      id !== undefined ? t("Réglages enregistrés", "Settings saved") : group ? t("Groupe créé", "Group created") : t("Moniteur ajouté", "Monitor added"),
      (error) => {
        if (!(error instanceof ApiError)) return;
        const refusal = serverErrors(draft, body, error.fields);
        setRefused(refusal);
        reveal(refusal.fields, form);
      },
    );
  };

  // A section opens by being drawn again: the number of times it was forced is part of its key.
  const drawing = (key: string) => `${key}:${forced[key] ?? 0}`;
  const grid = "grid items-start gap-5 pb-3 sm:grid-cols-2";

  const name = addressName(draft);
  const nameField: Field = {
    ...commonField("name"),
    example: name || (push ? t("Sauvegarde de nuit", "Nightly backup") : t("Site public", "Public website")),
    ...(push || group ? {} : { help: t("Laissez vide pour prendre l’adresse.", "Leave empty to use the address.") }),
    wide: true,
  };

  const interval = text(draft, "interval");
  const presets = frequencies();

  const locationName = (candidate: Location): string => {
    if (candidate.kind === "local") return t("Collecteur local", "Local collector");
    const base = candidate.name ?? candidate.region ?? `#${candidate.id}`;
    return candidate.kind === "shared" ? t(`${base} (partagé)`, `${base} (shared)`) : base;
  };
  // A collector that never answered is offered only when it was chosen already.
  const offered = lists.locations.filter((candidate) => String(candidate.id) === selected || candidate.state !== "waiting");
  // The chosen one stays in the list: its own reason is the error of the field.
  const unavailable = offered.flatMap((candidate) => {
    const reason = String(candidate.id) === selected ? null : locationBlock(draft, candidate.unavailable);
    return reason ? [{ id: candidate.id, name: locationName(candidate), reason: locationReason(reason) }] : [];
  });
  const locationItems = {
    ...(location ? {} : { [selected]: `#${selected}` }),
    ...Object.fromEntries(offered.map((candidate) => [String(candidate.id), { label: locationName(candidate), disabled: unavailable.some(({ id }) => id === candidate.id) }])),
  };

  const place = (
    <div className="flex min-w-0 flex-col gap-2" data-invalid={errors["location_id"] ? "" : undefined}>
      <Select
        label={t("Vérifier depuis", "Check from")}
        className="w-full"
        value={selected}
        onValueChange={(value) => write("location_id", String(value))}
        items={locationItems}
        description={local ? t("Toujours le serveur pour ce type.", "Always the server for this type.") : t("Pour un réseau privé, prenez le collecteur installé sur place.", "For a private network, take the collector installed there.")}
        {...(errors["location_id"] ? { error: errors["location_id"] } : {})}
      />
      {unavailable.length > 0 && (
        <ul className="m-0 flex list-none flex-col gap-1 p-0 text-sm text-pretty text-kumo-subtle">
          {unavailable.map(({ id, name, reason }) => <li key={id}>{t(`${name} : ${reason}`, `${name}: ${reason}`)}</li>)}
        </ul>
      )}
    </div>
  );

  const locked = draft.creating ? defaultChannels(lists) : [];
  const listed = (key: string): string[] => text(draft, key).split(",").filter(Boolean);
  const writeIds = (key: string, values: string[]) => write(key, [...values].map(Number).sort((a, b) => a - b).join(","));
  const told = [...new Set([...listed("notifications"), ...locked.map(String)])];
  const toldNames = lists.channels.filter((channel) => told.includes(String(channel.id))).map((channel) => channel.name);

  const channelLabel = domain ? t("Canaux d’alerte", "Alert channels") : t("Prévenir en cas de panne", "Warn on failure");
  const channels = lists.channels.length === 0 ? (
    <div>
      <p className="m-0 text-base font-medium text-kumo-default">{channelLabel}</p>
      <p className="m-0 mt-1 text-sm text-pretty text-kumo-subtle">
        {t("Aucun canal de notification pour le moment. Vous pourrez en associer un plus tard, dans ", "No notification channel yet. You can add one later, in ")}
        <a className="text-kumo-link" href={href("/notifications")}>Notifications</a>.
      </p>
    </div>
  ) : (
    <div data-invalid={errors["notifications"] ? "" : undefined}>
      <Checkbox.Group
        legend={channelLabel}
        value={told}
        allValues={lists.channels.map((channel) => String(channel.id))}
        onValueChange={(values) => writeIds("notifications", values)}
        {...(locked.length > 0 ? { description: t("Les canaux par défaut sont ajoutés à chaque nouveau moniteur.", "Default channels are added to every new monitor.") } : {})}
        {...(errors["notifications"] ? { error: errors["notifications"] } : {})}
      >
        {lists.channels.map((channel) => (
          <Checkbox.Item
            key={channel.id}
            value={String(channel.id)}
            label={channel.enabled ? channel.name : t(`${channel.name} (désactivé)`, `${channel.name} (turned off)`)}
            disabled={locked.includes(channel.id)}
          />
        ))}
      </Checkbox.Group>
    </div>
  );

  const members = lists.monitors.filter((monitor) => monitor.id !== id && monitor.kind !== "domain");
  const groups = members.filter((monitor) => monitor.kind === "group");
  const parent = text(draft, "parent");
  const parentItems = {
    none: t("Aucun", "None"),
    ...(parent && !groups.some((candidate) => String(candidate.id) === parent) ? { [parent]: `#${parent}` } : {}),
    ...Object.fromEntries(groups.map((candidate) => [String(candidate.id), candidate.name])),
  };

  const frequency = presets[interval]?.toLowerCase() ?? t(`toutes les ${interval} secondes`, `every ${interval} seconds`);
  const retries = Number(text(draft, "max_retries"));
  const collector = location ? locationName(location) : t("Le collecteur", "The collector");
  const address = name ? <span className="donnee break-all whitespace-normal!">{name}</span> : t("cette adresse", "this address");

  return (
    <form noValidate onSubmit={submit} className="flex flex-col gap-4">
      {refused.other.length > 0 && (
        <ul role="alert" className="m-0 flex list-none flex-col gap-1 p-0 text-base text-kumo-danger">
          {refused.other.map((message) => <li key={message}>{message}</li>)}
        </ul>
      )}
      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_300px]">
        <div className="flex min-w-0 flex-col gap-6">
          <Card title={group ? t("Groupe", "Group") : t("Ce qui est vérifié", "What is checked")} bodyClassName="p-5">
            <div className="grid items-start gap-5 sm:grid-cols-2">
              {id !== undefined && !domain && (
                <div className="sm:col-span-2">
                  <Select
                    label="Type"
                    className="w-full"
                    value={draft.type}
                    onValueChange={(value) => {
                      const next = String(value);
                      if (!isTypeId(next)) return;
                      setDraft((current) => changeType(current, next));
                      setRefused(NOTHING);
                      setTried(false);
                    }}
                    items={Object.fromEntries(TYPE_IDS.filter((candidate) => candidate !== "domain").map((candidate) => [candidate, monitorType(candidate).name]))}
                  />
                </div>
              )}
              {controls(type.essentials.filter((field) => field.key !== confirmation || confirmed || refused.fields[confirmation]))}
              <FieldControl field={nameField} draft={draft} edit={editField("name")} error={errors["name"]} />
              {push && (
                <p className="m-0 text-sm text-pretty text-kumo-subtle sm:col-span-2">
                  {t("L’adresse à appeler s’affiche sur la fiche du moniteur. Elle demande un jeton d’API de portée « Push ».", "The address to call is shown on the monitor’s page. It needs an API token of scope “Push”.")}
                </p>
              )}
              {type.note && <p className="m-0 text-sm text-pretty text-kumo-subtle sm:col-span-2">{type.note}</p>}
              {group && (
                <div className="sm:col-span-2" data-invalid={errors["children"] ? "" : undefined}>
                  {members.length === 0 ? (
                    <p className="m-0 text-sm text-kumo-subtle">{t("Aucun autre moniteur pour le moment.", "No other monitor yet.")}</p>
                  ) : (
                    <Checkbox.Group
                      legend={t("Moniteurs du groupe", "Monitors in the group")}
                      value={listed("children")}
                      allValues={members.map((monitor) => String(monitor.id))}
                      onValueChange={(values) => writeIds("children", values)}
                      {...(errors["children"] ? { error: errors["children"] } : {})}
                    >
                      <div className="grid max-h-72 gap-x-6 gap-y-2.5 overflow-y-auto rounded-lg p-3.5 ring ring-kumo-line sm:grid-cols-2">
                        {members.map((monitor) => (
                          <Checkbox.Item
                            key={monitor.id}
                            value={String(monitor.id)}
                            label={monitor.parent !== null && monitor.parent !== id ? t(`${monitor.name} · dans un autre groupe`, `${monitor.name} · in another group`) : monitor.name}
                          />
                        ))}
                      </div>
                    </Checkbox.Group>
                  )}
                </div>
              )}
            </div>
          </Card>

          <Card title={group ? t("Alertes", "Alerts") : t("Vérification et alertes", "Checks and alerts")} bodyClassName="p-5">
            <div className="flex flex-col gap-5">
              {(group || domain) && errors["location_id"] && place}
              {!group && !domain && (
                <div className="grid items-start gap-5 sm:grid-cols-2">
                  {place}
                  <div className="flex min-w-0 flex-col gap-3">
                    <div data-invalid={errors["interval"] && !customInterval ? "" : undefined}>
                      <Select
                        label={push ? t("Signal attendu", "Signal expected") : t("Fréquence", "Frequency")}
                        className="w-full"
                        value={customInterval ? "other" : interval}
                        onValueChange={(value) => {
                          setCustomInterval(value === "other");
                          if (value !== "other") write("interval", String(value));
                        }}
                        items={{ ...presets, other: t("Autre durée", "Another duration") }}
                        {...(errors["interval"] && !customInterval ? { error: errors["interval"] } : {})}
                      />
                    </div>
                    {customInterval && (
                      <FieldControl
                        field={{ ...commonField("interval"), help: t("De 20 à 86 400 secondes.", "From 20 to 86,400 seconds.") }}
                        draft={draft}
                        edit={editField("interval")}
                        error={errors["interval"]}
                      />
                    )}
                  </div>
                </div>
              )}
              {domain && <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Le registre est consulté chaque jour. Les rappels partent 60, 30, 14, 7 et 1 jour avant l’échéance.", "The registry is checked daily. Reminders go out 60, 30, 14, 7 and 1 day before expiry.")}</p>}
              {channels}
              {type.certificate && (
                <Switch
                  label={t("Prévenir avant l’expiration du certificat", "Warn before the certificate expires")}
                  checked={text(draft, "expiry_notification") === "true"}
                  onCheckedChange={(on) => write("expiry_notification", String(on))}
                />
              )}
            </div>
          </Card>

          <Card title={t("Réglages avancés", "Advanced settings")} text={t("Les valeurs d’origine conviennent presque toujours.", "The initial values almost always suit.")} bodyClassName="px-5 py-3">
            <div className="flex flex-col gap-1.5">
              {!group && !domain && (
                <Expandable key={drawing("timing")} open={Boolean(forced["timing"])} title={t("Délais et nouvelles tentatives", "Timeouts and retries")}>
                  <div className={grid}>
                    {["timeout", "max_retries", "retry_interval", "resend_interval"].map((key) => control(commonField(key)))}
                    <div className="sm:col-span-2">
                      <Switch
                        label={commonField("upside_down").label}
                        checked={text(draft, "upside_down") === "true"}
                        onCheckedChange={(on) => write("upside_down", String(on))}
                      />
                    </div>
                  </div>
                </Expandable>
              )}
              {type.advanced.map((part) => (
                <Expandable key={`${draft.type}:${drawing(part.id)}`} open={Boolean(forced[part.id])} title={part.title}>
                  {part.text && <p className="m-0 text-sm text-pretty text-kumo-subtle">{part.text}</p>}
                  <div className={grid}>{controls(part.fields)}</div>
                </Expandable>
              ))}
              <Expandable key={drawing("sorting")} open={Boolean(forced["sorting"])} title={t("Classement", "Sorting")}>
                <div className={grid}>
                  {!domain && <div data-invalid={errors["parent"] ? "" : undefined}>
                    <Select
                      label={t("Groupe", "Group")}
                      className="w-full"
                      value={parent || "none"}
                      onValueChange={(value) => write("parent", value === "none" ? "" : String(value))}
                      items={parentItems}
                      {...(errors["parent"] ? { error: errors["parent"] } : {})}
                    />
                  </div>}
                  {control(commonField("tags"))}
                  {control({ ...commonField("description"), wide: true })}
                  <div className="sm:col-span-2">
                    <Switch label={commonField("active").label} checked={text(draft, "active") === "true"} onCheckedChange={(on) => write("active", String(on))} />
                  </div>
                </div>
              </Expandable>
            </div>
          </Card>
        </div>

        <aside className="flex min-w-0 flex-col gap-4 lg:sticky lg:top-6">
          <Card title={draft.creating ? t("Ce qui va se passer", "What will happen") : t("Résumé", "Summary")}>
            <ul className="m-0 flex list-none flex-col gap-3 p-0 text-sm text-pretty text-kumo-default">
              {group ? (
                <li>{t("Le groupe résume l’état des moniteurs que vous y rangerez.", "The group sums up the state of the monitors you put in it.")}</li>
              ) : domain ? (
                <>
                  <li>{t("L’échéance est visible dans la console de votre équipe.", "Your team can see the expiry date in the console.")}</li>
                  <li>{toldNames.length ? toldNames.join(", ") : t("Aucun canal d’alerte n’est associé.", "No alert channel is selected.")}</li>
                  {text(draft, "active") !== "true" && <li>{t("Le moniteur est en pause.", "The monitor is paused.")}</li>}
                </>
              ) : (
                <>
                  <li>
                    {push
                      ? t(`TWT Status attend un signal ${frequency}.`, `TWT Status expects a signal ${frequency}.`)
                      : <><strong className="font-medium">{collector}</strong>{t(" vérifie ", " checks ")}{address} {frequency}.</>}
                  </li>
                  <li>
                    {toldNames.length === 0 ? t("En cas de panne, personne n’est prévenu.", "On failure, nobody is told.") : (
                      <>
                        {t("En cas de panne, message à ", "On failure, a message to ")}<strong className="font-medium">{toldNames.join(", ")}</strong>
                        {retries > 0 && t(` après ${retries} échec${retries > 1 ? "s" : ""} toléré${retries > 1 ? "s" : ""}`, ` after ${retries} allowed failure${retries > 1 ? "s" : ""}`)}
                        {t(". Un autre message annonce le retour.", ". Another message says when it is back.")}
                      </>
                    )}
                  </li>
                  {text(draft, "active") !== "true" && <li>{t("Le moniteur est en pause : rien n’est vérifié pour le moment.", "The monitor is paused: nothing is checked for now.")}</li>}
                  {draft.creating && <li className="text-kumo-subtle">{t("Rien n’apparaît sur vos pages de statut tant que vous ne l’y ajoutez pas.", "Nothing shows on your status pages until you add it there.")}</li>}
                </>
              )}
            </ul>
          </Card>
          <div className={cn("flex flex-wrap gap-2 [&>*]:flex-1 [&>*]:justify-center")}>
            <LinkButton href={href(back)} variant="secondary">{draft.creating && !saved ? t("Retour", "Back") : t("Annuler", "Cancel")}</LinkButton>
            <Button type="submit" variant="primary" loading={busy} disabled={id !== undefined && !isDirty(draft)}>
              {id !== undefined ? t("Enregistrer", "Save") : group ? t("Créer le groupe", "Create the group") : saved ? t("Créer la copie", "Create the copy") : t("Ajouter", "Add")}
            </Button>
          </div>
        </aside>
      </div>
    </form>
  );
}

/* ----------------------------------------------------------------------- Fields */

interface ControlProps {
  field: Field;
  draft: Draft;
  edit: Edit;
  error: string | undefined;
}

const WIDE: Field["codec"][] = ["url", "websocket", "bootstrap", "boolean", "headers"];

function FieldControl(props: ControlProps) {
  const { field, error } = props;
  return (
    <div className={cn("min-w-0", (field.wide || field.multiline || WIDE.includes(field.codec)) && "sm:col-span-2")} data-invalid={error ? "" : undefined}>
      {field.codec === "secret" ? <SecretControl {...props} /> : field.codec === "headers" ? <HeadersControl {...props} /> : <PlainControl {...props} />}
    </div>
  );
}

function PlainControl({ field, draft, edit, error }: ControlProps) {
  const value = text(draft, field.key);
  const write = (next: string) => edit((current) => setText(current, field.key, next));

  if (field.codec === "boolean") return <Checkbox label={field.label} checked={value === "true"} onCheckedChange={(on) => write(String(on))} {...(error ? { error } : {})} />;

  if (field.codec === "select") {
    const options: [string, string][] = [...(field.options ?? [])];
    if (field.none) options.unshift(["none", field.none]);
    return (
      <Select
        label={field.label}
        className="w-full"
        value={value || "none"}
        onValueChange={(next) => write(next === "none" ? "" : String(next))}
        items={Object.fromEntries(options)}
        {...(error ? { error } : field.help ? { description: field.help } : {})}
      />
    );
  }

  const common = {
    label: field.label,
    value,
    autoComplete: "off",
    spellCheck: false,
    ...(field.example ? { placeholder: field.example } : {}),
    ...(field.code ? { className: "font-mono" } : {}),
    ...(error ? fieldError(error) : field.help ? { description: field.help } : {}),
  };
  return field.multiline
    ? <InputArea {...common} rows={field.codec === "files" ? 8 : 3} onChange={(event) => write(event.target.value)} />
    : <Input
        {...common}
        {...(field.codec === "integer" ? { inputMode: "numeric" as const } : {})}
        {...(field.codec === "date" ? { type: "date" as const, min: "0001-01-01", max: "9999-12-31", className: "w-full min-w-0" } : {})}
        onChange={(event) => write(event.target.value)}
      />;
}

const NOT_MASKED = ["username", "basic_user", "proxy_username", "security_name"];

/** Write only: a saved value is never shown, it is kept, replaced or erased. */
function SecretControl({ field, draft, edit, error }: ControlProps) {
  const state = secretState(draft, field);
  const value = draft.texts[field.key] ?? "";
  const write = (next: string) => edit((current) => setText(current, field.key, next));
  const placeholder = state === "cleared"
    ? t("La valeur enregistrée sera effacée", "The saved value will be cleared")
    : state === "saved" ? t("Enregistré. Laissez vide pour le garder.", "Saved. Leave empty to keep it.") : (field.example ?? "");
  const common = { label: field.label, value, autoComplete: "off", spellCheck: false, placeholder, ...(error ? fieldError(error) : field.help ? { description: field.help } : {}) };

  return (
    <div className="flex flex-col gap-2">
      {field.multiline ? (
        <InputArea {...common} rows={3} className="font-mono" onChange={(event) => write(event.target.value)} />
      ) : NOT_MASKED.includes(field.key) ? (
        <Input {...common} onChange={(event) => write(event.target.value)} />
      ) : (
        <SecretField label={field.label} value={value} onValueChange={write} placeholder={placeholder} error={error} description={field.help} />
      )}
      {!field.required && (state === "saved" || state === "cleared") && (
        <Checkbox
          label={t("Effacer la valeur enregistrée", "Clear the saved value")}
          checked={state === "cleared"}
          onCheckedChange={(on) => edit((current) => (on ? clearSecret(current, field) : restoreSecret(current, field)))}
        />
      )}
    </div>
  );
}

function HeadersControl({ field, draft, edit, error }: ControlProps) {
  const saved = savedHeaders(draft, field);
  return (
    <div className="flex flex-col gap-3">
      {saved.length > 0 && (
        <div>
          <p className="m-0 text-base font-medium text-kumo-default">{t("En-têtes enregistrés", "Saved headers")}</p>
          <ul className="m-0 mt-1 flex list-none flex-col gap-1 p-0">
            {saved.map((header) => (
              <li key={header.name} className="flex items-center justify-between gap-3">
                <span className={cn("min-w-0 font-mono text-sm break-all", header.removed ? "text-kumo-subtle line-through" : "text-kumo-default")}>{header.name}</span>
                <Button type="button" size="xs" variant="ghost" onClick={() => edit((current) => toggleHeader(current, header.name))}>
                  {header.removed ? t("Rétablir", "Restore") : t("Retirer", "Remove")}
                </Button>
              </li>
            ))}
          </ul>
        </div>
      )}
      <InputArea
        label={saved.length > 0 ? t("Ajouter ou remplacer des en-têtes", "Add or replace headers") : field.label}
        rows={3}
        className="font-mono"
        spellCheck={false}
        placeholder={field.example ?? ""}
        value={text(draft, field.key)}
        onChange={(event) => edit((current) => setText(current, field.key, event.target.value))}
        {...(error ? fieldError(error) : { description: t("Un en-tête par ligne : « Nom: valeur ». Les valeurs enregistrées restent masquées.", "One header per line: “Name: value”. Saved values stay hidden.") })}
      />
    </div>
  );
}
