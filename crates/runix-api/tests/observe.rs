//! The server observed: its Prometheus metrics, its health and its alerts, from real
//! requests, a real agent and real jobs.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, Alert, Health, PipelineView, Source, Submit, Submitted};

const TOKEN: &str = "observe-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-observe-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(name: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(name),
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

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn get(server: &str, path: &str) -> (u16, String) {
    let mut r = http()
        .get(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

fn submit(server: &str, workflow: &str, source: &Source) -> u64 {
    http()
        .post(format!("{server}{}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(Submit {
            workflow: workflow.into(),
            source: source.clone(),
            branch: None,
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        })
        .unwrap()
        .body_mut()
        .read_json::<Submitted>()
        .unwrap()
        .pipeline
}

fn alerts(server: &str) -> Vec<Alert> {
    let (code, body) = get(server, protocol::ALERTS);
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

/// The value of a sample of the metrics, by its name and labels as written.
fn sample(metrics: &str, series: &str) -> Option<f64> {
    metrics
        .lines()
        .find_map(|l| l.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
}

#[test]
fn metrics_health_and_alerts_follow_what_happens() {
    let server = start("data");
    // Nothing without a token.
    let r = http()
        .get(format!("{server}{}", protocol::METRICS))
        .call()
        .unwrap();
    assert_eq!(r.status(), 401);

    let (code, body) = get(&server, protocol::HEALTH);
    assert_eq!(code, 200, "{body}");
    let health: Health = serde_json::from_str(&body).unwrap();
    assert_eq!(health.status, "ok");
    let services: Vec<&str> = health.checks.iter().map(|c| c.service.as_str()).collect();
    assert_eq!(
        services,
        [
            "api",
            "database",
            "artifact store",
            "disk",
            "secrets",
            "agents",
            "queue",
            "scheduler",
            "cache",
            "registry",
            "webhooks"
        ]
    );
    assert!(health.checks.iter().all(|c| c.ok), "{health:?}");
    let detail = |h: &Health, service: &str| {
        h.checks
            .iter()
            .find(|c| c.service == service)
            .map(|c| (c.ok, c.detail.clone()))
            .unwrap()
    };
    // The disk of the data: room left, and on which mount point.
    let (ok, disk) = detail(&health, "disk");
    assert!(ok, "{disk}");
    assert!(
        disk.contains(" free of ") && disk.ends_with(" %)"),
        "{disk}"
    );
    assert_eq!(detail(&health, "queue"), (true, "no job waiting".into()));
    assert_eq!(
        detail(&health, "webhooks"),
        (true, "not enabled (no --webhook-secret)".into())
    );
    assert!(alerts(&server).is_empty());

    // A delivery of a forge, counted: refused here, webhooks not being enabled.
    let refused = http()
        .post(format!("{server}/api/v1/hooks/git"))
        .header("X-GitHub-Event", "ping")
        .send("{}")
        .unwrap();
    assert_eq!(refused.status(), 404);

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
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let os = std::env::consts::OS;
    let workflow = format!(
        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: sleep 1 && mkdir -p out && echo built > out/app\n      - artifact: {{ upload: out, name: dist }}\n"
    );

    // A job waits and no agent is online: a critical alert, and the queue is unhealthy.
    let first = submit(&server, &workflow, &source);
    let (code, body) = get(&server, protocol::HEALTH);
    assert_eq!(code, 503, "{body}");
    let health: Health = serde_json::from_str(&body).unwrap();
    assert_eq!(health.status, "degraded");
    let (ok, why) = detail(&health, "queue");
    assert!(!ok, "{why}");
    assert!(
        why.starts_with("1 job ready, the oldest waiting ")
            && why.ends_with(": no machine takes jobs"),
        "{why}"
    );
    let a = alerts(&server);
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(
        (a[0].name.as_str(), a[0].severity.as_str()),
        ("no-agent-online", "critical")
    );

    // An agent comes, and runs it.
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
        let (_, body) = get(&server, &protocol::pipeline(first));
        let v: PipelineView = serde_json::from_str(&body).unwrap();
        if v.outcome.is_some() {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{v:?}");
        std::thread::sleep(Duration::from_millis(100));
    }

    // A job no machine of the fleet can run: a warning that names it.
    let other = if os == "linux" { "windows" } else { "linux" };
    let stuck = submit(
        &server,
        &format!("jobs:\n  port:\n    runner: {other}\n    steps:\n      - run: make\n"),
        &source,
    );
    let a = alerts(&server);
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].name, "jobs-without-machine");
    assert!(a[0].summary.contains(&format!("#{stuck} port")), "{a:?}");

    let (code, metrics) = get(&server, protocol::METRICS);
    assert_eq!(code, 200);
    assert!(metrics.contains("# TYPE runix_queue_wait_seconds histogram"));
    assert_eq!(
        sample(
            &metrics,
            "runix_agents{state=\"online\",execution=\"real\"}"
        ),
        Some(1.0)
    );
    assert_eq!(sample(&metrics, "runix_jobs{state=\"passed\"}"), Some(1.0));
    assert_eq!(sample(&metrics, "runix_jobs{state=\"queued\"}"), Some(1.0));
    assert_eq!(
        sample(&metrics, "runix_pipelines{outcome=\"passed\"}"),
        Some(1.0)
    );
    // How long the job ran (a second at least: it sleeps one), and the pipeline took,
    // from the queueing of its job (before any agent came) to its end.
    assert!(metrics.contains("# TYPE runix_job_duration_seconds histogram"));
    let job = |series: &str| {
        sample(
            &metrics,
            &format!("runix_job_duration_seconds{series}{{result=\"passed\",execution=\"real\"}}"),
        )
    };
    assert_eq!(job("_count"), Some(1.0));
    let ran = job("_sum").unwrap();
    assert!((1.0..60.0).contains(&ran), "{ran}");
    let bucket = |le: &str| {
        sample(
            &metrics,
            &format!(
                "runix_job_duration_seconds_bucket{{result=\"passed\",execution=\"real\",le=\"{le}\"}}"
            ),
        )
    };
    assert_eq!(bucket("1"), Some(0.0));
    assert_eq!(bucket("3600"), Some(1.0));
    assert_eq!(bucket("+Inf"), Some(1.0));
    let pipeline = |series: &str| {
        sample(
            &metrics,
            &format!("runix_pipeline_duration_seconds{series}{{outcome=\"passed\"}}"),
        )
    };
    assert_eq!(pipeline("_count"), Some(1.0));
    assert!(pipeline("_sum").unwrap() >= ran);
    // The job still in the queue is in neither.
    assert!(!metrics.contains("runix_job_duration_seconds_count{result=\"queued\""));
    assert_eq!(
        sample(&metrics, "runix_scheduler_placements_total"),
        Some(1.0)
    );
    assert_eq!(
        sample(&metrics, "runix_queue_wait_seconds_count"),
        Some(1.0)
    );
    assert_eq!(
        sample(&metrics, "runix_queue_wait_seconds_bucket{le=\"+Inf\"}"),
        Some(1.0)
    );
    assert!(sample(&metrics, "runix_artifact_uploads_total{result=\"stored\"}").unwrap() >= 1.0);
    // The job no machine runs is ready; nothing of the cache nor of the registries.
    assert_eq!(sample(&metrics, "runix_queue_ready_jobs"), Some(1.0));
    assert_eq!(sample(&metrics, "runix_agents_paused"), Some(0.0));
    // What the server process uses, and its machine.
    assert!(sample(&metrics, "process_resident_memory_bytes").unwrap() > 0.0);
    assert!(sample(&metrics, "process_virtual_memory_bytes").unwrap() > 0.0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let started = sample(&metrics, "process_start_time_seconds").unwrap();
    assert!(started > now - 3600.0 && started <= now, "{started} {now}");
    if cfg!(target_os = "linux") {
        assert!(sample(&metrics, "process_cpu_seconds_total").unwrap() > 0.0);
        assert!(sample(&metrics, "process_open_fds").unwrap() >= 3.0);
        assert!(sample(&metrics, "process_threads").unwrap() >= 1.0);
    }
    assert!(sample(&metrics, "runix_system_cpus").unwrap() >= 1.0);
    let total = sample(&metrics, "runix_system_memory_bytes{kind=\"total\"}").unwrap();
    let available = sample(&metrics, "runix_system_memory_bytes{kind=\"available\"}").unwrap();
    assert!(total > 0.0 && available <= total);
    if cfg!(unix) {
        assert!(sample(&metrics, "runix_system_load{period=\"1m\"}").unwrap() >= 0.0);
    }
    // The disk of the data, the same mount point as the health check says.
    let mount = metrics
        .lines()
        .find_map(|l| l.strip_prefix("runix_data_disk_bytes{mount=\""))
        .and_then(|l| l.split('"').next())
        .expect("the disk of the data is measured")
        .to_owned();
    assert!(disk.contains(&format!(" on {mount} (")), "{disk} {mount}");
    let total = sample(
        &metrics,
        &format!("runix_data_disk_bytes{{mount=\"{mount}\",kind=\"total\"}}"),
    )
    .unwrap();
    let free = sample(
        &metrics,
        &format!("runix_data_disk_bytes{{mount=\"{mount}\",kind=\"available\"}}"),
    )
    .unwrap();
    assert!(total > 0.0 && free <= total);
    assert_eq!(
        sample(&metrics, "runix_cache_jobs{result=\"missed\"}"),
        Some(0.0)
    );
    assert_eq!(
        sample(&metrics, "runix_registry_entries{registry=\"cargo\"}"),
        Some(0.0)
    );
    assert_eq!(
        sample(
            &metrics,
            "runix_webhook_deliveries_total{forge=\"github\",status=\"404\"}"
        ),
        Some(1.0)
    );
    // The queue is healthy again: a machine takes jobs, even if none can run that one.
    let (code, body) = get(&server, protocol::HEALTH);
    assert_eq!(code, 200, "{body}");
    // Requests counted by the route they matched, not by their path.
    assert!(
        sample(
            &metrics,
            "runix_http_requests_total{route=\"/api/v1/pipelines/{pipeline}\",method=\"GET\",status=\"200\"}"
        )
        .unwrap()
            >= 1.0,
        "{metrics}"
    );
    assert!(
        metrics.contains(
            "runix_http_request_duration_seconds_count{route=\"/api/v1/agents/jobs/next\"}"
        )
    );
    assert_eq!(
        sample(
            &metrics,
            "runix_http_requests_total{route=\"/api/v1/alerts\",method=\"GET\",status=\"200\"}"
        ),
        Some(3.0)
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();

    // The audit trail keeps what the agent did: the job it took, its end, the
    // artifact it published; not its heartbeats nor its lines.
    let (code, body) = get(
        &server,
        &format!("{}?actor=agent:machine-a", protocol::AUDIT),
    );
    assert_eq!(code, 200, "{body}");
    let trail: Vec<protocol::AuditEntry> = serde_json::from_str(&body).unwrap();
    let mut done: Vec<(String, String)> = trail
        .iter()
        .map(|e| (e.action.clone(), e.object.clone().unwrap_or_default()))
        .collect();
    done.sort();
    assert_eq!(
        done,
        [
            (
                "artifact.publish".to_owned(),
                format!("artifact dist of job build of pipeline {first}: 1 file(s), 6 bytes")
            ),
            (
                "job.finish".to_owned(),
                format!("job build of pipeline {first}: passed")
            ),
            (
                "job.start".to_owned(),
                format!("job build of pipeline {first} (attempt 1)")
            ),
        ],
        "{trail:?}"
    );
    assert!(
        trail.iter().all(|e| e.status < 300 && e.ip != "-"),
        "{trail:?}"
    );
    let (_, body) = get(&server, &format!("{}?action=job.finish", protocol::AUDIT));
    let finished: Vec<protocol::AuditEntry> = serde_json::from_str(&body).unwrap();
    assert_eq!(finished.len(), 1, "{finished:?}");
    assert_eq!(finished[0].actor, "agent:machine-a");
    assert_eq!(
        finished[0].route,
        "/api/v1/agents/jobs/{pipeline}/{job}/finish"
    );

    // What the machine of the agent uses, as it measured it: shown by the server.
    let memory = sample(
        &metrics,
        "runix_agent_memory_bytes{agent=\"machine-a\",kind=\"total\"}",
    )
    .expect("the memory of the machine of the agent");
    assert!(memory > 0.0);
    let disk = sample(
        &metrics,
        "runix_agent_disk_bytes{agent=\"machine-a\",kind=\"total\"}",
    )
    .unwrap();
    let free = sample(
        &metrics,
        "runix_agent_disk_bytes{agent=\"machine-a\",kind=\"available\"}",
    )
    .unwrap();
    assert!(disk > 0.0 && free <= disk);
    if cfg!(unix) {
        assert!(
            sample(
                &metrics,
                "runix_agent_load{agent=\"machine-a\",period=\"1m\"}"
            )
            .is_some()
        );
    }
    let (_, body) = get(&server, protocol::AGENTS);
    let agents: Vec<protocol::AgentView> = serde_json::from_str(&body).unwrap();
    let machine = agents[0].machine.clone().expect("measured");
    assert_eq!(machine.memory_total as f64, memory);
    assert_eq!(machine.disk_total as f64, disk);

    // An agent whose disk is nearly full: a warning that names it, gone once there is
    // room again.
    let mut full = runix_runner::Client::new(&server);
    full.register(&protocol::Register {
        token: TOKEN.into(),
        name: "nearly-full".into(),
        capacity: 1,
        profile: runix_runner_agent::detect(&work),
        organisations: Vec::new(),
        projects: Vec::new(),
        secret: None,
    })
    .unwrap();
    let mut load = protocol::MachineLoad {
        memory_total: 8_000_000_000,
        memory_available: 4_000_000_000,
        load: Some([0.5, 0.4, 0.3]),
        disk_total: 50_000_000_000,
        disk_available: 120_000_000,
    };
    full.heartbeat(Vec::new(), Some(load.clone())).unwrap();
    let a = alerts(&server);
    let warning = a
        .iter()
        .find(|a| a.name == "agent-disk-full")
        .unwrap_or_else(|| panic!("{a:?}"));
    assert_eq!(warning.severity, "warning");
    assert_eq!(
        warning.summary,
        "the disk of agents is nearly full: nearly-full (120.0 MB free of 50.0 GB)"
    );
    let (_, metrics) = get(&server, protocol::METRICS);
    assert_eq!(
        sample(
            &metrics,
            "runix_agent_disk_bytes{agent=\"nearly-full\",kind=\"available\"}"
        ),
        Some(120_000_000.0)
    );
    assert_eq!(
        sample(
            &metrics,
            "runix_agent_load{agent=\"nearly-full\",period=\"15m\"}"
        ),
        Some(0.3)
    );
    load.disk_available = 20_000_000_000;
    full.heartbeat(Vec::new(), Some(load)).unwrap();
    let a = alerts(&server);
    assert!(a.iter().all(|a| a.name != "agent-disk-full"), "{a:?}");
}

#[test]
fn a_change_of_the_workflow_of_a_repository_goes_into_the_audit_trail() {
    let server = start("workflow-change");
    let source = |repository: &str| Source {
        repository: repository.into(),
        revision: "0123456789abcdef0123456789abcdef01234567".into(),
    };
    let before = "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo one\n";
    let after = "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo two\n";
    let changes = |server: &str| -> Vec<protocol::AuditEntry> {
        let (code, body) = get(
            server,
            &format!("{}?action=workflow.change", protocol::AUDIT),
        );
        assert_eq!(code, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };

    // The same workflow again: nothing changed.
    submit(&server, before, &source("https://example.com/a.git"));
    let second = submit(&server, before, &source("https://example.com/a.git"));
    assert!(changes(&server).is_empty());
    // Another workflow in another repository: not a change of the first one.
    submit(&server, after, &source("https://example.com/b.git"));
    assert!(changes(&server).is_empty());

    // Another workflow in the same repository: a change, said once, by who made it.
    let third = submit(&server, after, &source("https://example.com/a.git"));
    submit(&server, after, &source("https://example.com/a.git"));
    let trail = changes(&server);
    assert_eq!(trail.len(), 1, "{trail:?}");
    let entry = &trail[0];
    let sha = |text: &str| runix_artifacts::sha256_of_bytes(text.as_bytes());
    assert_eq!(
        entry.object.as_deref(),
        Some(
            format!(
                "workflow {} of https://example.com/a.git: changed since pipeline {second} ({} → {}), in pipeline {third}",
                entry.object.as_deref().unwrap().split(' ').nth(1).unwrap(),
                &sha(before)[..12],
                &sha(after)[..12]
            )
            .as_str()
        ),
        "{entry:?}"
    );
    assert_eq!(entry.method, "POST");
    assert_eq!(entry.route, protocol::PIPELINES);
    assert!(entry.status < 300, "{entry:?}");
    // The request itself is kept too, as always.
    let (_, body) = get(&server, protocol::AUDIT);
    let all: Vec<protocol::AuditEntry> = serde_json::from_str(&body).unwrap();
    let submitted = all
        .iter()
        .filter(|e| {
            e.route == protocol::PIPELINES && e.method == "POST" && e.action != "workflow.change"
        })
        .count();
    assert_eq!(submitted, 5, "{all:?}");
}
