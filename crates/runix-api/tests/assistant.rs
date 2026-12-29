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
                    mutants: None,
                    outputs: Default::default(),
                    measures: None,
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
            about: [runix_api::AssistantAbout::Failures].into(),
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
            about: [runix_api::AssistantAbout::Failures].into(),
        }),
    );
    let id = failed_pipeline(&server);
    let (status, body) = explain(&server, id, 0);
    assert_eq!(status, 502, "{body}");
    assert!(body.contains("model not loaded"), "{body}");
}

/// An assistant that may be asked about these subjects.
fn about(url: String, about: &[runix_api::AssistantAbout]) -> Option<runix_api::Assistant> {
    Some(runix_api::Assistant {
        url,
        model: "local-model".into(),
        key: None,
        lines: runix_api::ASSISTANT_LINES,
        full_logs: false,
        about: about.iter().copied().collect(),
    })
}

/// A server of the chat completions protocol that says these answers, one after the
/// other, and the last one again.
fn model_saying(answers: &'static [&'static str]) -> (String, Received) {
    let received: Received = Arc::default();
    let app =
        axum::Router::new()
            .route(
                "/v1/chat/completions",
                post(
                    move |State(received): State<Received>,
                          Json(request): Json<serde_json::Value>| async move {
                        let mut received = received.lock().unwrap();
                        let text = answers[received.len().min(answers.len() - 1)];
                        received.push((None, request));
                        Json(serde_json::json!({
                            "choices": [{"message": {"role": "assistant", "content": text}}]
                        }))
                    },
                ),
            )
            .with_state(received.clone());
    (format!("{}/v1", serve(app)), received)
}

fn send(method: &str, server: &str, path: &str, body: &serde_json::Value) -> (u16, String) {
    let request = ureq::http::Request::builder()
        .method(method)
        .uri(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .unwrap();
    let mut response = http().run(request).unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_to_string().unwrap(),
    )
}

