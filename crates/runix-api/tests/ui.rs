//! The web interface, through HTTP, as a browser uses it.

use std::time::Duration;

use runix_executor::Stream;
use runix_runner::Client;
use runix_runner::protocol::{self, Line, Register, Source, Submit};
use runix_runner_agent::{Machine, Profile};

const TOKEN: &str = "ui-test-token-0123456789";

fn start(name: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: std::env::temp_dir().join(format!("runix-ui-{name}-{}", std::process::id())),
        lab: false,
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
    format!("http://{address}")
}

/// A browser that does not follow redirects, to see them.
fn browser() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

fn get(url: &str, cookie: Option<&str>) -> (u16, String, ureq::http::HeaderMap) {
    let mut request = browser().get(url);
    if let Some(cookie) = cookie {
        request = request.header("Cookie", cookie);
    }
    let mut response = request.call().unwrap();
    let headers = response.headers().clone();
    (
        response.status().as_u16(),
        response.body_mut().read_to_string().unwrap_or_default(),
        headers,
    )
}

fn sign_in(server: &str, token: &str) -> (u16, Option<String>) {
    let response = browser()
        .post(format!("{server}/login"))
        .send_form([("token", token)])
        .unwrap();
    let cookie = response
        .headers()
        .get("set-cookie")
        .map(|v| v.to_str().unwrap().to_owned());
    (response.status().as_u16(), cookie)
}

fn profile() -> Profile {
    Profile {
        tags: Vec::new(),
        most: Default::default(),
        machine: Machine {
            gpus: 0,
            name: "box".into(),
            platform: "linux".into(),
            execution: "real".into(),
            architecture: "x86_64".into(),
            os_version: String::new(),
            cpus: 2,
            memory: 1 << 30,
            disk_free: 1 << 30,
        },
        capabilities: Vec::new(),
        simulators: Vec::new(),
        pools: vec!["linux-general".into()],
    }
}

