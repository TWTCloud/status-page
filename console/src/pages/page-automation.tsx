/** What a status page tells its visitors by itself, for the page and for the services that differ from it. */
import { Button, Input, InputArea, Radio, Select } from "@cloudflare/kumo";
import { useState, type FormEvent } from "react";
import { getAll, get, put } from "../api.ts";
import { useCombined } from "../data.ts";
import { fieldErrors } from "../errors.ts";
import { duration } from "../format.ts";
import { t } from "../i18n.ts";
import { useCan } from "../session.ts";
import { useAction } from "../toast.ts";
import { Card, DetailList, Expandable, Read, fieldError } from "../ui.tsx";
import { DEFAULT_DELAY, DELAYS, SAME, rulesOf, withRule, type Automation, type Kind, type Mode, type PageRule, type Rules, type ServiceRule } from "./automation-rules.ts";

interface Component {
  id: number;
  name: string;
  monitor_id: number | null;
  published: boolean;
  latency_threshold_ms: number | null;
}

const modeNames = (): Record<Mode, string> => ({
  off: t("Ne rien préparer", "Prepare nothing"),
  manual: t("Préparer un brouillon", "Prepare a draft"),
  delayed: t("Publier après un délai", "Publish after a delay"),
  immediate: t("Publier tout de suite", "Publish at once"),
});

const modeTexts = (): Record<Mode, string> => ({
  off: t("L’équipe n’est pas prévenue non plus.", "The team is not told either."),
  manual: t("Vous le relisez et le publiez. Sans vous, les visiteurs ne lisent rien.", "You read it and publish it. Without you, visitors read nothing."),
  delayed: t("L’équipe est prévenue et peut publier, modifier ou annuler avant la fin du délai.", "The team is told and can publish, edit or cancel before the delay ends."),
  immediate: t("Le message part dès que la panne est confirmée.", "The message goes out as soon as the outage is confirmed."),
});

const kindNames = (): Record<Kind, string> => ({ outage: t("Quand un service tombe en panne", "When a service goes down"), slowdown: t("Quand un service ralentit", "When a service slows down") });

const modesOf = (kind: Kind): Mode[] => (kind === "outage" ? ["manual", "delayed", "immediate"] : ["off", "manual", "delayed", "immediate"]);

const ruleName = (rule: ServiceRule): string =>
  rule.mode === "delayed" ? t(`Publier après ${duration(rule.delay_seconds)}`, `Publish after ${duration(rule.delay_seconds)}`) : modeNames()[rule.mode];

function Delay({ value, onChange, label }: { value: number; onChange: (seconds: number) => void; label?: string }) {
  // The API takes any number of seconds: a value set there stays offered.
  const choices = [...new Set([...DELAYS, value])].sort((a, b) => a - b);
  return (
    <Select
      {...(label ? { "aria-label": label } : { label: t("Délai", "Delay") })}
      className="w-full sm:w-40"
      value={String(value)}
      onValueChange={(next) => onChange(Number(next))}
      items={choices.map((seconds) => ({ value: String(seconds), label: duration(seconds) }))}
    />
  );
}

/** The choice offered while creating a page. */
export function OutageChoice({ mode, onChange }: { mode: Mode; onChange: (mode: Mode) => void }) {
  return (
    <Radio.Group legend={kindNames().outage} value={mode} onValueChange={(value) => onChange(String(value) as Mode)}>
      {modesOf("outage").map((value) => (
        <Radio.Item key={value} value={value} label={value === "delayed" ? ruleName({ mode: "delayed", delay_seconds: DEFAULT_DELAY }) : modeNames()[value]} />
      ))}
    </Radio.Group>
  );
}

export function PageAutomation({ pageId }: { pageId: number }) {
  const manage = useCan("manage_pages");
  const resource = useCombined(`page-automation-${pageId}`, async () => {
    const [automation, components] = await Promise.all([
      get<Automation>(`/api/v1/pages/${pageId}/automation`),
      getAll<Component>(`/api/v1/pages/${pageId}/components`),
    ]);
    return { automation, components: components.filter((component) => component.published && component.monitor_id !== null) };
  });
  return (
    <Read resource={resource} what={t("les messages automatiques", "the automatic messages")} rows={3}>
      {({ automation, components }) =>
        manage ? (
          <Editor key={pageId} pageId={pageId} automation={automation} components={components} reload={resource.reload} />
        ) : (
          <Card title={t("Messages automatiques", "Automatic messages")} bodyClassName="p-5" className="max-w-[760px]">
            <DetailList rows={(["outage", "slowdown"] as const).map((kind) => ({ label: kindNames()[kind], value: ruleName(automation[kind]) }))} />
          </Card>
        )
      }
    </Read>
  );
}

