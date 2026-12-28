export interface BrowserOffer {
  page: string;
  install: boolean;
  send: (body: object) => Promise<Response>;
}

export function browserSupport({ protocol, embedded, worker, push, ios, standalone }:
  { protocol: string; embedded: boolean; worker: boolean; push: boolean; ios: boolean; standalone: boolean }) {
  if (protocol !== "https:" || embedded || !worker) return null;
  if (ios && !standalone) return "install";
  return push ? "ready" : null;
}

export async function savedSubscription(page: string) {
  const registration = await navigator.serviceWorker.getRegistration(page);
  return registration?.scope === page ? registration.pushManager.getSubscription() : null;
}

export async function changeBrowser(offer: BrowserOffer, current: PushSubscription | null, choices: object) {
  if (!current && Notification.permission !== "granted" &&
      (Notification.permission === "denied" || await Notification.requestPermission() !== "granted")) {
    return "permission";
  }
  let subscription = current;
  if (!subscription) {
    const response = await offer.send({ action: "key" });
    if (!response.ok) throw new Error();
    const { application_server_key } = await response.json();
    const registration = await navigator.serviceWorker.register("/public-status/push-worker.js", { scope: offer.page });
    const worker = registration.installing ?? registration.waiting;
    if (worker && !registration.active) {
      await new Promise<void>((resolve, reject) => {
        const signal = AbortSignal.timeout(8000);
        const installed = () => {
          if (worker.state === "activated") resolve();
          if (worker.state === "redundant") reject(new Error());
        };
        worker.addEventListener("statechange", installed, { signal });
        signal.addEventListener("abort", () => reject(new Error()), { once: true });
        installed();
      });
    }
    subscription = await registration.pushManager.subscribe({ applicationServerKey: application_server_key, userVisibleOnly: true });
  }
  try {
    const { endpoint, keys } = subscription.toJSON();
    const response = await offer.send({ action: current ? "unsubscribe" : "subscribe", endpoint, ...keys, ...(!current && choices) });
    if (!response.ok) {
      const problem = response.status === 429 ? await response.json().catch(() => null) : null;
      throw new Error(problem?.error);
    }
  } catch (error) {
    if (!current) await subscription.unsubscribe().catch(() => undefined);
    throw error;
  }
  if (current) {
    await current.unsubscribe();
    return null;
  }
  return subscription;
}