#[test]
fn signing_in_then_following_a_pipeline_down_to_its_log() {
    let server = start("follow");

    // Signed out: every page leads to the sign-in page.
    let (code, _, headers) = get(&format!("{server}/"), None);
    assert_eq!(code, 303);
    assert_eq!(headers.get("location").unwrap(), "/login");
    let (code, html, headers) = get(&format!("{server}/login"), None);
    assert_eq!(code, 200);
    assert!(html.contains("type=\"password\""));
    let csp = headers
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'"));
    assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");

    let (code, cookie) = sign_in(&server, "not-the-token");
    assert_eq!((code, cookie), (401, None));
    let (code, cookie) = sign_in(&server, TOKEN);
    assert_eq!(code, 303);
    let cookie = cookie.unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    let session = cookie.split(';').next().unwrap().to_owned();
    // A made-up session is not one.
    assert_eq!(
        get(&format!("{server}/"), Some("runix_session=forged")).0,
        303
    );

    let (code, html, _) = get(&format!("{server}/"), Some(&session));
    assert_eq!(code, 200);
    assert!(html.contains("Nothing yet"), "{html}");

    // An agent and a pipeline, with a job that prints markup.
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            projects: Vec::new(),
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let submitted = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "pipeline:\n  name: web <b>app</b>\n  jobs:\n    build:\n      runner: linux\n      steps:\n        - run: make\n    ios:\n      runner: macos\n      steps:\n        - run: xcodebuild\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(submitted.status(), 200);
    let build = agent.next().unwrap().unwrap();
    agent
        .lines(
            build.task,
            &[Line {
                stream: Stream::Stderr,
                text: "<script>alert(1)</script>".into(),
                at: None,
            }],
        )
        .unwrap();

    let (_, html, _) = get(&format!("{server}/"), Some(&session));
    assert!(html.contains("#1 web &lt;b&gt;app&lt;/b&gt;"), "{html}");
    assert!(html.contains("0/2 jobs done"));
    assert!(html.contains("0123456789"));
    assert!(!html.contains("0123456789abcdef"));
    assert!(html.contains("box") && html.contains("online") && html.contains("1/1 running"));
    // Something runs: the page reloads itself.
    assert!(html.contains("http-equiv=\"refresh\""));

    let (code, html, _) = get(&format!("{server}/pipelines/1"), Some(&session));
    assert_eq!(code, 200);
    assert!(html.contains("badge run\">running"), "{html}");
    assert!(html.contains("on box"));
    // No macOS machine: the job says why it waits.
    assert!(html.contains("needs macos"), "{html}");

    let (code, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert_eq!(code, 200);
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
    assert_eq!(
        get(&format!("{server}/pipelines/1/jobs/9"), Some(&session)).0,
        404
    );
    assert_eq!(get(&format!("{server}/pipelines/7"), Some(&session)).0, 404);

    // Signing out ends the session.
    let response = browser()
        .post(format!("{server}/logout"))
        .header("Cookie", &session)
        .send_empty()
        .unwrap();
    assert_eq!(response.status(), 303);
    assert_eq!(get(&format!("{server}/"), Some(&session)).0, 303);
    assert_eq!(get(&format!("{server}/ui.css"), None).0, 200);
}

#[test]
fn the_home_page_gives_an_overview_of_pipelines_machines_and_alerts() {
    let server = start("overview");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();

    // Nothing yet: no rate, no time, no agent, nothing wrong.
    let (_, html, _) = get(&format!("{server}/"), Some(&session));
    assert!(html.contains("<h2>Overview</h2>"), "{html}");
    assert!(
        html.contains("<b class=\"\">–</b><span>success rate"),
        "{html}"
    );
    assert!(html.contains("No alert"), "{html}");

    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    // Its machine: 4 GB, 1 GB of it still free.
    agent
        .heartbeat(
            Vec::new(),
            Some(protocol::MachineLoad {
                memory_total: 4 << 30,
                memory_available: 1 << 30,
                load: None,
                disk_total: 100 << 30,
                disk_available: 50 << 30,
            }),
        )
        .unwrap();
    let submit = |runner: &str| {
        let response = browser()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!(
                    "jobs:\n  build:\n    runner: {runner}\n    steps:\n      - run: make\n"
                ),
                source: Source {
                    repository: "https://example.org/app.git".into(),
                    revision: "0123456789abcdef".into(),
                },
                branch: None,
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap();
        assert_eq!(response.status(), 200);
    };
    let result = |status| runix_executor::JobResult {
        id: "build".into(),
        status,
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
    };
    // One passes, one fails, one waits for a Mac no one has.
    submit("linux");
    let job = agent.next().unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    agent
        .finish(job.task, result(runix_executor::Status::Passed))
        .unwrap();
    submit("linux");
    let job = agent.next().unwrap().unwrap();
    agent
        .finish(
            job.task,
            result(runix_executor::Status::Failed {
                step: 0,
                code: Some(2),
            }),
        )
        .unwrap();
    submit("macos");

    let (code, html, _) = get(&format!("{server}/"), Some(&session));
    assert_eq!(code, 200);
    for (value, what) in [
        ("<b class=\"run\">1</b>", "running"),
        ("<b class=\"bad\">1</b>", "failed"),
        ("<b class=\"ok\">1</b>", "passed"),
        ("<b class=\"\">50%</b>", "success rate (passed or failed)"),
        ("<b class=\"ok\">1</b>", "agents online"),
        ("<b class=\"off\">0</b>", "agents offline or paused"),
        ("<b class=\"\">75%</b>", "memory used on agents"),
    ] {
        assert!(
            html.contains(&format!("{value}<span>{what}</span>")),
            "{value} {what}: {html}"
        );
    }
    // Two pipelines ended, one of them after a second at least: a mean time.
    assert!(
        !html.contains("<b class=\"\">–</b><span>mean time"),
        "{html}"
    );
    assert!(
        html.contains("s</b><span>mean time of a pipeline"),
        "{html}"
    );
    // What is wrong: the job for a Mac no online machine can run.
    assert!(html.contains("jobs-without-machine"), "{html}");
    assert!(html.contains("badge warn\">warning"), "{html}");
    assert!(!html.contains("No alert"), "{html}");
}

#[test]
fn the_pipeline_page_draws_its_jobs_as_a_graph() {
    let server = start("graph");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let workflow = "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n  lint:\n    runner: linux\n    allow_failure: true\n    steps:\n      - run: lint\n  test:\n    runner: linux\n    needs: [build]\n    steps:\n      - run: make test\n  a-deployment-with-a-very-long-name:\n    runner: linux\n    needs: [test, lint]\n    steps:\n      - run: deploy\n";
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    // The first job is taken and runs.
    let build = agent.next().unwrap().unwrap();
    assert_eq!(build.job.id, "build");

    let (code, html, _) = get(&format!("{server}/pipelines/1"), Some(&session));
    assert_eq!(code, 200);
    let svg = &html[html.find("<svg").expect("a graph")..html.find("</svg>").unwrap()];
    // Three columns: build and lint, then test, then the deployment.
    assert!(svg.contains("width=\"688\""), "{svg}");
    assert!(svg.contains("height=\"142\""), "{svg}");
    // Each job a node linking to it, at its place, with its state.
    for (index, class, x, y, word) in [
        (0, "run", 12, 12, "running"),
        (1, "off opt", 12, 78, "queued"),
        (2, "off", 252, 12, "queued"),
        (3, "off", 492, 12, "queued"),
    ] {
        assert!(
            svg.contains(&format!(
                "<a href=\"/pipelines/1/jobs/{index}\" class=\"{class}\">"
            )),
            "job {index}: {svg}"
        );
        assert!(
            svg.contains(&format!("<rect x=\"{x}\" y=\"{y}\" width=\"184\"")),
            "job {index}: {svg}"
        );
        assert!(svg.contains(word), "{svg}");
    }
    // The running job says for how long; the long name is cut, whole in its title.
    assert!(
        svg.contains("running · 0s") || svg.contains("running · 1s"),
        "{svg}"
    );
    assert!(svg.contains(">a-deployment-with-a-ve…</text>"), "{svg}");
    assert!(svg.contains("<title>a-deployment-with-a-very-long-name: queued</title>"));
    assert!(svg.contains("<title>lint: queued (allowed to fail)</title>"));
    // An arrow for each job a job needs: build → test, test → deploy, lint → deploy.
    assert_eq!(svg.matches("<path class=\"e\"").count(), 3, "{svg}");
    assert!(svg.contains("d=\"M196 38C224 38 224 38 252 38\""), "{svg}");
    assert!(svg.contains("d=\"M436 38C464 38 464 38 492 38\""), "{svg}");
    // lint → deploy passes a column: under its job, not through it.
    assert!(
        svg.contains("d=\"M196 104C224 104 224 71 252 71L436 71C464 71 464 38 492 38\""),
        "{svg}"
    );
    // The list says what each waits for, by name.
    assert!(html.contains("after test, lint"), "{html}");
    assert!(html.contains("after build"), "{html}");
    // Larger, smaller, or as wide as the page: in the address, that a page which comes
    // again by itself keeps.
    let to = |zoom: &str| format!("href=\"/pipelines/1?zoom={zoom}#graph\"");
    assert!(html.contains(&to("75")) && html.contains(&to("150")) && html.contains(&to("fit")));
    let at = |zoom: &str| get(&format!("{server}/pipelines/1?zoom={zoom}"), Some(&session)).1;
    let half = at("50");
    assert!(
        half.contains("width=\"344\" height=\"71\" viewBox=\"0 0 688 142\""),
        "{half}"
    );
    assert!(
        half.contains(&to("25")) && half.contains(&to("75")),
        "{half}"
    );
    let largest = at("300");
    assert!(largest.contains("width=\"2064\"") && !largest.contains("aria-label=\"Larger\""));
    let fit = at("fit");
    assert!(
        fit.contains("class=\"dag fit\"") && fit.contains(&to("100")),
        "{fit}"
    );
    // What is no size is the usual one.
    for odd in ["7", "-1", "99999999999999999999", "%22%3E"] {
        assert!(at(odd).contains("width=\"688\""), "{odd}");
    }
}

#[test]
fn the_log_of_a_job_is_searched_filtered_paged_coloured_and_downloaded() {
    let server = start("log");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let build = agent.next().unwrap().unwrap();
    // 1200 lines: compiling, then a coloured error on stderr at line 1201.
    let mut lines: Vec<Line> = (1..=1200)
        .map(|n| Line {
            stream: Stream::Stdout,
            text: format!("compiling unit {n}"),
            at: None,
        })
        .collect();
    lines.push(Line {
        stream: Stream::Stderr,
        text: "\u{1b}[1;31merror\u{1b}[0m: unit 77 <broke>".into(),
        at: None,
    });
    agent.lines(build.task, &lines).unwrap();
    agent
        .finish(
            build.task,
            runix_executor::JobResult {
                id: "build".into(),
                status: runix_executor::Status::Failed {
                    step: 1,
                    code: Some(2),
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
    let page = |query: &str| {
        let (code, html, _) = get(
            &format!("{server}/pipelines/1/jobs/0{query}"),
            Some(&session),
        );
        assert_eq!(code, 200, "{html}");
        html
    };

    // The job ended: its log is kept compressed, without a database too.
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while !page("").contains("kept compressed in") {
        assert!(std::time::Instant::now() < until, "{}", page(""));
        std::thread::sleep(Duration::from_millis(50));
    }

    // At first, the last page: the end of the log, its colours, how it ended.
    let html = page("");
    assert!(html.contains("exit code 2"), "{html}");
    assert!(html.contains("1201 lines"), "{html}");
    assert!(html.contains("page 3 of 3 · lines 1001–1201"), "{html}");
    // Dated by the server when received (this agent does not date its lines); an error.
    assert!(html.contains(
        "<span id=\"L1201\" class=\"err lv-error\"><a class=\"ln\" href=\"#L1201\">1201</a><time class=\"ts\" datetime=\""
    ), "{html}");
    assert!(
        html.contains("</time><span class=\"f1 a-b\">error</span>: unit 77 &lt;broke&gt;</span>"),
        "{html}"
    );
    assert!(!html.contains("\u{1b}"));
    assert!(!html.contains("id=\"L1000\""));
    assert!(html.contains("href=\"/pipelines/1/jobs/0?page=2\">← earlier</a>"));
    assert!(!html.contains("later →"));
    // The first page, asked.
    let html = page("?page=1");
    assert!(html.contains("id=\"L1\"") && html.contains("id=\"L500\""));
    assert!(!html.contains("id=\"L501\""));
    assert!(html.contains("href=\"/pipelines/1/jobs/0?page=2\">later →</a>"));
    // A page past the last is the last.
    assert!(page("?page=99").contains("page 3 of 3"));

    // A search, any case: the lines that hold it, with their own numbers, marked.
    let html = page("?q=UNIT+77");
    assert!(html.contains("2 of 1201 lines"), "{html}");
    assert!(
        html.contains(
            "<span id=\"L77\" class=\"out\"><a class=\"ln\" href=\"#L77\">77</a><time class=\"ts\""
        ),
        "{html}"
    );
    assert!(
        html.contains("</time>compiling <mark>unit 77</mark></span>"),
        "{html}"
    );
    assert!(
        html.contains("<mark>unit 77</mark> &lt;broke&gt;"),
        "{html}"
    );
    assert!(html.contains("value=\"UNIT 77\""), "{html}");
    assert!(!html.contains("page 1 of"));
    // A stream: only the errors.
    let html = page("?stream=err");
    assert!(html.contains("1 of 1201 lines"), "{html}");
    assert!(html.contains("<option value=\"err\" selected>"));
    // Both, and nothing found.
    let html = page("?q=unit+12&stream=err");
    assert!(html.contains("No line matches."), "{html}");
    // A search kept through the pages.
    let html = page("?q=compiling&page=1");
    assert!(html.contains("1200 of 1201 lines"), "{html}");
    assert!(
        html.contains("href=\"/pipelines/1/jobs/0?page=2&amp;q=compiling\">later →</a>"),
        "{html}"
    );

    // The whole log, to save: the text of the API, as a file.
    let (code, text, headers) = get(
        &format!("{server}/pipelines/1/jobs/0/log.txt"),
        Some(&session),
    );
    assert_eq!(code, 200);
    assert_eq!(
        headers.get("content-disposition").unwrap(),
        "attachment; filename=\"pipeline-1-job-0.log\""
    );
    assert!(text.starts_with("  out | compiling unit 1\n"), "{text}");
    assert!(text.ends_with("  err | \u{1b}[1;31merror\u{1b}[0m: unit 77 <broke>\n"));
    assert_eq!(text.lines().count(), 1201);
    // Signed out, it is not given.
    assert_eq!(
        get(&format!("{server}/pipelines/1/jobs/0/log.txt"), None).0,
        303
    );
}

#[test]
fn a_manual_job_is_approved_from_its_page() {
    let server = start("approve");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  deploy:\n    runner: linux\n    manual: true\n    steps:\n      - run: deploy\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(html.contains("waiting for approval"), "{html}");
    assert!(
        html.contains("action=\"/pipelines/1/jobs/0/approve\"><button>Approve and run</button>"),
        "{html}"
    );
    // Signed out, nothing is approved.
    let r = browser()
        .post(format!("{server}/pipelines/1/jobs/0/approve"))
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(r.headers().get("location").unwrap(), "/login");
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(html.contains("waiting for approval"));
    // Signed in: approved, back on its page, queued, the button gone.
    let r = browser()
        .post(format!("{server}/pipelines/1/jobs/0/approve"))
        .header("Cookie", &session)
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(r.headers().get("location").unwrap(), "/pipelines/1/jobs/0");
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(html.contains("badge off\">queued"), "{html}");
    assert!(html.contains("approved: queued"), "{html}");
    assert!(!html.contains("Approve and run"));
    // Again: refused, it waits no more.
    let r = browser()
        .post(format!("{server}/pipelines/1/jobs/0/approve"))
        .header("Cookie", &session)
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 409);
}

#[test]
fn a_pipeline_is_paused_resumed_and_cancelled_from_its_page() {
    let server = start("commands");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  one:\n    runner: linux\n    steps:\n      - run: one\n  two:\n    runner: linux\n    steps:\n      - run: two\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let page = |path: &str| get(&format!("{server}{path}"), Some(&session)).1;
    let send = |path: &str| {
        let mut r = browser()
            .post(format!("{server}{path}"))
            .header("Cookie", &session)
            .send_empty()
            .unwrap();
        let to = r.headers().get("location").cloned();
        let to = to.map_or(String::new(), |l| l.to_str().unwrap().to_owned());
        (
            r.status().as_u16(),
            to,
            r.body_mut().read_to_string().unwrap(),
        )
    };
    let asks = |html: &str, what: &str| html.contains(&format!("/pipelines/1/{what}\""));
    let html = page("/pipelines/1");
    assert!(asks(&html, "pause") && asks(&html, "cancel"), "{html}");
    assert!(!asks(&html, "resume") && !asks(&html, "approve"), "{html}");
    // Paused, then resumed.
    let done = (303, "/pipelines/1".to_owned(), String::new());
    assert_eq!(send("/pipelines/1/pause"), done);
    let html = page("/pipelines/1");
    assert!(html.contains("the pipeline is paused"), "{html}");
    assert!(asks(&html, "resume") && !asks(&html, "pause"), "{html}");
    assert_eq!(send("/pipelines/1/resume"), done);
    assert!(!page("/pipelines/1").contains("the pipeline is paused"));
    // It waits for no approval: refused, with the way back.
    let (code, _, html) = send("/pipelines/1/approve");
    assert_eq!(code, 409);
    assert!(html.contains("does not wait for an approval"), "{html}");
    assert!(html.contains("href=\"/pipelines/1\">Back</a>"), "{html}");
    // One of its jobs, asked once more; then the whole of it.
    assert!(page("/pipelines/1/jobs/0").contains("/pipelines/1/jobs/0/cancel\""));
    assert!(page("/pipelines/1/jobs/0/cancel").contains("Cancel one of #1"));
    assert!(page("/pipelines/1/jobs/0").contains("badge off\">queued"));
    let (code, to, _) = send("/pipelines/1/jobs/0/cancel");
    assert_eq!((code, to.as_str()), (303, "/pipelines/1/jobs/0"));
    let html = page("/pipelines/1/jobs/0");
    assert!(
        html.contains("cancelled") && !html.contains("Cancel this job"),
        "{html}"
    );
    assert!(page("/pipelines/1/cancel").contains("Cancel pipeline #1"));
    assert_eq!(send("/pipelines/1/cancel"), done);
    let html = page("/pipelines/1");
    assert!(!asks(&html, "cancel") && !asks(&html, "pause"), "{html}");
    assert_eq!(send("/pipelines/1/cancel").0, 409);
}

#[test]
fn a_failed_job_runs_again_from_its_page() {
    let server = start("retry");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let result = |status| runix_executor::JobResult {
        id: "build".into(),
        status,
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
    };
    let first = agent.next().unwrap().unwrap();
    // While it runs, nothing to run again.
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(!html.contains("Run again"), "{html}");
    agent
        .finish(
            first.task,
            result(runix_executor::Status::Failed {
                step: 1,
                code: Some(1),
            }),
        )
        .unwrap();
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(
        html.contains("action=\"/pipelines/1/jobs/0/retry\"><button>Run again</button>"),
        "{html}"
    );
    let r = browser()
        .post(format!("{server}/pipelines/1/jobs/0/retry"))
        .header("Cookie", &session)
        .send_empty()
        .unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(r.headers().get("location").unwrap(), "/pipelines/1/jobs/0");
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(html.contains("badge off\">queued"), "{html}");
    assert!(
        html.contains("run again by hand: attempt 2 queued"),
        "{html}"
    );
    assert!(!html.contains("Run again</button>"));
    // The agent gets it again, as its second attempt; it passes.
    let second = agent.next().unwrap().unwrap();
    assert_eq!((second.job.id.as_str(), second.attempt), ("build", 2));
    agent
        .finish(second.task, result(runix_executor::Status::Passed))
        .unwrap();
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(html.contains("badge ok\">passed"), "{html}");
    assert!(html.contains("attempt 2"), "{html}");
}

#[test]
fn the_page_of_a_job_shows_its_history() {
    let server = start("history");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let submit = |workflow: &str, branch: &str| {
        let response = browser()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: workflow.into(),
                source: Source {
                    repository: "https://example.org/app.git".into(),
                    revision: "0123456789abcdef".into(),
                },
                branch: Some(branch.into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap();
        assert_eq!(response.status(), 200);
    };
    let job =
        |id: &str| format!("  {id}:\n    runner: linux\n    steps:\n      - run: make {id}\n");
    // #1: test alone, it fails; #2: lint then test, it passes; #3: another pipeline.
    submit(&format!("jobs:\n{}", job("test")), "main");
    submit(&format!("jobs:\n{}{}", job("lint"), job("test")), "fix");
    submit(&format!("name: nightly\njobs:\n{}", job("test")), "main");
    for _ in 0..4 {
        let task = agent.next().unwrap().unwrap();
        let status = if task.task.pipeline == 1 {
            runix_executor::Status::Failed {
                step: 1,
                code: Some(2),
            }
        } else {
            runix_executor::Status::Passed
        };
        agent
            .finish(
                task.task,
                runix_executor::JobResult {
                    id: task.job.id.clone(),
                    status,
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

    // The job test of #2 (its second job): its run, then that of #1 (its first job).
    let (code, html, _) = get(&format!("{server}/pipelines/2/jobs/1"), Some(&session));
    assert_eq!(code, 200);
    let history = &html[html.find("<h2>History</h2>").expect(&html)..];
    let history = &history[..history.find("</ul>").unwrap()];
    let this = history
        .find("<span class=\"name\">#2</span>")
        .expect(history);
    let before = history
        .find("<a class=\"card\" href=\"/pipelines/1/jobs/0\"><div class=\"row\"><span class=\"name\">#1</span><span class=\"badge bad\">failed</span>")
        .expect(history);
    assert!(this < before, "{history}");
    assert!(history.contains("this run · branch fix"), "{history}");
    assert!(history.contains("branch main"), "{history}");
    assert!(history.contains("on box"), "{history}");
    // Another pipeline, another job.
    assert!(!history.contains("#3"), "{history}");
    // A job with no other run has no history.
    let (_, html, _) = get(&format!("{server}/pipelines/3/jobs/0"), Some(&session));
    assert!(!html.contains("<h2>History</h2>"), "{html}");

    // The same from the API.
    let mut r = browser()
        .get(format!("{server}{}", protocol::job_history(1, 0)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 200);
    let runs: Vec<protocol::JobRun> = r.body_mut().read_json().unwrap();
    assert_eq!(
        runs.iter()
            .map(|r| (r.pipeline, r.job, r.branch.as_deref(), r.state.clone()))
            .collect::<Vec<_>>(),
        [
            (
                2,
                1,
                Some("fix"),
                protocol::JobState::Done(runix_executor::Status::Passed)
            ),
            (
                1,
                0,
                Some("main"),
                protocol::JobState::Done(runix_executor::Status::Failed {
                    step: 1,
                    code: Some(2)
                })
            ),
        ]
    );
    assert!(
        runs.iter()
            .all(|r| r.started_at.is_some() && r.ended_at >= r.started_at)
    );
    let r = browser()
        .get(format!("{server}{}", protocol::job_history(1, 5)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 404);
    let r = browser()
        .get(format!("{server}{}", protocol::job_history(1, 0)))
        .call()
        .unwrap();
    assert_eq!(r.status(), 401);
}

#[test]
fn the_page_of_a_job_shows_its_environment() {
    let server = start("environment");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "env:\n  LEVEL: info\n  NOTE: '<b>x</b>'\njobs:\n  deploy:\n    runner: linux\n    matrix:\n      region: [eu]\n    secrets: [DEPLOY_TOKEN]\n    env:\n      LEVEL: debug\n      REGION: 'in ${{ matrix.region }}'\n    steps:\n      - run: make deploy\n  plain:\n    runner: linux\n    steps:\n      - run: make\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let (code, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert_eq!(code, 200);
    assert!(
        html.contains("<h2>Environment</h2><div class=\"card\"><dl class=\"env\"><dt>LEVEL</dt><dd>debug</dd><dt>NOTE</dt><dd>&lt;b&gt;x&lt;/b&gt;</dd><dt>REGION</dt><dd>in eu</dd><dt>DEPLOY_TOKEN</dt><dd class=\"meta\">secret, masked in the log</dd></dl></div>"),
        "{html}"
    );
    // The variables of the workflow alone, for a job that declares none.
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/1"), Some(&session));
    assert!(
        html.contains("<dl class=\"env\"><dt>LEVEL</dt><dd>info</dd><dt>NOTE</dt>"),
        "{html}"
    );
    assert!(!html.contains("DEPLOY_TOKEN"), "{html}");
}

#[test]
fn the_page_of_a_job_shows_what_it_consumed() {
    let server = start("usage");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let task = agent.next().unwrap().unwrap();
    // Not measured yet: no resources.
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(!html.contains("<h2>Resources</h2>"), "{html}");
    agent
        .finish(
            task.task,
            runix_executor::JobResult {
                id: "build".into(),
                status: runix_executor::Status::Passed,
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
                usage: Some(runix_executor::Usage {
                    cpu_ms: 12_400,
                    memory: 512 << 20,
                    disk: Some(3 << 20),
                    received: Some(5 << 20),
                    sent: Some(1 << 20),
                }),
                toolchains: Vec::new(),
                images: Vec::new(),
                clean: false,
            },
        )
        .unwrap();
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    let section = &html[html.find("<h2>Resources</h2>").expect(&html)..];
    let section = &section[..section.find("</ul>").unwrap()];
    assert!(
        section.contains("<li><b class=\"\">12.4 s</b><span>CPU time</span></li>"),
        "{section}"
    );
    assert!(
        section.contains("<li><b class=\"\">512.0 MB</b><span>peak memory</span></li>")
            && section.contains(
                "<li><b class=\"\">5.0 MB</b><span>received from the network</span></li>"
            ),
        "{section}"
    );
    assert!(
        section.contains("<li><b class=\"\">3.0 MB</b><span>workspace at the end</span></li>"),
        "{section}"
    );
    assert!(section.contains("CPUs busy, on average"), "{section}");
    // The API says it too.
    let mut r = browser()
        .get(format!("{server}{}", protocol::pipeline(1)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let view: protocol::PipelineView = r.body_mut().read_json().unwrap();
    assert_eq!(
        view.jobs[0].usage,
        Some(runix_executor::Usage {
            cpu_ms: 12_400,
            memory: 512 << 20,
            disk: Some(3 << 20),
            received: Some(5 << 20),
            sent: Some(1 << 20),
        })
    );
}

#[test]
fn the_page_of_a_job_that_failed_diagnoses_it() {
    let server = start("diagnosis");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make prepare\n      - run: cargo build --release\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let task = agent.next().unwrap().unwrap();
    let line = |stream, text: &str| protocol::Line {
        stream,
        text: text.into(),
        at: None,
    };
    agent
        .lines(
            task.task,
            &[
                line(runix_executor::Stream::Runix, "$ make prepare"),
                line(runix_executor::Stream::Stdout, "prepared"),
                line(runix_executor::Stream::Runix, "$ cargo build --release"),
                line(runix_executor::Stream::Stderr, "sh: 1: cargo: not found"),
                line(runix_executor::Stream::Runix, "exit code 127"),
            ],
        )
        .unwrap();
    // While it runs: nothing to diagnose.
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(!html.contains("<h2>Diagnosis</h2>"), "{html}");
    let r = browser()
        .get(format!("{server}{}", protocol::job_diagnosis(1, 0)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 409);
    agent
        .finish(
            task.task,
            runix_executor::JobResult {
                id: "build".into(),
                status: runix_executor::Status::Failed {
                    step: 2,
                    code: Some(127),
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
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    let section = &html[html.find("<h2>Diagnosis</h2>").expect(&html)..];
    let section = &section[..section.find("</pre></div>").expect(section)];
    assert!(
        section.contains("<p class=\"name\">failed at step 2, exit code 127</p><p class=\"meta\">step <code>cargo build --release</code></p>"),
        "{section}"
    );
    assert!(
        section.contains("Command not found: `cargo` is not on the machine that ran it."),
        "{section}"
    );
    // Its line, linked to where it is in the log.
    assert!(
        section.contains(
            "<a class=\"ln\" href=\"/pipelines/1/jobs/0?page=1#L4\">4</a>sh: 1: cargo: not found"
        ),
        "{section}"
    );
    assert!(!section.contains("prepared"), "{section}");
    // The same from the API.
    let mut r = browser()
        .get(format!("{server}{}", protocol::job_diagnosis(1, 0)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 200);
    let d: protocol::Diagnosis = r.body_mut().read_json().unwrap();
    assert_eq!(
        (d.step, d.code, d.command.as_deref()),
        (Some(2), Some(127), Some("cargo build --release"))
    );
    assert_eq!(
        d.lines,
        [protocol::NumberedLine {
            number: 4,
            text: "sh: 1: cargo: not found".into()
        }]
    );
}

#[test]
fn each_line_of_a_log_says_when_it_was_written() {
    let server = start("timestamps");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let task = agent.next().unwrap().unwrap();
    agent
        .lines(
            task.task,
            &[
                protocol::Line {
                    stream: runix_executor::Stream::Stdout,
                    text: "compiling".into(),
                    at: Some(1_764_000_000_123),
                },
                // From an agent that does not date its lines: dated when received.
                protocol::Line {
                    stream: runix_executor::Stream::Stderr,
                    text: "undated".into(),
                    at: None,
                },
            ],
        )
        .unwrap();
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(
        html.contains("<span id=\"L1\" class=\"out\"><a class=\"ln\" href=\"#L1\">1</a><time class=\"ts\" datetime=\"2025-11-24T16:00:00.123Z\" title=\"2025-11-24T16:00:00.123Z\">16:00:00</time>compiling</span>"),
        "{html}"
    );
    assert!(html.contains("log.txt?timestamps=true\" download>with timestamps</a>"));
    let text = |path: &str| {
        browser()
            .get(format!("{server}{path}"))
            .header("Cookie", &session)
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap()
    };
    // The log as it was by default; with its times when asked.
    let plain = text("/pipelines/1/jobs/0/log.txt");
    assert!(plain.lines().any(|l| l == "  out | compiling"), "{plain}");
    let dated = text("/pipelines/1/jobs/0/log.txt?timestamps=true");
    assert!(
        dated
            .lines()
            .any(|l| l == "2025-11-24T16:00:00.123Z   out | compiling"),
        "{dated}"
    );
    let api = text(&format!(
        "{}?timestamps=true",
        protocol::log(protocol::Task {
            pipeline: 1,
            job: 0
        })
    ));
    assert_eq!(api, dated);
    // The undated line got the time it was received.
    let line = dated
        .lines()
        .find(|l| l.ends_with("err | undated"))
        .unwrap();
    let stamp = &line[..24];
    assert!(stamp.ends_with('Z') && stamp.starts_with("20"), "{line}");
    assert!(stamp.as_bytes()[10] == b'T', "{line}");
    assert!(html.contains("undated</span>"));
}

#[test]
fn the_lines_of_a_log_have_a_level_to_show_or_keep() {
    let server = start("levels");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let task = agent.next().unwrap().unwrap();
    let line = |stream, text: &str| protocol::Line {
        stream,
        text: text.into(),
        at: None,
    };
    use runix_executor::Stream::{Stderr, Stdout};
    agent
        .lines(
            task.task,
            &[
                line(Stdout, "Compiling app v0.1.0"),
                line(Stderr, "warning: unused variable: `x`"),
                line(Stdout, "::debug::cache key 4f2a"),
                line(Stderr, "error[E0308]: mismatched types"),
                line(Stdout, "2026-12-06T10:00:00Z  WARN app: slow"),
                line(Stderr, "Error handling is tested"),
            ],
        )
        .unwrap();
    let page = |query: &str| {
        get(
            &format!("{server}/pipelines/1/jobs/0{query}"),
            Some(&session),
        )
        .1
    };

    // The whole log, each error and warning marked, what it holds counted.
    let html = page("");
    assert!(
        html.contains("<span id=\"L2\" class=\"err lv-warning\">"),
        "{html}"
    );
    assert!(html.contains("<span id=\"L3\" class=\"out lv-debug\">"));
    assert!(html.contains("<span id=\"L4\" class=\"err lv-error\">"));
    assert!(html.contains("<span id=\"L5\" class=\"out lv-warning\">"));
    assert!(
        html.contains("<span id=\"L6\" class=\"err\">"),
        "a sentence is no error"
    );
    assert!(
        html.contains("<a class=\"lv-error\" href=\"/pipelines/1/jobs/0?level=error\">1 error</a>")
    );
    assert!(html.contains(
        "<a class=\"lv-warning\" href=\"/pipelines/1/jobs/0?level=warning\">2 warnings</a>"
    ));
    assert!(html.contains("<label for=\"level\">Level</label>"));

    // Only the errors, then the warnings too: each line keeps its number.
    let html = page("?level=error");
    assert!(html.contains("1 of 6 lines"), "{html}");
    assert!(html.contains("<span id=\"L4\" class=\"err lv-error\">"));
    assert!(!html.contains("id=\"L2\""));
    assert!(html.contains("<option value=\"error\" selected>errors</option>"));
    let html = page("?level=warning&stream=err");
    assert!(html.contains("2 of 6 lines"), "{html}");
    assert!(html.contains("id=\"L2\"") && html.contains("id=\"L4\""));
    assert!(!html.contains("id=\"L5\""), "a warning on stdout");
    // Without the details.
    let html = page("?level=info");
    assert!(
        html.contains("5 of 6 lines") && !html.contains("id=\"L3\""),
        "{html}"
    );
    // A level it does not know: the whole log.
    assert!(page("?level=loud").contains("6 lines"));

    // The same for the API and the download.
    let text = |path: &str| {
        let mut answer = browser()
            .get(format!("{server}{path}"))
            .header("Cookie", &session)
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        (
            answer.status().as_u16(),
            answer.body_mut().read_to_string().unwrap(),
        )
    };
    let log = protocol::log(protocol::Task {
        pipeline: 1,
        job: 0,
    });
    let (code, errors) = text(&format!("{log}?level=error"));
    assert_eq!(code, 200);
    assert_eq!(errors, "  err | error[E0308]: mismatched types\n");
    let (_, warnings) = text(&format!("{log}?level=warning"));
    assert_eq!(warnings.lines().count(), 3, "{warnings}");
    let (_, saved) = text("/pipelines/1/jobs/0/log.txt?level=warning");
    assert_eq!(saved, warnings);
    let (code, refused) = text(&format!("{log}?level=loud"));
    assert_eq!(code, 400);
    assert!(
        refused.contains("one of error, warning, info, debug"),
        "{refused}"
    );
}

#[test]
fn a_structured_log_is_read_and_given_as_structured_data() {
    let server = start("structured");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let task = agent.next().unwrap().unwrap();
    use runix_executor::Stream::Stdout;
    agent
        .lines(
            task.task,
            &[
                protocol::Line {
                    stream: Stdout,
                    text: "starting".into(),
                    at: Some(1_764_000_000_123),
                },
                protocol::Line {
                    stream: Stdout,
                    text: r#"{"level":"warn","msg":"slow <query>","ms":812,"db":"main"}"#.into(),
                    at: None,
                },
                protocol::Line {
                    stream: Stdout,
                    text: r#"{"level":50,"msg":"lost the connection"}"#.into(),
                    at: None,
                },
            ],
        )
        .unwrap();

    // The page: a structured line as its message and fields, of its level.
    let (_, html, _) = get(&format!("{server}/pipelines/1/jobs/0"), Some(&session));
    assert!(
        html.contains("<span id=\"L2\" class=\"out lv-warning\">"),
        "{html}"
    );
    assert!(
        html.contains("<span class=\"msg\">slow &lt;query&gt;</span><wbr><span class=\"kv\"><span class=\"k\">db</span>=main</span><wbr><span class=\"kv\"><span class=\"k\">ms</span>=812</span></span>"),
        "{html}"
    );
    assert!(html.contains("<span id=\"L3\" class=\"out lv-error\">"));
    // Searched: the line as it was written.
    let (_, html, _) = get(
        &format!("{server}/pipelines/1/jobs/0?q=812"),
        Some(&session),
    );
    assert!(html.contains("&quot;ms&quot;:<mark>812</mark>"), "{html}");

    // The API: a JSON object a line, its number in the whole log kept.
    let fetch = |path: &str| {
        let mut answer = browser()
            .get(format!("{server}{path}"))
            .header("Cookie", &session)
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        let kind = answer
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        (
            answer.status().as_u16(),
            kind,
            answer.body_mut().read_to_string().unwrap(),
        )
    };
    let log = protocol::log(protocol::Task {
        pipeline: 1,
        job: 0,
    });
    let (code, kind, body) = fetch(&format!("{log}?format=jsonl&level=warning"));
    assert_eq!((code, kind.as_str()), (200, "application/x-ndjson"));
    let entries: Vec<protocol::LogEntry> = body
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 2, "{body}");
    assert_eq!(
        (entries[0].number, entries[0].level.as_str()),
        (2, "warning")
    );
    assert_eq!(entries[0].message.as_deref(), Some("slow <query>"));
    let fields = entries[0].fields.as_ref().unwrap();
    assert_eq!(fields["ms"], 812);
    assert_eq!(fields["db"], "main");
    assert!(entries[0].at.is_some(), "dated when received");
    assert_eq!((entries[1].number, entries[1].level.as_str()), (3, "error"));
    // A line of text: no message, no fields.
    let (_, _, body) = fetch(&format!("{log}?format=jsonl"));
    let first: protocol::LogEntry = serde_json::from_str(body.lines().next().unwrap()).unwrap();
    assert_eq!(
        first,
        protocol::LogEntry {
            number: 1,
            stream: Stdout,
            at: Some(1_764_000_000_123),
            level: "info".into(),
            text: "starting".into(),
            message: None,
            fields: None,
            job: None,
        }
    );
    // The download, the same.
    let (code, _, saved) = fetch("/pipelines/1/jobs/0/log.txt?format=jsonl");
    assert_eq!((code, saved), (200, body));
    let (code, _, refused) = fetch(&format!("{log}?format=xml"));
    assert_eq!(code, 400);
    assert!(refused.contains("text or jsonl"), "{refused}");
}

#[test]
fn an_agent_has_a_page_with_its_log() {
    let server = start("agent-page");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    agent
        .heartbeat_with(
            Vec::new(),
            None,
            vec![protocol::Line {
                stream: runix_executor::Stream::Stdout,
                text: "error: cannot reach <the cache>".into(),
                at: Some(protocol::now_millis() + 1),
            }],
        )
        .unwrap();
    let (_, home, _) = get(&format!("{server}/"), Some(&session));
    assert!(
        home.contains("<a class=\"name\" href=\"/agents/agent-1\">box</a>"),
        "{home}"
    );
    let (code, html, _) = get(&format!("{server}/agents/agent-1"), Some(&session));
    assert_eq!(code, 200);
    assert!(html.contains("<h1>box</h1>"), "{html}");
    assert!(html.contains("2 lines (the last 500 are kept)"), "{html}");
    assert!(html.contains("<span id=\"L1\" class=\"runix\">"), "{html}");
    assert!(html.contains("registered as agent-1: "));
    assert!(
        html.contains("<span id=\"L2\" class=\"out lv-error\">"),
        "{html}"
    );
    assert!(html.contains("error: cannot reach &lt;the cache&gt;</span>"));
    // Paused from there, then resumed; what it says follows.
    let post = |path: &str| {
        browser()
            .post(format!("{server}{path}"))
            .header("Cookie", &session)
            .send_empty()
            .unwrap()
            .status()
            .as_u16()
    };
    for (action, label, said) in [
        ("pause", "Resume", "paused: it takes no new job"),
        ("resume", "Pause", "resumed: it takes jobs again"),
    ] {
        assert_eq!(post(&format!("/agents/agent-1/{action}")), 303);
        let (_, html, _) = get(&format!("{server}/agents/agent-1"), Some(&session));
        assert!(
            html.contains(&format!("<button>{label}</button>")),
            "{html}"
        );
        assert!(html.contains(said), "{html}");
        assert_eq!(html.contains(">paused</span>"), action == "pause", "{html}");
    }
    assert_eq!(post("/agents/nobody/pause"), 404);
    // By its name too; an agent it does not know.
    assert_eq!(get(&format!("{server}/agents/box"), Some(&session)).0, 200);
    assert_eq!(
        get(&format!("{server}/agents/nobody"), Some(&session)).0,
        404
    );
}

#[test]
fn the_server_has_a_page_with_its_own_log() {
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    // What a server started from the command line does: its events are kept, at its
    // level (the other tests of this process, and their clients, write too).
    let _ = tracing_subscriber::registry()
        .with(runix_api::SystemLog.with_filter(
            tracing_subscriber::filter::Targets::new().with_target("runix", tracing::Level::INFO),
        ))
        .try_init();
    let server = start("system-page");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let (_, home, _) = get(&format!("{server}/"), Some(&session));
    assert!(
        home.contains("<a href=\"/system\">The log of the server</a>"),
        "{home}"
    );
    let (code, html, _) = get(&format!("{server}/system"), Some(&session));
    assert_eq!(code, 200);
    assert!(html.contains("<h1>The server</h1>"), "{html}");
    assert!(html.contains("(the last 1000 are kept)"), "{html}");
    assert!(
        html.contains("runix::http: request method=GET route=/ status=200"),
        "{html}"
    );

    // Not for those who do not run it.
    let created: runix_auth::Created = browser()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(serde_json::json!({ "name": "dev", "role": "developer" }))
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let (_, cookie) = sign_in(&server, &created.token);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let (_, home, _) = get(&format!("{server}/"), Some(&session));
    assert!(!home.contains("href=\"/system\""), "{home}");
    let (code, _, _) = get(&format!("{server}/system"), Some(&session));
    assert_eq!(code, 403);
}

#[test]
fn the_log_of_a_pipeline_is_the_lines_of_its_jobs_as_they_were_written() {
    let server = start("pipeline-log");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 2,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n  lint:\n    runner: linux\n    steps:\n      - run: make lint\n".into(),
            source: Source {
                repository: "https://example.org/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let first = agent.next().unwrap().unwrap();
    let second = agent.next().unwrap().unwrap();
    let (build, lint) = if first.job.id == "build" {
        (first, second)
    } else {
        (second, first)
    };
    // Written in turn by the two jobs, sent job by job.
    let t = protocol::now_millis() + 1_000;
    let line = |text: &str, at: u64| protocol::Line {
        stream: Stream::Stdout,
        text: text.into(),
        at: Some(at),
    };
    agent
        .lines(
            build.task,
            &[line("compiling", t + 1), line("error: boom", t + 3)],
        )
        .unwrap();
    agent
        .lines(
            lint.task,
            &[line("checking", t + 2), line("warning: style", t + 4)],
        )
        .unwrap();

    let fetch = |path: &str| {
        let mut answer = browser()
            .get(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap();
        (
            answer.status().as_u16(),
            answer.body_mut().read_to_string().unwrap_or_default(),
        )
    };
    let (code, text) = fetch("/api/v1/pipelines/1/log");
    assert_eq!(code, 200, "{text}");
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("no `{needle}` in:\n{text}"))
    };
    // Each line after its job, the jobs in turn as they wrote.
    let order = [
        at("build    out | compiling\n"),
        at("lint     out | checking\n"),
        at("build    out | error: boom\n"),
        at("lint     out | warning: style\n"),
    ];
    assert!(order.is_sorted(), "{text}");
    assert_eq!(text.lines().count(), 4, "{text}");

    // By level, dated, as JSON with its job.
    let (_, worse) = fetch("/api/v1/pipelines/1/log?level=warning");
    assert_eq!(
        worse,
        "build    out | error: boom\nlint     out | warning: style\n"
    );
    let (_, dated) = fetch("/api/v1/pipelines/1/log?level=warning&timestamps=true");
    assert!(
        dated
            .lines()
            .all(|l| l.starts_with("20") && l.contains("Z ")),
        "{dated}"
    );
    let (_, json) = fetch("/api/v1/pipelines/1/log?level=warning&format=jsonl");
    let entries: Vec<protocol::LogEntry> = json
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        entries
            .iter()
            .map(|e| (e.job.as_deref(), e.level.as_str(), e.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (Some("build"), "error", "error: boom"),
            (Some("lint"), "warning", "warning: style"),
        ]
    );
    // Its number is its own in the log of its job.
    let (_, job) = fetch("/api/v1/pipelines/1/jobs/0/log");
    let own = job
        .lines()
        .position(|l| l.ends_with("error: boom"))
        .unwrap()
        + 1;
    let build_entry = &entries[0];
    assert_eq!(build_entry.number, own, "{job}");
    assert_eq!(fetch("/api/v1/pipelines/1/log?format=xml").0, 400);
    assert_eq!(fetch("/api/v1/pipelines/9/log").0, 404);

    // The page of the pipeline gives it to save, the same.
    let (_, html, _) = get(&format!("{server}/pipelines/1"), Some(&session));
    assert!(
        html.contains("<a href=\"/pipelines/1/log.txt\" download>Download</a>"),
        "{html}"
    );
    let (code, saved, headers) = get(&format!("{server}/pipelines/1/log.txt"), Some(&session));
    assert_eq!((code, saved), (200, text));
    assert_eq!(
        headers.get("content-disposition").unwrap(),
        "attachment; filename=\"pipeline-1.log\""
    );
}

#[test]
fn the_analytics_draw_the_pipelines_day_by_day() {
    let server = start("analytics");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let submit = |runner: &str| {
        let response = browser()
            .post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!(
                    "jobs:\n  build:\n    runner: {runner}\n    steps:\n      - run: make\n"
                ),
                source: Source {
                    repository: "https://example.org/acme/app.git".into(),
                    revision: "0123456789abcdef".into(),
                },
                branch: None,
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap();
        assert_eq!(response.status(), 200);
    };
    let result = |status, cache| runix_executor::JobResult {
        id: "build".into(),
        status,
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
        cache: Some(cache),
        // What each consumed, as its machine measured it.
        usage: Some(runix_executor::Usage {
            cpu_ms: 1_500,
            memory: 64 * 1024 * 1024,
            disk: Some(2 * 1024 * 1024),
            received: Some(5 << 20),
            sent: Some(1 << 20),
        }),
        toolchains: Vec::new(),
        images: Vec::new(),
        clean: false,
    };
    // One passes, its result reused; one fails, run because its steps changed; one waits
    // for a Mac no one has.
    submit("linux");
    let job = agent.next().unwrap().unwrap();
    // Its steps, dated by the machine: a clone, a build, the tests, then something else.
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        - 60_000;
    let step = |text: &str, at| Line {
        stream: Stream::Runix,
        text: text.into(),
        at: Some(at),
    };
    agent
        .lines(
            job.task,
            &[
                step("$ git clone https://example.org/app.git @ 0123", at),
                step("$ cargo build --release", at + 2_000),
                step("$ cargo test --workspace", at + 5_000),
                step("$ echo done", at + 9_000),
            ],
        )
        .unwrap();
    agent
        .finish(
            job.task,
            result(
                runix_executor::Status::Passed,
                runix_cache::Note {
                    reused: Some(1),
                    saved_ms: 4000,
                    miss: None,
                    shared: false,
                },
            ),
        )
        .unwrap();
    submit("linux");
    let job = agent.next().unwrap().unwrap();
    agent
        .finish(
            job.task,
            result(
                runix_executor::Status::Failed {
                    step: 0,
                    code: Some(2),
                },
                runix_cache::Note {
                    reused: None,
                    saved_ms: 0,
                    miss: Some(runix_cache::Cause::Steps { run: 1 }),
                    shared: false,
                },
            ),
        )
        .unwrap();
    submit("macos");

    let (_, home, _) = get(&format!("{server}/"), Some(&session));
    assert!(
        home.contains("<a href=\"/analytics\">Analytics</a>"),
        "{home}"
    );
    let (code, html, _) = get(&format!("{server}/analytics"), Some(&session));
    assert_eq!(code, 200, "{html}");
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86_400;
    // Today, in the calendar (1970-01-01 is day 0).
    let today = {
        let z = days as i64 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        format!("{y:04}-{m:02}-{d:02}")
    };
    for (value, what) in [
        ("3", "pipelines"),
        ("50%", "success rate (passed or failed)"),
        ("50%", "of the cached jobs reused"),
    ] {
        assert!(
            html.contains(&format!(
                "<li><b class=\"\">{value}</b><span>{what}</span></li>"
            )),
            "{value} {what}: {html}"
        );
    }
    // A bar a day of the 30 days in each of the eight charts, today's in parts, its figures
    // in its tooltip.
    assert_eq!(html.matches("<rect class=\"hit\"").count(), 8 * 30);
    assert!(
        html.contains(&format!(
            "<title>{today}: 1 passed, 1 failed, 1 other</title>"
        )),
        "{html}"
    );
    assert!(html.contains("<rect class=\"ok\""));
    assert!(html.contains("<rect class=\"bad\""));
    assert!(html.contains("<rect class=\"other\""));
    assert!(
        html.contains(&format!("<title>{today}: 50% reused (1 of 2)</title>")),
        "{html}"
    );
    // How long the two jobs that started waited for a machine: milliseconds.
    assert!(
        html.contains(" ms</b><span>median wait for a machine</span></li>"),
        "{html}"
    );
    assert!(
        html.contains(&format!("<title>{today}: "))
            && html.contains(" ms (2 jobs started)</title>"),
        "{html}"
    );
    // The machine time, by what the steps did, from their log.
    assert!(
        html.contains("s downloading, 3s building, 4s testing, "),
        "{html}"
    );
    assert!(html.contains(": 2s downloading,"), "{html}");
    assert!(html.contains("<rect class=\"download\""));
    assert!(html.contains("<rect class=\"build\""));
    assert!(html.contains("<rect class=\"test\""));
    // The same as a table.
    assert!(
        html.contains(&format!(
            "<tr><td>{today}</td><td>3</td><td>1</td><td>1</td>"
        )),
        "{html}"
    );
    assert!(
        html.contains("<td>2s</td><td>3s</td><td>4s</td><td>3.0 s</td><td>64.0 MB</td></tr>"),
        "{html}"
    );
    // The runner: online since it registered, its two jobs run, how much of its
    // capacity they used.
    assert!(html.contains("<h2>Runners</h2>"), "{html}");
    assert!(html.contains("<li><b class=\"\">1</b><span>runners</span></li>"));
    let row = html
        .split("<tr><td>box</td>")
        .nth(1)
        .and_then(|rest| rest.split("</tr>").next())
        .unwrap_or_else(|| panic!("{html}"));
    // Online for as long as this test ran, seconds: how many depends on the machine.
    let online: u64 = row
        .strip_prefix("<td>linux x86_64</td><td>1</td><td>")
        .and_then(|rest| rest.split_once("s · 0%</td>"))
        .and_then(|(seconds, _)| seconds.parse().ok())
        .unwrap_or_else(|| panic!("{row}"));
    assert!(online < 60, "{row}");
    assert!(row.ends_with("<td>2</td><td>online</td>"), "{row}");
    // Today, a share of its capacity online used, with what it is made of.
    let used = html.split(&format!("<title>{today}: ")).any(|rest| {
        rest.split("</title>")
            .next()
            .is_some_and(|t| t.contains("% used (") && t.contains(" of capacity online)"))
    });
    assert!(used, "{html}");
    // What the jobs consumed: their CPU time together, the most memory one held.
    for (value, what) in [
        ("3.0 s", "CPU time of the jobs"),
        ("64.0 MB", "most memory a job held"),
        ("2.0 MB", "largest workspace a job left"),
    ] {
        assert!(
            html.contains(&format!(
                "<li><b class=\"\">{value}</b><span>{what}</span></li>"
            )),
            "{value} {what}: {html}"
        );
    }
    assert!(
        html.contains(&format!(
            "<title>{today}: 3.0 s of CPU time, 2 jobs measured</title>"
        )),
        "{html}"
    );
    assert!(
        html.contains(&format!("<title>{today}: 64.0 MB at most</title>")),
        "{html}"
    );

    // Another period; one that is not.
    let (_, week, _) = get(&format!("{server}/analytics?since=7d"), Some(&session));
    assert!(week.contains("<b class=\"pill\">7 days</b>"));
    assert_eq!(week.matches("<rect class=\"hit\"").count(), 8 * 7);
    let (code, _, _) = get(&format!("{server}/analytics?since=forever"), Some(&session));
    assert_eq!(code, 400);

    // A release of the pipeline that passed, published, and deployed.
    let api = |method: &str, path: &str, body: serde_json::Value| -> String {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .unwrap();
        browser()
            .run(request)
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap_or_default()
    };
    api(
        "POST",
        protocol::RELEASES,
        serde_json::json!({ "version": "1.0.0", "pipeline": 1 }),
    );
    api(
        "POST",
        "/api/v1/releases/1.0.0/publish",
        serde_json::json!(null),
    );
    api(
        "PUT",
        &protocol::environment("staging"),
        serde_json::json!({ "name": "staging", "strategy": "rolling", "instances": 1, "deploy": "./deploy.sh", "runner": "linux" }),
    );
    let answer = api(
        "POST",
        &format!("{}/deploy", protocol::environment("staging")),
        serde_json::json!({ "version": "1.0.0" }),
    );
    let deploying = agent.next().unwrap().unwrap_or_else(|| panic!("{answer}"));
    let mut done = result(
        runix_executor::Status::Passed,
        runix_cache::Note {
            reused: None,
            saved_ms: 0,
            miss: None,
            shared: false,
        },
    );
    done.cache = None;
    done.id = deploying.job.id.clone();
    agent.finish(deploying.task, done).unwrap();
    let started = std::time::Instant::now();
    let html = loop {
        let (_, html, _) = get(&format!("{server}/analytics"), Some(&session));
        if html.contains("1 deployed") || started.elapsed() > Duration::from_secs(10) {
            break html;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(html.contains("<h2>Delivery</h2>"), "{html}");
    for (value, what) in [
        ("1 (1 published)", "releases made"),
        ("1", "deployments"),
        ("0%", "of the deployments failed"),
        ("0%", "rollbacks for a deployment"),
    ] {
        assert!(
            html.contains(&format!(
                "<li><b class=\"\">{value}</b><span>{what}</span></li>"
            )),
            "{value} {what}"
        );
    }
    assert!(
        html.contains(&format!("<title>{today}: 1 made, 1 published</title>")),
        "{html}"
    );
    assert!(
        html.contains(&format!(
            "<title>{today}: 1 deployed, 0 failed, 0 rolled back</title>"
        )),
        "{html}"
    );
    assert!(html.contains(&format!(
        "<tr><td>{today}</td><td>1</td><td>1</td><td>1</td><td>0</td><td>0</td></tr>"
    )));

    // A token of other projects counts none of these.
    let created: runix_auth::Created = browser()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(
            serde_json::json!({ "name": "other", "role": "viewer", "projects": ["other/*"] }),
        )
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let (_, cookie) = sign_in(&server, &created.token);
    let other = cookie.unwrap().split(';').next().unwrap().to_owned();
    let (_, none, _) = get(&format!("{server}/analytics"), Some(&other));
    assert!(
        none.contains("No pipeline started in this period."),
        "{none}"
    );
    // Nor the deliveries, which belong to every project.
    assert!(!none.contains("<h2>Delivery</h2>"), "{none}");
}

#[test]
fn the_server_shows_what_it_noticed_without_any_channel() {
    let server = start("notices");
    let (_, cookie) = sign_in(&server, TOKEN);
    let session = cookie.unwrap().split(';').next().unwrap().to_owned();
    let (code, html, _) = get(&format!("{server}/notifications"), Some(&session));
    assert_eq!(code, 200);
    assert!(html.contains("Nothing noticed yet"), "{html}");
    let (_, home, _) = get(&format!("{server}/"), Some(&session));
    assert!(home.contains("<a href=\"/notifications\">Notifications</a>"));

    // A pipeline of acme fails.
    let mut agent = Client::new(&server);
    agent
        .register(&Register {
            token: TOKEN.into(),
            name: "box".into(),
            capacity: 1,
            organisations: Vec::new(),
            projects: Vec::new(),
            profile: profile(),
            secret: None,
        })
        .unwrap();
    let response = browser()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n".into(),
            source: Source {
                repository: "https://example.org/acme/app.git".into(),
                revision: "0123456789abcdef".into(),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap();
    assert_eq!(response.status(), 200);
    let job = agent.next().unwrap().unwrap();
    agent
        .finish(
            job.task,
            runix_executor::JobResult {
                id: "build".into(),
                status: runix_executor::Status::Failed {
                    step: 0,
                    code: Some(2),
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

    // Told on the page, with where to look, though the server has no channel.
    let (_, html, _) = get(&format!("{server}/notifications"), Some(&session));
    assert!(
        html.contains("<li><a class=\"card\" href=\"/pipelines/1\"><div class=\"row\"><span class=\"name\">main #1 failed</span><span class=\"badge bad\">failed</span></div><p class=\"meta\">build: "),
        "{html}"
    );
    assert!(html.contains("<b class=\"pill\">all 1</b>"), "{html}");
    assert!(html.contains("<a class=\"pill\" href=\"/notifications?event=failed\">failed 1</a>"));
    let (_, only, _) = get(
        &format!("{server}/notifications?event=passed"),
        Some(&session),
    );
    assert!(!only.contains("main #1 failed"), "{only}");

    // The same from the API.
    let notices = |token: &str, query: &str| {
        let mut response = browser()
            .get(format!("{server}{}{query}", protocol::NOTIFICATIONS))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .unwrap();
        (
            response.status().as_u16(),
            response.body_mut().read_to_string().unwrap(),
        )
    };
    let (code, body) = notices(TOKEN, "");
    assert_eq!(code, 200, "{body}");
    let seen: Vec<protocol::NoticeView> = serde_json::from_str(&body).unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(
        (
            seen[0].event.as_str(),
            seen[0].title.as_str(),
            seen[0].path.as_deref(),
            seen[0].branch.as_deref()
        ),
        (
            "failed",
            "main #1 failed",
            Some("/pipelines/1"),
            Some("main")
        )
    );
    assert_eq!(notices(TOKEN, "?event=passed").1, "[]");
    let (code, why) = notices(TOKEN, "?event=colour");
    assert_eq!(code, 400);
    assert!(why.contains("`colour` is not an event"), "{why}");

    // A token of other projects sees none of it.
    let created: runix_auth::Created = browser()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(
            serde_json::json!({ "name": "other", "role": "viewer", "projects": ["other/*"] }),
        )
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert_eq!(notices(&created.token, ""), (200, "[]".to_owned()));
    let (_, cookie) = sign_in(&server, &created.token);
    let other = cookie.unwrap().split(';').next().unwrap().to_owned();
    let (code, none, _) = get(&format!("{server}/notifications"), Some(&other));
    assert_eq!(code, 200);
    assert!(none.contains("Nothing noticed yet"), "{none}");
}

#[test]
fn an_admin_manages_an_organisation_on_its_page_and_nobody_else() {
    let server = start("organisations");
    let api = |method: &str, path: &str, token: &str, body: Option<serde_json::Value>| {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{server}{path}"))
            .header("Authorization", format!("Bearer {token}"));
        let mut answer = match body {
            Some(body) => browser().run(
                request
                    .header("Content-Type", "application/json")
                    .body(body.to_string())
                    .unwrap(),
            ),
            None => browser().run(request.body(String::new()).unwrap()),
        }
        .unwrap();
        (
            answer.status().as_u16(),
            answer.body_mut().read_to_string().unwrap(),
        )
    };
    let token = |body: serde_json::Value| -> String {
        let (code, made) = api("POST", protocol::TOKENS, TOKEN, Some(body));
        assert_eq!(code, 201, "{made}");
        let made: serde_json::Value = serde_json::from_str(&made).unwrap();
        made["token"].as_str().unwrap().to_owned()
    };
    let session = |token: &str| -> String {
        let (code, cookie) = sign_in(&server, token);
        assert_eq!(code, 303);
        cookie.unwrap().split(';').next().unwrap().to_owned()
    };
    let post = |path: &str, session: &str, form: &[(&str, &str)]| {
        let mut answer = browser()
            .post(format!("{server}{path}"))
            .header("Cookie", session)
            .send_form(form.iter().copied())
            .unwrap();
        (
            answer.status().as_u16(),
            answer.body_mut().read_to_string().unwrap(),
        )
    };
    let submitted = Submit {
        workflow: "jobs:\n  build:\n    runner: linux\n    steps: [{ run: 'true' }]\n".into(),
        source: Source {
            repository: "https://example.org/acme/app.git".into(),
            revision: "abc123".into(),
        },
        branch: None,
        tag: None,
        event: None,
        approve: Vec::new(),
        parameters: Default::default(),
    };
    let body = serde_json::to_value(&submitted).unwrap();
    assert_eq!(api("POST", protocol::PIPELINES, TOKEN, Some(body)).0, 200);

    let owner = session(TOKEN);
    let (_, home, _) = get(&format!("{server}/"), Some(&owner));
    assert!(home.contains("href=\"/organisations\""));
    let (code, html, _) = get(&format!("{server}/organisations"), Some(&owner));
    assert_eq!(code, 200);
    assert!(
        html.contains("href=\"/organisations/acme\"") && html.contains("0 jobs running"),
        "{html}"
    );

    // Its quota, changed, then none.
    let page = || get(&format!("{server}/organisations/acme"), Some(&owner)).1;
    assert_eq!(
        post("/organisations/acme/quota", &owner, &[("jobs", "3")]).0,
        303
    );
    assert!(page().contains("0 of 3 jobs running"), "{}", page());
    let (code, html) = post("/organisations/acme/quota", &owner, &[("jobs", "0")]);
    assert!(
        code == 400 && html.contains("at least one job at once"),
        "{html}"
    );
    assert_eq!(
        post("/organisations/acme/quota", &owner, &[("jobs", "")]).0,
        303
    );
    assert!(page().contains("0 jobs running"));

    // Someone invited, to its projects only; the code works, and is never shown again.
    let invite = |projects: &str| {
        let form = [("role", "developer"), ("projects", projects)];
        post("/organisations/acme/invite", &owner, &form)
    };
    for wrong in ["", "other/app", "acme/app, other/app"] {
        let (code, html) = invite(wrong);
        assert!(
            code == 400 && html.contains("the projects of acme only"),
            "{html}"
        );
    }
    let (code, html) = invite("acme/app");
    assert_eq!(code, 201, "{html}");
    let at = html.find("rnxi_").unwrap();
    let invited: String = html[at..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect();
    assert!(!page().contains("rnxi_"));
    let taken = serde_json::json!({ "code": invited, "name": "alice" });
    let (code, made) = api("POST", protocol::ACCEPT, TOKEN, Some(taken));
    assert_eq!(code, 201, "{made}");
    let made: serde_json::Value = serde_json::from_str(&made).unwrap();
    let alice = made["token"].as_str().unwrap().to_owned();
    assert!(page().contains("/organisations/acme/members/alice/revoke"));
    assert!(!page().contains("/members/server/revoke"));

    // Whoever reads sees what runs, not who is there, and changes nothing.
    let viewer = session(&token(
        serde_json::json!({ "name": "eve", "role": "viewer" }),
    ));
    let (code, html, _) = get(&format!("{server}/organisations/acme"), Some(&viewer));
    assert!(
        code == 200 && !html.contains("alice") && !html.contains("<select"),
        "{html}"
    );
    for (path, form) in [
        ("/organisations/acme/quota", &[("jobs", "1")][..]),
        (
            "/organisations/acme/invite",
            &[("role", "viewer"), ("projects", "acme/*")],
        ),
        ("/organisations/acme/members/alice/revoke", &[]),
    ] {
        assert_eq!(post(path, &viewer, form).0, 403, "{path}");
    }
    // Limited to one project, she does not see the whole; and one that is not there.
    let limited = session(&alice);
    let (code, html, _) = get(&format!("{server}/organisations"), Some(&limited));
    assert!(
        code == 200 && !html.contains("/organisations/acme"),
        "{html}"
    );
    assert_eq!(
        get(&format!("{server}/organisations/acme"), Some(&limited)).0,
        404
    );
    assert_eq!(
        get(&format!("{server}/organisations/nobody"), Some(&owner)).0,
        404
    );
    // An admin does not revoke an owner, nor invite as more than they may give.
    token(serde_json::json!({ "name": "boss", "role": "owner" }));
    let admin = session(&token(
        serde_json::json!({ "name": "root", "role": "admin" }),
    ));
    let revoke = |who: &str, session: &str| {
        post(
            &format!("/organisations/acme/members/{who}/revoke"),
            session,
            &[],
        )
        .0
    };
    assert_eq!(revoke("boss", &admin), 403);
    assert_eq!(revoke("root", &admin), 404);
    let form = [("role", "admin"), ("projects", "acme/*")];
    assert_eq!(post("/organisations/acme/invite", &admin, &form).0, 403);

    // Revoked: refused at once.
    assert_eq!(revoke("alice", &owner), 303);
    assert!(!page().contains("alice"));
    assert_eq!(api("GET", protocol::PIPELINES, &alice, None).0, 401);
    let (_, trail) = api("GET", protocol::AUDIT, TOKEN, None);
    for done in ["organisation.quota", "invitation.create", "token.revoke"] {
        assert!(trail.contains(done), "{trail}");
    }
    assert!(trail.contains("token alice") && !trail.contains("rnxi_"));
}
