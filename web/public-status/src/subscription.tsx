/** Updates by email. A visitor asks here, then confirms from the link they receive. */
import type { ComponentChildren } from "preact";
import { useRef, useState } from "preact/hooks";
import { useKept, usePage } from "./context.ts";
import { Button, Checkbox, Choice, EmailField, Icon } from "./kit.tsx";
import { maxComponents, serviceChoices, subscriptionRequest } from "./subscribe.ts";
import type { Component } from "./types.ts";

type Answer = { good: boolean; text: string } | null;
const Result = ({ id, answer }: { id?: string; answer: Answer }) => (
  <p class="result" id={id} role="status" data-tone={answer?.good ? "ok" : "outage"}>
    {answer && <><Icon name={answer.good ? "ok" : "outage"} filled /><span>{answer.text}</span></>}
  </p>
);

export function SubscriptionForm({ components, feeds }: { components: Component[]; feeds: ComponentChildren }) {
  const { copy: { subscription: copy }, send } = usePage();
  const services = serviceChoices(components);
  const [email, setEmail] = useState("");
  const [scope, setScope] = useState<"all" | "some">("all");
  const [chosen, choose] = useState<string[]>([]);
  const [everyUpdate, setEveryUpdate] = useState(false);
  const [sending, setSending] = useState(false);
  const [answer, setAnswer] = useState<Answer>(null);
  const [refused, setRefused] = useState(false);

  // The button stays enabled while sending: disabled, it would lose the keyboard focus.
  const submit = async (event: SubmitEvent) => {
    event.preventDefault();
    if (sending) return;
    const wholePage = scope === "all";
    if (!wholePage && (!chosen.length || chosen.length > maxComponents)) return setAnswer({ good: false, text: copy.serviceCount(maxComponents) });
    setSending(true);
    setAnswer(null);
    const status = await send("subscriptions", subscriptionRequest({ email, wholePage, components: chosen, everyUpdate })).catch(() => 0);
    setSending(false);
    setRefused(status === 400);
    if (status === 202) {
      setEmail("");
      setScope("all");
      choose([]);
      setEveryUpdate(false);
    }
    setAnswer({ good: status === 202, text: status === 202 ? copy.requested : status === 400 ? copy.invalid : copy.failed });
  };
  const changeScope = (value: "all" | "some") => { setScope(value); setAnswer(null); };
  const toggle = (id: string, checked: boolean) => { choose(checked ? [...chosen, id] : chosen.filter((other) => other !== id)); setAnswer(null); };
  return (
    <form class="subscription" onSubmit={submit}>
      <div class="subscription-intro"><h2 id="subscription-title">{copy.title}</h2><p>{copy.explanation}</p>{feeds}</div>
      <div class="subscription-fields">
        <EmailField label={copy.email} name="email" autoComplete="email" maxLength={254} required value={email}
          aria-invalid={refused || undefined} aria-describedby={refused ? "subscription-result" : undefined}
          onInput={(event) => { setEmail(event.currentTarget.value); setRefused(false); }} />
        {services.length > 1 && <Choice name="scope" legend={copy.scope} value={scope} onChange={changeScope} options={[{ value: "all", label: copy.allServices }, { value: "some", label: copy.someServices }]} />}
        {scope === "some" && (
          <div class="subscription-services" role="group" aria-label={copy.someServices}>
            {services.map(({ id, name }) => <Checkbox key={id} label={name} checked={chosen.includes(id)} onChange={(checked) => toggle(id, checked)} />)}
          </div>
        )}
        <Checkbox label={copy.everyUpdate} checked={everyUpdate} onChange={setEveryUpdate} />
        <Button primary submit>{copy.submit}</Button>
        <Result id="subscription-result" answer={answer} />
        <p class="meta">{copy.privacy}</p>
      </div>
    </form>
  );
}

/** Opening the link of the message is not enough: some mail software opens links by itself. */
export function ConfirmSubscription({ token, page }: { token: string; page: string }) {
  const { copy: { subscription: copy }, send } = usePage();
  const [answer, setAnswer] = useKept<Answer>(`answer:${token}`, null);
  const [used, setUsed] = useKept(`used:${token}`, false);
  const [sending, setSending] = useState(false);
  const box = useRef<HTMLElement>(null);
  const confirm = async () => {
    if (sending) return;
    setSending(true);
    setAnswer(null);
    const status = await send("subscriptions/confirm", { token }).catch(() => 0);
    setSending(false);
    if (status === 204 || status === 404) {
      // The button is about to leave: the focus goes to the answer, not back to the top of the page.
      box.current?.focus();
      setUsed(true);
      history.replaceState(null, "", location.pathname + location.search);
    }
    setAnswer({ good: status === 204, text: status === 204 ? copy.confirm.done : status === 404 ? copy.confirm.expired : copy.failed });
  };
  return (
    <section class="confirmation" id="subscription-link" ref={box} tabIndex={-1} aria-labelledby="confirmation-title">
      <div><h2 id="confirmation-title">{copy.confirm.title}</h2>{!used && <p>{copy.confirm.question(page)}</p>}<Result answer={answer} /></div>
      {!used && <Button primary onClick={confirm}>{copy.confirm.action}</Button>}
    </section>
  );
}
