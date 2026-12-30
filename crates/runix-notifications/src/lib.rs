//! The notifications of RUNIX: only what matters, where people already are.
//!
//! A server is given channels (`runix server --notify notify.yml`):
//!
//! ```yaml
//! stuck_after: 10m           # a job no online machine can run, for that long
//! slow_after: 1h             # a job that runs for that long
//! slower_than_usual: 3       # or for that many times what it usually takes
//! alerts:                    # what raises an alert: see [`alerts`]
//!   ignore: [lab-faults]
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
//!   - kind: plugin           # a plugin of the machine of the server
//!     plugin: pager@1
//!     with: { team: infra }
//! ```
//!
//! Events: `failed`, `passed`, `cancelled` (a pipeline that ended), `approval` (a job
//! waits for one), `deployment` (a deployment succeeded or failed), `security` (a
//! credential found in a log or an artifact), `stuck` (a job no online machine can run,
//! for `stuck_after`), `slow` (a job that runs for `slow_after`, or much longer than it
//! usually does), `runner` (an agent
//! went offline, not heard from for the server's `--offline-after`, or came back
//! online), `quota` (a pipeline whose jobs wait for the quota of its organisation: as
//! many of its jobs run at once as it may), `incident` (an incident of an environment
//! opened by a failed deployment, acknowledged or resolved), `alert` (something wrong
//! with the server or its machines, by the rules of the alerts: raised, or over). A channel with
//! `digest:` gets, once a day or a week, a summary of the period instead. Each channel gets
//! them in its own format, in the order they happened, whatever the others do; what it
//! does not take because it is down is sent again, for an hour.
//!
//! A channel of kind `webhook` may send a document of its own (`body:`), with its headers
//! (`headers:`), signed (`secret:`), as Standard Webhooks has it.
//!
//! A channel of kind `plugin` runs a plugin (see `runix-plugin`) of the machine of the
//! server, found in the folders of `RUNIX_PLUGIN_PATH` when the server starts: its
//! command gets the notification as JSON on its standard input (the document of a
//! webhook) and as `RUNIX_EVENT`, `RUNIX_TITLE`, `RUNIX_TEXT`, `RUNIX_LINK`,
//! `RUNIX_PIPELINE`, `RUNIX_BRANCH` and `RUNIX_ENVIRONMENT`, its inputs as
//! `RUNIX_INPUT_*`, and has 30 seconds.

pub mod alerts;
mod deliver;
mod hook;
pub mod push;

pub use deliver::{Counts, Notifier, Waiting};

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// What happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    /// `failed`, `passed`, `cancelled`, `approval`, `deployment`, `security`, `stuck`,
    /// `slow`, `runner`, `quota`, `incident` or `alert`.
    pub event: &'static str,
    pub title: String,
    pub text: String,
    /// Where to look.
    pub link: Option<String>,
    pub pipeline: Option<String>,
    pub branch: Option<String>,
    pub environment: Option<String>,
}

/// A [`Notification`], as it is kept.
#[derive(Serialize, Deserialize)]
struct Written {
    event: String,
    title: String,
    text: String,
    link: Option<String>,
    pipeline: Option<String>,
    branch: Option<String>,
    environment: Option<String>,
}

impl From<Notification> for Written {
    fn from(n: Notification) -> Written {
        Written {
            event: n.event.to_owned(),
            title: n.title,
            text: n.text,
            link: n.link,
            pipeline: n.pipeline,
            branch: n.branch,
            environment: n.environment,
        }
    }
}

impl Serialize for Notification {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        Written::from(self.clone()).serialize(to)
    }
}

impl<'de> Deserialize<'de> for Notification {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Notification, D::Error> {
        Notification::try_from(Written::deserialize(from)?).map_err(serde::de::Error::custom)
    }
}

impl TryFrom<Written> for Notification {
    type Error = String;

