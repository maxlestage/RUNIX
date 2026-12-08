//! `GET /api/v1/openapi.json`: the API described as an OpenAPI 3.1 document (spec §18),
//! made from the table of `docs/api.md` — the very table a test holds to the routes the
//! server declares, so the document names every route, no more. Each operation has its
//! method and path, its path parameters, what it does (the text of the table, in
//! CommonMark), who may call it (the scheme of its credentials, and the permission the
//! table says) and a tag (`pipelines`, `agents`, `registry`…). Anyone may read it: it
//! says what the server can do, never what it holds.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

/// The table of the routes, as the documentation has it.
const TABLE: &str = include_str!("../../../docs/api.md");

/// A row of the table.
struct Row<'a> {
    method: &'a str,
    path: &'a str,
    who: &'a str,
    what: &'a str,
}

fn rows() -> impl Iterator<Item = Row<'static>> {
    TABLE.lines().filter_map(|line| {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        let tick = |s: &'static str| s.strip_prefix('`')?.strip_suffix('`');
        Some(Row {
            method: tick(cells.get(1)?)?,
            path: tick(cells.get(2)?)?,
            who: cells.get(3)?,
            what: cells.get(4)?,
        })
    })
}

/// The schemes of the credentials, by name.
fn schemes() -> Value {
    json!({
        "token": {
            "type": "http",
            "scheme": "bearer",
            "description": "A token of the server (`Authorization: Bearer TOKEN`); its role gives its permissions"
        },
        "agent": {
            "type": "http",
            "scheme": "bearer",
            "description": "The secret an agent was given when it registered"
        },
        "basic": {
            "type": "http",
            "scheme": "basic",
            "description": "A token of the server as the password, any user"
        },
        "raw": {
            "type": "apiKey",
            "in": "header",
            "name": "Authorization",
            "description": "A token of the server as the whole header, as package tools send an API key"
        },
        "query": {
            "type": "apiKey",
            "in": "query",
            "name": "token",
            "description": "A token of the server in the address"
        },
        "session": {
            "type": "apiKey",
            "in": "cookie",
            "name": "runix_session",
            "description": "The session of the web interface, made by signing in with a token"
        }
    })
}

/// Who may call it, as requirements of OpenAPI (any one of them): none for what anyone
/// may reach, or what checks its own credential (a code, a signature, a token in the
/// body).
fn security(who: &str) -> Value {
    let one = |name: &str| json!({ name: [] });
    let mut any = Vec::new();
    if who.starts_with("agent") {
        any.push(one("agent"));
    } else if who.contains("web session") && !who.contains("token") {
        any.push(one("session"));
    } else if who.starts_with("token") {
        if who.contains("Basic") {
            any.push(one("basic"));
        }
        if who.contains("raw") {
            any.push(one("raw"));
        }
        if !who.contains("Basic") && !who.contains("raw") {
            any.push(one("token"));
        }
        if who.contains("web session") {
            any.push(one("session"));
        }
        if who.contains("`token=`") {
            any.push(one("query"));
        }
        // A server may serve it to anyone (`--public-badges`).
        if who.contains("none with") {
            any.push(json!({}));
        }
    }
    Value::Array(any)
}

/// What it is about: the first part of its path (`/api/v1/pipelines/…`: `pipelines`).
fn tag(path: &str) -> String {
    let rest = path.strip_prefix("/api/v1/").unwrap_or(path);
    let first = rest.trim_start_matches('/').split('/').next().unwrap_or("");
    let first = first.split('.').next().unwrap_or("");
    match first {
        // The container registry speaks the distribution API of OCI.
        "v2" => "registry".into(),
        "" | "ui" | "login" | "logout" => "web".into(),
        first if first.starts_with('{') => "web".into(),
        first => first.into(),
    }
}

/// The path as OpenAPI writes it: `{*rest}` (the rest of the path, slashes and all)
/// becomes `{rest}`; and its parameters.
fn path(path: &str) -> (String, Vec<Value>) {
    let mut out = String::new();
    let mut parameters = Vec::new();
    let mut rest = path;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        out += &rest[..open];
        let name = &rest[open + 1..open + close];
        let (name, description) = match name.strip_prefix('*') {
            Some(name) => (name, "The rest of the path, its slashes included"),
            None => (name, ""),
        };
        out += &format!("{{{name}}}");
        let mut parameter = json!({
            "name": name,
            "in": "path",
            "required": true,
            "schema": { "type": "string" },
        });
        if !description.is_empty() {
            parameter["description"] = description.into();
        }
        parameters.push(parameter);
        rest = &rest[open + close + 1..];
    }
    out += rest;
    (out, parameters)
}

