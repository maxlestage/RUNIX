//! The optional assistant, on a real server: it is asked why a failed job failed, through
//! the chat completions protocol, and is sent only the job, its failed step and the last
//! lines of its log. Here it is a small server of that protocol that records what it was
//! sent; with `RUNIX_TEST_ASSISTANT_URL` and `RUNIX_TEST_ASSISTANT_MODEL`, a real model
//! server answers as well.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use runix_executor::{Status, Stream};
use runix_runner::Client;
use runix_runner::protocol::{self, Explanation, Line, Register, Source, Submit, Submitted};
use runix_runner_agent::{Capability, Machine, Profile};

const TOKEN: &str = "test-assistant-token-0123456789";

fn serve(app: axum::Router) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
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
    format!("http://{address}")
}

fn start(name: &str, assistant: Option<runix_api::Assistant>) -> String {
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-assistant-{name}-{}", std::process::id())),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy {
            assistant,
            ..runix_api::Policy::default()
        },
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    };
    serve(runix_api::router(config))
}

/// What the model server received: the authorization, the request.
type Received = Arc<Mutex<Vec<(Option<String>, serde_json::Value)>>>;

/// A server of the chat completions protocol: it answers with `answer`, or refuses.
fn model_server(answer: Option<&'static str>) -> (String, Received) {
    let received: Received = Arc::default();
    let app = axum::Router::new()
        .route(
            "/v1/chat/completions",
            post(
                move |State(received): State<Received>,
                      headers: HeaderMap,
                      Json(request): Json<serde_json::Value>| async move {
                    let authorization = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    received.lock().unwrap().push((authorization, request));
                    match answer {
                        Some(text) => (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "id": "chatcmpl-1",
                                "object": "chat.completion",
                                "choices": [{
                                    "index": 0,
                                    "message": {"role": "assistant", "content": text},
                                    "finish_reason": "stop"
                                }]
                            })),
                        ),
                        None => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({"error": {"message": "model not loaded"}})),
                        ),
                    }
                },
            ),
        )
        .with_state(received.clone());
    (format!("{}/v1", serve(app)), received)
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn profile() -> Profile {
    Profile {
        tags: Vec::new(),
        most: Default::default(),
        machine: Machine {
            gpus: 0,
            name: "builder".into(),
            platform: "linux".into(),
            execution: "real".into(),
            architecture: "x86_64".into(),
            os_version: String::new(),
            cpus: 4,
            memory: 8 << 30,
            disk_free: 50 << 30,
        },
        capabilities: vec![Capability {
            name: "git".into(),
            available: true,
            detail: "test".into(),
        }],
        simulators: Vec::new(),
        pools: runix_runner_agent::pools("linux", |n| n == "git"),
    }
}

const WORKFLOW: &str = "pipeline:\n  name: app\n  jobs:\n    test:\n      runner: linux\n      steps:\n        - run: cargo build\n        - run: cargo test\n    lint:\n      runner: linux\n      steps:\n        - run: cargo clippy\n";

