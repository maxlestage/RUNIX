//! The notifications on their way: each channel has its own thread, so that one that
//! answers slowly, or not at all, holds back no other. What a channel does not take
//! because it is down is sent again, for an hour, in its order; what it refuses is not.
//! What is on its way can be kept ([`Notifier::waiting`]), and go on after the server
//! started again ([`Notifier::resume`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{Channel, Kind, Notification, hook, run_plugin, send_email};

/// How long after the first try a notification is given up.
const GIVEN_UP: Duration = Duration::from_secs(3600);
/// How long between two tries, at the most.
const APART: Duration = Duration::from_secs(60);
/// How many wait for a channel, at the most: those that come then are lost.
const WAITING: usize = 1000;

/// How old one kept by a server that stopped may be: later, it is news no more.
const STALE: Duration = Duration::from_secs(24 * 3600);

/// A notification on its way to a channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// The channel, by its key.
    channel: String,
    /// The same at each try, whatever server tries: whoever got it twice knows it. When it
    /// was made, in nanoseconds since 1970, or just after.
    stamp: u64,
    what: Notification,
}

impl Waiting {
    fn new(channel: &str, what: Notification) -> Waiting {
        static MADE: AtomicU64 = AtomicU64::new(0);
        Waiting {
            channel: channel.to_owned(),
            stamp: nanos_now().wrapping_add(MADE.fetch_add(1, Ordering::Relaxed)),
            what,
        }
    }
}

fn nanos_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

/// What became of the notifications of a channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub sent: u64,
    /// Refused, given up after an hour, or come while too many waited.
    pub lost: u64,
    /// Tries that failed, and were done again.
    pub again: u64,
    pub waiting: u64,
}

#[derive(Default)]
struct Counters {
    sent: AtomicU64,
    lost: AtomicU64,
    again: AtomicU64,
}

/// A channel, and what waits for it.
struct Lane {
    channel: Channel,
    key: String,
    counters: Arc<Counters>,
    queue: Mutex<Option<SyncSender<Waiting>>>,
    /// What waits, the one that is tried first.
    waiting: Arc<Mutex<Vec<Waiting>>>,
    /// Among them, those not to be tried before [`Notifier::go`].
    held: Mutex<Vec<Waiting>>,
    /// Changes when something begins or ceases to wait.
    changes: Arc<AtomicU64>,
}

fn locked<T>(what: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sends the notifications, each channel in a thread of its own, in the order they
/// happened.
pub struct Notifier {
    lanes: Vec<Lane>,
    changes: Arc<AtomicU64>,
}

/// Why a notification did not go.
pub(crate) struct Failure {
    pub said: String,
    /// Whether to send it again, and not before when.
    pub again: bool,
    pub after: Option<Duration>,
}

impl Failure {
    pub(crate) fn last(said: String) -> Failure {
        Failure {
            said,
            again: false,
            after: None,
        }
    }
}

impl Notifier {
    pub fn new(channels: Vec<Channel>) -> Notifier {
        let changes = Arc::<AtomicU64>::default();
        let mut lanes: Vec<Lane> = Vec::with_capacity(channels.len());
        for channel in channels {
            // The same one twice: the second is another.
            let mut key = channel.key();
            while lanes.iter().any(|l| l.key == key) {
                key.push('+');
            }
            lanes.push(Lane {
                channel,
                key,
                counters: Arc::default(),
                queue: Mutex::new(None),
                waiting: Arc::default(),
                held: Mutex::default(),
                changes: changes.clone(),
            });
        }
        Notifier { lanes, changes }
    }

    /// What is on its way, in its order for each channel.
    pub fn waiting(&self) -> Vec<Waiting> {
        self.lanes
            .iter()
            .flat_map(|l| locked(&l.waiting).clone())
            .collect()
    }

    /// Another number once what is on its way is not the same.
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::SeqCst)
    }

    /// Goes on with what a server that stopped had on its way, but what is too old, or for
    /// a channel that is no more.
    pub fn resume(&self, kept: Vec<Waiting>) {
        let oldest = nanos_now().saturating_sub(STALE.as_nanos() as u64);
        for w in kept.into_iter().filter(|w| w.stamp >= oldest) {
            if let Some(lane) = self.lanes.iter().find(|l| l.key == w.channel) {
                lane.wait(w.clone());
                lane.enqueue(w);
            }
        }
    }

    /// The channels, each with what tells it from the others from one start of the server
    /// to the next.
    pub fn keys(&self) -> impl Iterator<Item = (&str, &Channel)> {
        self.lanes.iter().map(|l| (l.key.as_str(), &l.channel))
    }

    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }

    pub fn channels(&self) -> impl Iterator<Item = &Channel> {
        self.lanes.iter().map(|l| &l.channel)
    }

    /// What became of the notifications of each channel, in the order of the file.
    pub fn counts(&self) -> impl Iterator<Item = (&Channel, Counts)> {
        self.lanes.iter().map(|l| {
            let read = |n: &AtomicU64| n.load(Ordering::Relaxed);
            (
                &l.channel,
                Counts {
                    sent: read(&l.counters.sent),
                    lost: read(&l.counters.lost),
                    again: read(&l.counters.again),
                    waiting: locked(&l.waiting).len() as u64,
                },
            )
        })
    }

    /// To every channel that wants it, once it may [`go`](Notifier::go).
    pub fn send(&self, n: &Notification) {
        for lane in self.lanes.iter().filter(|l| l.channel.wants(n)) {
            lane.hold(n);
        }
    }

    /// To one channel (a digest), once it may [`go`](Notifier::go).
    pub fn send_to(&self, index: usize, n: &Notification) {
        if let Some(lane) = self.lanes.get(index) {
            lane.hold(n);
        }
    }

    /// What was sent goes: to be called once it is written that it waits. One that went
    /// before would be told again, as another, by the server that starts after a kill.
    pub fn go(&self) {
        for lane in &self.lanes {
            for w in std::mem::take(&mut *locked(&lane.held)) {
                lane.enqueue(w);
            }
        }
    }
}

