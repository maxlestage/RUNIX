//! The traces of the pipelines, received by a real OpenTelemetry collector (in Docker),
//! which writes what it accepted to a file.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, PipelineView, Source, Submit, Submitted};
use serde_json::Value;

const TOKEN: &str = "telemetry-test-token-0123456789";
/// The collector, at a fixed version.
const COLLECTOR: &str = "otel/opentelemetry-collector:0.166.0";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-otel-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A collector that receives OTLP/HTTP and writes the traces to `out/traces.json`;
/// removed when dropped.
struct Collector {
    container: String,
    endpoint: String,
    out: PathBuf,
}

impl Collector {
    fn start() -> Result<Collector, String> {
        let dir = temp("collector");
        let out = dir.join("out");
        std::fs::create_dir_all(&out).unwrap();
        // The collector does not run as root: its folder is open to it.
        Command::new("chmod")
            .args(["777"])
            .arg(&out)
            .status()
            .unwrap();
        std::fs::write(
            dir.join("config.yaml"),
            "receivers:\n  otlp:\n    protocols:\n      http:\n        endpoint: 0.0.0.0:4318\nexporters:\n  file:\n    path: /out/traces.json\n    flush_interval: 100ms\nservice:\n  pipelines:\n    traces:\n      receivers: [otlp]\n      exporters: [file]\n",
        )
        .unwrap();
        let run = Command::new("docker")
            .args(["run", "--detach", "--rm", "--publish", "127.0.0.1::4318"])
            .arg("--volume")
            .arg(format!(
                "{}:/etc/runix-otel.yaml:ro",
                dir.join("config.yaml").display()
            ))
            .arg("--volume")
            .arg(format!("{}:/out", out.display()))
            .args([COLLECTOR, "--config", "/etc/runix-otel.yaml"])
            .output()
            .map_err(|e| format!("docker: {e}"))?;
        if !run.status.success() {
            return Err(String::from_utf8_lossy(&run.stderr).trim().to_owned());
        }
        let container = String::from_utf8_lossy(&run.stdout).trim().to_owned();
        let port = Command::new("docker")
            .args(["port", &container, "4318/tcp"])
            .output()
            .map_err(|e| e.to_string())?;
        let port = String::from_utf8_lossy(&port.stdout)
            .lines()
            .next()
            .and_then(|l| l.rsplit(':').next().map(str::to_owned))
            .ok_or("no port published")?;
        let collector = Collector {
            container,
            endpoint: format!("http://127.0.0.1:{port}"),
            out,
        };
        // Ready when its receiver answers.
        let started = Instant::now();
        loop {
            let ready = ureq::post(format!("{}/v1/traces", collector.endpoint))
                .header("Content-Type", "application/json")
                .send("{}")
                .is_ok();
            if ready {
                return Ok(collector);
            }
            if started.elapsed() > Duration::from_secs(60) {
                return Err("the collector did not start in 60 s".into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Every span it wrote, flattened.
    fn spans(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.out.join("traces.json")).unwrap_or_default();
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .flat_map(|request| {
                request["resourceSpans"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .flat_map(|rs| {
                let service = rs["resource"]["attributes"].clone();
                rs["scopeSpans"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .flat_map(move |ss| {
                        let service = service.clone();
                        ss["spans"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .map(move |mut span| {
                                span["service"] = service.clone();
                                span
                            })
                    })
            })
            .collect()
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.container])
            .output();
    }
}

fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|a| a["key"] == key)
        .map(|a| &a["value"])
}

fn text<'a>(span: &'a Value, key: &str) -> &'a str {
    attribute(span, key)
        .and_then(|v| v["stringValue"].as_str())
        .unwrap_or_default()
}

#[test]
fn the_trace_of_a_pipeline_reaches_a_real_collector() {
    let collector = match Collector::start() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipped: no OpenTelemetry collector in Docker here ({e})");
            return;
        }
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: Some(collector.endpoint.clone()),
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

    let repo = temp("repo");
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
    std::fs::write(repo.join("README.md"), "app\n").unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let os = std::env::consts::OS;
    let workflow = format!(
        "pipeline:\n  name: main\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - run: sleep 0.3\n    test:\n      runner: {os}\n      depends_on: [build]\n      steps:\n        - run: exit 3\n    deploy:\n      runner: {os}\n      depends_on: [test]\n      steps:\n        - run: echo never\n"
    );
    let id = ureq::post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow,
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline;

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };
    let started = Instant::now();
    loop {
        let v: PipelineView = ureq::get(format!("{server}{}", protocol::pipeline(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        if v.outcome.is_some() {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
        std::thread::sleep(Duration::from_millis(100));
    }

    // What the collector accepted and wrote.
    let started = Instant::now();
    let spans = loop {
        let spans = collector.spans();
        if spans.len() >= 4 {
            break spans;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the collector wrote {spans:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(spans.len(), 4, "{spans:#?}");
    let root = spans
        .iter()
        .find(|s| s["name"] == "pipeline main")
        .expect("the pipeline span");
    assert_eq!(text(root, "runix.outcome"), "failed");
    assert_eq!(text(root, "runix.branch"), "main");
    assert_eq!(root["status"]["code"], 2);
    assert_eq!(
        attribute(root, "runix.pipeline.id").unwrap()["intValue"],
        id.to_string()
    );
    let service = root["service"].as_array().unwrap();
    assert!(
        service
            .iter()
            .any(|a| a["key"] == "service.name" && a["value"]["stringValue"] == "runix")
    );
    let trace = root["traceId"].as_str().unwrap();
    assert_eq!(trace.len(), 32);
    let job = |name: &str| {
        let span = spans
            .iter()
            .find(|s| s["name"] == format!("job {name}"))
            .unwrap_or_else(|| panic!("job {name}: {spans:#?}"));
        assert_eq!(span["traceId"], trace);
        assert_eq!(span["parentSpanId"], root["spanId"]);
        span
    };
    let build = job("build");
    assert_eq!(text(build, "runix.job.result"), "passed");
    assert_eq!(text(build, "runix.agent"), "machine-a");
    assert_eq!(text(build, "runix.execution"), "real");
    assert!(attribute(build, "runix.queue.wait_ms").is_some());
    let nanos = |span: &Value, key: &str| span[key].as_str().unwrap().parse::<u128>().unwrap();
    let ran = nanos(build, "endTimeUnixNano") - nanos(build, "startTimeUnixNano");
    assert!(
        ran >= 300_000_000,
        "the job slept 0.3 s, its span lasts {ran} ns"
    );
    assert!(nanos(root, "startTimeUnixNano") <= nanos(build, "startTimeUnixNano"));
    assert!(nanos(root, "endTimeUnixNano") >= nanos(job("test"), "endTimeUnixNano"));
    let test = job("test");
    assert_eq!(text(test, "runix.job.result"), "failed");
    assert_eq!(test["status"]["code"], 2);
    assert_eq!(text(job("deploy"), "runix.job.result"), "skipped");

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
