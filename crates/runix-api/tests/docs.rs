//! `docs/api.md` against the server: its table names every route of the code, no more,
//! and every route it names is one a real server has.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use runix_runner::protocol;

const TOKEN: &str = "docs-test-token-0123456789";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(root().join(path)).unwrap()
}

/// `(METHOD, path)` of the rows of the table of `docs/api.md`.
fn documented() -> BTreeSet<(String, String)> {
    read("docs/api.md")
        .lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            let method = cells.get(1)?.strip_prefix('`')?.strip_suffix('`')?;
            let path = cells.get(2)?.strip_prefix('`')?.strip_suffix('`')?;
            Some((method.to_owned(), path.to_owned()))
        })
        .collect()
}

/// The `pub const NAME: &str = "…"` of the protocol.
fn constants() -> BTreeMap<String, String> {
    read("crates/runix-runner/src/protocol.rs")
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("pub const ")?;
            let (name, value) = rest.split_once(": &str = \"")?;
            Some((name.to_owned(), value.strip_suffix("\";")?.to_owned()))
        })
        .collect()
}

/// `(METHOD, path)` of every `.route(…)` of the source files of the server.
fn declared() -> BTreeSet<(String, String)> {
    let constants = constants();
    let mut out = BTreeSet::new();
    for file in ["src/lib.rs", "src/cluster.rs"] {
        let source =
            std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
        let mut rest = source.as_str();
        while let Some(at) = rest.find(".route(") {
            // The arguments, up to the parenthesis that closes them.
            let args = &rest[at + ".route(".len()..];
            let mut depth = 1;
            let end = args
                .char_indices()
                .find(|&(_, c)| {
                    depth += match c {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    depth == 0
                })
                .map(|(i, _)| i)
                .unwrap();
            let (path, handlers) = args[..end].split_once(',').unwrap();
            let path = path.trim();
            let path = match path.strip_prefix("protocol::") {
                Some(name) => constants[name].clone(),
                None => path.trim_matches('"').to_owned(),
            };
            for method in ["get", "post", "put", "delete", "patch"] {
                let called = handlers.match_indices(&format!("{method}(")).any(|(i, _)| {
                    i == 0 || !handlers[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_')
                });
                if called {
                    out.insert((method.to_uppercase(), path.clone()));
                }
            }
            rest = &args[end..];
        }
    }
    out
}

#[test]
fn the_api_table_names_every_route_and_no_other() {
    let (docs, code) = (documented(), declared());
    assert!(code.len() > 50, "{code:?}");
    let missing: Vec<_> = code.difference(&docs).collect();
    let extra: Vec<_> = docs.difference(&code).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "not in docs/api.md: {missing:?}\nin docs/api.md but not in the code: {extra:?}"
    );
}

#[test]
fn every_documented_route_is_served() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let data = std::env::temp_dir().join(format!("runix-docs-{}", std::process::id()));
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: true,
        limits: runix_api::Limits::NONE,
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, runix_api::router(config)).await
            })
    });
    let http: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    for (method, path) in documented() {
        // Served by the nodes of a cluster, in front of the server (see tests/cluster.rs).
        if path == protocol::NODES {
            continue;
        }
        let concrete: String = path
            .split('/')
            .map(|part| if part.starts_with('{') { "1" } else { part })
            .collect::<Vec<_>>()
            .join("/");
        let url = format!("http://{address}{concrete}");
        let auth = format!("Bearer {TOKEN}");
        let call = || match method.as_str() {
            "GET" => http.get(&url).header("Authorization", &auth).call(),
            "DELETE" => http.delete(&url).header("Authorization", &auth).call(),
            "POST" => http
                .post(&url)
                .header("Authorization", &auth)
                .content_type("application/json")
                .send("{}"),
            "PUT" => http
                .put(&url)
                .header("Authorization", &auth)
                .content_type("application/json")
                .send("{}"),
            "PATCH" => http
                .patch(&url)
                .header("Authorization", &auth)
                .content_type("application/json")
                .send("{}"),
            other => panic!("{other}"),
        };
        // A connection kept from the request before may be closed by the server as it
        // is reused: once more, on a new one.
        let mut response = call()
            .or_else(|first| {
                eprintln!("{method} {path}: {first}, once more");
                call()
            })
            .unwrap_or_else(|e| panic!("{method} {path}: {e}"));
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_string().unwrap_or_default();
        // No such route: 405 (another method), or 404 with nothing to say.
        assert!(
            status != 405 && !(status == 404 && body.is_empty()),
            "{method} {path}: {status} {body}"
        );
    }
}