    fn try_from(n: Written) -> Result<Notification, String> {
        let event = EVENTS
            .into_iter()
            .chain(["digest"])
            .find(|e| *e == n.event)
            .ok_or_else(|| format!("no event `{}`", n.event))?;
        Ok(Notification {
            event,
            title: n.title,
            text: n.text,
            link: n.link,
            pipeline: n.pipeline,
            branch: n.branch,
            environment: n.environment,
        })
    }
}

/// The events a channel gets when it does not say.
pub const DEFAULT_EVENTS: [&str; 9] = [
    "failed",
    "approval",
    "deployment",
    "security",
    "stuck",
    "slow",
    "runner",
    "incident",
    "alert",
];
/// Every event there is.
pub const EVENTS: [&str; 12] = [
    "failed",
    "passed",
    "cancelled",
    "approval",
    "deployment",
    "security",
    "stuck",
    "slow",
    "runner",
    "quota",
    "incident",
    "alert",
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
    /// A plugin of the machine of the server, run with the notification.
    Plugin,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Webhook => "webhook",
            Kind::Slack => "slack",
            Kind::Discord => "discord",
            Kind::Teams => "teams",
            Kind::Matrix => "matrix",
            Kind::Email => "email",
            Kind::Plugin => "plugin",
        }
    }
}

/// A value of an input of a plugin: text, a whole number or a boolean.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Input {
    Bool(bool),
    Int(i64),
    Text(String),
}

impl std::fmt::Display for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Input::Bool(b) => write!(f, "{b}"),
            Input::Int(n) => write!(f, "{n}"),
            Input::Text(t) => f.write_str(t),
        }
    }
}

/// The plugin of a channel, found: what runs, where, with which inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// `pager 1.2.0`.
    pub name: String,
    pub dir: std::path::PathBuf,
    pub run: String,
    /// Its inputs, as `RUNIX_INPUT_*`.
    pub env: Vec<(String, String)>,
}

/// Where notifications go, and which.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub kind: Kind,
    /// The webhook (or, for Matrix, the homeserver; for email, the SMTP server).
    #[serde(default)]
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
    /// Plugin: which, and the versions it takes (`pager`, `pager@1`).
    #[serde(default)]
    pub plugin: Option<String>,
    /// Plugin: its inputs.
    #[serde(default)]
    pub with: indexmap::IndexMap<String, Input>,
    /// Webhook: what it sends instead of the document of RUNIX; `{{title}}` and the
    /// like in its texts are what the notification says.
    #[serde(default)]
    pub body: Option<Value>,
    /// Webhook: headers it adds.
    #[serde(default)]
    pub headers: indexmap::IndexMap<String, String>,
    /// Webhook: what signs it (`whsec_…`).
    #[serde(default)]
    pub secret: Option<String>,
    /// Plugin: found by [`resolve`].
    #[serde(skip)]
    pub found: Option<Found>,
}

impl Channel {
    /// What tells it from the others from one start of the server to the next, whatever
    /// its place in the file: the hash of where it writes (an address may be a secret).
    fn key(&self) -> String {
        let place = json!([
            self.kind.name(),
            self.url,
            self.room,
            self.to,
            self.plugin,
            self.digest,
            self.events,
            self.pipelines,
            self.branches,
            self.environments,
        ]);
        let hash = <sha2::Sha256 as sha2::Digest>::digest(place.to_string());
        hash.iter().take(16).map(|b| format!("{b:02x}")).collect()
    }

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
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub channels: Vec<Channel>,
    /// After how long a job no online machine can run is `stuck`.
    pub stuck_after: Duration,
    /// After how long a running job is `slow`.
    pub slow_after: Duration,
    /// A running job is `slow` too once it runs for that many times what it usually
    /// takes; 0: whatever it takes.
    pub slower_than_usual: u32,
    /// But not before it ran for that much longer than usual.
    pub slower_by: Duration,
    /// What raises an alert.
    pub alerts: alerts::Alerts,
    /// The push services of browsers it may speak to, besides those it knows ([`push`]).
    pub push_services: Vec<String>,
    /// The period of every digest, instead of a day or a week (for tests).
    pub digest_period: Option<Duration>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            channels: Vec::new(),
            stuck_after: Duration::from_secs(600),
            slow_after: Duration::from_secs(3600),
            slower_than_usual: 3,
            slower_by: Duration::from_secs(60),
            alerts: alerts::Alerts::default(),
            push_services: Vec::new(),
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
    slower_than_usual: Option<u32>,
    #[serde(default)]
    alerts: Option<alerts::Written>,
    #[serde(default)]
    push_services: Vec<String>,
    #[serde(default)]
    channels: Vec<Channel>,
}

