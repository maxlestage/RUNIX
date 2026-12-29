//! What `/api/v1` promises: `docs/api-v1.json` holds its routes and the fields of its
//! answers, taken from a real server that ran a real pipeline. This test asks the server of
//! today for the same, and fails when a route or a field is gone, or has another type.
//! What is new is added to the file with:
//!
//! ```sh
//! RUNIX_CONTRACT=write cargo test -p runix-sdk --test contract
//! ```
//!
//! which never takes anything out of it. A field whose name ends with `?` may be absent (a
//! machine that does not measure it).
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use runix_sdk::{Client, Method, Outcome, Pipeline};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const TOKEN: &str = "contract-test-token-0123456789";

#[derive(Default, Serialize, Deserialize)]
struct Contract {
    /// `GET /api/v1/pipelines`, each with who may ask.
    routes: BTreeMap<String, String>,
    /// The shape of the answer of a `GET`.
    answers: BTreeMap<String, Value>,
}

fn file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/api-v1.json")
}

/// The fields of a value and their types; the elements of a list, together.
fn shape(value: &Value) -> Value {
    match value {
        Value::Null => json!("any"),
        Value::Bool(_) => json!("boolean"),
        Value::Number(_) => json!("number"),
        Value::String(_) => json!("string"),
        Value::Array(items) => {
            let mut all = json!("any");
            for (i, item) in items.iter().enumerate() {
                let one = shape(item);
                all = if i == 0 { one } else { together(&all, &one) };
            }
            json!([all])
        }
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, v)| (name.clone(), shape(v)))
                .collect(),
        ),
    }
}

/// Two elements of a list: what only one of them has may be absent.
fn together(a: &Value, b: &Value) -> Value {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            let bare = |m: &Map<String, Value>| -> BTreeMap<String, (bool, Value)> {
                m.iter()
                    .map(|(k, v)| {
                        let name = k.trim_end_matches('?').to_owned();
                        (name, (k.ends_with('?'), v.clone()))
                    })
                    .collect()
            };
            let (a, b) = (bare(a), bare(b));
            let names: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            let mut out = Map::new();
            for name in names {
                let (optional, value) = match (a.get(name), b.get(name)) {
                    (Some((x, v)), Some((y, w))) => (*x || *y, together(v, w)),
                    (Some((_, v)), None) | (None, Some((_, v))) => (true, v.clone()),
                    (None, None) => continue,
                };
                let mark = if optional { "?" } else { "" };
                out.insert(format!("{name}{mark}"), value);
            }
            Value::Object(out)
        }
        (Value::Array(a), Value::Array(b)) => json!([together(&a[0], &b[0])]),
        (a, b) if a == b => a.clone(),
        (Value::String(any), other) | (other, Value::String(any)) if any == "any" => other.clone(),
        // A state, whose detail is a word or an object.
        _ => json!("varies"),
    }
}

/// What the answer lacks of what was promised.
fn broken(at: &str, promised: &Value, answer: &Value, out: &mut Vec<String>) {
    match (promised, answer) {
        (Value::String(any), _) if any == "any" || any == "varies" => {}
        // Nothing to tell from: a field with no value now, a list with nothing in it.
        (_, Value::Null) => {}
        (Value::Object(fields), Value::Object(got)) => {
            for (name, promised) in fields {
                let bare = name.trim_end_matches('?');
                match got.get(bare) {
                    Some(value) => broken(&format!("{at}.{bare}"), promised, value, out),
                    None if name.ends_with('?') => {}
                    None => out.push(format!("{at}.{bare} is gone")),
                }
            }
        }
        (Value::Array(of), Value::Array(items)) => {
            for item in items {
                broken(&format!("{at}[]"), &of[0], item, out);
            }
        }
        (promised, answer) if *promised == shape(answer) => {}
        (promised, answer) => out.push(format!("{at} was {promised}, it is {answer}")),
    }
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-contract-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn serve() -> String {
    let app = runix_api::router(runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
        lab: true,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        oidc: None,
        github: None,
        bucket: None,
        notify: runix_notifications::Settings::default(),
    });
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
                axum::serve(listener, app).await
            })
    });
    address
}