/// The last thing the model was asked.
fn last_question(received: &Received) -> String {
    let received = received.lock().unwrap();
    let messages = received.last().unwrap().1["messages"].as_array().unwrap();
    messages.last().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A pipeline of one job, that is given a secret and ends as told, its log and the
/// message of its failed test holding that secret.
fn told_pipeline(server: &str, revision: &str, failed: bool) -> u64 {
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
    let (code, body) = send(
        "POST",
        server,
        protocol::PIPELINES,
        &serde_json::json!({
            "workflow": "pipeline:\n  name: app\n  jobs:\n    test:\n      runner: linux\n      secrets: [DEPLOY_KEY]\n      steps:\n        - run: cargo test\n",
            "source": {"repository": "https://example.org/acme/app.git", "revision": revision},
            "branch": "main",
            "event": "push",
        }),
    );
    assert_eq!(code, 200, "{body}");
    let id = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let given = agent.next().unwrap().unwrap();
    let line = |text: &str| Line {
        stream: Stream::Stdout,
        text: text.into(),
        at: None,
    };
    agent
        .lines(given.task, &[line("a line of the log, s3cr3t-value")])
        .unwrap();
    agent
        .finish(
            given.task,
            runix_executor::JobResult {
                id: given.job.id.clone(),
                status: if failed {
                    Status::Failed {
                        step: 1,
                        code: Some(101),
                    }
                } else {
                    Status::Passed
                },
                attempts: 1,
                duration: Duration::ZERO,
                log: None,
                artifacts: Vec::new(),
                tests: vec![runix_tests::TestCase {
                    flaky: None,
                    tried_again: false,
                    file: None,
                    suite: "app".into(),
                    name: "adds".into(),
                    outcome: if failed {
                        runix_tests::Outcome::Failed
                    } else {
                        runix_tests::Outcome::Passed
                    },
                    duration: Duration::from_millis(5),
                    message: failed.then(|| "login with s3cr3t-value refused".into()),
                }],
                coverage: None,
                findings: None,
                mutants: None,
                outputs: Default::default(),
                measures: None,
                cache: None,
                usage: None,
                toolchains: Vec::new(),
                images: Vec::new(),
                clean: false,
            },
        )
        .unwrap();
    id
}

#[test]
fn a_pipeline_is_summed_up_from_what_is_known_of_it_without_its_logs() {
    use runix_api::AssistantAbout as About;
    let (url, received) = model_saying(&["<think>Let me see.</think>\n\nOne test fails."]);
    let server = start("sums", about(url, &[About::Pipelines]));
    let (code, body) = send(
        "PUT",
        &server,
        "/api/v1/secrets/DEPLOY_KEY",
        &serde_json::json!({"repository": "https://example.org/acme/app.git", "value": "s3cr3t-value"}),
    );
    assert!((200..300).contains(&code), "{code} {body}");
    told_pipeline(&server, "abc123", true);
    let id = told_pipeline(&server, "def456", true);
    let path = format!("/api/v1/pipelines/{id}/summary");
    let (code, body) = send("POST", &server, &path, &serde_json::json!({}));
    assert_eq!(code, 200, "{body}");
    let answer: protocol::Summary = serde_json::from_str(&body).unwrap();
    // What the model thought before it answered is not its answer.
    assert_eq!(answer.summary, "One test fails.");
    assert_eq!(answer.model, "local-model");
    let question = last_question(&received);
    assert_eq!(answer.sent, question, "what it was sent is told whole");
    for known in [
        "Repository: acme/app @ def456",
        "Branch or tag: main",
        "1 failed",
        "`app::adds` (test) — login with *** refused",
        "The job test: failed at step 1, exit code 101, running `cargo test`",
        "It failed in 2 of the last 2 runs of this workflow.",
    ] {
        assert!(question.contains(known), "{known}: {question}");
    }
    assert!(!question.contains("a line of the log"), "{question}");
    assert!(!question.contains("s3cr3t-value"), "{question}");

    // This one may not be asked about anything else, and was not.
    let asked = received.lock().unwrap().len();
    let (code, body) = explain(&server, id, 0);
    assert_eq!(code, 403, "{body}");
    assert!(body.contains("--assistant-about failures"), "{body}");
    let wish = serde_json::json!({"wish": "test it"});
    let (code, body) = send("POST", &server, protocol::WRITE, &wish);
    assert_eq!(code, 403, "{body}");
    let (code, _) = send(
        "POST",
        &server,
        "/api/v1/releases/1.0.0/summary",
        &serde_json::json!({}),
    );
    assert_eq!(code, 403);
    assert_eq!(received.lock().unwrap().len(), asked);

    // A pipeline that does not exist, and one that did not end.
    let path = "/api/v1/pipelines/99/summary";
    assert_eq!(send("POST", &server, path, &serde_json::json!({})).0, 404);
    let submitted = serde_json::json!({
        "workflow": WORKFLOW,
        "source": {"repository": "https://example.org/acme/app.git", "revision": "abc"},
    });
    let (code, body) = send("POST", &server, protocol::PIPELINES, &submitted);
    assert_eq!(code, 200, "{body}");
    let waits = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let path = format!("/api/v1/pipelines/{waits}/summary");
    let (code, body) = send("POST", &server, &path, &serde_json::json!({}));
    assert_eq!(code, 409, "{body}");
}

#[test]
fn a_release_is_summed_up_against_the_one_before_it() {
    let (url, received) = model_saying(&["A small release."]);
    let server = start(
        "release",
        about(url, &[runix_api::AssistantAbout::Releases]),
    );
    let (code, body) = send(
        "PUT",
        &server,
        "/api/v1/secrets/DEPLOY_KEY",
        &serde_json::json!({"repository": "https://example.org/acme/app.git", "value": "s3cr3t-value"}),
    );
    assert!((200..300).contains(&code), "{code} {body}");
    for (version, revision) in [("1.0.0", "abc123"), ("1.1.0", "def456")] {
        let pipeline = told_pipeline(&server, revision, false);
        let (code, body) = send(
            "POST",
            &server,
            protocol::RELEASES,
            &serde_json::json!({
                "version": version, "pipeline": pipeline,
                "notes": format!("Notes of {version}, s3cr3t-value"),
            }),
        );
        assert_eq!(code, 201, "{body}");
    }
    let path = "/api/v1/releases/1.1.0/summary";
    let (code, body) = send("POST", &server, path, &serde_json::json!({}));
    assert_eq!(code, 200, "{body}");
    let question = last_question(&received);
    for known in [
        "Release: 1.1.0 of acme/app, not published",
        "Notes of 1.1.0, ***",
        "The release before it: 1.0.0, commit abc123",
        "Its third-party packages are not known",
        "known vulnerabilities is not known",
    ] {
        assert!(question.contains(known), "{known}: {question}");
    }
    // The first one has none before it.
    let path = "/api/v1/releases/1.0.0/summary";
    assert_eq!(send("POST", &server, path, &serde_json::json!({})).0, 200);
    assert!(!last_question(&received).contains("before it"));
    let path = "/api/v1/releases/2.0.0/summary";
    assert_eq!(send("POST", &server, path, &serde_json::json!({})).0, 404);
}

#[test]
fn a_workflow_is_written_until_runix_reads_it() {
    const GOOD: &str = "```yaml\njobs:\n  test:\n    runner: linux\n    steps: [checkout, { run: cargo test }]\n```";
    const BAD: &str =
        "```yaml\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps: [checkout]\n```";
    let workflows = [runix_api::AssistantAbout::Workflows];
    let (url, received) = model_saying(&[BAD, GOOD]);
    let server = start("writes", about(url, &workflows));
    let wish = serde_json::json!({"wish": "run the tests", "current": "jobs: {}\n# mine\n"});
    let (code, body) = send("POST", &server, protocol::WRITE, &wish);
    assert_eq!(code, 200, "{body}");
    let written: protocol::Written = serde_json::from_str(&body).unwrap();
    assert_eq!(written.tries, 2);
    let workflow = runix_workflow::parse(&written.workflow).unwrap();
    assert!(workflow.jobs.contains_key("test"));
    {
        let received = received.lock().unwrap();
        let first = received[0].1["messages"].as_array().unwrap();
        assert!(
            first[0]["content"]
                .as_str()
                .unwrap()
                .contains("depends_on:")
        );
        let asked = first.last().unwrap()["content"].as_str().unwrap();
        assert!(asked.contains("run the tests") && asked.contains("# mine"));
        // Told of what RUNIX refused in what it wrote.
        let again = received[1].1["messages"].as_array().unwrap();
        assert_eq!(again.len(), first.len() + 2);
        let refused = again.last().unwrap()["content"].as_str().unwrap();
        assert!(refused.contains("runs-on"), "{refused}");
    }
    // Nothing was started.
    let (_, pipelines) = send(
        "GET",
        &server,
        protocol::PIPELINES,
        &serde_json::json!(null),
    );
    assert_eq!(pipelines, "[]");
    // Neither an empty wish nor a workflow made of others.
    for wish in [
        serde_json::json!({"wish": "  "}),
        serde_json::json!({"wish": "add a job", "current": "include: ci/lint.yml\njobs: {}\n"}),
    ] {
        let (code, body) = send("POST", &server, protocol::WRITE, &wish);
        assert_eq!(code, 422, "{body}");
    }

    // A model that never writes one is given up on, and nothing it wrote is passed on.
    let (url, received) = model_saying(&[BAD]);
    let server = start("gives-up", about(url, &workflows));
    let wish = serde_json::json!({"wish": "run the tests"});
    let (code, body) = send("POST", &server, protocol::WRITE, &wish);
    assert_eq!(code, 502, "{body}");
    assert!(body.contains("in 3 tries"), "{body}");
    // Told of its problems the second time; the last one begins again.
    let received = received.lock().unwrap();
    let said = |i: usize| received[i].1["messages"].as_array().unwrap().len();
    assert_eq!(received.len(), 3);
    assert_eq!((said(1), said(2)), (said(0) + 2, said(0)));
}

#[test]
fn the_pages_ask_the_assistant_and_escape_what_it_says() {
    use runix_api::AssistantAbout as About;
    let (url, received) = model_saying(&["<script>alert(1)</script> fails"]);
    let server = start("pages", about(url, &[About::Failures, About::Pipelines]));
    let id = failed_pipeline(&server);
    let browser: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let signed = browser
        .post(format!("{server}/login"))
        .send_form([("token", TOKEN)])
        .unwrap();
    let cookie = signed.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let get = |path: &str| {
        let request = browser.get(format!("{server}{path}"));
        let mut r = request.header("Cookie", &cookie).call().unwrap();
        r.body_mut().read_to_string().unwrap()
    };
    // The buttons are where there is something to ask.
    let job = format!("/pipelines/{id}/jobs/0");
    assert!(get(&job).contains(&format!("action=\"{job}/explain\"")));
    assert!(!get(&format!("/pipelines/{id}/jobs/1")).contains("/explain"));
    let summary = format!("/pipelines/{id}/summary");
    assert!(get(&format!("/pipelines/{id}")).contains(&format!("action=\"{summary}\"")));

    for path in [&format!("{job}/explain"), &summary] {
        // Nobody signed in: nothing is asked.
        let asked = received.lock().unwrap().len();
        let r = browser
            .post(format!("{server}{path}"))
            .send_empty()
            .unwrap();
        assert_eq!(r.status().as_u16(), 303);
        assert_eq!(received.lock().unwrap().len(), asked);
        let request = browser.post(format!("{server}{path}"));
        let mut r = request.header("Cookie", &cookie).send_empty().unwrap();
        let html = r.body_mut().read_to_string().unwrap();
        assert_eq!(r.status().as_u16(), 200, "{html}");
        assert!(html.contains("&lt;script&gt;alert(1)"), "{html}");
        assert!(!html.contains("<script>"), "{html}");
        assert!(html.contains("Written by local-model, a model"), "{html}");
    }

    // This one may not write workflows: no link leads there, and the page says so.
    assert!(!get("/").contains("/write"));
    assert!(get("/write").contains("--assistant-about workflows"));

    // A server without an assistant has no such button.
    let server = start("no-button", None);
    let id = failed_pipeline(&server);
    let signed = browser
        .post(format!("{server}/login"))
        .send_form([("token", TOKEN)])
        .unwrap();
    let cookie = signed.headers()["set-cookie"].to_str().unwrap();
    let request = browser.get(format!("{server}/pipelines/{id}/jobs/0"));
    let request = request.header("Cookie", cookie.split(';').next().unwrap());
    let html = request.call().unwrap().body_mut().read_to_string().unwrap();
    assert!(!html.contains("assistant"), "{html}");
}

#[test]
fn the_page_writes_a_workflow_then_changes_it() {
    const FIRST: &str =
        "jobs:\n  test:\n    runner: linux\n    steps: [checkout, { run: make test }]\n";
    const SECOND: &str = "jobs:\n  \"a<b\":\n    runner: linux\n    steps: [checkout]\n";
    let (url, received) = model_saying(&[FIRST, "no idea", "no idea", "no idea", SECOND]);
    let server = start(
        "write-page",
        about(url, &[runix_api::AssistantAbout::Workflows]),
    );
    let browser: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let signed = browser
        .post(format!("{server}/login"))
        .send_form([("token", TOKEN)])
        .unwrap();
    let cookie = signed.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let page = format!("{server}/write");
    let mut home = browser
        .get(format!("{server}/"))
        .header("Cookie", &cookie)
        .call()
        .unwrap();
    let home = home.body_mut().read_to_string().unwrap();
    assert!(home.contains("href=\"/write\""), "{home}");
    let ask = |wish: &str, workflow: &str| {
        let mut r = browser
            .post(&page)
            .header("Cookie", &cookie)
            .send_form([("wish", wish), ("workflow", workflow)])
            .unwrap();
        let html = r.body_mut().read_to_string().unwrap();
        (r.status().as_u16(), html)
    };
    let (code, html) = ask("run make test", "");
    assert_eq!(code, 200, "{html}");
    assert!(html.contains("{ run: make test }]\n</textarea>"), "{html}");
    assert!(html.contains("on linux · 2 steps"), "{html}");

    // None RUNIX reads: said, and what was written in the page is still there.
    let (code, html) = ask("add <b>", "jobs: {}\r\n# mine\r\n");
    assert_eq!(code, 502, "{html}");
    assert!(html.contains("role=\"alert\""), "{html}");
    assert!(html.contains("add &lt;b&gt;</textarea>"), "{html}");
    assert!(html.contains("# mine"), "{html}");
    assert!(
        last_question(&received).contains("jobs: {}\n# mine\n"),
        "without the carriage returns of the browser"
    );
    let (_, html) = ask("rename it", FIRST);
    assert!(html.contains("a&lt;b") && !html.contains("a<b"), "{html}");
    let signed_out = browser
        .post(&page)
        .send_form([("wish", "test"), ("workflow", "")])
        .unwrap();
    assert_eq!(signed_out.status().as_u16(), 303);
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
            about: [runix_api::AssistantAbout::Failures].into(),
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
