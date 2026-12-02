//! The notifications of RUNIX: only what matters, where people already are.
//!
//! A server is given channels (`runix server --notify notify.yml`):
//!
//! ```yaml
//! stuck_after: 10m           # a job no online machine can run, for that long
//! slow_after: 1h             # a job that runs for that long
//! channels:
//!   - kind: slack            # webhook, slack, discord, teams, matrix
//!     url: https://hooks.slack.com/services/…
//!     events: [failed, approval, deployment, security]   # the default
//!     pipelines: [main]      # only these pipelines (all when absent)
//!     branches: [main, "release/*"]
//!   - kind: matrix
//!     url: https://matrix.example.org
//!     room: "!abc:example.org"
//!     token: "…"
//!   - kind: email
//!     url: smtps://user:password@smtp.example.org   # or smtp://host:25
//!     from: RUNIX <ci@example.org>
//!     to: [team@example.org]
//!   - kind: slack
//!     url: https://hooks.slack.com/services/…
//!     digest: daily          # or weekly: a summary instead of each event
//! ```
//!
//! Events: `failed`, `passed`, `cancelled` (a pipeline that ended), `approval` (a job
//! waits for one), `deployment` (a deployment succeeded or failed), `security` (a
//! credential found in a log or an artifact), `stuck` (a job no online machine can run,
//! for `stuck_after`), `slow` (a job that runs for `slow_after`). A channel with
//! `digest:` gets, once a day or a week, a summary of the period instead. Each channel gets them in its own format,
//! one after the other, in the order they happened.

use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

/// What happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    /// `failed`, `passed`, `cancelled`, `approval`, `deployment` or `security`.
    pub event: &'static str,
    pub title: String,
    pub text: String,
    /// Where to look.
    pub link: Option<String>,
    pub pipeline: Option<String>,
    pub branch: Option<String>,
    pub environment: Option<String>,
}

/// The events a channel gets when it does not say.
pub const DEFAULT_EVENTS: [&str; 6] = [
    "failed",
    "approval",
    "deployment",
    "security",
    "stuck",
    "slow",
];
/// Every event there is.
pub const EVENTS: [&str; 8] = [
    "failed",
    "passed",
    "cancelled",
    "approval",
    "deployment",
    "security",
    "stuck",
    "slow",
];

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A JSON document of the notification, to any address.
    Webhook,
    Slack,
    Discord,
    Teams,
    Matrix,
    /// An email, over SMTP.
    Email,
}

/// Where notifications go, and which.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub kind: Kind,
    /// The webhook (or, for Matrix, the homeserver).
    pub url: String,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub pipelines: Vec<String>,
    #[serde(default)]
    pub branches: Vec<String>,
    #[serde(default)]
    pub environments: Vec<String>,
    /// Matrix: the room, and the access token of the account that writes.
    #[serde(default)]
    pub room: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    /// Email: who it is from, and to whom.
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Vec<String>,
    /// `daily` or `weekly`: a summary of the period, instead of each event.
    #[serde(default)]
    pub digest: Option<String>,
}

impl Channel {
    /// How often its digest goes, when it has one.
    pub fn digest_every(&self) -> Option<Duration> {
        match self.digest.as_deref() {
            Some("daily") => Some(Duration::from_secs(86_400)),
            Some("weekly") => Some(Duration::from_secs(7 * 86_400)),
            _ => None,
        }
    }
}

/// What `--notify` gives a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub channels: Vec<Channel>,
    /// After how long a job no online machine can run is `stuck`.
    pub stuck_after: Duration,
    /// After how long a running job is `slow`.
    pub slow_after: Duration,
    /// The period of every digest, instead of a day or a week (for tests).
    pub digest_period: Option<Duration>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            channels: Vec::new(),
            stuck_after: Duration::from_secs(600),
            slow_after: Duration::from_secs(3600),
            digest_period: None,
        }
    }
}

/// `90s`, `10m`, `1h`: a duration.
fn duration(text: &str) -> Result<Duration, String> {
    let text = text.trim();
    let (number, unit) = text.split_at(
        text.find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len()),
    );
    let n: u64 = number
        .parse()
        .map_err(|_| format!("`{text}` is not a duration: 90s, 10m, 1h"))?;
    let seconds = match unit {
        "s" | "" => n,
        "m" => n * 60,
        "h" => n * 3600,
        _ => return Err(format!("`{text}` is not a duration: 90s, 10m, 1h")),
    };
    Ok(Duration::from_secs(seconds))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    stuck_after: Option<String>,
    #[serde(default)]
    slow_after: Option<String>,
    #[serde(default)]
    channels: Vec<Channel>,
}

/// The channels of a file, checked.
pub fn parse(text: &str) -> Result<Vec<Channel>, String> {
    settings(text).map(|s| s.channels)
}