/// The channels of a file, checked.
pub fn parse(text: &str) -> Result<Vec<Channel>, String> {
    settings(text).map(|s| s.channels)
}

/// The settings of a file, checked.
pub fn settings(text: &str) -> Result<Settings, String> {
    // A number between quotes is that number.
    let options = serde_saphyr::options! { coerce_quoted_scalars: true };
    let file: File =
        serde_saphyr::from_str_with_options(text, options).map_err(|e| e.to_string())?;
    let stuck_after = match &file.stuck_after {
        Some(text) => duration(text).map_err(|e| format!("stuck_after: {e}"))?,
        None => Settings::default().stuck_after,
    };
    let slow_after = match &file.slow_after {
        Some(text) => duration(text).map_err(|e| format!("slow_after: {e}"))?,
        None => Settings::default().slow_after,
    };
    let slower_than_usual = match file.slower_than_usual {
        Some(1) => return Err("slower_than_usual: 2 times or more, or 0 for never".into()),
        Some(times) => times,
        None => Settings::default().slower_than_usual,
    };
    let alerts = match file.alerts {
        Some(written) => written.checked().map_err(|e| format!("alerts: {e}"))?,
        None => alerts::Alerts::default(),
    };
    for service in &file.push_services {
        push::check_service(service).map_err(|e| format!("push_services: {e}"))?;
    }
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
        } else if c.kind == Kind::Plugin {
            let plugin = c
                .plugin
                .as_deref()
                .ok_or(format!("{at}: a plugin channel needs plugin"))?;
            runix_plugin::Reference::parse(plugin).map_err(|e| format!("{at}: plugin: {e}"))?;
        } else if !c.url.starts_with("http://") && !c.url.starts_with("https://") {
            return Err(format!("{at}: url must be http:// or https://"));
        }
        if c.kind != Kind::Plugin && (c.plugin.is_some() || !c.with.is_empty()) {
            return Err(format!(
                "{at}: plugin and with are for a channel of kind plugin"
            ));
        }
        if c.kind != Kind::Webhook
            && (c.body.is_some() || !c.headers.is_empty() || c.secret.is_some())
        {
            return Err(format!(
                "{at}: body, headers and secret are for a channel of kind webhook"
            ));
        }
        if let Some(body) = &c.body {
            hook::check(body).map_err(|e| format!("{at}: body: {e}"))?;
        }
        hook::check_headers(&c.headers).map_err(|e| format!("{at}: headers: {e}"))?;
        if let Some(secret) = &c.secret {
            hook::key(secret).map_err(|e| format!("{at}: {e}"))?;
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
        slower_than_usual,
        alerts,
        push_services: file.push_services,
        ..Settings::default()
    })
}

/// Finds the plugin of each plugin channel in these folders and checks its inputs.
pub fn resolve(
    settings: &mut Settings,
    folders: &[(std::path::PathBuf, runix_plugin::Origin)],
) -> Result<(), String> {
    for (n, c) in settings.channels.iter_mut().enumerate() {
        let Some(plugin) = c.plugin.as_deref().filter(|_| c.kind == Kind::Plugin) else {
            continue;
        };
        let at = format!("channel {}", n + 1);
        let reference =
            runix_plugin::Reference::parse(plugin).map_err(|e| format!("{at}: plugin: {e}"))?;
        let found = runix_plugin::find(&reference, folders).map_err(|e| format!("{at}: {e}"))?;
        let with = c
            .with
            .iter()
            .map(|(k, v)| (k.clone(), v.to_string()))
            .collect();
        let env = runix_plugin::inputs(&found.manifest, &with).map_err(|e| format!("{at}: {e}"))?;
        c.found = Some(Found {
            name: format!("{} {}", found.manifest.name, found.manifest.version),
            dir: found.dir,
            run: found.manifest.run,
            env,
        });
    }
    Ok(())
}

