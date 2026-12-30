// What the browser runs when the server tells this device something, the page closed or
// not: it shows it, and opens its page once touched. It keeps nothing and answers no page.
self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()));

self.addEventListener("push", (event) => {
  let told = {};
  try {
    told = event.data.json();
  } catch {
    // Shown all the same: a browser takes the right back from who says nothing.
  }
  event.waitUntil(
    self.registration.showNotification(told.title || "RUNIX", {
      body: told.text || "",
      tag: told.tag || "runix",
      renotify: true,
      data: told.path || "/notifications",
      icon: "/icons/icon-192.png",
    }),
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const page = new URL(event.notification.data, self.location.origin).href;
  const show = async () => {
    const open = await self.clients.matchAll({ type: "window" });
    for (const one of open) {
      try {
        await one.focus();
        if (await one.navigate(page)) return;
      } catch {
        // This one may not: another, or a new one.
      }
    }
    await self.clients.openWindow(page);
  };
  event.waitUntil(show());
});
