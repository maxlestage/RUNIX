//! The phones and the computers told by their browser, the page closed or not: whoever
//! signed in there asks for it on the page of the notifications, and chooses of what. A
//! device is told what its owner may see, as long as they may: the token it was asked with
//! revoked, or limited to other projects, it is told no more, or of those.
//!
//! How a browser is told: [`runix_notifications::push`]. The key the server signs with is
//! made from its signing key: the nodes that share the folder have the same.

use std::collections::BinaryHeap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Json};
use runix_auth::Identity;
use runix_notifications::push::{self, Browser, Keys, Sender, Told, Way};
use serde::{Deserialize, Serialize};

use crate::ui::Opened;
use crate::{Server, Shared, refuse};

/// How many devices one person has, at the most, and how many there are.
const EACH: usize = 20;
const MOST: usize = 1000;
/// How long a device asked for with an identity provider is told after its owner was last
/// seen there: the server learns no other way that they left.
const UNSEEN: Duration = Duration::from_secs(30 * 24 * 3600);
/// How long a message is tried, and how long between two tries at the most.
const GIVEN_UP: Duration = Duration::from_secs(3600);
const APART: Duration = Duration::from_secs(300);
/// How many are told at once, and how many messages wait at the most.
const AT_ONCE: usize = 4;
const WAITING: usize = 5000;
/// The most of a title, and of a text: a phone shows a few lines.
const TITLE: usize = 200;
const TEXT: usize = 600;

/// The cookie that says which one a browser is, to sign out: the session it was asked from
/// may be over since.
pub(crate) const COOKIE: &str = "runix_device";

/// What the database keeps of them, by name.
pub(crate) const DEVICES: &str = "devices";

/// A browser to tell, and whose it is.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Device {
    /// The start of the SHA-256 of its address.
    id: String,
    browser: Browser,
    /// What it is told of.
    events: Vec<String>,
    /// `Safari on iPhone`.
    name: String,
    who: Identity,
    /// What the session it was asked from was opened with, and whether that is an identity
    /// provider, as for the session.
    opened_with: [u8; 32],
    provider: bool,
    /// The SHA-256 of the cookie of that session: signing out ends both.
    session: [u8; 32],
    /// The key of the server it was asked with: it takes no other.
    key: String,
    /// When its owner was last seen there, in milliseconds since 1970.
    seen: u64,
    /// Why it was not told, the last time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trouble: Option<String>,
}

#[derive(Default)]
struct Known {
    all: Vec<Device>,
    changes: u64,
    saved: u64,
}

/// A message on its way.
struct Message {
    device: String,
    /// With what its owner had signed in.
    opened_with: [u8; 32],
    browser: Browser,
    said: Vec<u8>,
    urgent: bool,
    topic: String,
    first: Instant,
    at: Instant,
    apart: Duration,
}

// The first to go is the greatest.
impl Ord for Message {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other.at.cmp(&self.at)
    }
}
impl PartialOrd for Message {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Message {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
    }
}
impl Eq for Message {}

#[derive(Default)]
struct Queue {
    waiting: BinaryHeap<Message>,
    telling: usize,
    counts: Counts,
}

/// What became of the messages.
#[derive(Clone, Copy, Default)]
pub(crate) struct Counts {
    pub(crate) sent: u64,
    pub(crate) lost: u64,
    pub(crate) again: u64,
}

pub(crate) struct Devices {
    /// Or why there is none.
    sender: Result<Sender, String>,
    known: Mutex<Known>,
    queue: Mutex<Queue>,
    more: Condvar,
}

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

