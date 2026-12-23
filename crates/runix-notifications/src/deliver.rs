//! The notifications on their way: each channel has its own thread, so that one that
//! answers slowly, or not at all, holds back no other. What a channel does not take
//! because it is down is sent again, for an hour, in its order; what it refuses is not.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{Channel, Kind, Notification, hook, run_plugin, send_email};

/// How long after the first try a notification is given up.
const GIVEN_UP: Duration = Duration::from_secs(3600);
/// How long between two tries, at the most.
const APART: Duration = Duration::from_secs(60);
/// How many wait for a channel, at the most: those that come then are lost.
const WAITING: usize = 1000;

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
    waiting: AtomicU64,
}

/// A channel, and what waits for it.
struct Lane {
    channel: Channel,
    counters: Arc<Counters>,
    queue: Mutex<Option<SyncSender<Notification>>>,
}

/// Sends the notifications, each channel in a thread of its own, in the order they
/// happened.
pub struct Notifier {
    lanes: Vec<Lane>,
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
        Notifier {
            lanes: channels
                .into_iter()
                .map(|channel| Lane {
                    channel,
                    counters: Arc::default(),
                    queue: Mutex::new(None),
                })
                .collect(),
        }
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
                    waiting: read(&l.counters.waiting),
                },
            )
        })
    }

    /// To every channel that wants it.
    pub fn send(&self, n: &Notification) {
        for lane in self.lanes.iter().filter(|l| l.channel.wants(n)) {
            lane.enqueue(n);
        }
    }

    /// To one channel (a digest).
    pub fn send_to(&self, index: usize, n: &Notification) {
        if let Some(lane) = self.lanes.get(index) {
            lane.enqueue(n);
        }
    }
}

impl Lane {
    fn enqueue(&self, n: &Notification) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        let tx = queue.get_or_insert_with(|| {
            let (tx, rx) = sync_channel::<Notification>(WAITING);
            let (channel, counters) = (self.channel.clone(), self.counters.clone());
            std::thread::spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(15)))
                    .http_status_as_error(false)
                    .build()
                    .into();
                for n in rx {
                    let gone = deliver(&agent, &channel, &n, &counters);
                    counters.waiting.fetch_sub(1, Ordering::Relaxed);
                    let which = if gone { &counters.sent } else { &counters.lost };
                    which.fetch_add(1, Ordering::Relaxed);
                }
            });
            tx
        });
        self.counters.waiting.fetch_add(1, Ordering::Relaxed);
        if let Err(TrySendError::Full(n) | TrySendError::Disconnected(n)) = tx.try_send(n.clone()) {
            self.counters.waiting.fetch_sub(1, Ordering::Relaxed);
            self.counters.lost.fetch_add(1, Ordering::Relaxed);
            eprintln!(
                "notification to {:?} lost, too many wait for it: {}",
                self.channel.kind, n.title
            );
        }
    }
}

/// Sends a notification until it is taken, refused or given up; whether it was taken.
fn deliver(agent: &ureq::Agent, channel: &Channel, n: &Notification, counters: &Counters) -> bool {
    // The same at each try: whoever got it twice knows it.
    static MADE: AtomicU64 = AtomicU64::new(0);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
        .wrapping_add(MADE.fetch_add(1, Ordering::Relaxed));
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