/// The longest a plugin may take with a notification.
pub const PLUGIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs the plugin of a channel with a notification.
pub fn run_plugin(channel: &Channel, n: &Notification) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    let found = channel.found.as_ref().ok_or_else(|| {
        format!(
            "the plugin {} was not looked for",
            channel.plugin.as_deref().unwrap_or_default()
        )
    })?;
    let mut command = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", &found.run]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", &found.run]);
        c
    };
    let optional = |v: &Option<String>| v.clone().unwrap_or_default();
    command
        .current_dir(&found.dir)
        .envs(found.env.iter().map(|(k, v)| (k, v)))
        .env("RUNIX", "true")
        .env("RUNIX_PLUGIN_DIR", &found.dir)
        .env("RUNIX_EVENT", n.event)
        .env("RUNIX_TITLE", &n.title)
        .env("RUNIX_TEXT", &n.text)
        .env("RUNIX_LINK", optional(&n.link))
        .env("RUNIX_PIPELINE", optional(&n.pipeline))
        .env("RUNIX_BRANCH", optional(&n.branch))
        .env("RUNIX_ENVIRONMENT", optional(&n.environment))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("{} cannot start: {e}", found.name))?;
    let (_, body) = channel.request(n, 0);
    if let Some(mut stdin) = child.stdin.take() {
        // A plugin that does not read it is not a failure.
        let _ = stdin.write_all(body.to_string().as_bytes());
    }
    let mut stderr = child.stderr.take();
    let said = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_string(&mut text);
        }
        text
    });
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < PLUGIN_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} did not end within {} s: stopped",
                    found.name,
                    PLUGIN_TIMEOUT.as_secs()
                ));
            }
            Err(e) => return Err(format!("{}: {e}", found.name)),
        }
    };
    let said = said.join().unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        let last = said
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        Err(format!(
            "{} failed ({status}){}",
            found.name,
            if last.is_empty() {
                String::new()
            } else {
                format!(": {last}")
            }
        ))
    }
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