#[test]
fn the_first_version_of_the_api_keeps_its_routes_and_its_fields() {
    let server = serve();
    let runix = Client::new(&server, TOKEN);
    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
            projects: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    // One of each thing the API shows.
    let repo = temp("repo").join("acme/app");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(
        repo.join("report.xml"),
        "<testsuite name=\"s\"><testcase name=\"a\" classname=\"s\" time=\"0.1\"/><testcase name=\"b\" classname=\"s\" time=\"0.1\"><skipped/></testcase></testsuite>\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("broken.xml"),
        "<testsuite name=\"s\"><testcase name=\"a\" classname=\"s\" time=\"0.1\"><failure message=\"no\"/></testcase></testsuite>\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let submit = |workflow: &str| {
        let pipeline = Pipeline::of(repo.display().to_string(), &commit)
            .workflow(workflow)
            .branch("main");
        let id = runix.submit(&pipeline).unwrap();
        runix.wait(id, Duration::from_secs(60)).unwrap()
    };
    let done = submit(
        "name: main\njobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo program > app\n      - artifact: { upload: app, name: app }\n  test:\n    runner: linux\n    needs: [build]\n    steps:\n      - checkout\n      - tests: report.xml\n      - run: printf 'SF:a.rs\\nDA:1,1\\nDA:2,0\\nend_of_record\\n' > lcov.info\n      - coverage: lcov.info\n",
    );
    assert_eq!(done.outcome, Some(Outcome::Passed), "{done:?}");
    let failed = submit(
        "name: main\njobs:\n  test:\n    runner: linux\n    steps:\n      - run: echo 'fatal, no such file' >&2 && exit 2\n      - tests: broken.xml\n",
    );
    assert_eq!(failed.outcome, Some(Outcome::Failed));
    let again = runix.replay(done.id).unwrap();
    runix.wait(again, Duration::from_secs(60)).unwrap();
    let send = |method: Method, path: &str, body: Value| {
        runix
            .send::<Value>(method, path, &body)
            .unwrap_or_else(|e| panic!("{path}: {e}"))
    };
    use Method::{Post, Put};
    send(
        Post,
        "/api/v1/releases",
        json!({ "version": "1.0.0", "pipeline": done.id, "notes": "The first." }),
    );
    send(Post, "/api/v1/releases/1.0.0/publish", json!({}));
    send(
        Put,
        "/api/v1/secrets/KEY",
        json!({ "repository": "acme/app", "value": "a value" }),
    );
    send(
        Post,
        "/api/v1/tokens",
        json!({ "name": "eve", "role": "viewer" }),
    );
    send(Post, "/api/v1/invitations", json!({ "role": "viewer" }));
    send(
        Put,
        "/api/v1/teams/backend",
        json!({ "role": "developer", "projects": ["acme/*"] }),
    );
    send(
        Put,
        "/api/v1/runner-groups/macs",
        json!({ "organisations": ["acme"], "projects": [] }),
    );
    send(
        Put,
        "/api/v1/organisations/acme/quota",
        json!({ "jobs": 3 }),
    );
    send(
        Post,
        "/api/v1/projects",
        json!({ "repository": "acme/new" }),
    );

    // A release deployed, and a deployment that fails: its incident.
    for (environment, command) in [("staging", "true"), ("broken", "false")] {
        send(
            Put,
            &format!("/api/v1/environments/{environment}"),
            json!({
                "name": environment, "strategy": "rolling", "instances": 1,
                "deploy": command, "runner": "linux",
            }),
        );
        let asked = runix.deploy(environment, "1.0.0").unwrap();
        runix
            .wait_deployment(asked.deployment.id, Duration::from_secs(60))
            .unwrap();
    }

    // Its routes, as it describes them; then what each `GET` answers.
    let described: Value = runix.get("/api/v1/openapi.json").unwrap();
    let mut routes = BTreeMap::new();
    for (path, methods) in described["paths"].as_object().unwrap() {
        if !path.starts_with("/api/v1/") {
            continue;
        }
        for (method, operation) in methods.as_object().unwrap() {
            if !["get", "post", "put", "delete", "patch"].contains(&method.as_str()) {
                continue;
            }
            let who = operation["security"][0]
                .as_object()
                .and_then(|s| s.keys().next().cloned())
                .unwrap_or_else(|| "anyone".into());
            routes.insert(format!("{} {path}", method.to_uppercase()), who);
        }
    }
    let mut answers = BTreeMap::new();
    for route in routes.keys() {
        let Some(path) = route.strip_prefix("GET ") else {
            continue;
        };
        // Those that stream, or answer something else than JSON.
        if path.contains("*")
            || ["/events", "/openapi.json"]
                .iter()
                .any(|p| path.ends_with(p))
        {
            continue;
        }
        let failing = path.ends_with("/diagnosis");
        let named = if path.starts_with("/api/v1/artifacts") {
            "app"
        } else if path.starts_with("/api/v1/organisations") {
            "acme"
        } else if path.starts_with("/api/v1/environments") {
            "staging"
        } else {
            "none"
        };
        let pipeline = if path.ends_with("/compare") && path.contains("{pipeline}") {
            again
        } else if failing {
            failed.id
        } else {
            done.id
        };
        let asked = path
            .replace("{pipeline}", &pipeline.to_string())
            .replace("{job}", "0")
            .replace("{version}", "1.0.0")
            .replace("{other}", "1.0.0")
            .replace("{agent}", "machine-a")
            .replace("{id}", "1")
            .replace("{name}", named);
        // What needs something this server has not (a database, a cluster…) says so.
        let Ok(text) = runix.text(&asked) else {
            continue;
        };
        if let Ok(answer) = serde_json::from_str::<Value>(&text) {
            answers.insert(route.clone(), answer);
        }
    }
    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    let known: Contract = std::fs::read_to_string(file())
        .map(|text| serde_json::from_str(&text).unwrap())
        .unwrap_or_default();
    if std::env::var("RUNIX_CONTRACT").as_deref() == Ok("write") {
        let mut next = known;
        for (route, who) in routes {
            next.routes.entry(route).or_insert(who);
        }
        for (route, answer) in &answers {
            let now = shape(answer);
            let kept = match next.answers.get(route) {
                Some(before) => added(before, &now),
                None => now,
            };
            next.answers.insert(route.clone(), kept);
        }
        let text = serde_json::to_string_pretty(&next).unwrap() + "\n";
        std::fs::write(file(), text).unwrap();
        return;
    }
    let mut wrong = Vec::new();
    for (route, who) in &known.routes {
        match routes.get(route) {
            None => wrong.push(format!("{route} is gone")),
            Some(now) if now != who => {
                wrong.push(format!("{route} was for {who}, it is for {now}"))
            }
            Some(_) => {}
        }
    }
    for (route, promised) in &known.answers {
        match answers.get(route) {
            None => wrong.push(format!("{route} answers no more")),
            Some(answer) => broken(route, promised, answer, &mut wrong),
        }
    }
    let new: Vec<&String> = routes
        .keys()
        .filter(|r| !known.routes.contains_key(*r))
        .collect();
    assert!(
        wrong.is_empty(),
        "what `/api/v1` promises is broken:\n{}",
        wrong.join("\n")
    );
    assert!(
        new.is_empty(),
        "new routes, to be added to docs/api-v1.json (RUNIX_CONTRACT=write): {new:?}"
    );
}