fn id_of(endpoint: &str) -> String {
    let sha = crate::hash(endpoint);
    sha[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// `text`, cut after `most` characters; those a screen does not show are spaces.
fn cut(text: &str, most: usize) -> String {
    let text = text.replace(|c: char| c.is_control() && c != '\n', " ");
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text,
    }
}

/// What a browser says it is, in a few words.
fn named(agent: &str) -> String {
    let first = |of: &[(&'static str, &'static str)]| {
        of.iter()
            .find(|(mark, _)| agent.contains(mark))
            .map(|f| f.1)
    };
    // In this order: each says it is those after it as well.
    let browser = first(&[
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("SamsungBrowser", "Samsung Internet"),
        ("Firefox/", "Firefox"),
        ("FxiOS", "Firefox"),
        ("CriOS", "Chrome"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
        ("AppleWebKit", "Safari"),
    ]);
    let system = first(&[
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("CrOS", "ChromeOS"),
        ("Macintosh", "Mac"),
        ("Windows", "Windows"),
        ("Linux", "Linux"),
    ]);
    match (browser, system) {
        (Some(b), Some(s)) => format!("{b} on {s}"),
        (Some(one), None) | (None, Some(one)) => one.to_owned(),
        (None, None) => "a browser".to_owned(),
    }
}

impl Devices {
    pub(crate) fn new(
        signing: &Result<runix_secrets::SigningKey, String>,
        public_url: Option<&str>,
    ) -> Arc<Devices> {
        // Whom a push service may ask: some refuse one that nobody could reach.
        let contact = public_url
            .filter(|url| url.starts_with("https://"))
            .unwrap_or(env!("CARGO_PKG_REPOSITORY"));
        Arc::new(Devices {
            sender: (signing.as_ref())
                .map_err(Clone::clone)
                .and_then(|key| Sender::new(&key.derived("web push"), contact)),
            known: Mutex::default(),
            queue: Mutex::default(),
            more: Condvar::new(),
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        locked(&self.known).all.is_empty()
    }

    /// How many there are, how many messages wait, and what became of the others.
    pub(crate) fn counts(&self) -> (usize, usize, Counts) {
        let known = locked(&self.known).all.len();
        let queue = locked(&self.queue);
        (known, queue.waiting.len(), queue.counts)
    }

    /// Those the database has; not those of another key, that take nothing from this one.
    pub(crate) fn resume(&self, kept: Option<serde_json::Value>) {
        let (Some(kept), Ok(sender)) = (kept, &self.sender) else {
            return;
        };
        match serde_json::from_value::<Vec<Device>>(kept) {
            Ok(mut all) => {
                all.retain(|d| d.key == sender.public());
                locked(&self.known).all = all;
            }
            Err(e) => tracing::error!("what was kept of the devices to tell: {e}"),
        }
    }

    /// What the database does not have yet, and its number.
    pub(crate) fn unsaved(&self) -> Option<(serde_json::Value, u64)> {
        let known = locked(&self.known);
        (known.changes != known.saved)
            .then(|| serde_json::to_value(&known.all).ok())
            .flatten()
            .map(|all| (all, known.changes))
    }

    pub(crate) fn saved(&self, number: u64) {
        locked(&self.known).saved = number;
    }

    /// Whoever signs out is not told there any more: on the browser that says it is the
    /// device `this`, or the one that asked with this session.
    pub(crate) fn signed_out(&self, session: &[u8; 32], this: Option<&str>) {
        let mut known = locked(&self.known);
        let before = known.all.len();
        (known.all).retain(|d| !crate::same(&d.session, session) && Some(d.id.as_str()) != this);
        if known.all.len() != before {
            known.changes += 1;
        }
    }

    fn enqueue(self: &Arc<Self>, message: Message) {
        let mut queue = locked(&self.queue);
        // What it is still tried to be told of the same thing is no longer so.
        (queue.waiting).retain(|m| m.device != message.device || m.topic != message.topic);
        if queue.waiting.len() >= WAITING {
            queue.counts.lost += 1;
            return;
        }
        queue.waiting.push(message);
        if queue.telling < AT_ONCE.min(queue.waiting.len()) {
            queue.telling += 1;
            let devices = self.clone();
            std::thread::spawn(move || devices.work());
        }
        drop(queue);
        self.more.notify_one();
    }

    /// Tells what waits, each in its time, until nothing does.
    fn work(&self) {
        let agent: ureq::Agent = runix_trust::config()
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        loop {
            let mut message = {
                let mut queue = locked(&self.queue);
                loop {
                    let Some(first) = queue.waiting.peek() else {
                        queue.telling -= 1;
                        return;
                    };
                    let left = first.at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break queue.waiting.pop().expect("the one just seen");
                    }
                    queue = (self.more.wait_timeout(queue, left))
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            };
            let Ok(sender) = &self.sender else { continue };
            // Forgotten since, or somebody else's: it says nothing to them.
            let still = (locked(&self.known).all.iter())
                .any(|d| d.id == message.device && d.opened_with == message.opened_with);
            if !still {
                locked(&self.queue).counts.lost += 1;
                continue;
            }
            let way = Way {
                urgent: message.urgent,
                topic: Some(&message.topic),
            };
            match sender.tell(&agent, &message.browser, &message.said, way) {
                Told::Yes => {
                    self.became(&message, None);
                    locked(&self.queue).counts.sent += 1;
                }
                Told::Gone => {
                    let mut known = locked(&self.known);
                    known.all.retain(|d| d.id != message.device);
                    known.changes += 1;
                    drop(known);
                    locked(&self.queue).counts.lost += 1;
                }
                Told::Later(why, after) => {
                    let wait = after.unwrap_or(message.apart).max(message.apart);
                    if message.first.elapsed() + wait > GIVEN_UP {
                        self.became(&message, Some(why));
                        locked(&self.queue).counts.lost += 1;
                        continue;
                    }
                    message.at = Instant::now() + wait;
                    message.apart = (message.apart * 2).min(APART);
                    let mut queue = locked(&self.queue);
                    queue.counts.again += 1;
                    queue.waiting.push(message);
                }
                Told::Refused(why) => {
                    self.became(&message, Some(why));
                    locked(&self.queue).counts.lost += 1;
                }
            }
        }
    }

    fn became(&self, message: &Message, trouble: Option<String>) {
        if let Some(why) = &trouble {
            tracing::warn!("the device {} was not told: {why}", message.device);
        }
        let mut known = locked(&self.known);
        let known = &mut *known;
        if let Some(d) = known.all.iter_mut().find(|d| d.id == message.device)
            && d.trouble != trouble
        {
            d.trouble = trouble;
            known.changes += 1;
        }
    }

    fn say(self: &Arc<Self>, device: &Device, said: &Said, urgent: bool) {
        let now = Instant::now();
        // The service reads it: with what only that browser knows, it says nothing.
        let topic = crate::hash(&format!("{} {}", device.browser.keys.auth, said.tag));
        self.enqueue(Message {
            device: device.id.clone(),
            opened_with: device.opened_with,
            browser: device.browser.clone(),
            said: serde_json::to_vec(said).unwrap_or_default(),
            urgent,
            // 32 characters of base64url at the most.
            topic: topic[..16].iter().map(|b| format!("{b:02x}")).collect(),
            first: now,
            at: now,
            apart: Duration::from_secs(5),
        });
    }
}

/// What a device is told, as its worker reads it.
#[derive(Serialize)]
struct Said<'a> {
    title: String,
    text: String,
    path: &'a str,
    /// One of the same takes its place on the screen.
    tag: &'a str,
}

/// Whose device it is, as they are now; none when it is to be told no more.
fn owner(server: &Server, d: &Device) -> Option<Identity> {
    if !d.provider {
        return server.holder(&d.opened_with);
    }
    let providers = [
        server.config.oidc.as_ref().map(crate::ui::provider),
        server.config.github.as_ref().map(crate::ui::provider),
    ];
    let unseen = crate::epoch_millis(SystemTime::now()).saturating_sub(d.seen);
    (providers.contains(&Some(d.opened_with)) && unseen < crate::millis(UNSEEN))
        .then(|| d.who.clone())
}

/// Tells the devices of what the server noticed, those whose owners may see it.
pub(crate) fn tell(server: &Server, notice: &crate::notify::Notice) {
    if server.devices.is_empty() || server.retired() {
        return;
    }
    let n = &notice.notification;
    let mut known = locked(&server.devices.known);
    let before = known.all.len();
    let mut to = Vec::new();
    known.all.retain(|d| {
        let Some(who) = owner(server, d) else {
            return false;
        };
        if d.events.iter().any(|e| e == n.event) && crate::notify::may_see(&who, notice) {
            to.push(d.clone());
        }
        true
    });
    if known.all.len() != before {
        known.changes += 1;
    }
    drop(known);
    let said = Said {
        title: cut(&n.title, TITLE),
        text: cut(&n.text, TEXT),
        path: notice.path.as_deref().unwrap_or("/notifications"),
        tag: &notice.key,
    };
    // Those somebody is waited for.
    let urgent = !matches!(n.event, "passed" | "cancelled" | "quota" | "slow");
    for device in &to {
        server.devices.say(device, &said, urgent);
    }
}

/// What the script of the page asks.
#[derive(Deserialize)]
pub(crate) struct Asked {
    endpoint: String,
    #[serde(default)]
    keys: Option<Keys>,
    /// What it is to be told of.
    #[serde(default)]
    events: Vec<String>,
    /// It is only back on the page: what it is told of already.
    #[serde(default)]
    again: bool,
    /// It is to be told no more.
    #[serde(default)]
    stop: bool,
}

/// `POST /notifications/devices`: this browser is to be told, or no more.
pub(crate) async fn set(
    State(server): State<Shared>,
    headers: HeaderMap,
    Json(asked): Json<Asked>,
) -> Response {
    let mut inner = server.inner.lock().await;
    let Some((who, opened, session)) = crate::ui::opened(&server, &mut inner, &headers) else {
        return refuse(StatusCode::UNAUTHORIZED, "sign in first").into_response();
    };
    let id = id_of(&asked.endpoint);
    let answer = changed(&server, &headers, asked, (who, opened, session));
    server.persist_quietly(&mut inner).await;
    match answer {
        Ok(events) => {
            let mut response = Json(serde_json::json!({ "events": events })).into_response();
            let cookie =
                format!("{COOKIE}={id}; HttpOnly; SameSite=Strict; Path=/logout; Max-Age=31536000");
            if let Ok(cookie) = HeaderValue::try_from(cookie) {
                response.headers_mut().append(header::SET_COOKIE, cookie);
            }
            response
        }
        Err((code, why)) => refuse(code, why).into_response(),
    }
}

fn changed(
    server: &Shared,
    headers: &HeaderMap,
    asked: Asked,
    (who, opened, session): (Identity, Opened, [u8; 32]),
) -> Result<Vec<String>, (StatusCode, String)> {
    let sender = (server.devices.sender.as_ref())
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.clone()))?;
    let bad = |why: String| (StatusCode::BAD_REQUEST, why);
    let id = id_of(&asked.endpoint);
    let mut known = locked(&server.devices.known);
    let at = known.all.iter().position(|d| d.id == id);
    if asked.stop {
        // Whoever knows its address is on it.
        if let Some(at) = at {
            known.all.remove(at);
            known.changes += 1;
        }
        return Ok(Vec::new());
    }
    let browser = Browser {
        endpoint: asked.endpoint,
        keys: (asked.keys).ok_or_else(|| bad("this browser gave no keys".to_owned()))?,
    };
    (browser.check(&server.config.notify.push_services)).map_err(bad)?;
    let events = match (asked.again, at) {
        (true, Some(at)) => known.all[at].events.clone(),
        (true, None) => {
            let why = "this device is not told of anything";
            return Err((StatusCode::NOT_FOUND, why.to_owned()));
        }
        (false, _) => asked.events,
    };
    let kinds = runix_notifications::EVENTS;
    let events: Vec<String> = (kinds.iter())
        .filter(|kind| events.iter().any(|e| e == *kind))
        .map(|kind| (*kind).to_owned())
        .collect();
    if events.is_empty() {
        return Err(bad(format!(
            "of what is it to be told? {}",
            kinds.join(", ")
        )));
    }
    let agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let (opened_with, provider) = match opened {
        Opened::Token(with) => (with, false),
        Opened::Provider(with) => (with, true),
    };
    // Whoever is signed in there now is told, and nobody else.
    let device = Device {
        id,
        browser,
        events: events.clone(),
        name: named(agent.unwrap_or_default()),
        who,
        opened_with,
        provider,
        session,
        key: sender.public().to_owned(),
        seen: crate::epoch_millis(SystemTime::now()),
        trouble: None,
    };
    match at {
        Some(at) => known.all[at] = device.clone(),
        None => {
            let theirs = (known.all.iter())
                .filter(|d| d.who.name == device.who.name)
                .count();
            if theirs >= EACH || known.all.len() >= MOST {
                let why = "there are too many devices already: forget some of them";
                return Err((StatusCode::CONFLICT, why.to_owned()));
            }
            known.all.push(device.clone());
        }
    }
    known.changes += 1;
    drop(known);
    if !asked.again {
        let hello = Said {
            title: "RUNIX tells this device".to_owned(),
            text: format!("Of: {}.", events.join(", ")),
            path: "/notifications",
            tag: "runix",
        };
        server.devices.say(&device, &hello, true);
    }
    Ok(events)
}

#[derive(Deserialize)]
pub(crate) struct Forget {
    id: String,
}

/// `POST /notifications/devices/forget`: one of the devices of whoever asks, lost or left
/// aside, is told no more.
pub(crate) async fn forget(
    State(server): State<Shared>,
    headers: HeaderMap,
    Form(asked): Form<Forget>,
) -> Response {
    let mut inner = server.inner.lock().await;
    let Some(who) = crate::ui::session(&server, &mut inner, &headers) else {
        return crate::ui::to_login();
    };
    {
        let mut known = locked(&server.devices.known);
        let before = known.all.len();
        (known.all).retain(|d| !(d.id == asked.id && d.who.name == who.name));
        if known.all.len() != before {
            known.changes += 1;
        }
    }
    server.persist_quietly(&mut inner).await;
    Redirect::to("/notifications").into_response()
}

/// The part of the page of the notifications about the devices of `who`.
pub(crate) fn section(server: &Server, who: &Identity) -> String {
    use std::fmt::Write;
    let esc = crate::ui::esc;
    let Ok(sender) = &server.devices.sender else {
        return String::new();
    };
    let mut out = format!(
        "<h2 id=\"on-this-device\">On this device</h2><p class=\"sub\" id=\"device-said\" role=\"status\">A phone or a computer is told even when this page is closed: its browser needs JavaScript for it.</p><form id=\"device\" class=\"actions\" data-key=\"{}\" hidden><div class=\"ticks\">",
        esc(sender.public())
    );
    for kind in runix_notifications::EVENTS {
        let ticked = runix_notifications::DEFAULT_EVENTS.contains(&kind);
        let _ = write!(
            out,
            "<label><input type=\"checkbox\" name=\"event\" value=\"{kind}\"{}> {kind}</label>",
            if ticked { " checked" } else { "" }
        );
    }
    out.push_str("</div><div class=\"row\"><button>Notify this device</button><button type=\"button\" class=\"quiet\" id=\"device-off\" hidden>Stop</button></div></form>");
    let known = locked(&server.devices.known);
    let mut theirs = (known.all.iter())
        .filter(|d| d.who.name == who.name)
        .peekable();
    if theirs.peek().is_some() {
        out.push_str("<h2>Your devices</h2><ul class=\"list\">");
        for d in theirs {
            let _ = write!(
                out,
                "<li class=\"card\"><div class=\"row\"><span class=\"name\">{}</span><form method=\"post\" action=\"/notifications/devices/forget\"><input type=\"hidden\" name=\"id\" value=\"{}\"><button class=\"quiet\">Forget</button></form></div><p class=\"meta\">{} · last seen {}{}</p></li>",
                esc(&d.name),
                esc(&d.id),
                esc(&d.events.join(", ")),
                esc(&crate::guard::iso8601(d.seen / 1000)),
                match &d.trouble {
                    Some(why) => format!(
                        " · <span class=\"error\">not told the last time: {}</span>",
                        esc(why)
                    ),
                    None => String::new(),
                }
            );
        }
        out.push_str("</ul>");
    }
    out.push_str("<script src=\"/device.js\" defer></script>");
    out
}

fn served(kind: &'static str, keep: &'static str, body: impl IntoResponse) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(keep));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