impl Lane {
    fn wait(&self, w: Waiting) {
        locked(&self.waiting).push(w);
        self.changes.fetch_add(1, Ordering::SeqCst);
    }

    fn hold(&self, n: &Notification) {
        let w = Waiting::new(&self.key, n.clone());
        locked(&self.held).push(w.clone());
        self.wait(w);
    }

    /// One that waits already, to be tried now.
    fn enqueue(&self, w: Waiting) {
        let mut queue = locked(&self.queue);
        let tx = queue.get_or_insert_with(|| {
            let (tx, rx) = sync_channel::<Waiting>(WAITING);
            let (channel, counters) = (self.channel.clone(), self.counters.clone());
            let (waiting, changes) = (self.waiting.clone(), self.changes.clone());
            std::thread::spawn(move || {
                let agent: ureq::Agent = runix_trust::config()
                    .timeout_global(Some(Duration::from_secs(15)))
                    .http_status_as_error(false)
                    .build()
                    .into();
                for w in rx {
                    let gone = deliver(&agent, &channel, &w, &counters);
                    locked(&waiting).retain(|other| other.stamp != w.stamp);
                    changes.fetch_add(1, Ordering::SeqCst);
                    let which = if gone { &counters.sent } else { &counters.lost };
                    which.fetch_add(1, Ordering::Relaxed);
                }
            });
            tx
        });
        if let Err(TrySendError::Full(w) | TrySendError::Disconnected(w)) = tx.try_send(w) {
            locked(&self.waiting).retain(|other| other.stamp != w.stamp);
            self.changes.fetch_add(1, Ordering::SeqCst);
            self.counters.lost.fetch_add(1, Ordering::Relaxed);
            eprintln!(
                "notification to {:?} lost, too many wait for it: {}",
                self.channel.kind, w.what.title
            );
        }
    }
}

/// Sends a notification until it is taken, refused or given up; whether it was taken.
fn deliver(agent: &ureq::Agent, channel: &Channel, w: &Waiting, counters: &Counters) -> bool {
    let (n, stamp) = (&w.what, w.stamp);
    let first = Instant::now();
    let mut apart = Duration::from_secs(1);
    loop {
        let tried = match channel.kind {
            Kind::Email => send_email(channel, n),
            Kind::Plugin => run_plugin(channel, n).map_err(Failure::last),
            _ => post(agent, channel, n, stamp),
        };
        let Err(failure) = tried else {
            return true;
        };
        let wait = failure.after.unwrap_or(apart).clamp(apart, GIVEN_UP);
        if !failure.again || first.elapsed() + wait > GIVEN_UP {
            eprintln!(
                "notification to {:?} lost: {}: {}",
                channel.kind, n.title, failure.said
            );
            return false;
        }
        eprintln!(
            "notification to {:?} not sent, again in {} s: {}",
            channel.kind,
            wait.as_secs(),
            failure.said
        );
        counters.again.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(wait);
        apart = (apart * 2).min(APART);
    }
}

/// One try over HTTP.
fn post(
    agent: &ureq::Agent,
    channel: &Channel,
    n: &Notification,
    stamp: u64,
) -> Result<(), Failure> {
    let (url, body) = channel.request(n, stamp);
    // A body that is a text goes as it is, any other as JSON.
    let (kind, bytes) = match body {
        serde_json::Value::String(text) => ("text/plain; charset=utf-8", text.into_bytes()),
        body => ("application/json", body.to_string().into_bytes()),
    };
    let mut request = if channel.kind == Kind::Matrix {
        agent.put(&url).header(
            "Authorization",
            format!("Bearer {}", channel.token.as_deref().unwrap_or_default()),
        )
    } else {
        agent.post(&url)
    };
    if !channel
        .headers
        .keys()
        .any(|h| h.eq_ignore_ascii_case("content-type"))
    {
        request = request.header("Content-Type", kind);
    }
    for (name, value) in &channel.headers {
        request = request.header(name, value);
    }
    if channel.kind == Kind::Webhook {
        let id = format!("msg_{stamp:x}");
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        request = request
            .header("webhook-id", &id)
            .header("webhook-timestamp", seconds.to_string());
        if let Some(secret) = &channel.secret {
            let key = hook::key(secret).map_err(Failure::last)?;
            request = request.header(
                "webhook-signature",
                hook::signature(&key, &id, seconds, &bytes),
            );
        }
    }
    match request.send(&bytes[..]) {
        Ok(r) if r.status().is_success() => Ok(()),
        Ok(r) => {
            let code = r.status().as_u16();
            Err(Failure {
                said: format!("answered {}", r.status()),
                again: code == 408 || code == 429 || code >= 500,
                after: r
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok()?.trim().parse().ok())
                    .map(Duration::from_secs),
            })
        }
        Err(e) => Err(Failure {
            said: e.to_string(),
            again: true,
            after: None,
        }),
    }
}