function Editor({ pageId, automation, components, reload }: { pageId: number; automation: Automation; components: Component[]; reload: () => void }) {
  const [busy, run] = useAction();
  const [form, setForm] = useState<Rules>(() => rulesOf(automation));
  const [errors, setErrors] = useState<Record<string, string>>({});
  const changed = JSON.stringify(form) !== JSON.stringify(rulesOf(automation));
  const measured = components.some((component) => component.latency_threshold_ms !== null);

  const save = async (event: FormEvent) => {
    event.preventDefault();
    setErrors({});
    const done = await run(() => put(`/api/v1/pages/${pageId}/automation`, form), t("Messages automatiques enregistrés", "Automatic messages saved"), (error) => setErrors(fieldErrors(error)));
    if (done) reload();
  };

  const section = (kind: Kind) => {
    const rule = form[kind];
    const update = (changes: Partial<PageRule>) => setForm({ ...form, [kind]: { ...rule, ...changes } });
    return (
      <div className="flex flex-col gap-4 border-t border-kumo-hairline p-5 first:border-t-0">
        <Radio.Group legend={kindNames()[kind]} description={modeTexts()[rule.mode]} value={rule.mode} onValueChange={(value) => update({ mode: String(value) as Mode })}>
          {modesOf(kind).map((mode) => <Radio.Item key={mode} value={mode} label={modeNames()[mode]} />)}
        </Radio.Group>
        {rule.mode === "delayed" && <Delay value={rule.delay_seconds} onChange={(delay_seconds) => update({ delay_seconds })} />}
        {kind === "slowdown" && !measured && rule.mode !== "off" && (
          <p className="m-0 text-sm text-pretty text-kumo-subtle">{t("Aucun composant n’a de seuil de lenteur. Donnez-en un dans l’onglet Composants pour que ce réglage serve.", "No component has a slowness threshold. Set one in the Components tab for this setting to have an effect.")}</p>
        )}
        {rule.mode !== "off" && (
          <Expandable title={t("Texte du message", "Message text")} open={Boolean(rule.title || rule.body_markdown)}>
            <Input
              label={t("Titre", "Title")}
              required={false}
              placeholder={automation.defaults[kind].title}
              value={rule.title ?? ""}
              onChange={(event) => update({ title: event.target.value || null })}
              {...fieldError(errors["title"] && t("1 à 200 octets, sans caractère de contrôle.", "1 to 200 bytes, without control characters."))}
            />
            <InputArea
              label="Message"
              rows={3}
              required={false}
              placeholder={automation.defaults[kind].body_markdown}
              value={rule.body_markdown ?? ""}
              onChange={(event) => update({ body_markdown: event.target.value || null })}
              {...(errors["body_markdown"]
                ? fieldError(t("Écrivez un message de 16 Ko au maximum, avec du texte visible et {service} dix fois au plus.", "Write a message of at most 16 KB, with visible text and {service} at most ten times."))
                : { description: t("{service} est remplacé par le nom du service. N’écrivez que ce qui est sûr : personne ne relit ce message avant son envoi.", "{service} is replaced by the name of the service. Only write what is certain: nobody reads this message before it goes out.") })}
            />
          </Expandable>
        )}
      </div>
    );
  };

  return (
    <form noValidate className="flex max-w-[760px] flex-col gap-6" onSubmit={(event) => void save(event)}>
      <Card
        title={t("Messages automatiques", "Automatic messages")}
        text={t("Ce que les visiteurs lisent quand un moniteur confirme un problème. Le retour à la normale est annoncé de la même façon.", "What visitors read when a monitor confirms a problem. The recovery is announced the same way.")}
        bodyClassName="p-0"
      >
        {section("outage")}
        {section("slowdown")}
        {components.length > 0 && (
          <div className="border-t border-kumo-hairline p-5">
            <Expandable title={t("Réglage propre à un service", "Rule of one service")} open={form.components.length > 0}>
              {components.map((component) => <Service key={component.id} component={component} form={form} onChange={setForm} />)}
            </Expandable>
          </div>
        )}
      </Card>
      <div className="flex justify-end"><Button type="submit" variant="primary" disabled={!changed || busy}>{t("Enregistrer", "Save")}</Button></div>
    </form>
  );
}

function Service({ component, form, onChange }: { component: Component; form: Rules; onChange: (rules: Rules) => void }) {
  const own = form.components.find((item) => item.component_id === component.id);
  const name = component.name || t(`Composant ${component.id}`, `Component ${component.id}`);
  const kinds: Kind[] = component.latency_threshold_ms === null ? ["outage"] : ["outage", "slowdown"];
  return (
    <fieldset className="m-0 flex min-w-0 flex-col gap-3 border-0 p-0">
      <legend className="mb-2 p-0 text-base font-medium break-words text-kumo-default">{name}</legend>
      {kinds.map((kind) => {
        const rule = own?.[kind] ?? null;
        const set = (next: ServiceRule | null) => onChange(withRule(form, component.id, kind, next));
        return (
          <div key={kind} className="flex flex-wrap items-end gap-3">
            <Select
              label={kind === "outage" ? t("Panne", "Outage") : t("Ralentissement", "Slowdown")}
              className="w-full sm:w-72"
              value={rule?.mode ?? SAME}
              onValueChange={(value) => set(String(value) === SAME ? null : { mode: String(value) as Mode, delay_seconds: rule?.delay_seconds ?? form[kind].delay_seconds })}
              items={[{ value: SAME, label: t("Comme la page", "Same as the page") }, ...modesOf(kind).map((mode) => ({ value: mode, label: modeNames()[mode] }))]}
            />
            {rule?.mode === "delayed" && <Delay label={t(`Délai pour ${name}`, `Delay for ${name}`)} value={rule.delay_seconds} onChange={(delay_seconds) => set({ ...rule, delay_seconds })} />}
          </div>
        );
      })}
    </fieldset>
  );
}