const SCRIPT: &str = "text/javascript; charset=utf-8";

/// `GET /device.js`: the script of the page of the notifications.
pub(crate) async fn script() -> Response {
    served(SCRIPT, "no-cache", include_str!("web/device.js"))
}

/// `GET /worker.js`: what the browser runs when it is told something.
pub(crate) async fn worker() -> Response {
    served(SCRIPT, "no-cache", include_str!("web/worker.js"))
}

/// `GET /manifest.webmanifest`: what makes the interface an application of the phone.
pub(crate) async fn manifest() -> Response {
    let icon = |name: &str, side: u32, purpose: &str| {
        serde_json::json!({ "src": format!("/icons/{name}"), "sizes": format!("{side}x{side}"),
            "type": "image/png", "purpose": purpose })
    };
    let manifest = serde_json::json!({
        "id": "/", "start_url": "/", "scope": "/", "name": "RUNIX", "short_name": "RUNIX",
        "description": "The pipelines, the approvals and the deployments of this server.",
        "display": "standalone", "background_color": "#06090b", "theme_color": "#06090b",
        "icons": [icon("icon-192.png", 192, "any"), icon("icon-512.png", 512, "any"),
            icon("icon-maskable-512.png", 512, "maskable")],
    });
    served(
        "application/manifest+json",
        "public, max-age=3600",
        manifest.to_string(),
    )
}