/// The TLS an address of a mail server asks for, as `SmtpTransport::from_url` reads it, with
/// these authorities; none without TLS.
fn mail_tls(
    url: &str,
    authorities: &[ureq::tls::Certificate<'static>],
) -> Result<Option<lettre::transport::smtp::client::Tls>, String> {
    use lettre::transport::smtp::client::{Certificate, CertificateStore, Tls, TlsParameters};
    let read = ureq::http::Uri::try_from(url).map_err(|e| e.to_string())?;
    let asked = |how: &str| {
        let query = read.query().unwrap_or_default();
        query
            .split('&')
            .any(|q| q.strip_prefix("tls=") == Some(how))
    };
    let kind = match read.scheme_str() {
        Some("smtps") => Tls::Wrapper,
        _ if asked("required") => Tls::Required,
        _ if asked("opportunistic") => Tls::Opportunistic,
        _ => return Ok(None),
    };
    let host = read.host().unwrap_or_default().to_owned();
    let mut parameters = TlsParameters::builder(host).certificate_store(CertificateStore::None);
    for authority in authorities {
        let one = Certificate::from_der(authority.der().to_vec()).map_err(|e| e.to_string())?;
        parameters = parameters.add_root_certificate(one);
    }
    parameters
        .build()
        .map(|p| Some(kind(p)))
        .map_err(|e| e.to_string())
}

fn send_email(channel: &Channel, n: &Notification) -> Result<(), deliver::Failure> {
    use lettre::Transport;
    let message = email(channel, n).map_err(deliver::Failure::last)?;
    let mut transport = lettre::SmtpTransport::from_url(&channel.url)
        .map_err(|e| deliver::Failure::last(e.to_string()))?;
    let authorities = runix_trust::authorities();
    if !authorities.is_empty()
        && let Some(tls) = mail_tls(&channel.url, &authorities).map_err(deliver::Failure::last)?
    {
        transport = transport.tls(tls);
    }
    let transport = transport.timeout(Some(Duration::from_secs(15))).build();
    transport
        .send(&message)
        .map(|_| ())
        .map_err(|e| deliver::Failure {
            said: e.to_string(),
            again: !e.is_permanent(),
            after: None,
        })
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
            Kind::Webhook | Kind::Plugin => (
                self.url.clone(),
                match &self.body {
                    Some(body) => hook::filled(body, n),
                    None => hook::document(n),
                },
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
        assert_eq!(settings("{}").unwrap().slower_than_usual, 3);
        assert_eq!(
            settings("slower_than_usual: 0\n")
                .unwrap()
                .slower_than_usual,
            0
        );
        assert!(settings("slower_than_usual: 1\n").is_err());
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
        // A plugin: its name and versions, no url; `plugin` only on a channel of that kind.
        let s = settings("channels:\n  - kind: plugin\n    plugin: pager@1\n    with: { team: infra, urgent: true, level: 2 }\n").unwrap();
        assert_eq!(s.channels[0].kind, Kind::Plugin);
        assert_eq!(s.channels[0].with["level"], Input::Int(2));
        let e = settings("channels:\n  - kind: plugin\n").unwrap_err();
        assert!(
            e.contains("channel 1: a plugin channel needs plugin"),
            "{e}"
        );
        let e = settings("channels:\n  - kind: plugin\n    plugin: Pager\n").unwrap_err();
        assert!(
            e.contains("channel 1: plugin: `Pager` is not a name"),
            "{e}"
        );
        let e = settings("channels:\n  - kind: slack\n    url: https://x\n    plugin: pager\n")
            .unwrap_err();
        assert!(
            e.contains("plugin and with are for a channel of kind plugin"),
            "{e}"
        );
        assert!(settings("channels:\n  - kind: slack\n").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_plugin_that_fails_says_why() {
        let dir = std::env::temp_dir().join(format!("runix-notify-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let plugin = dir.join("pager");
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(
            plugin.join("plugin.yml"),
            "name: pager\nversion: 1.0.0\nrun: read -r body; echo \"$body\" | grep -q '\"event\":\"failed\"' && echo \"no pager for $RUNIX_TITLE\" >&2; exit 4\n",
        )
        .unwrap();
        let mut s = settings("channels:\n  - kind: plugin\n    plugin: pager\n").unwrap();
        resolve(&mut s, &[(dir.clone(), runix_plugin::Origin::Machine)]).unwrap();
        let e = run_plugin(&s.channels[0], &failed("main")).unwrap_err();
        assert!(e.starts_with("pager 1.0.0 failed (exit status: 4)"), "{e}");
        assert!(e.ends_with(": no pager for app #3 failed"), "{e}");
        // One not looked for yet.
        let unresolved = settings("channels:\n  - kind: plugin\n    plugin: pager\n").unwrap();
        assert!(run_plugin(&unresolved.channels[0], &failed("main")).is_err());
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
            plugin: None,
            with: Default::default(),
            body: None,
            headers: Default::default(),
            secret: None,
            found: None,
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
        let own = "channels:\n  - kind: webhook\n    url: https://x\n    body: { summary: \"{{title}}\" }\n    headers: { X-Team: infra }\n    secret: whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw\n";
        let (_, hook) = parse(own).unwrap()[0].request(&n, 1);
        assert_eq!(hook, json!({ "summary": "app #3 failed" }));
        for (from, to, why) in [
            ("webhook", "slack", "are for a channel of kind webhook"),
            ("{{title}}", "{{name}}", "`{{name}}` is not one of event,"),
            ("X-Team", "Host", "`Host` is set by RUNIX"),
            ("whsec_M", "M", "openssl rand -base64 32"),
        ] {
            let e = parse(&own.replace(from, to)).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
    }
}
