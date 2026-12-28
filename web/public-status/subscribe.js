// Matches the limit of the server for one subscription.
const maxComponents = 50;

/** What the link of a message asks for. Opening it changes nothing: a press does. */
export function subscriptionLink(hash) {
  const [, action, token] = hash.match(/^#(subscribe|unsubscribe)=([A-Za-z0-9_-]{16,4096})$/) ?? [];
  return action ? { action, token } : null;
}

export function subscriptionRequest({ email, wholePage, components, everyUpdate }) {
  const request = { email: email.trim(), every_update: everyUpdate };
  return wholePage ? request : { ...request, components };
}

/** The services a visitor may choose, named with their group. */
export function serviceChoices(components) {
  const ordered = [...components].sort((a, b) => a.position - b.position);
  const groups = new Map(ordered.filter((entry) => entry.group).map((entry) => [entry.id, entry.name]));
  return ordered
    .filter((entry) => !entry.group)
    .map(({ id, name, group_id: group }) => ({ id, name: groups.has(group) ? groups.get(group) + " · " + name : name }));
}

function option(node, type, name, text) {
  const label = node("label", "choice");
  const input = node("input");
  input.type = type;
  input.name = name;
  label.append(input, node("span", "", text));
  return { label, input };
}

function outcome(node) {
  const element = node("p", "subscription-outcome");
  element.setAttribute("role", "status");
  return element;
}

/** `send(endpoint, body)` resolves to the HTTP status and rejects when the server cannot be reached. */
export function subscriptionForm({ node, copy, components, send }) {
  const form = node("form");
  const heading = node("h2", "", copy.title);
  heading.id = "email-subscription-title";
  form.setAttribute("aria-labelledby", heading.id);

  const address = node("label", "subscription-address", copy.email);
  const email = node("input");
  email.type = "email";
  email.name = "email";
  email.autocomplete = "email";
  email.maxLength = 254;
  email.required = true;
  address.append(email);
  form.append(heading, node("p", "", copy.explanation), address);

  const choices = serviceChoices(components);
  const all = option(node, "radio", "scope", copy.allServices);
  const some = option(node, "radio", "scope", copy.someServices);
  // The default, so that a reset returns to it.
  all.input.defaultChecked = true;
  const services = choices.map(({ id, name }) => ({ id, ...option(node, "checkbox", "service", name) }));
  const list = node("div", "subscription-services");
  list.hidden = true;
  if (services.length > 1) {
    const scope = node("fieldset");
    list.append(...services.map(({ label }) => label));
    scope.append(node("legend", "", copy.scope), all.label, some.label, list);
    scope.addEventListener("change", () => {
      list.hidden = !some.input.checked;
      some.input.setCustomValidity("");
    });
    form.append(scope);
  }

  const every = option(node, "checkbox", "every_update", copy.everyUpdate);
  const submit = node("button", "button button-primary", copy.submit);
  submit.type = "submit";
  const result = outcome(node);
  form.append(every.label, submit, result, node("p", "meta", copy.privacy));

  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const chosen = services.filter(({ input }) => input.checked).map(({ id }) => id);
    if (some.input.checked && (!chosen.length || chosen.length > maxComponents)) {
      some.input.setCustomValidity(copy.serviceCount(maxComponents));
      some.input.reportValidity();
      return;
    }
    submit.disabled = true;
    result.textContent = "";
    const status = await send("subscriptions", subscriptionRequest({
      email: email.value,
      wholePage: !some.input.checked,
      components: chosen,
      everyUpdate: every.input.checked,
    })).catch(() => 0);
    submit.disabled = false;
    if (status === 202) {
      form.reset();
      list.hidden = true;
    }
    result.textContent = status === 202 ? copy.requested : status === 400 ? copy.invalid : copy.failed;
  });
  return form;
}

/** The question that follows the link of a message. `done` runs once the link has served. */
export function subscriptionPrompt({ node, copy, link, page, send, done }) {
  const leaving = link.action === "unsubscribe";
  const text = leaving ? copy.leave : copy.confirm;
  const heading = node("h2", "", text.title);
  const question = node("p", "", text.question(page));
  const press = node("button", "button button-primary", text.action);
  press.type = "button";
  const result = outcome(node);
  press.addEventListener("click", async () => {
    press.disabled = true;
    result.textContent = "";
    const status = await (leaving
      ? send("subscriptions/" + link.token + "/leave")
      : send("subscriptions/confirm", { token: link.token })).catch(() => 0);
    if (status === 204 || status === 404) {
      question.remove();
      press.remove();
      done();
    }
    press.disabled = false;
    result.textContent = status === 204 ? text.done : status === 404 ? text.expired : copy.failed;
  });
  return [heading, question, press, result];
}
