//! The badge of a branch: an SVG image of the result of its last pipeline, for a
//! README, as Travis CI serves one.
//!
//! `GET /badge.svg?branch=main` shows the last pipeline of `main` that ended (one still
//! running does not change it): `passing`, `failing`, `cancelled`, `waiting` (for an
//! approval), `simulated`, or `unknown` when none ended yet. `pipeline=NAME` keeps the
//! pipelines of that name; `label=TEXT` changes the left half (`build`). The pipelines
//! of pull requests are not counted: a badge shows its branch.
//!
//! A badge says only that; still, it is read with a token of the server that may read
//! (in the header, or `token=` in its address, for an image), unless the server serves
//! them to everybody (`--public-badges`). With a token limited to projects, the badge
//! is of their pipelines only.

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use runix_auth::Permission;
use runix_executor::Outcome;

use crate::{Shared, refuse, view};

/// What a badge says, and its colour.
pub(crate) fn message(outcome: Option<Outcome>) -> (&'static str, &'static str) {
    match outcome {
        Some(Outcome::Passed) => ("passing", "#4c1"),
        Some(Outcome::Failed) => ("failing", "#e05d44"),
        Some(Outcome::Cancelled) => ("cancelled", "#9f9f9f"),
        Some(Outcome::Waiting) => ("waiting", "#dfb317"),
        Some(Outcome::Hybrid) => ("simulated", "#dfb317"),
        None => ("unknown", "#9f9f9f"),
    }
}

pub(crate) async fn badge(
    State(server): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    // Served to everybody, it is of any project; otherwise of those of the token.
    let mut reader = None;
    if !server.rules().public_badges {
        let token = crate::bearer(&headers)
            .map(|t| t.into_owned())
            .or_else(|| query.get("token").cloned());
        reader = token
            .and_then(|t| server.identity(&t))
            .filter(|who| who.role.can(Permission::Read));
        if reader.is_none() {
            return refuse(
                StatusCode::UNAUTHORIZED,
                "a token of the server is needed (or `token=` in the address of the badge)",
            )
            .into_response();
        }
    }
    let branch = query.get("branch").filter(|b| !b.is_empty());
    let name = query.get("pipeline").filter(|n| !n.is_empty());
    let outcome = {
        let inner = server.inner.lock().await;
        inner
            .pipelines
            .iter()
            .rev()
            .filter(|p| p.pull_request.is_none())
            .filter(|p| {
                reader
                    .as_ref()
                    .is_none_or(|who| who.covers(&p.source.repository))
            })
            // A job run to be debugged, or built again alone, says nothing of its branch.
            .filter(|p| !p.plan.jobs.iter().any(|j| j.debug))
            .filter(|p| !p.alone())
            .filter(|p| branch.is_none_or(|b| p.branch.as_ref() == Some(b)))
            .filter(|p| name.is_none_or(|n| &p.plan.name == n))
            .find_map(|p| view(p).outcome)
    };
    let label = query
        .get("label")
        .filter(|l| !l.is_empty())
        .map_or("build", String::as_str);
    let (text, colour) = message(outcome);
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml;charset=utf-8"),
            // Always asked again: an image cached by a forge would go on saying the last
            // result it saw.
            (header::CACHE_CONTROL, "no-cache, no-store, max-age=0"),
        ],
        svg(label, text, colour),
    )
        .into_response()
}

/// The width of a text in Verdana 11 px (the font of the badges), near enough.
fn width(text: &str) -> u32 {
    let tenths: u32 = text
        .chars()
        .map(|c| match c {
            'i' | 'j' | 'l' | '.' | ',' | ':' | ';' | '\'' | '!' | '|' => 30,
            'f' | 'r' | 't' | ' ' | 'I' | '(' | ')' | '[' | ']' | '-' => 42,
            'm' | 'w' | 'M' | 'W' => 98,
            'A'..='Z' => 75,
            _ => 66,
        })
        .sum();
    tenths.div_ceil(10)
}

/// Text in XML.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A badge: the label on grey, the message on its colour.
pub(crate) fn svg(label: &str, message: &str, colour: &str) -> String {
    let label: String = label.chars().take(40).collect();
    let left = width(&label) + 10;
    let right = width(message) + 10;
    let total = left + right;
    let (l, m) = (escape(&label), escape(message));
    let (lx, mx) = (left * 5, left * 10 + right * 5);
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{total}" height="20" role="img" aria-label="{l}: {m}"><title>{l}: {m}</title><linearGradient id="s" x2="0" y2="100%"><stop offset="0" stop-color="#bbb" stop-opacity=".1"/><stop offset="1" stop-opacity=".1"/></linearGradient><clipPath id="r"><rect width="{total}" height="20" rx="3" fill="#fff"/></clipPath><g clip-path="url(#r)"><rect width="{left}" height="20" fill="#555"/><rect x="{left}" width="{right}" height="20" fill="{colour}"/><rect width="{total}" height="20" fill="url(#s)"/></g><g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" text-rendering="geometricPrecision" font-size="110"><text x="{lx}" y="150" fill="#010101" fill-opacity=".3" transform="scale(.1)">{l}</text><text x="{lx}" y="140" transform="scale(.1)">{l}</text><text x="{mx}" y="150" fill="#010101" fill-opacity=".3" transform="scale(.1)">{m}</text><text x="{mx}" y="140" transform="scale(.1)">{m}</text></g></svg>"##
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_badge_is_svg_with_its_texts_escaped() {
        let badge = svg("a<b>&\"c\"", "passing", "#4c1");
        assert!(badge.starts_with("<svg "), "{badge}");
        assert!(
            badge.contains("a&lt;b&gt;&amp;&quot;c&quot;: passing"),
            "{badge}"
        );
        assert!(!badge.contains("a<b>"), "{badge}");
        // Wider texts make a wider badge.
        let narrow = svg("build", "passing", "#4c1");
        let wide = svg("integration tests", "passing", "#4c1");
        let w = |s: &str| {
            s.split("width=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .parse::<u32>()
                .unwrap()
        };
        assert!(w(&wide) > w(&narrow) + 40, "{} {}", w(&wide), w(&narrow));
    }
}