/// The settings of a file, checked.
pub fn settings(text: &str) -> Result<Settings, String> {
    let file: File = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    let stuck_after = match &file.stuck_after {
        Some(text) => duration(text).map_err(|e| format!("stuck_after: {e}"))?,
        None => Settings::default().stuck_after,
    };
    let slow_after = match &file.slow_after {
        Some(text) => duration(text).map_err(|e| format!("slow_after: {e}"))?,
        None => Settings::default().slow_after,
    };
    for (n, c) in file.channels.iter().enumerate() {
        let at = format!("channel {}", n + 1);
        if c.kind == Kind::Email {
            if !c.url.starts_with("smtp://") && !c.url.starts_with("smtps://") {
                return Err(format!("{at}: an email url is smtp:// or smtps://"));
            }
            let from = c.from.as_deref().ok_or(format!("{at}: email needs from"))?;
            from.parse::<lettre::message::Mailbox>()
                .map_err(|e| format!("{at}: from `{from}`: {e}"))?;
            if c.to.is_empty() {
                return Err(format!("{at}: email needs to"));
            }
            for to in &c.to {
                to.parse::<lettre::message::Mailbox>()
                    .map_err(|e| format!("{at}: to `{to}`: {e}"))?;
            }
        } else if !c.url.starts_with("http://") && !c.url.starts_with("https://") {
            return Err(format!("{at}: url must be http:// or https://"));
        }
        if let Some(bad) = c.events.iter().find(|e| !EVENTS.contains(&e.as_str())) {
            return Err(format!(
                "{at}: unknown event `{bad}` (events: {})",
                EVENTS.join(", ")
            ));
        }
        for pattern in &c.branches {
            globset::Glob::new(pattern).map_err(|e| format!("{at}: branch `{pattern}`: {e}"))?;
        }
        if c.kind == Kind::Matrix && (c.room.is_none() || c.token.is_none()) {
            return Err(format!("{at}: matrix needs room and token"));
        }
        if c.digest.is_some() && c.digest_every().is_none() {
            return Err(format!("{at}: digest is daily or weekly"));
        }
    }
    Ok(Settings {
        channels: file.channels,
        stuck_after,
        slow_after,
        digest_period: None,
    })
}

/// An email of a notification.
fn email(channel: &Channel, n: &Notification) -> Result<lettre::Message, String> {
    let mut builder = lettre::Message::builder()
        .from(
            channel
                .from
                .as_deref()
                .unwrap_or_default()
                .parse()
                .map_err(|e| format!("from: {e}"))?,
        )
        .subject(format!("[RUNIX] {}", n.title));
    for to in &channel.to {
        builder = builder.to(to.parse().map_err(|e| format!("to: {e}"))?);
    }
    let mut body = format!("{}\n\n{}\n", n.title, n.text);
    if let Some(link) = &n.link {
        body.push_str(&format!("\n{link}\n"));
    }
    builder
        .header(lettre::message::header::ContentType::TEXT_PLAIN)
        .body(body)
        .map_err(|e| e.to_string())
}

