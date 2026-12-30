// The only script of the interface: a browser gives its address for notifications to a
// script alone. On the page of the notifications: this device is told, or no longer.
(async () => {
  const form = document.getElementById("device");
  const said = document.getElementById("device-said");
  const off = document.getElementById("device-off");
  const say = (text) => {
    said.textContent = text;
  };
  const phone = /iPhone|iPad/.test(navigator.userAgent);
  if (!window.isSecureContext) {
    return say("A browser takes notifications from a server reached over HTTPS only.");
  }
  if (!("serviceWorker" in navigator && "PushManager" in window && "Notification" in window)) {
    return say(
      phone
        ? "On an iPhone or an iPad: Share, then Add to Home Screen, and open RUNIX from there."
        : "This browser takes no notifications.",
    );
  }
  const send = (path, body) =>
    fetch(path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
  const bytes = (text) =>
    Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
  const key = bytes(form.dataset.key);
  const ours = (subscription) => {
    const its = subscription.options.applicationServerKey;
    return !its || new Uint8Array(its).every((byte, i) => byte === key[i]);
  };
  const boxes = [...form.querySelectorAll("input[name=event]")];
  const wanted = () => boxes.filter((box) => box.checked).map((box) => box.value);

  let worker;
  try {
    worker = await navigator.serviceWorker.register("/worker.js");
    await navigator.serviceWorker.ready;
  } catch (error) {
    return say(`This browser refused: ${error.message}`);
  }
  const subscribe = () =>
    worker.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });

  const show = (events) => {
    form.hidden = false;
    off.hidden = !events;
    form.querySelector("button").textContent = events ? "Save" : "Notify this device";
    if (events) {
      for (const box of boxes) box.checked = events.includes(box.value);
      say("This device is told of what is ticked.");
    } else {
      say("This device is not told of anything yet.");
    }
  };

  // What it was: the server may have forgotten it, or have another key.
  let subscription = await worker.pushManager.getSubscription();
  if (subscription && !ours(subscription)) {
    await subscription.unsubscribe();
    subscription = null;
  }
  let events = null;
  if (subscription) {
    const answer = await send("/notifications/devices", { ...subscription.toJSON(), again: true });
    if (answer.ok) events = (await answer.json()).events;
  }
  show(events);

  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!wanted().length) return say("Tick what it is told of, or stop.");
    try {
      if ((await Notification.requestPermission()) !== "granted") {
        return say("Notifications of this site are blocked: allow them in the settings of the browser.");
      }
      subscription = (await worker.pushManager.getSubscription()) || (await subscribe());
      const answer = await send("/notifications/devices", {
        ...subscription.toJSON(),
        events: wanted(),
      });
      if (!answer.ok) throw new Error((await answer.json()).error);
      show((await answer.json()).events);
    } catch (error) {
      say(`It could not be done: ${error.message}`);
    }
  });

  off.addEventListener("click", async () => {
    const endpoint = subscription && subscription.endpoint;
    if (subscription) await subscription.unsubscribe();
    subscription = null;
    if (endpoint) await send("/notifications/devices", { endpoint, stop: true });
    show(null);
  });
})();
