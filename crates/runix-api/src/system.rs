//! The log of the server itself: what it reports through `tracing` (the database that
//! fails, a forge that refuses a status, a node of a cluster that takes the lead, a
//! release published…), its last [`SYSTEM_LOG`] events kept in memory to be read from
//! the API, the web interface and `runix server logs`, as it writes them on its standard
//! error.

use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::Mutex;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use runix_executor::Stream;
use runix_runner::protocol::Line;
use tracing::field::{Field, Visit};

use crate::{Shared, refuse};

/// The events of the server it keeps.
pub const SYSTEM_LOG: usize = 1000;

static EVENTS: Mutex<VecDeque<Line>> = Mutex::new(VecDeque::new());

/// A `tracing` layer that keeps the events of the server, each a line
/// `LEVEL target: message key=value…`; installed by `runix server` with the one that
/// writes them on its standard error, behind the same filter (`--log-level`).
pub struct SystemLog;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for SystemLog {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let meta = event.metadata();
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut text = format!("{:<5} {}: {}", meta.level(), meta.target(), fields.message);
        for (key, value) in fields.rest {
            let _ = write!(text, " {key}={value}");
        }
        keep(Line::now(Stream::Runix, text));
    }
}

/// Keeps a line of the log of the server.
fn keep(line: Line) {
    if let Ok(mut events) = EVENTS.lock() {
        if events.len() >= SYSTEM_LOG {
            events.pop_front();
        }
        events.push_back(line);
    }
}

/// The lines kept, oldest first.
pub fn lines() -> Vec<Line> {
    EVENTS
        .lock()
        .map(|e| e.iter().cloned().collect())
        .unwrap_or_default()
}

#[derive(Default)]
struct Fields {
    message: String,
    rest: Vec<(&'static str, String)>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_owned();
        } else if value.contains(char::is_whitespace) || value.is_empty() {
            self.rest.push((field.name(), format!("{value:?}")));
        } else {
            self.rest.push((field.name(), value.to_owned()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.rest.push((field.name(), format!("{value:?}")));
        }
    }
}

/// `GET /api/v1/system/log`: the log of the server, as the log of a job is given
/// (`?timestamps=`, `?level=`, `?format=jsonl`).
pub(crate) async fn log(State(_): State<Shared>, Query(asked): Query<crate::LogText>) -> Response {
    let how = match asked.rendering() {
        Ok(how) => how,
        Err(e) => return refuse(StatusCode::BAD_REQUEST, e).into_response(),
    };
    (
        [(axum::http::header::CONTENT_TYPE, crate::log_type(how))],
        crate::log_text(&lines(), 0, how),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn the_events_of_the_server_are_kept_as_lines_of_their_level() {
        let subscriber = tracing_subscriber::registry().with(SystemLog);
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: "runix::forge", url = "https://x/y", "status not reported");
            tracing::error!("database write failed: {}", "connection refused");
            tracing::info!(target: "runix::http", method = "GET", status = 200u16, millis = 1.5, "request");
        });
        // Another test fills the same log: these lines are found, not counted.
        let lines = lines();
        let find = |text: &str| {
            lines
                .iter()
                .find(|l| l.text == text)
                .unwrap_or_else(|| panic!("no `{text}`"))
        };
        use crate::levels::{Level, level};
        for (text, wanted) in [
            (
                "WARN  runix::forge: status not reported url=https://x/y",
                Level::Warning,
            ),
            (
                "ERROR runix_api::system::tests: database write failed: connection refused",
                Level::Error,
            ),
            (
                "INFO  runix::http: request method=GET status=200 millis=1.5",
                Level::Info,
            ),
        ] {
            let line = find(text);
            assert_eq!(level(line), wanted, "{text}");
            assert!(line.at.is_some() && line.stream == Stream::Runix);
        }
    }

    #[test]
    fn only_the_last_events_are_kept() {
        for n in 0..SYSTEM_LOG + 5 {
            keep(Line::now(Stream::Runix, format!("event {n}")));
        }
        let lines = lines();
        assert_eq!(lines.len(), SYSTEM_LOG);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert!(texts.contains(&format!("event {}", SYSTEM_LOG + 4).as_str()));
        assert!(!texts.contains(&"event 0"));
    }
}