/// What was promised, with what is new.
fn added(before: &Value, now: &Value) -> Value {
    match (before, now) {
        (Value::Object(before), Value::Object(now)) => {
            let mut out = before.clone();
            for (name, value) in now {
                let bare = name.trim_end_matches('?');
                let known = [bare.to_owned(), format!("{bare}?")]
                    .into_iter()
                    .find(|n| out.contains_key(n));
                match known {
                    Some(n) => {
                        let kept = added(&out[&n], value);
                        out.insert(n, kept);
                    }
                    None => {
                        out.insert(name.clone(), value.clone());
                    }
                }
            }
            Value::Object(out)
        }
        (Value::Array(before), Value::Array(now)) => json!([added(&before[0], &now[0])]),
        (Value::String(any), now) if any == "any" => now.clone(),
        (before, _) => before.clone(),
    }
}

#[test]
fn what_is_gone_or_changed_is_said_and_what_is_new_is_not() {
    let promised = shape(&json!([
        { "id": 1, "name": "a", "note": null, "jobs": [{ "id": "x", "agent": "m" }, { "id": "y" }] }
    ]));
    assert_eq!(
        promised,
        json!([{ "id": "number", "name": "string", "note": "any", "jobs": [{ "id": "string", "agent?": "string" }] }])
    );
    // Of two shapes, whatever comes third.
    assert_eq!(
        shape(&json!([{ "d": "x" }, { "d": { "code": 1 } }, { "d": "y" }])),
        json!([{ "d": "varies" }])
    );
    let said = |answer: Value| {
        let mut out = Vec::new();
        broken("answer", &promised, &answer, &mut out);
        out
    };
    assert!(said(json!([])).is_empty());
    assert!(
        said(json!([{ "id": 2, "name": "b", "note": "x", "jobs": [{ "id": "z" }], "more": 1 }]))
            .is_empty()
    );
    assert_eq!(
        said(json!([{ "id": "2", "note": 1, "jobs": [{ "agent": null }] }])),
        [
            "answer[].id was \"number\", it is \"2\"",
            "answer[].jobs[].id is gone",
            "answer[].name is gone"
        ]
    );
    // Written again, nothing is taken out.
    assert_eq!(
        added(&promised, &json!([{ "id": "string", "more": "number" }])),
        json!([{ "id": "number", "name": "string", "note": "any", "more": "number", "jobs": [{ "id": "string", "agent?": "string" }] }])
    );
}
