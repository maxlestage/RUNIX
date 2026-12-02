//! The notifications of RUNIX: only what matters, where people already are.
//!
//! A server is given channels (`runix server --notify notify.yml`):
//!
//! ```yaml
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
//! ```
//!
//! Events: `failed`, `passed`, `cancelled` (a pipeline that ended), `approval` (a job
//! waits for one), `deployment` (a deployment succeeded or failed), `security` (a
//! credential found in a log or an artifact). Each channel gets them in its own format,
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
pub const DEFAULT_EVENTS: [&str; 4] = ["failed", "approval", "deployment", "security"];
/// Every event there is.
pub const EVENTS: [&str; 6] = [
    "failed",
    "passed",
    "cancelled",
    "approval",
    "deployment",
    "security",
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    channels: Vec<Channel>,
}

/// The channels of a file, checked.
pub fn parse(text: &str) -> Result<Vec<Channel>, String> {
    let file: File = serde_saphyr::from_str(text).map_err(|e| e.to_string())?;
    for (n, c) in file.channels.iter().enumerate() {
        let at = format!("channel {}", n + 1);
        if !c.url.starts_with("http://") && !c.url.starts_with("https://") {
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
    }
    Ok(file.channels)
}

impl Channel {
    /// Whether this channel wants that notification.
    pub fn wants(&self, n: &Notification) -> bool {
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

    /// To every channel that wants it.
    pub fn send(&self, n: &Notification) {
        let wanted: Vec<&Channel> = self.channels.iter().filter(|c| c.wants(n)).collect();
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
            let _ = tx.send((c.clone(), n.clone()));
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
