//! What a channel of kind `webhook` makes its own: the document it sends (`body:`), the
//! headers it adds (`headers:`), and the signature that proves where it comes from
//! (`secret:`), as [Standard Webhooks](https://www.standardwebhooks.com) has it, so that
//! the libraries that check those check these.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;

use crate::Notification;

/// What a body may name, between `{{` and `}}`.
pub const FIELDS: [&str; 7] = [
    "event",
    "title",
    "text",
    "link",
    "pipeline",
    "branch",
    "environment",
];

/// The headers a channel does not set: those of the request itself, and of the signature.
const KEPT: [&str; 7] = [
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "webhook-id",
    "webhook-timestamp",
    "webhook-signature",
];

/// The document of a notification, when the channel gives none.
pub fn document(n: &Notification) -> Value {
    json!({
        "event": n.event, "title": n.title, "text": n.text, "link": n.link,
        "pipeline": n.pipeline, "branch": n.branch, "environment": n.environment,
    })
}

/// The names a text holds between `{{` and `}}`, with where each begins and ends.
fn names(text: &str) -> Result<Vec<(usize, usize, &str)>, String> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(open) = text[at..].find("{{").map(|i| at + i) {
        let close = text[open..]
            .find("}}")
            .map(|i| open + i)
            .ok_or_else(|| format!("`{text}`: `{{{{` without `}}}}`"))?;
        found.push((open, close + 2, text[open + 2..close].trim()));
        at = close + 2;
    }
    Ok(found)
}

/// Whether a body names only what a notification has.
pub fn check(body: &Value) -> Result<(), String> {
    match body {
        Value::String(text) => match names(text)?.iter().find(|(_, _, n)| !FIELDS.contains(n)) {
            Some((_, _, name)) => Err(format!(
                "`{{{{{name}}}}}` is not one of {}",
                FIELDS.join(", ")
            )),
            None => Ok(()),
        },
        Value::Array(items) => items.iter().try_for_each(check),
        Value::Object(fields) => fields.values().try_for_each(check),
        _ => Ok(()),
    }
}

/// The headers of a channel, checked.
pub fn check_headers<'a>(
    headers: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Result<(), String> {
    for (name, value) in headers {
        ureq::http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("`{name}` is not the name of a header"))?;
        ureq::http::HeaderValue::from_str(value)
            .map_err(|_| format!("the value of `{name}` is not one of a header"))?;
        if KEPT.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(format!("`{name}` is set by RUNIX"));
        }
    }
    Ok(())
}

/// A body with what the notification says in the place of the names. A text that is one
/// name and nothing else takes its value as it is: `null` for what there is not.
pub fn filled(body: &Value, n: &Notification) -> Value {
    let all = document(n);
    fill(body, &all)
}

fn fill(body: &Value, all: &Value) -> Value {
    match body {
        Value::String(text) => {
            let Ok(names) = names(text) else {
                return body.clone();
            };
            if let [(0, end, name)] = names[..]
                && end == text.len()
            {
                return all[name].clone();
            }
            let mut out = String::new();
            let mut at = 0;
            for (from, to, name) in names {
                out.push_str(&text[at..from]);
                out.push_str(all[name].as_str().unwrap_or_default());
                at = to;
            }
            out.push_str(&text[at..]);
            Value::String(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|i| fill(i, all)).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), fill(v, all)))
                .collect::<Map<_, _>>(),
        ),
        other => other.clone(),
    }
}

/// The key of a secret: `whsec_` and 24 to 64 bytes in base64, as Standard Webhooks has
/// them.
pub fn key(secret: &str) -> Result<Vec<u8>, String> {
    let made = "`secret` is `whsec_` and 24 to 64 random bytes in base64: `echo whsec_$(openssl rand -base64 32)` makes one";
    secret
        .strip_prefix("whsec_")
        .and_then(|encoded| STANDARD.decode(encoded).ok())
        .filter(|key| (24..=64).contains(&key.len()))
        .ok_or_else(|| made.to_owned())
}

/// `webhook-signature`: the HMAC-SHA256 of the id, the time and the body.
pub fn signature(key: &[u8], id: &str, seconds: u64, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("a key of any length");
    mac.update(format!("{id}.{seconds}.").as_bytes());
    mac.update(body);
    format!("v1,{}", STANDARD.encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed() -> Notification {
        Notification {
            event: "failed",
            title: "app #3 \"failed\"".into(),
            text: "line 1\nline 2".into(),
            link: None,
            pipeline: Some("app".into()),
            branch: Some("main".into()),
            environment: None,
        }
    }

    #[test]
    fn a_body_is_filled_and_what_it_names_checked() {
        let body = json!({
            "summary": "{{title}} on {{ branch }}",
            "link": "{{link}}",
            "labels": ["ci", "{{pipeline}}", 3, true],
            "env": "in {{environment}}.",
        });
        check(&body).unwrap();
        assert_eq!(
            filled(&body, &failed()),
            json!({
                "summary": "app #3 \"failed\" on main",
                "link": null,
                "labels": ["ci", "app", 3, true],
                "env": "in .",
            })
        );
        // What the notification says is never read as a name.
        let mut sly = failed();
        sly.title = "{{text}}".into();
        assert_eq!(filled(&json!("a {{title}}"), &sly), json!("a {{text}}"));
        assert!(check(&json!(["{{titel}}"])).unwrap_err().contains("titel"));
        assert!(check(&json!("{{title")).is_err());
        assert!(check(&json!("{ {title} }")).is_ok());
    }

    #[test]
    fn the_signature_is_the_one_of_standard_webhooks() {
        // The example of its specification and libraries.
        let key = key("whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
        assert_eq!(
            signature(
                &key,
                "msg_p5jXN8AQM9LWM0D4loKWxJek",
                1_614_265_330,
                b"{\"test\": 2432232314}"
            ),
            "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE="
        );
        for bad in ["", "secret", "whsec_", "whsec_c2hvcnQ=", "whsec_???"] {
            assert!(super::key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_headers_are_headers_and_not_those_of_runix() {
        let ok = |name: &str, value: &str| {
            check_headers([(&name.to_owned(), &value.to_owned())]).is_ok()
        };
        assert!(ok("X-Team", "infra"));
        assert!(ok("Authorization", "Bearer abc"));
        assert!(!ok("X Team", "infra"));
        assert!(!ok("X-Team", "a\r\nX-Other: b"));
        assert!(!ok("Webhook-Signature", "v1,x"));
        assert!(!ok("Content-Length", "3"));
    }
}