fn send_email(channel: &Channel, n: &Notification) -> Result<(), String> {
    use lettre::Transport;
    let message = email(channel, n)?;
    let transport = lettre::SmtpTransport::from_url(&channel.url)
        .map_err(|e| e.to_string())?
        .timeout(Some(Duration::from_secs(15)))
        .build();
    transport
        .send(&message)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

impl Channel {
    /// Whether this channel wants that notification.
    pub fn wants(&self, n: &Notification) -> bool {
        // A digest channel gets its digests, and nothing else.
        if self.digest.is_some() || n.event == "digest" {
            return false;
        }
        let events_ok = if self.events.is_empty() {
            DEFAULT_EVENTS.contains(&n.event)
        } else {
            self.events.iter().any(|e| e == n.event)
        };
        let pipeline_ok = self.pipelines.is_empty()
            || n.pipeline
                .as_ref()
                .is_some_and(|p| self.pipelines.contains(p));
        let branch_ok = self.branches.is_empty()
            || n.branch.as_ref().is_some_and(|b| {
                self.branches.iter().any(|pattern| {
                    globset::GlobBuilder::new(pattern)
                        .literal_separator(true)
                        .build()
                        .is_ok_and(|g| g.compile_matcher().is_match(b))
                })
            });
        let environment_ok = self.environments.is_empty()
            || n.environment.is_none()
            || n.environment
                .as_ref()
                .is_some_and(|e| self.environments.contains(e));
        events_ok && pipeline_ok && branch_ok && environment_ok
    }

    /// The request this channel takes: its address and its body.
    pub fn request(&self, n: &Notification, txn: u64) -> (String, Value) {
        let link = n.link.clone().unwrap_or_default();
        match self.kind {
            Kind::Webhook => (
                self.url.clone(),
                json!({
                    "event": n.event, "title": n.title, "text": n.text, "link": n.link,
                    "pipeline": n.pipeline, "branch": n.branch, "environment": n.environment,
                }),
            ),
            Kind::Slack => {
                let mut text = format!("*{}*\n{}", n.title, n.text);
                if !link.is_empty() {
                    text.push_str(&format!("\n<{link}|Open in RUNIX>"));
                }
                (self.url.clone(), json!({ "text": text }))
            }
            Kind::Discord => {
                let mut text = format!("**{}**\n{}", n.title, n.text);
                if !link.is_empty() {
                    text.push_str(&format!("\n{link}"));
                }
                // Discord keeps 2000 characters.
                let text: String = text.chars().take(2000).collect();
                (self.url.clone(), json!({ "content": text }))
            }
            Kind::Teams => {
                // A Workflows webhook of Teams takes an Adaptive Card.
                let mut body = vec![
                    json!({ "type": "TextBlock", "text": n.title, "weight": "Bolder", "wrap": true }),
                    json!({ "type": "TextBlock", "text": n.text, "wrap": true }),
                ];
                if !link.is_empty() {
                    body.push(json!({ "type": "TextBlock", "text": format!("[Open in RUNIX]({link})"), "wrap": true }));
                }
                (
                    self.url.clone(),
                    json!({
                        "type": "message",
                        "attachments": [{
                            "contentType": "application/vnd.microsoft.card.adaptive",
                            "content": {
                                "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
                                "type": "AdaptiveCard", "version": "1.4", "body": body,
                            },
                        }],
                    }),
                )
            }
            Kind::Email => (
                self.url.clone(),
                json!({ "subject": format!("[RUNIX] {}", n.title), "text": n.text, "link": n.link }),
            ),
            Kind::Matrix => {
                let room = self.room.clone().unwrap_or_default();
                let mut text = format!("{}\n{}", n.title, n.text);
                if !link.is_empty() {
                    text.push_str(&format!("\n{link}"));
                }
                (
                    format!(
                        "{}/_matrix/client/v3/rooms/{}/send/m.room.message/runix-{txn}",
                        self.url.trim_end_matches('/'),
                        room.replace('!', "%21").replace(':', "%3A")
                    ),
                    json!({ "msgtype": "m.text", "body": text }),
                )
            }
        }
    }
}

/// Sends the notifications, one after the other, in a thread of its own.
pub struct Notifier {
    channels: Vec<Channel>,
    queue: Mutex<Option<Sender<(Channel, Notification)>>>,
}

impl Notifier {
    pub fn new(channels: Vec<Channel>) -> Notifier {
        Notifier {
            channels,
            queue: Mutex::new(None),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.channels.is_empty()
    }

    pub fn channels(&self) -> &[Channel] {
        &self.channels
    }

    /// To every channel that wants it.
    pub fn send(&self, n: &Notification) {
        let wanted: Vec<&Channel> = self.channels.iter().filter(|c| c.wants(n)).collect();
        self.enqueue(&wanted, n);
    }

    /// To one channel (a digest).
    pub fn send_to(&self, index: usize, n: &Notification) {
        if let Some(c) = self.channels.get(index) {
            self.enqueue(&[c], n);
        }
    }

    fn enqueue(&self, wanted: &[&Channel], n: &Notification) {
        if wanted.is_empty() {
            return;
        }
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        let tx = queue.get_or_insert_with(|| {
            let (tx, rx) = channel::<(Channel, Notification)>();
            std::thread::spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(15)))
                    .http_status_as_error(false)
                    .build()
                    .into();
                for (txn, (channel, n)) in rx.into_iter().enumerate() {
                    if channel.kind == Kind::Email {
                        if let Err(e) = send_email(&channel, &n) {
                            eprintln!("notification by email not sent: {e}");
                        }
                        continue;
                    }
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_nanos() as u64)
                        .wrapping_add(txn as u64);
                    let (url, body) = channel.request(&n, stamp);
                    let request = if channel.kind == Kind::Matrix {
                        agent
                            .put(&url)
                            .header(
                                "Authorization",
                                format!("Bearer {}", channel.token.clone().unwrap_or_default()),
                            )
                            .send_json(&body)
                    } else {
                        agent.post(&url).send_json(&body)
                    };
                    match request {
                        Ok(r) if r.status().is_success() => {}
                        Ok(r) => {
                            eprintln!("notification to {:?} refused: {}", channel.kind, r.status())
                        }
                        Err(e) => eprintln!("notification to {:?} not sent: {e}", channel.kind),
                    }
                }
            });
            tx
        });
        for c in wanted {
            let _ = tx.send(((*c).clone(), n.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(branch: &str) -> Notification {
        Notification {
            event: "failed",
            title: "app #3 failed".into(),
            text: "test failed at step 2".into(),
            link: Some("https://ci.example.org/pipelines/3".into()),
            pipeline: Some("app".into()),
            branch: Some(branch.into()),
            environment: None,
        }
    }

    #[test]
    fn channels_are_read_and_checked() {
        let channels = parse(
            "channels:\n  - kind: slack\n    url: https://hooks.example.org/x\n    branches: [main, \"release/*\"]\n  - kind: matrix\n    url: https://matrix.example.org\n    room: \"!r:example.org\"\n    token: t\n",
        )
        .unwrap();
        assert_eq!(channels.len(), 2);
        assert!(parse("channels:\n  - kind: slack\n    url: ftp://x\n").is_err());
        assert!(
            parse("channels:\n  - kind: slack\n    url: https://x\n    events: [everything]\n")
                .is_err()
        );
        assert!(parse("channels:\n  - kind: matrix\n    url: https://x\n").is_err());
        assert!(parse("channels:\n  - kind: pager\n    url: https://x\n").is_err());
        // Email: an SMTP address, a sender and recipients that are addresses.
        let mail = "channels:\n  - kind: email\n    url: smtp://localhost:25\n    from: RUNIX <ci@example.org>\n    to: [team@example.org]\n";
        assert_eq!(parse(mail).unwrap()[0].kind, Kind::Email);
        assert!(parse(&mail.replace("smtp://", "https://")).is_err());
        assert!(parse(&mail.replace("team@example.org", "not an address")).is_err());
        assert!(parse(&mail.replace("    to: [team@example.org]\n", "")).is_err());
        let s = settings("stuck_after: 90s\nchannels: []\n").unwrap();
        assert_eq!(s.stuck_after, Duration::from_secs(90));
        assert_eq!(
            settings("channels: []\n").unwrap().stuck_after,
            Duration::from_secs(600)
        );
        assert!(settings("stuck_after: soon\n").is_err());
        let s = settings(
            "slow_after: 30m\nchannels:\n  - kind: slack\n    url: https://x\n    digest: weekly\n",
        )
        .unwrap();
        assert_eq!(s.slow_after, Duration::from_secs(1800));
        assert_eq!(
            s.channels[0].digest_every(),
            Some(Duration::from_secs(7 * 86_400))
        );
        assert!(
            settings("channels:\n  - kind: slack\n    url: https://x\n    digest: hourly\n")
                .is_err()
        );
    }

    #[test]
    fn a_channel_takes_only_what_it_asks_for() {
        let channels = parse(
            "channels:\n  - kind: slack\n    url: https://hooks.example.org/x\n    branches: [main, \"release/*\"]\n",
        )
        .unwrap();
        let slack = &channels[0];
        assert!(slack.wants(&failed("main")));
        assert!(slack.wants(&failed("release/2")));
        assert!(!slack.wants(&failed("feature/x")));
        // `passed` is not among the default events.
        let mut passed = failed("main");
        passed.event = "passed";
        assert!(!slack.wants(&passed));
    }

    #[test]
    fn each_kind_its_format() {
        let n = failed("main");
        let channel = |kind| Channel {
            kind,
            url: "https://hooks.example.org/x".into(),
            events: Vec::new(),
            pipelines: Vec::new(),
            branches: Vec::new(),
            environments: Vec::new(),
            room: Some("!r:example.org".into()),
            token: Some("t".into()),
            from: None,
            to: Vec::new(),
            digest: None,
        };
        let (_, slack) = channel(Kind::Slack).request(&n, 1);
        assert_eq!(
            slack["text"],
            "*app #3 failed*\ntest failed at step 2\n<https://ci.example.org/pipelines/3|Open in RUNIX>"
        );
        let (_, discord) = channel(Kind::Discord).request(&n, 1);
        assert!(
            discord["content"]
                .as_str()
                .unwrap()
                .starts_with("**app #3 failed**")
        );
        let (_, teams) = channel(Kind::Teams).request(&n, 1);
        assert_eq!(
            teams["attachments"][0]["contentType"],
            "application/vnd.microsoft.card.adaptive"
        );
        let (url, matrix) = channel(Kind::Matrix).request(&n, 7);
        assert_eq!(
            url,
            "https://hooks.example.org/x/_matrix/client/v3/rooms/%21r%3Aexample.org/send/m.room.message/runix-7"
        );
        assert_eq!(matrix["msgtype"], "m.text");
        let (_, hook) = channel(Kind::Webhook).request(&n, 1);
        assert_eq!(hook["event"], "failed");
        assert_eq!(hook["branch"], "main");
    }
}
