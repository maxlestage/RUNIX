//! `GET /api/v1/openapi.json` on a real server: an OpenAPI 3.1 document a parser of
//! OpenAPI reads, naming every route of `docs/api.md` (the table the routes are held
//! to) with its path parameters and who may call it; and its operations are served.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use oas3::spec::{ObjectOrReference, ParameterIn};
use runix_runner::protocol;

const TOKEN: &str = "openapi-test-token-0123456789";

fn serve() -> String {
    let data = std::env::temp_dir().join(format!("runix-openapi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: true,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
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
    address
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

/// `(METHOD, path)` of the rows of the table of `docs/api.md`, written as OpenAPI writes
/// a path (`{*rest}`: `{rest}`).
fn documented() -> BTreeSet<(String, String)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join("docs/api.md"))
        .unwrap()
        .lines()
        .filter_map(|line| {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            let method = cells.get(1)?.strip_prefix('`')?.strip_suffix('`')?;
            let path = cells.get(2)?.strip_prefix('`')?.strip_suffix('`')?;
            Some((method.to_owned(), path.replace("{*", "{")))
        })
        .collect()
}

#[test]
fn the_api_describes_itself_as_openapi() {
    let server = serve();
    // Anyone may read it: no token.
    let mut response = http()
        .get(format!("{server}{}", protocol::OPENAPI))
        .call()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"].to_str().unwrap(),
        "application/json"
    );
    let text = response.body_mut().read_to_string().unwrap();
    let spec = oas3::from_json(&text).unwrap();
    assert_eq!(spec.validate_version().unwrap().to_string(), "3.1.0");
    assert_eq!(spec.info.title, "RUNIX");

    // Every route of the table, no more.
    let described: BTreeSet<(String, String)> = spec
        .operations()
        .map(|(path, method, _)| (method.as_str().to_owned(), path))
        .collect();
    assert_eq!(described, documented());
    assert!(described.contains(&("GET".into(), protocol::OPENAPI.into())));

    let schemes: HashSet<String> = spec
        .components
        .as_ref()
        .unwrap()
        .security_schemes
        .keys()
        .cloned()
        .collect();
    let mut ids = HashSet::new();
    for (path, method, operation) in spec.operations() {
        let id = operation.operation_id.clone().unwrap();
        assert!(ids.insert(id.clone()), "{id} twice");
        assert!(operation.summary.as_deref().is_some_and(|s| !s.is_empty()));
        assert!(
            operation
                .description
                .as_deref()
                .unwrap()
                .contains("\n\nWho: ")
        );
        assert_eq!(operation.tags.len(), 1, "{method} {path}");
        assert!(operation.responses.as_ref().is_some_and(|r| !r.is_empty()));
        // Each parameter of its path declared, required, and no other.
        let templated: BTreeSet<&str> = path
            .split('{')
            .skip(1)
            .map(|p| p.split('}').next().unwrap())
            .collect();
        let declared: BTreeSet<String> = operation
            .parameters
            .iter()
            .map(|p| match p {
                ObjectOrReference::Object(p) => {
                    assert!(matches!(p.location, ParameterIn::Path));
                    assert_eq!(p.required, Some(true));
                    p.name.clone()
                }
                ObjectOrReference::Ref { .. } => panic!("a reference"),
            })
            .collect();
        assert_eq!(
            declared,
            templated.iter().map(|s| s.to_string()).collect(),
            "{method} {path}"
        );
        // Who may call it: schemes the document defines.
        for requirement in &operation.security {
            for name in requirement.0.keys() {
                assert!(schemes.contains(name), "{name} in {method} {path}");
            }
        }
    }
    let security = |method: &str, path: &str| -> Vec<Vec<String>> {
        spec.operation(&method.parse().unwrap(), path)
            .unwrap_or_else(|| panic!("{method} {path}"))
            .security
            .iter()
            .map(|r| r.0.keys().cloned().collect())
            .collect()
    };
    assert_eq!(security("GET", protocol::PIPELINES), [["token"]]);
    assert_eq!(security("POST", "/api/v1/agents/heartbeat"), [["agent"]]);
    assert_eq!(security("GET", "/pipelines/{pipeline}"), [["session"]]);
    assert!(security("GET", "/health").is_empty());
    assert!(security("POST", "/api/v1/agents/register").is_empty());
    let cancel = spec
        .operation(
            &"POST".parse().unwrap(),
            "/api/v1/pipelines/{pipeline}/cancel",
        )
        .unwrap();
    assert_eq!(cancel.tags, ["pipelines"]);
    assert_eq!(
        cancel.operation_id.as_deref(),
        Some("post_api_v1_pipelines_pipeline_cancel")
    );

    // What it describes is served: each `GET` of the API that needs a token and no
    // parameter answers the token, not 404 nor 405.
    let mut called = 0;
    for (path, method, operation) in spec.operations() {
        let token_only = operation.security.iter().any(|r| r.0.contains_key("token"));
        // The nodes: served by the nodes of a cluster only.
        if method != "GET"
            || !path.starts_with("/api/v1/")
            || path.contains('{')
            || !token_only
            || path == protocol::NODES
        {
            continue;
        }
        let code = http()
            .get(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .status()
            .as_u16();
        assert!(code != 404 && code != 405, "{path}: {code}");
        called += 1;
    }
    assert!(called > 20, "{called}");
}