/// `GET /icons/{name}`.
pub(crate) async fn icon(Path(name): Path<String>) -> Response {
    macro_rules! icons {
        ($($name:literal),+) => {
            match name.as_str() {
                $($name => &include_bytes!(concat!("../../../public/icons/", $name))[..],)+
                _ => return refuse(StatusCode::NOT_FOUND, "no such icon").into_response(),
            }
        };
    }
    let bytes = icons!(
        "icon-192.png",
        "icon-512.png",
        "icon-maskable-512.png",
        "apple-touch-icon.png"
    );
    served("image/png", "public, max-age=86400", bytes)
}

/// The most a message has to hold is a message.
const _: () = assert!((TITLE + TEXT) * 4 < push::LONGEST);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_is_named_in_a_few_words() {
        for (agent, name) in [
            (
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148",
                "Safari on iPhone",
            ),
            (
                "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Mobile Safari/537.36",
                "Chrome on Android",
            ),
            (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0",
                "Edge on Windows",
            ),
            (
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:146.0) Gecko/20100101 Firefox/146.0",
                "Firefox on Mac",
            ),
            ("curl/8", "a browser"),
        ] {
            assert_eq!(named(agent), name);
        }
    }

    #[test]
    fn a_text_is_cut_between_characters() {
        assert_eq!(cut("été", 3), "été");
        assert_eq!(cut("été chaud", 4), "été…");
        // Whatever it says, the message fits.
        for one in ["\u{1}", "\"", "\n", "🚀"] {
            let long = one.repeat(10_000);
            let said = Said {
                title: cut(&long, TITLE),
                text: cut(&long, TEXT),
                path: "/pipelines/1",
                tag: "pipeline:1",
            };
            assert!(serde_json::to_vec(&said).unwrap().len() < push::LONGEST);
        }
    }
}