/// A pipeline whose `test` fails at its second step, after ten lines; `lint` passes.
fn failed_pipeline(server: &str) -> u64 {
    let mut agent = Client::new(server);
    agent
        .register(&Register {
            projects: Vec::new(),
            token: TOKEN.into(),
            name: "builder".into(),
            capacity: 1,
            organisations: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let mut response = http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: WORKFLOW.to_owned(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "abc123".into(),
            },
            branch: Some("main".into()),
            tag: None,
            event: Some("push".into()),
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    let id = response
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline;
    while let Some(given) = agent.next().unwrap() {
        let failing = given.job.id == "test";
        if failing {
            let mut lines: Vec<Line> = (1..=7)
                .map(|i| Line {
                    stream: Stream::Stdout,
                    text: format!("   Compiling crate-{i} v0.1.0"),
                    at: None,
                })
                .collect();
            lines.extend(
                [
                    "test tests::adds ... FAILED",
                    "thread 'tests::adds' panicked at src/lib.rs:12:9: assertion `left == right` failed: left: 4, right: 5",
                    "error: test failed, to rerun pass `--lib`",
                ]
                .map(|text| Line {
                    stream: Stream::Stderr,
                    text: text.into(),
                    at: None,
                }),
            );
            agent.lines(given.task, &lines).unwrap();
        }
        agent
            .finish(
                given.task,
                runix_executor::JobResult {
                    id: given.job.id.clone(),
                    status: if failing {
                        Status::Failed {
                            step: 2,
                            code: Some(101),
                        }
                    } else {
                        Status::Passed
                    },
                    attempts: 1,
                    duration: Duration::ZERO,
                    log: None,
                    artifacts: Vec::new(),
                    tests: Vec::new(),
                    coverage: None,
                    findings: None,
                    cache: None,
                    usage: None,
                    toolchains: Vec::new(),
                    images: Vec::new(),
                    clean: false,
                },
            )
            .unwrap();
    }
    id
}

fn explain(server: &str, pipeline: u64, job: usize) -> (u16, String) {
    let mut response = http()
        .post(format!(
            "{server}{}/jobs/{job}/explain",
            protocol::pipeline(pipeline)
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({}))
        .unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_to_string().unwrap(),
    )
}

#[test]
fn the_assistant_explains_a_failed_job_from_the_last_lines_of_its_log() {
    let (url, received) = model_server(Some("The assertion in src/lib.rs:12 compares 4 with 5."));
    let server = start(
        "explains",
        Some(runix_api::Assistant {
            url,
            model: "local-model".into(),
            key: Some("assistant-key".into()),
            lines: 3,
            full_logs: false,
        }),
    );
    let id = failed_pipeline(&server);

    let (status, body) = explain(&server, id, 0);
    assert_eq!(status, 200, "{body}");
    let answer: Explanation = serde_json::from_str(&body).unwrap();
    assert_eq!(
        answer,
        Explanation {
            explanation: "The assertion in src/lib.rs:12 compares 4 with 5.".into(),
            model: "local-model".into(),
            lines: 3,
        }
    );
    // What it was sent: the job, its failed step, the last three lines, nothing else.
    let received = received.lock().unwrap();
    assert_eq!(received.len(), 1);
    let (authorization, request) = &received[0];
    assert_eq!(authorization.as_deref(), Some("Bearer assistant-key"));
    assert_eq!(request["model"], "local-model");
    assert_eq!(request["messages"][0]["role"], "system");
    let question = request["messages"][1]["content"].as_str().unwrap();
    assert!(question.contains("Job: test, on linux"), "{question}");
    assert!(
        question.contains("failed at step 2, exit code 101"),
        "{question}"
    );
    assert!(question.contains("The step: `cargo test`"), "{question}");
    assert!(
        question.contains("The last 3 lines of its log (of 10)")
            && question.contains("left: 4, right: 5"),
        "{question}"
    );
    assert!(!question.contains("crate-7"), "{question}");
    drop(received);

    // A job that passed has nothing to explain.
    let (status, body) = explain(&server, id, 1);
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("lint did not fail"), "{body}");
}

#[test]
fn without_an_assistant_runix_says_so_and_a_refusal_is_reported() {
    let server = start("none", None);
    let id = failed_pipeline(&server);
    let (status, body) = explain(&server, id, 0);
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("no assistant is set up"), "{body}");

    let (url, _) = model_server(None);
    let server = start(
        "refuses",
        Some(runix_api::Assistant {
            url,
            model: "local-model".into(),
            key: None,
            lines: runix_api::ASSISTANT_LINES,
            full_logs: false,
        }),
    );
    let id = failed_pipeline(&server);
    let (status, body) = explain(&server, id, 0);
    assert_eq!(status, 502, "{body}");
    assert!(body.contains("model not loaded"), "{body}");
}

/// Against a real model server, when one is given.
#[test]
fn a_real_model_explains_a_failed_job() {
    let (Ok(url), Ok(model)) = (
        std::env::var("RUNIX_TEST_ASSISTANT_URL"),
        std::env::var("RUNIX_TEST_ASSISTANT_MODEL"),
    ) else {
        eprintln!("skipped: no RUNIX_TEST_ASSISTANT_URL and RUNIX_TEST_ASSISTANT_MODEL");
        return;
    };
    let server = start(
        "real",
        Some(runix_api::Assistant {
            url,
            model: model.clone(),
            key: None,
            lines: runix_api::ASSISTANT_LINES,
            full_logs: false,
        }),
    );
    let id = failed_pipeline(&server);
    let (status, body) = explain(&server, id, 0);
    assert_eq!(status, 200, "{body}");
    let answer: Explanation = serde_json::from_str(&body).unwrap();
    eprintln!("{} said: {}", answer.model, answer.explanation);
    assert_eq!(answer.lines, 10);
    assert!(!answer.explanation.is_empty());
}