/// Its summary: the first clause of what it does, as plain text.
fn summary(what: &str) -> String {
    let plain = what.replace('`', "");
    let end = [": ", "; ", ". ", " ("]
        .iter()
        .filter_map(|cut| plain.find(cut))
        .min()
        .unwrap_or(plain.len());
    let mut summary = plain[..end].trim().to_owned();
    if summary.chars().count() > 100 {
        summary = summary.chars().take(99).collect::<String>() + "…";
    }
    summary
}

/// A name for its operation, the same in every version of the document.
fn operation_id(method: &str, path: &str) -> String {
    let mut id = method.to_ascii_lowercase();
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.ends_with('_') {
            id.push('_');
        }
    }
    id.trim_end_matches('_').to_owned()
}

/// The document.
pub(crate) fn document() -> Value {
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for row in rows() {
        let (path, parameters) = path(row.path);
        let mut operation = json!({
            "operationId": operation_id(row.method, row.path),
            "summary": summary(row.what),
            "description": format!("{}\n\nWho: {}.", row.what, row.who.replace('`', "")),
            "tags": [tag(row.path)],
            "security": security(row.who),
            "responses": {
                "default": {
                    "description": "Its answer: JSON for the API, else what the route serves; a refusal says why in plain text, with its status (400, 401, 403, 404, 409, 429…)"
                }
            },
        });
        if !parameters.is_empty() {
            operation["parameters"] = Value::Array(parameters);
        }
        paths
            .entry(path)
            .or_default()
            .insert(row.method.to_ascii_lowercase(), operation);
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "RUNIX",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "The API of a RUNIX server: pipelines, jobs, agents, artifacts, releases, registries, secrets, environments, deployments, tokens, teams, projects. The events as they happen are a WebSocket, or server-sent events with `Accept: text/event-stream`: `GET /api/v1/events`.",
        },
        "servers": [{ "url": "/" }],
        "components": { "securitySchemes": schemes() },
        "paths": paths,
    })
}

/// `GET /api/v1/openapi.json`.
pub(crate) async fn serve() -> Response {
    static TEXT: OnceLock<String> = OnceLock::new();
    let text = TEXT.get_or_init(|| document().to_string());
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        text.as_str(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_its_parameters_and_its_name() {
        let (p, parameters) = path("/api/v1/pipelines/{pipeline}/jobs/{job}/log");
        assert_eq!(p, "/api/v1/pipelines/{pipeline}/jobs/{job}/log");
        assert_eq!(parameters.len(), 2);
        assert_eq!(parameters[1]["name"], "job");
        let (p, parameters) = path("/registry/npm/{*rest}");
        assert_eq!(p, "/registry/npm/{rest}");
        assert_eq!(parameters[0]["required"], true);
        assert_eq!(
            operation_id("GET", "/api/v1/pipelines/{pipeline}"),
            "get_api_v1_pipelines_pipeline"
        );
        assert_eq!(tag("/api/v1/pipelines/{pipeline}/cancel"), "pipelines");
        assert_eq!(tag("/registry/cargo/api/v1/crates"), "registry");
        assert_eq!(tag("/"), "web");
        assert_eq!(tag("/badge.svg"), "badge");
        assert_eq!(tag("/v2/{*rest}"), "registry");
        assert_eq!(tag("/ui.css"), "web");
        assert_eq!(tag("/api/v1/openapi.json"), "openapi");
    }

    #[test]
    fn who_may_call_it() {
        assert_eq!(security("token"), json!([{ "token": [] }]));
        assert_eq!(security("token (`debug`)"), json!([{ "token": [] }]));
        assert_eq!(security("agent"), json!([{ "agent": [] }]));
        assert_eq!(security("web session (admin)"), json!([{ "session": [] }]));
        assert_eq!(
            security("token or web session"),
            json!([{ "token": [] }, { "session": [] }])
        );
        assert_eq!(
            security("token (raw, or Basic with any user)"),
            json!([{ "basic": [] }, { "raw": [] }])
        );
        assert_eq!(
            security("token, or `token=` in the query (none with `--public-badges`)"),
            json!([{ "token": [] }, { "query": [] }, {}])
        );
        for none in [
            "none",
            "its code",
            "webhook signature",
            "registration token",
        ] {
            assert_eq!(security(none), json!([]), "{none}");
        }
        assert_eq!(
            summary("The pipelines, the oldest first; filtered by `?project=`"),
            "The pipelines, the oldest first"
        );
    }
}
