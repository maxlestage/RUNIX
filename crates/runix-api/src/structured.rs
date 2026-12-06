//! Structured logs: a line that is a JSON object, as programs write them (`tracing`,
//! `slog`, pino, logrus, zap, structlog…), read as its level, its message and its other
//! fields; and a log given as structured data, a JSON object a line.

use runix_executor::Stream;
use runix_runner::protocol::LogEntry;
use serde_json::{Map, Value};

use crate::levels::Level;

/// The keys a level is found under, then those of a message.
const LEVEL: [&str; 4] = ["level", "severity", "lvl", "log.level"];
const MESSAGE: [&str; 3] = ["msg", "message", "event"];

/// The fields of a line that is a JSON object.
pub(crate) fn object(text: &str) -> Option<Map<String, Value>> {
    let t = text.trim();
    if !t.starts_with('{') || !t.ends_with('}') {
        return None;
    }
    match serde_json::from_str(t) {
        Ok(Value::Object(fields)) => Some(fields),
        _ => None,
    }
}

/// The level its fields say: a name (`warn`, `ERROR`, `critical`…) or a number as pino
/// writes it (10 trace … 60 fatal).
pub(crate) fn level(fields: &Map<String, Value>) -> Option<Level> {
    let value = LEVEL.iter().find_map(|k| fields.get(*k))?;
    if let Some(n) = value.as_u64() {
        return Some(match n {
            0..=29 => Level::Debug,
            30..=39 => Level::Info,
            40..=49 => Level::Warning,
            _ => Level::Error,
        });
    }
    match value.as_str()?.to_ascii_lowercase().as_str() {
        "error" | "err" | "fatal" | "critical" | "crit" | "panic" | "alert" | "emergency"
        | "emerg" => Some(Level::Error),
        "warning" | "warn" => Some(Level::Warning),
        "info" | "notice" | "information" => Some(Level::Info),
        "debug" | "trace" | "verbose" => Some(Level::Debug),
        _ => None,
    }
}

/// Its message, and its other fields (all but its level and its message).
pub(crate) fn split(fields: &Map<String, Value>) -> (Option<String>, Map<String, Value>) {
    let key = MESSAGE
        .iter()
        .find(|k| fields.get(**k).is_some_and(Value::is_string));
    let message = key.and_then(|k| fields.get(*k)?.as_str().map(str::to_owned));
    let rest = fields
        .iter()
        .filter(|(k, _)| Some(&k.as_str()) != key && !LEVEL.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    (message, rest)
}

/// A field's value as it is shown: a string as it is, anything else as JSON.
pub(crate) fn shown(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Line `number` (from 1) of a log as structured data.
pub(crate) fn entry(number: usize, line: &runix_runner::protocol::Line) -> LogEntry {
    let parsed = object(&crate::ui::plain(&line.text));
    let (message, fields) = match &parsed {
        Some(fields) => {
            let (message, rest) = split(fields);
            (message, Some(rest))
        }
        None => (None, None),
    };
    LogEntry {
        number,
        stream: line.stream,
        at: line.at,
        level: crate::levels::level(line).name().to_owned(),
        text: line.text.clone(),
        message,
        fields,
        job: None,
    }
}

/// The name of a stream as a log shows it.
pub(crate) fn stream_name(stream: Stream) -> &'static str {
    match stream {
        Stream::Runix => "runix",
        Stream::Stdout => "out",
        Stream::Stderr => "err",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_json_line_is_read_as_its_level_message_and_fields() {
        let fields =
            object(r#"  {"level":"WARN","msg":"slow query","ms":812,"db":"main"}"#).unwrap();
        assert_eq!(level(&fields), Some(Level::Warning));
        let (message, rest) = split(&fields);
        assert_eq!(message.as_deref(), Some("slow query"));
        assert_eq!(
            rest.keys().map(String::as_str).collect::<Vec<_>>(),
            ["db", "ms"]
        );
        assert_eq!(shown(&rest["ms"]), "812");
        assert_eq!(shown(&rest["db"]), "main");
        // pino: levels as numbers.
        assert_eq!(
            level(&object(r#"{"level":50,"msg":"x"}"#).unwrap()),
            Some(Level::Error)
        );
        assert_eq!(
            level(&object(r#"{"level":20}"#).unwrap()),
            Some(Level::Debug)
        );
        // Other keys a level or a message are found under.
        let gcp = object(r#"{"severity":"CRITICAL","message":"down"}"#).unwrap();
        assert_eq!(level(&gcp), Some(Level::Error));
        assert_eq!(split(&gcp).0.as_deref(), Some("down"));
        let ecs = object(r#"{"log.level":"debug","event":"tick"}"#).unwrap();
        assert_eq!(level(&ecs), Some(Level::Debug));
        assert_eq!(split(&ecs).0.as_deref(), Some("tick"));
        // No level, no message: fields only.
        let plain = object(r#"{"a":1}"#).unwrap();
        assert_eq!((level(&plain), split(&plain).0), (None, None));
        // Not objects.
        for text in [
            "[1,2]",
            "{not json}",
            "{\"a\":1} trailing",
            "plain text",
            "{",
        ] {
            assert_eq!(object(text), None, "{text}");
        }
    }
}
