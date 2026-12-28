/** The service choices and message frequency are shared by both channels. */
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";
import { changeBrowser, savedSubscription, type BrowserOffer } from "./browser.ts";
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

export function SubscriptionForm({ components, feeds, browser }: {
  components: Component[]; feeds: ComponentChildren; browser?: BrowserOffer;
}) {
  const { copy: { subscription: copy }, send } = usePage();
  const services = serviceChoices(components);
  const [email, setEmail] = useState("");
  const [scope, setScope] = useState<"all" | "some">("all");
  const [chosen, choose] = useState<string[]>([]);
  const [everyUpdate, setEveryUpdate] = useState(false);
  const [sending, setSending] = useState(false);
  const [answer, setAnswer] = useState<Answer>(null);
  const [refused, setRefused] = useState(false);
  const [current, setCurrent] = useState<PushSubscription | null | undefined>(browser && !browser.install ? undefined : null);
  const [showInstall, setShowInstall] = useState(false);
  const [denied, setDenied] = useState(() => !!browser && !browser.install && Notification.permission === "denied");
  useEffect(() => {
    if (!browser || browser.install) return;
    let active = true;
    void savedSubscription(browser.page).catch(() => null).then((value) => { if (active) setCurrent(value); });
    return () => { active = false; };
  }, [browser?.page, browser?.install]);

  // The button stays enabled while sending: disabled, it would lose the keyboard focus.
  const submit = async (event: SubmitEvent) => {
    event.preventDefault();
    if (sending || (browser && current === undefined)) return;
    if (browser?.install) return setShowInstall(!showInstall);
    if (browser && denied && !current) return;
    const wholePage = scope === "all";
    if (!current && !wholePage && (!chosen.length || chosen.length > maxComponents)) return setAnswer({ good: false, text: copy.serviceCount(maxComponents) });
    setSending(true);
    setAnswer(null);
    const request = subscriptionRequest({ email, wholePage, components: chosen, everyUpdate });
    if (browser) {
      const { email: _, ...choices } = request;
      try {
        const next = await changeBrowser(browser, current ?? null, choices);
        if (next === "permission") setDenied(Notification.permission === "denied");
        else {
          setCurrent(next);
          setAnswer({ good: true, text: next ? copy.browser.on : copy.browser.off });
        }
      } catch (error) {
        const full = error instanceof Error && error.message === "browser_subscription_limit";
        setAnswer({ good: false, text: full ? copy.browser.full : copy.failed });
      } finally {
        setSending(false);
      }
      return;
    }
    const status = await send("subscriptions", request).catch(() => 0);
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
  const choices = !browser || (!browser.install && !denied && current === null);
  return (
    <form class="subscription" onSubmit={submit}>
      <div class="subscription-intro"><h2 id={browser ? "browser-subscription-title" : "subscription-title"}>{browser ? copy.browser.title : copy.title}</h2><p>{copy.explanation}</p>{feeds}</div>
      <div class="subscription-fields">
        {!browser && <EmailField label={copy.email} name="email" autoComplete="email" maxLength={254} required value={email}
          aria-invalid={refused || undefined} aria-describedby={refused ? "subscription-result" : undefined}
          onInput={(event) => { setEmail(event.currentTarget.value); setRefused(false); }} />}
        {choices && services.length > 1 && <Choice name={browser ? "browser-scope" : "scope"} legend={copy.scope} value={scope} onChange={changeScope} options={[{ value: "all", label: copy.allServices }, { value: "some", label: copy.someServices }]} />}
        {choices && scope === "some" && (
          <div class="subscription-services" role="group" aria-label={copy.someServices}>
            {services.map(({ id, name }) => <Checkbox key={id} label={name} checked={chosen.includes(id)} onChange={(checked) => toggle(id, checked)} />)}
          </div>
        )}
        {choices && <Checkbox label={copy.everyUpdate} checked={everyUpdate} onChange={setEveryUpdate} />}
        {(!browser || current !== undefined) && (!denied || current) && <Button primary submit>
          {browser?.install ? copy.browser.title : current ? copy.browser.stop : copy.submit}
        </Button>}
        <Result id={browser ? undefined : "subscription-result"} answer={answer} />
        {denied && <p role="status">{copy.browser.denied}</p>}
        {showInstall && <p role="status">{copy.browser.install}</p>}
        {!browser && <p class="meta">{copy.privacy}</p>}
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
