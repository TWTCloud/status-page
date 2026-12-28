self.addEventListener("push", (event) => {
  const { title, body, url, tag } = event.data?.json() ?? {};
  if (!title || !url || !tag) return;
  event.waitUntil(self.registration.showNotification(title, { body, tag, data: url }));
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const url = event.notification.data;
  const scope = self.registration.scope;
  if (typeof url === "string" && url.startsWith(scope) && /^incidents\/[a-z0-9][a-z0-9-]{0,62}$/.test(url.slice(scope.length))) {
    event.waitUntil(self.clients.openWindow(url));
  }
});
