//! Deployments through a real server and a real agent, with a real deployment script
//! that writes where the instances "run": approvals, locks, rolling, a failed health
//! check rolled back by itself, a rollback by hand, blue/green, progressive waves,
//! conditions (after another environment, within a window), the incidents of the
//! deployments that failed, containers of Docker, servers reached through ssh, and a
//! Deployment of Kubernetes (in the CI, on a cluster of kind).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_deploy::{
    DeployRequest, DeploymentState, DeploymentView, Environment, EnvironmentView, Incident,
    IncidentNote, IncidentState, Kind, Strategy,
};
use runix_executor::Status;
use runix_runner::protocol::{
    self, JobState, NewRelease, PipelineView, SecretView, SetSecret, Source, Submit, Submitted,
};

const TOKEN: &str = "deploy-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-dep-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start() -> String {
    start_in("data")
}

fn start_in(data: &str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp(data),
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

struct Api(String);

impl Api {
    fn http() -> ureq::Agent {
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into()
    }

    fn post<B: serde::Serialize>(&self, path: &str, body: &B) -> (u16, String) {
        let mut r = Api::http()
            .post(format!("{}{path}", self.0))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(body)
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    }

    fn put<B: serde::Serialize>(&self, path: &str, body: &B) -> (u16, String) {
        let mut r = Api::http()
            .put(format!("{}{path}", self.0))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(body)
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    }

    fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        Api::http()
            .get(format!("{}{path}", self.0))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    }

    /// The log of a deployment.
    fn said(&self, d: &runix_deploy::Deployment) -> String {
        let of = format!("{}/log", protocol::pipeline(d.pipeline.unwrap()));
        let asked = Api::http()
            .get(format!("{}{of}", self.0))
            .header("Authorization", format!("Bearer {TOKEN}"));
        let mut answer = asked.call().unwrap();
        answer.body_mut().read_to_string().unwrap()
    }

    /// Deploys, and waits for the end of the deployment (and of its rollback, if any).
    fn finished(&self, id: u64) -> DeploymentView {
        let started = Instant::now();
        loop {
            let v: DeploymentView = self.get(&protocol::deployment(id));
            if !matches!(
                v.deployment.state,
                DeploymentState::Running | DeploymentState::WaitingApproval
            ) {
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn deploy(&self, env: &str, version: &str) -> (u16, Option<DeploymentView>) {
        let (code, body) = self.post(
            &format!("{}/deploy", protocol::environment(env)),
            &DeployRequest {
                version: version.into(),
            },
        );
        (code, serde_json::from_str(&body).ok())
    }

    /// The same, with the answer as it is.
    fn deploy_raw(&self, env: &str, version: &str) -> (u16, String) {
        self.post(
            &format!("{}/deploy", protocol::environment(env)),
            &DeployRequest {
                version: version.into(),
            },
        )
    }
}

fn read(dir: &Path, file: &str) -> String {
    std::fs::read_to_string(dir.join(file))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

#[test]
fn releases_go_to_environments_and_come_back_when_they_fail() {
    let server = start();
    let api = Api(server.clone());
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
    // A plugin of the project that deploys: it keeps what it is asked to do.
    let deployer = repo.join(".runix/plugins/deployer");
    std::fs::create_dir_all(&deployer).unwrap();
    std::fs::write(
        deployer.join("plugin.yml"),
        "name: deployer\nversion: 1.0.0\nrun: sh \"$RUNIX_PLUGIN_DIR/deploy.sh\"\ninputs:\n  action: { required: true }\n  version: { required: true }\n  environment: { required: true }\n  instance: {}\n  slot: {}\n  region: { required: true }\n  dir: { required: true }\n",
    )
    .unwrap();
    std::fs::write(
        deployer.join("deploy.sh"),
        r#"d="$RUNIX_INPUT_DIR"
echo "$RUNIX_INPUT_ACTION $RUNIX_INPUT_VERSION $RUNIX_INPUT_ENVIRONMENT $RUNIX_INPUT_INSTANCE $RUNIX_INPUT_SLOT $RUNIX_INPUT_REGION" >> "$d/plugin-log"
case "$RUNIX_INPUT_ACTION" in
  deploy) echo "$RUNIX_INPUT_VERSION" > "$d/plugin-$RUNIX_INPUT_SLOT" ;;
  check) test "$(cat "$d/plugin-$RUNIX_INPUT_SLOT")" = "$RUNIX_INPUT_VERSION" ;;
  switch) echo "$RUNIX_INPUT_SLOT" > "$d/plugin-live" ;;
  *) exit 9 ;;
esac
"#,
    )
    .unwrap();
    git(&["init", "--quiet"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "app"]);
    let source = Source {
        repository: repo.display().to_string(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let os = std::env::consts::OS;

    let work = temp("work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: server.clone(),
            token: TOKEN.into(),
            name: "deployer".into(),
            capacity: 2,
            work: work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&work);
        let stop = stop.clone();
        std::thread::spawn(move || runix_runner::serve(&config, &profile, &stop, &|_| {}))
    };

    // One passed pipeline, three versions made from it.
    let (_, body) = api.post(
        protocol::PIPELINES,
        &Submit {
            workflow: format!(
                "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: 'true'\n"
            ),
            source: source.clone(),
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        },
    );
    let pipeline = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let started = Instant::now();
    while api
        .get::<PipelineView>(&protocol::pipeline(pipeline))
        .outcome
        .is_none()
    {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(100));
    }
    for version in ["1.0.0", "1.1.0", "2.0.0-bad"] {
        let (code, _) = api.post(
            protocol::RELEASES,
            &NewRelease {
                version: version.into(),
                pipeline,
                notes: None,
                simulated: false,
            },
        );
        assert_eq!(code, 201);
    }

    // Where the instances run: each deployed instance writes its version there; the
    // health check reads it back, and fails for a "bad" version.
    let servers = temp("servers");
    let s = servers.display();
    let production = Environment {
        name: "production".into(),
        strategy: Strategy::Rolling,
        instances: 2,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: format!("echo \"$RUNIX_WITH_VERSION\" > {s}/instance-$RUNIX_WITH_INSTANCE"),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: None,
        service: None,
        check: Some(format!(
            "case \"$RUNIX_WITH_VERSION\" in *bad*) echo unhealthy; exit 1;; esac; test \"$(cat {s}/instance-$RUNIX_WITH_INSTANCE)\" = \"$RUNIX_WITH_VERSION\""
        )),
        stop: None,
        switch: None,
        runner: os.into(),
        approval: true,
        locked: false,
        published_only: true,
        check_timeout: None,
        auto_rollback: true,
        active: None,
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: Vec::new(),
        files: None,
    };
    let (code, body) = api.put(&protocol::environment("production"), &production);
    assert_eq!(code, 201, "{body}");
    let mut wrong = production.clone();
    wrong.instances = 0;
    assert_eq!(api.put(&protocol::environment("broken"), &wrong).0, 400);

    // Only published releases here.
    assert_eq!(api.deploy("production", "1.0.0").0, 409);
    for v in ["1.0.0", "1.1.0", "2.0.0-bad"] {
        assert_eq!(
            api.post(&format!("{}/publish", protocol::release(v)), &())
                .0,
            200
        );
    }
    // It waits for an approval, then runs.
    let (code, d) = api.deploy("production", "1.0.0");
    assert_eq!(code, 201);
    let d = d.unwrap().deployment;
    assert_eq!(d.state, DeploymentState::WaitingApproval);
    assert_eq!(
        api.post(&format!("{}/approve", protocol::deployment(d.id)), &())
            .0,
        200
    );
    let done = api.finished(d.id);
    assert_eq!(
        done.deployment.state,
        DeploymentState::Succeeded,
        "{done:?}"
    );
    assert_eq!(
        (read(&servers, "instance-1"), read(&servers, "instance-2")),
        ("1.0.0".into(), "1.0.0".into())
    );

    // Locked: nothing goes.
    assert_eq!(
        api.post(
            &format!("{}/lock", protocol::environment("production")),
            &()
        )
        .0,
        200
    );
    assert_eq!(api.deploy("production", "1.1.0").0, 409);
    assert_eq!(
        api.post(
            &format!("{}/unlock", protocol::environment("production")),
            &()
        )
        .0,
        200
    );

    let deploy = |version: &str| {
        let (code, d) = api.deploy("production", version);
        assert_eq!(code, 201, "{version}");
        let id = d.unwrap().deployment.id;
        api.post(&format!("{}/approve", protocol::deployment(id)), &());
        api.finished(id)
    };
    let next = deploy("1.1.0");
    assert_eq!(next.deployment.state, DeploymentState::Succeeded);
    assert_eq!(next.deployment.from.as_deref(), Some("1.0.0"));

    // A version whose health check fails: the deployment fails, and rolls back by
    // itself to the version before.
    let bad = deploy("2.0.0-bad");
    assert_eq!(bad.deployment.state, DeploymentState::Failed);
    let reason = bad.deployment.reason.clone().unwrap();
    assert!(reason.contains("instance-1 failed at step 3"), "{reason}");
    let view: EnvironmentView = api.get(&protocol::environment("production"));
    let rollback = &view.journal[0];
    assert_eq!(
        (rollback.kind, rollback.version.as_str()),
        (Kind::Rollback, "1.1.0")
    );
    assert_eq!(rollback.rolls_back, Some(bad.deployment.id));
    let rolled = api.finished(rollback.id);
    assert_eq!(rolled.deployment.state, DeploymentState::Succeeded);
    let view: EnvironmentView = api.get(&protocol::environment("production"));
    assert_eq!(view.environment.active.as_deref(), Some("1.1.0"));
    assert_eq!(read(&servers, "instance-1"), "1.1.0");

    // A rollback by hand: back to the version before the active one.
    let (code, body) = api.post(
        &format!("{}/rollback", protocol::environment("production")),
        &(),
    );
    assert_eq!(code, 200, "{body}");
    let back: DeploymentView = serde_json::from_str(&body).unwrap();
    assert_eq!(back.deployment.version, "1.0.0");
    assert_eq!(
        api.finished(back.deployment.id).deployment.state,
        DeploymentState::Succeeded
    );
    assert_eq!(read(&servers, "instance-2"), "1.0.0");
    let journal: Vec<(String, DeploymentState)> = api
        .get::<EnvironmentView>(&protocol::environment("production"))
        .journal
        .iter()
        .map(|d| (d.version.clone(), d.state))
        .collect();
    assert_eq!(
        journal,
        [
            ("1.0.0".into(), DeploymentState::Succeeded),
            ("1.1.0".into(), DeploymentState::Succeeded),
            ("2.0.0-bad".into(), DeploymentState::Failed),
            ("1.1.0".into(), DeploymentState::Succeeded),
            ("1.0.0".into(), DeploymentState::Succeeded),
        ]
    );

    // The failure opened an incident on production: the rollback that followed and the
    // rollback by hand are in its timeline. Someone acknowledges it, then resolves it.
    let incidents: Vec<Incident> = api.get(protocol::INCIDENTS);
    assert_eq!(incidents.len(), 1, "{incidents:?}");
    let incident = &incidents[0];
    assert_eq!(
        (
            incident.environment.as_str(),
            incident.deployment,
            incident.version.as_str(),
            incident.from.as_deref(),
            incident.state
        ),
        (
            "production",
            bad.deployment.id,
            "2.0.0-bad",
            Some("1.1.0"),
            IncidentState::Open
        )
    );
    let timeline: Vec<&str> = incident.timeline.iter().map(|e| e.what.as_str()).collect();
    let (rolled, by_hand) = (rollback.id, back.deployment.id);
    assert_eq!(
        timeline,
        [
            format!(
                "deployment #{} of 2.0.0-bad failed: {reason}",
                bad.deployment.id
            ),
            format!("rollback #{rolled} to 1.1.0 started by itself"),
            format!("rollback #{rolled} to 1.1.0 succeeded: production runs 1.1.0"),
            format!("rollback #{by_hand} to 1.0.0 asked by hand"),
            format!("rollback #{by_hand} to 1.0.0 succeeded: production runs 1.0.0"),
        ]
    );
    let settle = |action: &str, note: &str| {
        api.post(
            &format!("{}/{action}", protocol::incident(incident.id)),
            &IncidentNote {
                note: Some(note.into()),
            },
        )
    };
    let (code, body) = settle("acknowledge", "looking at the health check");
    assert_eq!(code, 200, "{body}");
    let acked: Incident = serde_json::from_str(&body).unwrap();
    assert_eq!(acked.state, IncidentState::Acknowledged);
    let last = acked.timeline.last().unwrap();
    assert_eq!(
        (last.what.as_str(), last.by.as_deref()),
        ("acknowledged: looking at the health check", Some("server"))
    );
    assert_eq!(settle("acknowledge", "again").0, 409);
    let (code, body) = settle("resolve", "2.0.0 had a bad configuration");
    assert_eq!(code, 200, "{body}");
    let resolved: Incident = serde_json::from_str(&body).unwrap();
    assert_eq!(resolved.state, IncidentState::Resolved);
    assert!(resolved.resolved_at.is_some());
    assert_eq!(
        resolved.timeline.last().unwrap().what,
        "resolved: 2.0.0 had a bad configuration"
    );
    assert_eq!(settle("resolve", "again").0, 409);
    // Each step was noticed once, as an `incident` event, the newest first.
    let told: Vec<protocol::NoticeView> =
        api.get(&format!("{}?event=incident", protocol::NOTIFICATIONS));
    let told: Vec<(&str, &str, Option<&str>)> = told
        .iter()
        .map(|n| (n.title.as_str(), n.text.as_str(), n.environment.as_deref()))
        .collect();
    let opened = format!(
        "deployment #{} of 2.0.0-bad failed: {reason}",
        bad.deployment.id
    );
    let id = incident.id;
    assert_eq!(
        told,
        [
            (
                format!("incident #{id} on production resolved by server").as_str(),
                "2.0.0 had a bad configuration",
                Some("production")
            ),
            (
                format!("incident #{id} on production acknowledged by server").as_str(),
                "looking at the health check",
                Some("production")
            ),
            (
                format!("incident #{id} opened on production").as_str(),
                opened.as_str(),
                Some("production")
            ),
        ]
    );
    assert_eq!(
        api.post(&format!("{}/close", protocol::incident(incident.id)), &())
            .0,
        404
    );
    assert_eq!(
        api.post(&format!("{}/resolve", protocol::incident(999)), &())
            .0,
        404
    );

    // Blue/green: the idle colour, then the switch; the next deployment goes to the
    // other colour.
    let preview = Environment {
        name: "preview".into(),
        strategy: Strategy::BlueGreen,
        instances: 1,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: format!("echo \"$RUNIX_WITH_VERSION\" > {s}/$RUNIX_WITH_SLOT"),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: None,
        service: None,
        check: None,
        switch: Some(format!("echo \"$RUNIX_WITH_SLOT\" > {s}/live")),
        stop: None,
        approval: false,
        published_only: false,
        check_timeout: None,
        auto_rollback: false,
        ..production.clone()
    };
    assert_eq!(api.put(&protocol::environment("preview"), &preview).0, 201);
    let first = api.deploy("preview", "1.0.0").1.unwrap().deployment.id;
    assert_eq!(
        api.finished(first).deployment.slot.as_deref(),
        Some("green")
    );
    assert_eq!(
        (read(&servers, "live"), read(&servers, "green")),
        ("green".into(), "1.0.0".into())
    );
    let second = api.deploy("preview", "1.1.0").1.unwrap().deployment.id;
    assert_eq!(
        api.finished(second).deployment.slot.as_deref(),
        Some("blue")
    );
    assert_eq!(
        (read(&servers, "live"), read(&servers, "blue")),
        ("blue".into(), "1.1.0".into())
    );

    // Progressive: one instance of four, then the three others side by side, once the
    // first is deployed and checked. A version whose health check fails stops at the
    // first wave: the others keep the version they run.
    let fleet = Environment {
        name: "fleet".into(),
        strategy: Strategy::Progressive,
        instances: 4,
        waves: vec![25, 100],
        deploy: format!(
            "echo \"$RUNIX_WITH_VERSION\" > {s}/fleet-$RUNIX_WITH_INSTANCE; echo \"$RUNIX_WITH_VERSION $RUNIX_WITH_INSTANCE\" >> {s}/fleet-order"
        ),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: None,
        service: None,
        check: Some(format!(
            "case \"$RUNIX_WITH_VERSION\" in *bad*) exit 1;; esac; test \"$(cat {s}/fleet-$RUNIX_WITH_INSTANCE)\" = \"$RUNIX_WITH_VERSION\""
        )),
        approval: false,
        check_timeout: None,
        auto_rollback: false,
        ..production.clone()
    };
    let (code, body) = api.put(&protocol::environment("fleet"), &fleet);
    assert_eq!(code, 201, "{body}");
    let mut uneven = fleet.clone();
    uneven.waves = vec![50, 25, 100];
    assert_eq!(api.put(&protocol::environment("uneven"), &uneven).0, 400);
    let (code, d) = api.deploy("fleet", "1.1.0");
    assert_eq!(code, 201);
    let done = api.finished(d.unwrap().deployment.id);
    assert_eq!(
        done.deployment.state,
        DeploymentState::Succeeded,
        "{done:?}"
    );
    let order = read(&servers, "fleet-order");
    let order: Vec<&str> = order.lines().collect();
    assert_eq!(order.len(), 4, "{order:?}");
    assert_eq!(order[0], "1.1.0 1", "the first wave goes first: {order:?}");
    for i in 1..=4 {
        assert_eq!(read(&servers, &format!("fleet-{i}")), "1.1.0");
    }
    let (code, d) = api.deploy("fleet", "2.0.0-bad");
    assert_eq!(code, 201);
    let failed = api.finished(d.unwrap().deployment.id);
    assert_eq!(failed.deployment.state, DeploymentState::Failed);
    let reason = failed.deployment.reason.clone().unwrap();
    assert!(reason.contains("wave-1-instance-1 failed"), "{reason}");
    assert_eq!(read(&servers, "fleet-1"), "2.0.0-bad");
    for i in 2..=4 {
        assert_eq!(
            read(&servers, &format!("fleet-{i}")),
            "1.1.0",
            "instance {i}"
        );
    }
    let order = read(&servers, "fleet-order");
    assert_eq!(order.lines().count(), 5, "{order}");
    // A new incident, on fleet this time; the one of production stays resolved.
    let incidents: Vec<Incident> = api.get(protocol::INCIDENTS);
    assert_eq!(incidents.len(), 2);
    assert_eq!(
        (incidents[0].environment.as_str(), incidents[0].state),
        ("fleet", IncidentState::Open)
    );
    assert_eq!(incidents[1].state, IncidentState::Resolved);
    assert_eq!(
        incidents[0].timeline[0].what,
        format!(
            "deployment #{} of 2.0.0-bad failed: {reason}",
            failed.deployment.id
        )
    );

    // Conditional: a version goes to `regulated` only once it succeeded on `fleet`,
    // and only within its window (a day far from today, then every day).
    let weekday = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86_400
        + 3)
        % 7;
    let far = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"][(weekday as usize + 3) % 7];
    let mut regulated = Environment {
        name: "regulated".into(),
        strategy: Strategy::Rolling,
        instances: 1,
        deploy: format!("echo \"$RUNIX_WITH_VERSION\" > {s}/regulated"),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: None,
        service: None,
        check: None,
        approval: false,
        check_timeout: None,
        auto_rollback: false,
        after: vec!["fleet".into()],
        window: Some(format!("{far} 00:00-24:00")),
        ..production.clone()
    };
    let (code, body) = api.put(&protocol::environment("regulated"), &regulated);
    assert_eq!(code, 201, "{body}");
    let mut itself = regulated.clone();
    itself.after = vec!["regulated".into()];
    assert_eq!(api.put(&protocol::environment("regulated"), &itself).0, 400);
    let mut no_window = regulated.clone();
    no_window.window = Some("weekdays 9-5".into());
    assert_eq!(
        api.put(&protocol::environment("regulated"), &no_window).0,
        400
    );
    let refused = |version: &str, why: &str| {
        let (code, body) = api.deploy_raw("regulated", version);
        assert_eq!(code, 409, "{version}: {body}");
        assert!(body.contains(why), "{version}: {body}");
    };
    // Never on fleet, failed on fleet, then out of its window.
    refused(
        "1.0.0",
        "regulated takes a version only after fleet, and 1.0.0 was not",
    );
    refused(
        "2.0.0-bad",
        "and 2.0.0-bad was not deployed there with success",
    );
    refused("1.1.0", &format!("only within {far} 00:00-24:00 (UTC)"));
    regulated.window = Some("daily 00:00-24:00".into());
    assert_eq!(
        api.put(&protocol::environment("regulated"), &regulated).0,
        200
    );
    let (code, d) = api.deploy("regulated", "1.1.0");
    assert_eq!(code, 201);
    let done = api.finished(d.unwrap().deployment.id);
    assert_eq!(
        done.deployment.state,
        DeploymentState::Succeeded,
        "{done:?}"
    );
    assert_eq!(read(&servers, "regulated"), "1.1.0");
    // Checked again when it is approved: asked within its window, approved outside.
    regulated.approval = true;
    assert_eq!(
        api.put(&protocol::environment("regulated"), &regulated).0,
        200
    );
    let (code, d) = api.deploy("regulated", "1.1.0");
    assert_eq!(code, 201);
    let waiting = d.unwrap().deployment;
    assert_eq!(waiting.state, DeploymentState::WaitingApproval);
    regulated.window = Some(format!("{far} 00:00-24:00"));
    assert_eq!(
        api.put(&protocol::environment("regulated"), &regulated).0,
        200
    );
    let (code, body) = api.post(
        &format!("{}/approve", protocol::deployment(waiting.id)),
        &(),
    );
    assert_eq!(code, 409, "{body}");
    assert!(body.contains("only within"), "{body}");

    // Verified before anything is deployed: a version its verification refuses fails
    // with nothing deployed, and neither rolls back nor opens an incident.
    let gated = Environment {
        name: "gated".into(),
        deploy: format!("echo \"$RUNIX_WITH_VERSION\" >> {s}/gated"),
        verify: Some("case \"$RUNIX_WITH_VERSION\" in *bad*) echo refused; exit 1;; esac".into()),
        check: None,
        approval: false,
        check_timeout: None,
        auto_rollback: true,
        after: Vec::new(),
        window: None,
        ..production.clone()
    };
    assert_eq!(api.put(&protocol::environment("gated"), &gated).0, 201);
    let (code, d) = api.deploy("gated", "1.1.0");
    assert_eq!(code, 201);
    let done = api.finished(d.unwrap().deployment.id);
    assert_eq!(
        done.deployment.state,
        DeploymentState::Succeeded,
        "{done:?}"
    );
    // Both instances, once verified.
    assert_eq!(read(&servers, "gated"), "1.1.0\n1.1.0");
    let (code, d) = api.deploy("gated", "2.0.0-bad");
    assert_eq!(code, 201);
    let done = api.finished(d.unwrap().deployment.id);
    assert_eq!(done.deployment.state, DeploymentState::Failed);
    assert_eq!(
        done.deployment.reason.as_deref(),
        Some("verify failed at step 2 (exit code 1): nothing was deployed")
    );
    assert_eq!(read(&servers, "gated"), "1.1.0\n1.1.0");
    let view: EnvironmentView = api.get(&protocol::environment("gated"));
    assert_eq!(view.environment.active.as_deref(), Some("1.1.0"));
    assert_eq!(view.environment.verify, gated.verify);
    assert_eq!(view.journal.len(), 2, "no rollback: {:?}", view.journal);
    let incidents: Vec<Incident> = api.get(protocol::INCIDENTS);
    assert!(incidents.iter().all(|i| i.environment != "gated"));

    // Blue/green by a plugin of the project: it deploys, checks and switches.
    let edge = Environment {
        name: "edge".into(),
        deploy: String::new(),
        switch: None,
        plugin: Some("deployer@1".into()),
        inputs: [
            ("region".to_owned(), "eu".to_owned()),
            ("dir".to_owned(), servers.display().to_string()),
        ]
        .into(),
        ..preview.clone()
    };
    // Not with a command beside it.
    let mut both = edge.clone();
    both.check = Some("true".into());
    let (code, body) = api.put(&protocol::environment("edge"), &both);
    assert_eq!(code, 400, "{body}");
    assert!(body.contains("no command for them"), "{body}");
    assert_eq!(api.put(&protocol::environment("edge"), &edge).0, 201);
    let first = api.deploy("edge", "1.0.0").1.unwrap().deployment.id;
    let done = api.finished(first).deployment;
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
    assert_eq!(done.slot.as_deref(), Some("green"));
    let second = api.deploy("edge", "1.1.0").1.unwrap().deployment.id;
    assert_eq!(
        api.finished(second).deployment.state,
        DeploymentState::Succeeded
    );
    assert_eq!(
        (
            read(&servers, "plugin-live"),
            read(&servers, "plugin-green"),
            read(&servers, "plugin-blue")
        ),
        ("blue".into(), "1.0.0".into(), "1.1.0".into())
    );
    assert_eq!(
        read(&servers, "plugin-log"),
        "deploy 1.0.0 edge 1 green eu\ncheck 1.0.0 edge 1 green eu\nswitch 1.0.0 edge  green eu\ndeploy 1.1.0 edge 1 blue eu\ncheck 1.1.0 edge 1 blue eu\nswitch 1.1.0 edge  blue eu"
    );

    // One deployment at a time: another approved beside it, or a rollback asked for in its
    // middle, is refused. What it replaces is what runs when it starts, not when it was asked.
    let mut slow = Environment {
        name: "slow".into(),
        instances: 2,
        deploy: format!("sleep 1; echo \"$RUNIX_WITH_VERSION\" > {s}/slow-$RUNIX_WITH_INSTANCE"),
        check: Some(format!(
            "case \"$RUNIX_WITH_VERSION\" in *bad*) test ! -e {s}/slow-strict;; esac"
        )),
        auto_rollback: false,
        ..production.clone()
    };
    assert_eq!(api.put(&protocol::environment("slow"), &slow).0, 201);
    let asked = |version: &str| api.deploy("slow", version).1.unwrap().deployment;
    let approve = |id: u64| api.post(&format!("{}/approve", protocol::deployment(id)), &());
    let rollback = || {
        let to = format!("{}/rollback", protocol::environment("slow"));
        api.post(&to, &())
    };
    let waiting = [asked("1.0.0"), asked("1.1.0"), asked("2.0.0-bad")].map(|d| d.id);
    assert_eq!(approve(waiting[0]).0, 200);
    for (code, body) in [approve(waiting[1]), rollback()] {
        assert_eq!(code, 409, "{body}");
        assert!(
            body.contains(&format!("to slow is already running (#{}", waiting[0])),
            "{body}"
        );
    }
    let ended = |id: u64| {
        let d = api.finished(id).deployment;
        (d.state, d.version, d.from)
    };
    let (done, failed) = (DeploymentState::Succeeded, DeploymentState::Failed);
    assert_eq!(ended(waiting[0]), (done, "1.0.0".into(), None));
    assert_eq!(approve(waiting[1]).0, 200);
    let from = Some("1.0.0".to_owned());
    assert_eq!(ended(waiting[1]), (done, "1.1.0".into(), from));
    std::fs::write(servers.join("slow-strict"), "").unwrap();
    assert_eq!(approve(waiting[2]).0, 200);
    let from = Some("1.1.0".to_owned());
    assert_eq!(ended(waiting[2]), (failed, "2.0.0-bad".into(), from));
    let both = || (read(&servers, "slow-1"), read(&servers, "slow-2"));
    assert_eq!(both(), ("2.0.0-bad".into(), "1.1.0".into()));
    // Torn between two versions: back to the one it began to replace, then further.
    for version in ["1.1.0", "1.0.0"] {
        let (code, body) = rollback();
        assert_eq!(code, 200, "{body}");
        let back: DeploymentView = serde_json::from_str(&body).unwrap();
        assert_eq!(ended(back.deployment.id).0, done);
        assert_eq!(both(), (version.into(), version.into()));
    }

    // Blue/green: what fails before the switch changed nothing, and nothing goes back.
    slow = Environment {
        name: "colours".into(),
        strategy: Strategy::BlueGreen,
        switch: Some(format!("echo \"$RUNIX_WITH_SLOT\" >> {s}/colours")),
        approval: false,
        auto_rollback: true,
        ..slow
    };
    assert_eq!(api.put(&protocol::environment("colours"), &slow).0, 201);
    let deployed = |version: &str| {
        let d = api.deploy("colours", version).1.unwrap().deployment;
        api.finished(d.id).deployment
    };
    assert_eq!(deployed("1.0.0").state, done);
    let bad = deployed("2.0.0-bad");
    assert_eq!(bad.state, failed);
    let reason = bad.reason.unwrap();
    assert!(reason.ends_with(": 1.0.0 still serves"), "{reason}");
    let view: EnvironmentView = api.get(&protocol::environment("colours"));
    assert_eq!(view.journal.len(), 2, "no rollback: {:?}", view.journal);
    assert_eq!(read(&servers, "colours"), "green");

    // From the web interface: whoever deploys chooses among what may go there, is asked
    // once more, and goes back the same way.
    let web = |cookie: &str, path: &str, form: Option<&[(&str, &str)]>| {
        let http: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        let url = format!("{server}{path}");
        let answer = match form {
            Some(form) => (http.post(url).header("Cookie", cookie)).send_form(form.iter().copied()),
            None => http.get(url).header("Cookie", cookie).call(),
        };
        let mut answer = answer.unwrap();
        let (code, headers) = (answer.status().as_u16(), answer.headers().clone());
        let session = headers.get("set-cookie").map_or("", |c| {
            c.to_str().unwrap().split(';').next().unwrap_or_default()
        });
        let to = headers.get("location").map_or("", |l| l.to_str().unwrap());
        let html = answer.body_mut().read_to_string().unwrap();
        (code, html, to.to_owned(), session.to_owned())
    };
    let signed_in = |token: &str| web("", "/login", Some(&[("token", token)])).3;
    let owner = signed_in(TOKEN);
    let card = |cookie: &str| {
        let html = web(cookie, "/environments", None).1;
        let at = html.find("<h2>colours</h2>").unwrap();
        let end = html[at + 1..].find("<h2>");
        html[at..end.map_or(html.len(), |e| at + 1 + e)].to_owned()
    };
    let shown = card(&owner);
    assert!(
        shown.contains("<option value=\"1.1.0\">1.1.0</option>"),
        "{shown}"
    );
    assert!(shown.contains(">1.0.0 (there now)</option>"), "{shown}");
    assert!(
        shown.contains("action=\"/environments/colours/lock\""),
        "{shown}"
    );
    let (code, html, ..) = web(&owner, "/environments/colours/deploy?version=1.1.0", None);
    assert_eq!(code, 200);
    assert!(html.contains("Deploy 1.1.0 to colours?"), "{html}");
    assert!(
        html.contains("1.0.0 is there now. It starts at once."),
        "{html}"
    );
    let latest = || {
        let view: EnvironmentView = api.get(&protocol::environment("colours"));
        let last = view.journal[0].clone();
        (view.journal.len(), api.finished(last.id).deployment)
    };
    assert_eq!(latest().0, 2, "nothing deployed by asking");
    let sent = web(
        &owner,
        "/environments/colours/deploy",
        Some(&[("version", "1.1.0")]),
    );
    assert_eq!((sent.0, sent.2.as_str()), (303, "/environments"));
    let (count, last) = latest();
    assert_eq!(
        (count, last.version.as_str(), last.state),
        (3, "1.1.0", done)
    );
    let (_, html, ..) = web(&owner, "/environments/colours/rollback", None);
    assert!(html.contains("Roll colours back to 1.0.0?"), "{html}");
    let sent = web(&owner, "/environments/colours/rollback", Some(&[]));
    assert_eq!((sent.0, sent.2.as_str()), (303, "/environments"));
    let (count, last) = latest();
    assert_eq!(
        (count, last.version.as_str(), last.state),
        (4, "1.0.0", done)
    );
    // Locked: offered nothing, and what is asked all the same is refused by a page that
    // leads back.
    assert_eq!(web(&owner, "/environments/colours/lock", Some(&[])).0, 303);
    let shown = card(&owner);
    assert!(
        shown.contains("Nothing to deploy now: it is locked."),
        "{shown}"
    );
    assert!(!shown.contains("<select"), "{shown}");
    let (code, html, ..) = web(
        &owner,
        "/environments/colours/deploy",
        Some(&[("version", "1.1.0")]),
    );
    assert_eq!(code, 409);
    assert!(html.contains("<h1>Not done</h1>"), "{html}");
    assert!(html.contains("href=\"/environments\">Back</a>"), "{html}");
    assert_eq!(
        web(&owner, "/environments/colours/unlock", Some(&[])).0,
        303
    );
    assert!(card(&owner).contains("<select"));
    assert_eq!(web(&owner, "/environments/colours/burn", Some(&[])).0, 404);
    assert_eq!(
        web(&owner, "/environments/none/deploy?version=1.1.0", None).0,
        404
    );
    // An incident is taken, then resolved, from its page, where its environment leads.
    let open = |environment: &str| {
        let list: Vec<Incident> = api.get(protocol::INCIDENTS);
        (list.into_iter()).find(|i| i.environment == environment && i.is_open())
    };
    let one = open("colours").unwrap();
    let place = format!("/incidents/{}", one.id);
    assert!(card(&owner).contains(&format!("<a href=\"{place}\">Incident #{}</a>", one.id)));
    let (_, html, ..) = web(&owner, &place, None);
    assert!(
        html.contains("On colours: 2.0.0-bad did not go, in place of 1.0.0."),
        "{html}"
    );
    assert!(
        html.contains("I am on it") && html.contains(">Resolved<"),
        "{html}"
    );
    let taken = format!("{place}/acknowledge");
    let sent = web(&owner, &taken, Some(&[("note", "<b>looking</b>")]));
    assert_eq!((sent.0, sent.2.as_str()), (303, place.as_str()));
    let (_, html, ..) = web(&owner, &place, None);
    assert!(
        html.contains("acknowledged: &lt;b&gt;looking&lt;/b&gt;"),
        "{html}"
    );
    assert!(!html.contains("I am on it"), "{html}");
    assert_eq!(web(&owner, &taken, Some(&[("note", "")])).0, 409);
    assert_eq!(web(&owner, "/incidents/999", None).0, 404);
    assert_eq!(
        web(&owner, "/incidents/999/resolve", Some(&[("note", "")])).0,
        404
    );
    // Whoever only reads is offered nothing, and may do nothing.
    let (code, body) = api.post(
        protocol::TOKENS,
        &serde_json::json!({ "name": "eve", "role": "viewer" }),
    );
    assert_eq!(code, 201, "{body}");
    let token: serde_json::Value = serde_json::from_str(&body).unwrap();
    let viewer = signed_in(token["token"].as_str().unwrap());
    let shown = card(&viewer);
    assert!(
        !shown.contains("<form") && !shown.contains("rollback\""),
        "{shown}"
    );
    let (code, html, ..) = web(&viewer, "/environments/colours/rollback", Some(&[]));
    assert_eq!(code, 403);
    assert!(html.contains("<h1>Not done</h1>"), "{html}");
    assert_eq!(latest().0, 4);
    assert!(
        !web(&viewer, &place, None)
            .1
            .contains("<input name=\"note\"")
    );
    let resolved = format!("{place}/resolve");
    assert_eq!(web(&viewer, &resolved, Some(&[("note", "")])).0, 403);
    assert_eq!(web(&owner, &resolved, Some(&[("note", "")])).0, 303);
    assert!(open("colours").is_none() && !card(&owner).contains("/incidents/"));

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// A secret of an environment, set for it alone: its deployments get it before the
/// secret of the same name of the repository, and no other pipeline gets it.
#[test]
fn an_environment_gives_its_secrets_to_its_deployments_only() {
    let server = start_in("env-secrets-data");
    let api = Api(server.clone());
    let repo = temp("env-secrets-repo");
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
    let repository = repo.display().to_string();
    let source = Source {
        repository: repository.clone(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let os = std::env::consts::OS;
    let work = temp("env-secrets-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "deployer".into(),
            capacity: 2,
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
    let submit = |workflow: String| -> u64 {
        let (code, body) = api.post(
            protocol::PIPELINES,
            &Submit {
                workflow,
                source: source.clone(),
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            },
        );
        assert_eq!(code, 200, "{body}");
        serde_json::from_str::<Submitted>(&body).unwrap().pipeline
    };
    let ended = |id: u64| -> PipelineView {
        let started = Instant::now();
        loop {
            let v: PipelineView = api.get(&protocol::pipeline(id));
            if v.outcome.is_some() {
                return v;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let set = |name: &str, environment: Option<&str>, branches: &[&str], value: &str| {
        api.put(
            &protocol::secret(name),
            &SetSecret {
                repository: repository.clone(),
                organisation: None,
                branches: branches.iter().map(|b| b.to_string()).collect(),
                jobs: Vec::new(),
                environment: environment.map(str::to_owned),
                expires_in: None,
                approval: false,
                pipelines: Vec::new(),
                from: None,
                value: runix_secrets::Value(value.into()),
            },
        )
    };

    let pipeline = submit(format!(
        "jobs:\n  build:\n    runner: {os}\n    steps:\n      - run: 'true'\n"
    ));
    ended(pipeline);
    for version in ["1.0.0", "1.1.0"] {
        let release = NewRelease {
            version: version.into(),
            pipeline,
            notes: None,
            simulated: false,
        };
        assert_eq!(api.post(protocol::RELEASES, &release).0, 201);
    }

    // The token of the repository, and those of production.
    assert_eq!(set("DEPLOY_TOKEN", None, &[], "repo-wide-token").0, 201);
    assert_eq!(
        set("DEPLOY_TOKEN", Some("production"), &[], "production-token").0,
        201
    );
    assert_eq!(
        set("DB_PASSWORD", Some("production"), &[], "production-db-pass").0,
        201
    );
    // Replaced: the one of production, not the one of the repository.
    assert_eq!(
        set("DB_PASSWORD", Some("production"), &[], "prod-db-pass-2").0,
        200
    );
    let (code, body) = set("DB_PASSWORD", Some("production"), &["main"], "x-value");
    assert_eq!(code, 400);
    assert!(body.contains("not to branches"), "{body}");
    assert_eq!(set("DB_PASSWORD", Some("Prod"), &[], "x-value").0, 400);
    let listed: Vec<SecretView> = api.get(protocol::SECRETS);
    let mut scopes: Vec<(String, Option<String>)> = listed
        .into_iter()
        .map(|s| (s.name, s.environment))
        .collect();
    scopes.sort();
    assert_eq!(
        scopes,
        [
            ("DB_PASSWORD".to_owned(), Some("production".to_owned())),
            ("DEPLOY_TOKEN".to_owned(), None),
            ("DEPLOY_TOKEN".to_owned(), Some("production".to_owned())),
        ]
    );

    // Each environment writes what its deployment was given.
    let servers = temp("env-secrets-servers");
    let s = servers.display();
    let environment = |name: &str, secrets: &[&str]| Environment {
        name: name.into(),
        strategy: Strategy::Rolling,
        instances: 1,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: format!(
            "printf '%s|%s' \"$DEPLOY_TOKEN\" \"$DB_PASSWORD\" > {s}/{name}; echo \"given $DEPLOY_TOKEN\""
        ),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: None,
        service: None,
        check: None,
        stop: None,
        switch: None,
        runner: os.into(),
        approval: false,
        locked: false,
        published_only: false,
        check_timeout: None,
        auto_rollback: false,
        active: None,
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: secrets.iter().map(|s| s.to_string()).collect(),
        files: None,
    };
    for (name, secrets) in [
        ("production", &["DEPLOY_TOKEN", "DB_PASSWORD"][..]),
        ("staging", &["DEPLOY_TOKEN"][..]),
        ("edge", &["DB_PASSWORD"][..]),
    ] {
        let (code, body) = api.put(&protocol::environment(name), &environment(name, secrets));
        assert_eq!(code, 201, "{body}");
    }
    let (code, body) = api.put(
        &protocol::environment("broken"),
        &environment("broken", &["deploy-token"]),
    );
    assert_eq!(code, 400);
    assert!(body.contains("deploy-token is not a secret name"), "{body}");

    let deployed = |env: &str, version: &str| -> DeploymentView {
        let (code, d) = api.deploy(env, version);
        assert_eq!(code, 201);
        api.finished(d.unwrap().deployment.id)
    };
    // Production: its own token, before the one of the repository, and its password.
    let done = deployed("production", "1.0.0");
    assert_eq!(
        done.deployment.state,
        DeploymentState::Succeeded,
        "{done:?}"
    );
    assert_eq!(
        read(&servers, "production"),
        "production-token|prod-db-pass-2"
    );
    // Masked in the log of the deployment.
    let task = protocol::Task {
        pipeline: done.deployment.pipeline.unwrap(),
        job: 0,
    };
    let log = Api::http()
        .get(format!("{server}{}", protocol::log(task)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(log.contains("given ***"), "{log}");
    assert!(!log.contains("production-token"), "{log}");
    // Staging: the token of the repository; the password of production is not its own.
    let done = deployed("staging", "1.0.0");
    assert_eq!(
        done.deployment.state,
        DeploymentState::Succeeded,
        "{done:?}"
    );
    assert_eq!(read(&servers, "staging"), "repo-wide-token|");
    // Edge asks for the password of production: its deployment is refused it.
    let done = deployed("edge", "1.0.0");
    assert_eq!(done.deployment.state, DeploymentState::Failed, "{done:?}");
    let view: PipelineView = api.get(&protocol::pipeline(done.deployment.pipeline.unwrap()));
    match &view.jobs[0].state {
        JobState::Done(Status::Unavailable(why)) => assert!(
            why.contains("secret DB_PASSWORD is not available")
                && why.contains("deploying to edge"),
            "{why}"
        ),
        other => panic!("{other:?}"),
    }
    assert!(!servers.join("edge").exists());
    // Nor does a pipeline that deploys nothing, on any branch.
    let id = submit(format!(
        "jobs:\n  leak:\n    runner: {os}\n    secrets: [DB_PASSWORD]\n    steps:\n      - run: 'echo \"$DB_PASSWORD\" > {s}/leak'\n"
    ));
    let view = ended(id);
    assert!(
        matches!(&view.jobs[0].state, JobState::Done(Status::Unavailable(_))),
        "{view:?}"
    );
    assert!(!servers.join("leak").exists());

    // The token of production revoked: its next deployment falls back on the one of the
    // repository.
    let gone = Api::http()
        .delete(format!(
            "{server}{}?repository={}&environment=production",
            protocol::secret("DEPLOY_TOKEN"),
            protocol::encode(&repository)
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    assert_eq!(gone.status().as_u16(), 204);
    let done = deployed("production", "1.1.0");
    assert_eq!(
        done.deployment.state,
        DeploymentState::Succeeded,
        "{done:?}"
    );
    assert_eq!(
        read(&servers, "production"),
        "repo-wide-token|prod-db-pass-2"
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// What Docker says, or nothing when it fails.
fn docker(args: &[&str]) -> Option<String> {
    let out = Command::new("docker").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The containers of an environment and the images of a test, removed when dropped.
struct Cleanup {
    environment: String,
    image: String,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let label = format!("label=runix.environment={}", self.environment);
        if let Some(ids) = docker(&["ps", "-aq", "--filter", &label]) {
            for id in ids.lines() {
                docker(&["rm", "-f", id]);
            }
        }
        for tag in ["1.0.0", "1.1.0", "2.0.0-bad"] {
            docker(&["rmi", "-f", &format!("{}:{tag}", self.image)]);
        }
    }
}

#[test]
fn a_docker_environment_runs_one_container_per_instance() {
    if docker(&["info", "--format", "{{.ServerVersion}}"]).is_none() || !cfg!(target_os = "linux") {
        eprintln!("skipped: no Docker here");
        return;
    }
    let image = format!("runix-deploy-test-{}", std::process::id());
    let name = format!("docker-{}", std::process::id());
    // What it made in Docker is removed in the end, even when it fails.
    let _cleanup = Cleanup {
        environment: name.clone(),
        image: image.clone(),
    };
    // Its versions are images: two that keep running, one that stops at once.
    for (tag, command) in [
        ("1.0.0", "[\"sleep\", \"600\"]"),
        ("1.1.0", "[\"sleep\", \"600\"]"),
        (
            "2.0.0-bad",
            "[\"sh\", \"-c\", \"echo no database; exit 3\"]",
        ),
        // Healthy after a while, by its own HEALTHCHECK; and never.
        (
            "3.0.0",
            "[\"sh\", \"-c\", \"sleep 3; touch /ready; sleep 600\"]\nHEALTHCHECK --interval=1s --start-period=30s CMD test -e /ready",
        ),
        (
            "3.1.0-bad",
            "[\"sleep\", \"600\"]\nHEALTHCHECK --interval=1s --retries=2 CMD echo not ready; exit 1",
        ),
    ] {
        let mut build = Command::new("docker")
            .args(["build", "-q", "-t", &format!("{image}:{tag}"), "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::io::Write::write_all(
            build.stdin.as_mut().unwrap(),
            format!("FROM alpine:3\nSTOPSIGNAL SIGKILL\nCMD {command}\n").as_bytes(),
        )
        .unwrap();
        drop(build.stdin.take());
        if !build.wait().unwrap().success() {
            eprintln!("skipped: no image can be built here (alpine:3)");
            return;
        }
    }
    // Four host ports free one after the other: two instances, of two colours.
    let port = (20_000..60_000)
        .step_by(7)
        .find(|p| (0..4).all(|n| std::net::TcpListener::bind(("0.0.0.0", *p + n)).is_ok()))
        .unwrap();

    let server = start_in("docker-data");
    let api = Api(server.clone());
    let repo = temp("docker-repo");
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
    let work = temp("docker-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "deployer".into(),
            capacity: 2,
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
    let (_, body) = api.post(
        protocol::PIPELINES,
        &Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: 'true'\n"
                .into(),
            source,
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        },
    );
    let pipeline = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let started = Instant::now();
    while api
        .get::<PipelineView>(&protocol::pipeline(pipeline))
        .outcome
        .is_none()
    {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(100));
    }
    for version in [
        "1.0.0",
        "1.1.0",
        "2.0.0-bad",
        "3.0.0",
        "3.1.0-bad",
        "4.0.0-lost",
    ] {
        let release = NewRelease {
            version: version.into(),
            pipeline,
            notes: None,
            simulated: false,
        };
        assert_eq!(api.post(protocol::RELEASES, &release).0, 201);
    }

    let mut env = Environment {
        name: name.clone(),
        strategy: Strategy::Rolling,
        instances: 2,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: String::new(),
        verify: None,
        docker: Some(runix_deploy::Docker {
            image: image.clone(),
            publish: vec![format!("{port}:8080")],
        }),
        ssh: None,
        kubernetes: None,
        service: None,
        check: None,
        stop: None,
        switch: None,
        runner: "linux".into(),
        approval: false,
        locked: false,
        published_only: false,
        check_timeout: None,
        auto_rollback: true,
        active: None,
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: Vec::new(),
        files: None,
    };
    let (code, body) = api.put(&protocol::environment(&name), &env);
    assert_eq!(code, 201, "{body}");
    // Each instance: a container of the version, labelled, on its own host port.
    let running = |version: &str| {
        for i in 1..=2 {
            let container = format!("runix-{name}-{i}");
            assert_eq!(
                docker(&[
                    "inspect",
                    "-f",
                    "{{.State.Running}} {{.Config.Image}} {{index .Config.Labels \"runix.version\"}}",
                    &container,
                ])
                .as_deref(),
                Some(format!("true {image}:{version} {version}").as_str()),
                "{container}"
            );
            let published = docker(&["port", &container, "8080"]).unwrap_or_default();
            assert!(
                published.contains(&format!(":{}", port + i - 1)),
                "{container}: {published}"
            );
        }
    };
    let deployed = |version: &str| {
        let (code, d) = api.deploy(&name, version);
        assert_eq!(code, 201);
        api.finished(d.unwrap().deployment.id).deployment
    };
    let done = deployed("1.0.0");
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
    running("1.0.0");

    // A version whose container stops: its check fails, and RUNIX puts the version
    // before back by itself.
    let done = deployed("2.0.0-bad");
    assert_eq!(done.state, DeploymentState::Failed);
    // Its log says why: how it stopped, and what it said.
    let said = api.said(&done);
    assert!(
        said.contains("exit code 3") && said.contains("no database"),
        "{said}"
    );
    assert_eq!(
        done.reason.as_deref(),
        Some("instance-1 failed at step 3 (exit code 1)")
    );
    let started = Instant::now();
    loop {
        let view: EnvironmentView = api.get(&protocol::environment(&name));
        if view.journal.len() == 3
            && view
                .journal
                .iter()
                .all(|d| !matches!(d.state, DeploymentState::Running))
        {
            // The newest first.
            assert_eq!(
                (view.journal[0].kind, view.journal[0].state),
                (Kind::Rollback, DeploymentState::Succeeded)
            );
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{view:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    running("1.0.0");

    // Recreate: every container of the environment removed, then each made again.
    env.strategy = Strategy::Recreate;
    assert_eq!(api.put(&protocol::environment(&name), &env).0, 200);
    let done = deployed("1.1.0");
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
    running("1.1.0");
    let all = docker(&[
        "ps",
        "-aq",
        "--filter",
        &format!("label=runix.environment={name}"),
    ])
    .unwrap();
    assert_eq!(all.lines().count(), 2, "{all}");

    // A version whose image is nowhere: what runs is left as it is, not stopped first.
    env.auto_rollback = false;
    assert_eq!(api.put(&protocol::environment(&name), &env).0, 200);
    let first = format!("runix-{name}-1");
    let since = || docker(&["inspect", "-f", "{{.State.StartedAt}}", &first]);
    let before = since();
    assert_eq!(deployed("4.0.0-lost").state, DeploymentState::Failed);
    running("1.1.0");
    assert_eq!(since(), before);

    // Healthy when its image says so, and not before; then only as many as there are.
    env.strategy = Strategy::Rolling;
    env.instances = 1;
    assert_eq!(api.put(&protocol::environment(&name), &env).0, 200);
    let done = deployed("3.0.0");
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
    let left = || {
        let label = format!("label=runix.environment={name}");
        let format = "{{.Names}} {{.Status}}";
        let all = docker(&["ps", "-a", "--filter", &label, "--format", format]).unwrap();
        all.lines().map(str::to_owned).collect::<Vec<_>>()
    };
    assert!(
        left().len() == 1 && left()[0].contains("(healthy)"),
        "{:?}",
        left()
    );
    let done = deployed("3.1.0-bad");
    assert_eq!(done.state, DeploymentState::Failed, "{done:?}");
    let said = api.said(&done);
    assert!(
        said.contains("health: unhealthy") && said.contains("not ready"),
        "{said}"
    );

    // A check of its own passes once the application is there.
    env.check = Some("docker exec \"runix-$RUNIX_WITH_ENVIRONMENT-1\" test -e /ready".into());
    assert_eq!(api.put(&protocol::environment(&name), &env).0, 200);
    let done = deployed("3.0.0");
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");

    // Blue/green: both colours run at once, each on ports of its own.
    docker(&["rm", "-f", &first]);
    env.check = None;
    env.strategy = Strategy::BlueGreen;
    env.instances = 2;
    env.switch = Some("true".into());
    assert_eq!(api.put(&protocol::environment(&name), &env).0, 200);
    for (version, slot, from) in [("1.0.0", "green", port), ("1.1.0", "blue", port + 2)] {
        let done = deployed(version);
        assert_eq!(done.state, DeploymentState::Succeeded, "{slot}: {done:?}");
        for i in 1..=2 {
            let container = format!("runix-{name}-{slot}-{i}");
            let ports = docker(&["port", &container, "8080"]).unwrap();
            assert!(
                ports.contains(&format!(":{}", from + i - 1)),
                "{slot}: {ports}"
            );
        }
    }
    assert_eq!(left().len(), 4, "{:?}", left());

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// The path of a program, when it is installed (sshd is often outside the PATH).
fn program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/usr/sbin".into(), "/usr/local/sbin".into()])
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Servers of sshd, stopped when dropped.
struct Sshd(Vec<std::process::Child>);

impl Drop for Sshd {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn servers_are_deployed_through_ssh() {
    let required = std::env::var_os("RUNIX_REQUIRE_SSH").is_some();
    let (Some(sshd), Some(_), Some(keygen)) =
        (program("sshd"), program("ssh"), program("ssh-keygen"))
    else {
        assert!(!required, "ssh, sshd and ssh-keygen are needed");
        eprintln!("skipped: no ssh, sshd or ssh-keygen here");
        return;
    };
    if cfg!(windows) {
        return;
    }
    let dir = temp("ssh");
    let keygen = |file: &str| {
        let out = Command::new(&keygen)
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "runix", "-f"])
            .arg(dir.join(file))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    keygen("host_key");
    keygen("other_host_key");
    keygen("client_key");
    std::fs::copy(dir.join("client_key.pub"), dir.join("authorized_keys")).unwrap();
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_owned();
    let root = user == "root";
    if root {
        // Where sshd separates its privileges, when it runs as root.
        let _ = std::fs::create_dir_all("/run/sshd");
    }
    // Two servers, each its own sshd on its own port, the same host key.
    let mut ports = Vec::new();
    let mut servers = Sshd(Vec::new());
    for _ in 0..2 {
        let port = runix_db::scratch::address().port();
        let config = dir.join(format!("sshd-{port}.conf"));
        std::fs::write(
            &config,
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {d}/host_key\nPidFile {d}/sshd-{port}.pid\nAuthorizedKeysFile {d}/authorized_keys\nStrictModes no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\n",
                d = dir.display()
            ),
        )
        .unwrap();
        servers.0.push(
            Command::new(&sshd)
                .arg("-D")
                .arg("-e")
                .arg("-f")
                .arg(&config)
                .stdout(std::process::Stdio::null())
                .stderr(std::fs::File::create(dir.join(format!("sshd-{port}.log"))).unwrap())
                .spawn()
                .unwrap(),
        );
        ports.push(port);
    }
    let started = Instant::now();
    for port in &ports {
        while std::net::TcpStream::connect(("127.0.0.1", *port)).is_err() {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "sshd: {}",
                read(&dir, &format!("sshd-{port}.log"))
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let known = |key: &str| {
        let public = read(&dir, &format!("{key}.pub"));
        ports
            .iter()
            .map(|p| format!("[127.0.0.1]:{p} {public}"))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let server = start_in("ssh-data");
    let api = Api(server.clone());
    let repo = temp("ssh-repo");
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
    let repository = repo.display().to_string();
    let source = Source {
        repository: repository.clone(),
        revision: git(&["rev-parse", "HEAD"]),
    };
    let set = |name: &str, value: &str| {
        let (code, body) = api.put(
            &protocol::secret(name),
            &SetSecret {
                repository: repository.clone(),
                organisation: None,
                branches: Vec::new(),
                jobs: Vec::new(),
                environment: None,
                expires_in: None,
                approval: false,
                pipelines: Vec::new(),
                from: None,
                value: runix_secrets::Value(value.into()),
            },
        );
        assert!(code == 200 || code == 201, "{code} {body}");
    };
    set("DEPLOY_KEY", &read(&dir, "client_key"));
    set("KNOWN_HOSTS", &known("host_key"));

    let work = temp("ssh-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "deployer".into(),
            capacity: 2,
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
    let (_, body) = api.post(
        protocol::PIPELINES,
        &Submit {
            workflow: format!(
                "jobs:\n  build:\n    runner: {}\n    steps:\n      - run: 'mkdir -p out/bin && echo echo it runs > out/bin/app && chmod +x out/bin/app && date +%s%N > out/when'\n      - artifact: {{ upload: out, name: app }}\n",
                std::env::consts::OS
            ),
            source,
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        },
    );
    let pipeline = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let started = Instant::now();
    while api
        .get::<PipelineView>(&protocol::pipeline(pipeline))
        .outcome
        .is_none()
    {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(100));
    }
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        let release = NewRelease {
            version: version.into(),
            pipeline,
            notes: None,
            simulated: false,
        };
        assert_eq!(api.post(protocol::RELEASES, &release).0, 201);
    }

    // What runs on a server says which one it is: the port sshd took it on.
    let served = dir.join("served");
    let os = std::env::consts::OS;
    let mut env = Environment {
        name: "servers".into(),
        strategy: Strategy::Rolling,
        instances: 2,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: format!(
            "mkdir -p {s} && echo \"$RUNIX_WITH_VERSION $RUNIX_WITH_ENVIRONMENT ${{SSH_CONNECTION##* }}\" > {s}/$RUNIX_WITH_INSTANCE",
            s = served.display()
        ),
        verify: None,
        docker: None,
        ssh: Some(runix_deploy::Ssh {
            hosts: ports
                .iter()
                .map(|p| format!("{user}@127.0.0.1:{p}"))
                .collect(),
            key: Some("DEPLOY_KEY".into()),
            known_hosts: Some("KNOWN_HOSTS".into()),
        }),
        kubernetes: None,
        service: None,
        check: Some(format!(
            "test -n \"$SSH_CONNECTION\" && grep -q \"^$RUNIX_WITH_VERSION \" {}/$RUNIX_WITH_INSTANCE",
            served.display()
        )),
        stop: Some(format!(
            "echo \"${{SSH_CONNECTION##* }}\" >> {}/stops",
            dir.display()
        )),
        switch: None,
        runner: os.into(),
        approval: false,
        locked: false,
        published_only: false,
        check_timeout: None,
        auto_rollback: false,
        active: None,
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: Vec::new(),
        files: None,
    };
    let (code, body) = api.put(&protocol::environment("servers"), &env);
    assert_eq!(code, 201, "{body}");
    let deployed = |version: &str| {
        let (code, d) = api.deploy("servers", version);
        assert_eq!(code, 201);
        api.finished(d.unwrap().deployment.id).deployment
    };
    let logs = |pipeline: u64| {
        let view: PipelineView = api.get(&protocol::pipeline(pipeline));
        (0..view.jobs.len())
            .map(|job| {
                let r = Api::http()
                    .get(format!(
                        "{server}{}",
                        protocol::log(protocol::Task { pipeline, job })
                    ))
                    .header("Authorization", format!("Bearer {TOKEN}"))
                    .call();
                r.map(|mut r| r.body_mut().read_to_string().unwrap_or_default())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let on_servers = |version: &str| {
        for (i, port) in ports.iter().enumerate() {
            assert_eq!(
                read(&served, &(i + 1).to_string()),
                format!("{version} servers {port}"),
                "instance {}",
                i + 1
            );
        }
    };

    // Each instance on its server, given the values of its step there.
    let done = deployed("1.0.0");
    let log = logs(done.pipeline.unwrap());
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}\n{log}");
    on_servers("1.0.0");
    assert!(log.contains(&format!("on {user}@127.0.0.1")), "{log}");
    // The private key is a secret: never in the log.
    let key = read(&dir, "client_key");
    let secret_line = key.lines().nth(1).unwrap();
    assert!(!log.contains(secret_line), "{log}");

    // Recreate: stopped on every server, then each deployed again.
    env.strategy = Strategy::Recreate;
    assert_eq!(api.put(&protocol::environment("servers"), &env).0, 200);
    let done = deployed("1.1.0");
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
    on_servers("1.1.0");
    let stops: Vec<u16> = read(&dir, "stops")
        .lines()
        .map(|l| l.parse().unwrap())
        .collect();
    assert_eq!(stops, ports);

    // The files of the release are sent to each server, for the time of its command.
    env.strategy = Strategy::Rolling;
    env.files = Some("dist".into());
    let command = env.deploy.clone();
    env.deploy = format!(
        "{command} && sh -c \"$RUNIX_WITH_FILES/app/bin/app\" && cat \"$RUNIX_WITH_FILES/app/when\" > {s}/when-$RUNIX_WITH_INSTANCE && echo \"$RUNIX_WITH_FILES\" >> {s}/where",
        s = served.display()
    );
    assert_eq!(api.put(&protocol::environment("servers"), &env).0, 200);
    let done = deployed("1.1.0");
    let log = logs(done.pipeline.unwrap());
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}\n{log}");
    assert_eq!(log.matches("it runs").count(), 2, "{log}");
    let when = read(&served, "when-1");
    assert!(when.len() > 10 && when == read(&served, "when-2"), "{when}");
    for at in read(&served, "where").lines() {
        assert!(
            at.starts_with('/') && !Path::new(at).parent().unwrap().exists(),
            "{at}"
        );
    }
    // A command that fails leaves nothing there either, and fails.
    env.deploy = format!(
        "echo \"$RUNIX_WITH_FILES\" > {}/left; exit 3",
        served.display()
    );
    assert_eq!(api.put(&protocol::environment("servers"), &env).0, 200);
    let done = deployed("1.1.0");
    assert_eq!(done.state, DeploymentState::Failed, "{done:?}");
    assert_eq!(
        done.reason.as_deref(),
        Some("instance-1 failed at step 3 (exit code 3)")
    );
    let left = read(&served, "left");
    assert!(
        left.starts_with('/') && !Path::new(&left).parent().unwrap().exists(),
        "{left}"
    );
    env.files = None;
    env.deploy = command;

    // A server whose key is not the one known: nothing goes there.
    set("KNOWN_HOSTS", &known("other_host_key"));
    env.strategy = Strategy::Rolling;
    assert_eq!(api.put(&protocol::environment("servers"), &env).0, 200);
    let done = deployed("1.2.0");
    assert_eq!(done.state, DeploymentState::Failed, "{done:?}");
    let log = logs(done.pipeline.unwrap());
    assert!(log.contains("Host key verification failed"), "{log}");
    on_servers("1.1.0");

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
    drop(servers);
}

/// A Deployment of the cluster of a test, deleted when dropped.
struct KubeDeployment(String);

impl Drop for KubeDeployment {
    fn drop(&mut self) {
        let _ = Command::new("kubectl")
            .args([
                "delete",
                "deployment",
                &self.0,
                "--ignore-not-found",
                "--wait=false",
            ])
            .output();
    }
}

#[test]
fn a_kubernetes_deployment_is_rolled_out_and_back() {
    // A cluster, and an image of it at 1.0.0 and 1.1.0 (the CI loads them into kind).
    let Ok(image) = std::env::var("RUNIX_KUBERNETES_IMAGE") else {
        eprintln!("skipped: no cluster given (RUNIX_KUBERNETES_IMAGE)");
        return;
    };
    let kubectl = |args: &[&str]| {
        let out = Command::new("kubectl").args(args).output().unwrap();
        assert!(out.status.success(), "kubectl {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let name = format!("runix-test-{}", std::process::id());
    let _cleanup = KubeDeployment(name.clone());
    kubectl(&[
        "create",
        "deployment",
        &name,
        "--image",
        &format!("{image}:1.0.0"),
        "--replicas",
        "2",
    ]);
    kubectl(&[
        "rollout",
        "status",
        &format!("deployment/{name}"),
        "--timeout=180s",
    ]);
    // Its image now, and the version RUNIX noted on it.
    let image_now = || {
        let d: serde_json::Value = serde_json::from_str(&kubectl(&[
            "get",
            &format!("deployment/{name}"),
            "-o",
            "json",
        ]))
        .unwrap();
        format!(
            "{} {}",
            d["spec"]["template"]["spec"]["containers"][0]["image"]
                .as_str()
                .unwrap_or_default(),
            d["metadata"]["annotations"]["runix/version"]
                .as_str()
                .unwrap_or_default()
        )
    };

    let server = start_in("kube-data");
    let api = Api(server.clone());
    let repo = temp("kube-repo");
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
    let repository = repo.display().to_string();
    // The kubeconfig of the cluster, as a secret: the jobs need nothing of the machine.
    let (code, body) = api.put(
        &protocol::secret("KUBECONFIG_CI"),
        &SetSecret {
            repository: repository.clone(),
            organisation: None,
            branches: Vec::new(),
            jobs: Vec::new(),
            environment: None,
            expires_in: None,
            approval: false,
            pipelines: Vec::new(),
            from: None,
            value: runix_secrets::Value(kubectl(&["config", "view", "--raw", "--minify"])),
        },
    );
    assert!(code == 200 || code == 201, "{code} {body}");

    let work = temp("kube-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "deployer".into(),
            capacity: 2,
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
    let (_, body) = api.post(
        protocol::PIPELINES,
        &Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: 'true'\n"
                .into(),
            source: Source {
                repository,
                revision: git(&["rev-parse", "HEAD"]),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        },
    );
    let pipeline = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let started = Instant::now();
    while api
        .get::<PipelineView>(&protocol::pipeline(pipeline))
        .outcome
        .is_none()
    {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(100));
    }
    // 9.9.9: an image that does not exist, whose pods never come up.
    for version in ["1.0.0", "1.1.0", "9.9.9"] {
        let release = NewRelease {
            version: version.into(),
            pipeline,
            notes: None,
            simulated: false,
        };
        assert_eq!(api.post(protocol::RELEASES, &release).0, 201);
    }
    let env = Environment {
        name: "cluster".into(),
        strategy: Strategy::Rolling,
        instances: 1,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: String::new(),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: Some(runix_deploy::Kubernetes {
            deployment: name.clone(),
            namespace: None,
            container: None,
            image: image.clone(),
            timeout: Some(45),
            kubeconfig: Some("KUBECONFIG_CI".into()),
        }),
        service: None,
        // Its own check, with the kubeconfig too: both pods ready.
        check: Some(format!(
            "test \"$(kubectl get deployment/{name} -o jsonpath='{{.status.readyReplicas}}')\" = 2"
        )),
        stop: None,
        switch: None,
        runner: "linux".into(),
        approval: false,
        locked: false,
        published_only: false,
        check_timeout: None,
        auto_rollback: true,
        active: None,
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: Vec::new(),
        files: None,
    };
    let (code, body) = api.put(&protocol::environment("cluster"), &env);
    assert_eq!(code, 201, "{body}");
    let deployed = |version: &str| {
        let (code, d) = api.deploy("cluster", version);
        assert_eq!(code, 201);
        api.finished(d.unwrap().deployment.id).deployment
    };

    for version in ["1.0.0", "1.1.0"] {
        let done = deployed(version);
        assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
        assert_eq!(image_now(), format!("{image}:{version} {version}"));
    }

    // A version whose pods never come up: its rollout runs out of time, and RUNIX puts
    // the version before back by itself.
    let done = deployed("9.9.9");
    assert_eq!(done.state, DeploymentState::Failed, "{done:?}");
    // Its log says why: the newest pod waits, and for what.
    let log = api.said(&done);
    assert!(
        log.contains("the newest, pod/") && log.contains("waiting"),
        "{log}"
    );
    let started = Instant::now();
    loop {
        let view: EnvironmentView = api.get(&protocol::environment("cluster"));
        if view.journal.len() == 4
            && view
                .journal
                .iter()
                .all(|d| !matches!(d.state, DeploymentState::Running))
        {
            assert_eq!(
                (view.journal[0].kind, view.journal[0].state),
                (Kind::Rollback, DeploymentState::Succeeded),
                "{view:?}"
            );
            assert_eq!(view.environment.active.as_deref(), Some("1.1.0"));
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(180), "{view:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(image_now(), format!("{image}:1.1.0 1.1.0"));
    kubectl(&[
        "rollout",
        "status",
        &format!("deployment/{name}"),
        "--timeout=60s",
    ]);

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

/// The units of a test, stopped and removed when dropped.
struct Units {
    template: String,
    file: PathBuf,
}

impl Drop for Units {
    fn drop(&mut self) {
        let systemctl = |args: &[&str]| {
            let _ = Command::new("systemctl").arg("--user").args(args).output();
        };
        systemctl(&["stop", &format!("{}@*.service", self.template)]);
        let _ = std::fs::remove_file(&self.file);
        systemctl(&["daemon-reload"]);
        systemctl(&["reset-failed"]);
    }
}

#[test]
fn a_service_of_systemd_is_deployed_restarted_and_rolled_back() {
    let required = std::env::var_os("RUNIX_REQUIRE_SYSTEMD").is_some();
    let manager = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !manager {
        assert!(!required, "no manager of systemd for this user");
        eprintln!("skipped: no manager of systemd for this user");
        return;
    }
    let systemctl = |args: &[&str]| {
        Command::new("systemctl")
            .arg("--user")
            .args(args)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let dir = temp("unit");
    let template = format!("runix-test-{}", std::process::id());
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap()).join(".config"));
    let units = config.join("systemd/user");
    std::fs::create_dir_all(&units).unwrap();
    let file = units.join(format!("{template}@.service"));
    // An instance runs the version put in place for it; a bad one stops at once.
    std::fs::write(
        &file,
        format!(
            "[Service]\nExecStart=/bin/sh -c 'v=$(cat {d}/%i.version); case \"$v\" in *bad*) exit 1;; esac; echo \"$v\" > {d}/%i.running; exec sleep 600'\n",
            d = dir.display()
        ),
    )
    .unwrap();
    let _cleanup = Units {
        template: template.clone(),
        file,
    };

    let server = start_in("unit-data");
    let api = Api(server.clone());
    let repo = temp("unit-repo");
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
    let work = temp("unit-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "deployer".into(),
            capacity: 2,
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
    let (_, body) = api.post(
        protocol::PIPELINES,
        &Submit {
            workflow: "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: 'true'\n"
                .into(),
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            branch: Some("main".into()),
            tag: None,
            event: None,
            approve: Vec::new(),
            parameters: Default::default(),
        },
    );
    let pipeline = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
    let started = Instant::now();
    while api
        .get::<PipelineView>(&protocol::pipeline(pipeline))
        .outcome
        .is_none()
    {
        assert!(started.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(100));
    }
    for version in ["1.0.0", "1.1.0", "2.0.0-bad"] {
        let release = NewRelease {
            version: version.into(),
            pipeline,
            notes: None,
            simulated: false,
        };
        assert_eq!(api.post(protocol::RELEASES, &release).0, 201);
    }
    let mut env = Environment {
        name: "services".into(),
        strategy: Strategy::Rolling,
        instances: 2,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: format!(
            "echo \"$RUNIX_WITH_VERSION\" > {}/$RUNIX_WITH_INSTANCE.version",
            dir.display()
        ),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: None,
        service: Some(runix_deploy::Service {
            unit: format!("{template}@.service"),
            user: true,
        }),
        check: None,
        stop: None,
        switch: None,
        runner: "linux".into(),
        approval: false,
        locked: false,
        published_only: false,
        check_timeout: None,
        auto_rollback: true,
        active: None,
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: Vec::new(),
        files: None,
    };
    let (code, body) = api.put(&protocol::environment("services"), &env);
    assert_eq!(code, 201, "{body}");
    let deployed = |version: &str| {
        let (code, d) = api.deploy("services", version);
        assert_eq!(code, 201);
        api.finished(d.unwrap().deployment.id).deployment
    };
    let running = |version: &str| {
        for i in 1..=2 {
            assert_eq!(read(&dir, &format!("{i}.running")), version, "instance {i}");
            assert_eq!(
                systemctl(&["is-active", &format!("{template}@{i}.service")]),
                "active"
            );
        }
    };

    let done = deployed("1.0.0");
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
    running("1.0.0");

    // A version whose service does not stay up: its check fails, and the version
    // before comes back by itself.
    let done = deployed("2.0.0-bad");
    assert_eq!(done.state, DeploymentState::Failed);
    assert_eq!(
        done.reason.as_deref(),
        Some("instance-1 failed at step 3 (exit code 3)")
    );
    let started = Instant::now();
    loop {
        let view: EnvironmentView = api.get(&protocol::environment("services"));
        if view.journal.len() == 3
            && view
                .journal
                .iter()
                .all(|d| !matches!(d.state, DeploymentState::Running))
        {
            assert_eq!(
                (view.journal[0].kind, view.journal[0].state),
                (Kind::Rollback, DeploymentState::Succeeded),
                "{view:?}"
            );
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{view:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    running("1.0.0");

    // Recreate: every unit of the template stopped, then each started again.
    env.strategy = Strategy::Recreate;
    assert_eq!(api.put(&protocol::environment("services"), &env).0, 200);
    let done = deployed("1.1.0");
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
    running("1.1.0");

    // Of an environment that has one instance less, the one beyond it stops.
    env.strategy = Strategy::Rolling;
    env.instances = 1;
    assert_eq!(api.put(&protocol::environment("services"), &env).0, 200);
    let done = deployed("1.0.0");
    assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
    let state = |i: u32| systemctl(&["is-active", &format!("{template}@{i}.service")]);
    assert_eq!(
        (state(1).as_str(), state(2).as_str()),
        ("active", "inactive")
    );

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}

#[test]
fn what_is_deployed_is_what_was_published() {
    if cfg!(windows) {
        return;
    }
    let server = start_in("files-data");
    let api = Api(server.clone());
    let repo = temp("files-repo");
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
    let work = temp("files-work");
    let stop = Arc::new(AtomicBool::new(false));
    let agent = {
        let config = runix_runner::Config {
            server: server.clone(),
            token: TOKEN.into(),
            name: "deployer".into(),
            capacity: 2,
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
    let os = std::env::consts::OS;
    // Never built twice the same: a deployment that builds again would show.
    let built = |steps: &str| {
        let (_, body) = api.post(
            protocol::PIPELINES,
            &Submit {
                workflow: format!("jobs:\n{steps}").replace("OS", os),
                source: source.clone(),
                branch: Some("main".into()),
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            },
        );
        let pipeline = serde_json::from_str::<Submitted>(&body).unwrap().pipeline;
        let started = Instant::now();
        while api
            .get::<PipelineView>(&protocol::pipeline(pipeline))
            .outcome
            .is_none()
        {
            assert!(started.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(100));
        }
        pipeline
    };
    let release = |version: &str, pipeline: u64| {
        let release = NewRelease {
            version: version.into(),
            pipeline,
            notes: None,
            simulated: false,
        };
        let (code, body) = api.post(protocol::RELEASES, &release);
        assert_eq!(code, 201, "{body}");
    };
    let app = "    runner: OS
    steps:
      - run: 'mkdir -p out/bin && printf \"#!/bin/sh\\necho it runs\\n\" > out/bin/app && chmod +x out/bin/app && date +%s%N$$ > out/when'
      - artifact: { upload: out, name: app }
";
    release("1.0.0", built(&format!("  build:\n{app}")));
    release("1.1.0", built(&format!("  build:\n{app}")));
    release(
        "2.0.0",
        built("  build:\n    runner: OS\n    steps:\n      - run: 'true'\n"),
    );
    release("3.0.0", built(&format!("  one:\n{app}  two:\n{app}")));

    let there = temp("files-there");
    let at = there.display();
    let mut env = Environment {
        name: "production".into(),
        strategy: Strategy::Recreate,
        instances: 2,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: format!(
            "\"$RUNIX_WITH_FILES/app/bin/app\" && test -f README.md && cp \"$RUNIX_WITH_FILES/app/when\" {at}/$RUNIX_WITH_INSTANCE"
        ),
        verify: Some(format!("cp dist/app/when {at}/verified")),
        docker: None,
        ssh: None,
        kubernetes: None,
        service: None,
        check: None,
        stop: Some(format!("ls > {at}/stopped")),
        switch: None,
        runner: os.into(),
        approval: false,
        locked: false,
        published_only: false,
        check_timeout: None,
        auto_rollback: false,
        active: None,
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: Vec::new(),
        files: Some("dist".into()),
    };
    let (code, body) = api.put(&protocol::environment("production"), &env);
    assert_eq!(code, 201, "{body}");
    let deployed = |version: &str| {
        let (code, d) = api.deploy("production", version);
        assert_eq!(code, 201);
        api.finished(d.unwrap().deployment.id).deployment
    };
    let published = |version: &str| {
        let release: protocol::Release = api.get(&protocol::release(version));
        let when = release.assets.iter().find(|a| a.path == "when").unwrap();
        when.sha256.clone()
    };
    let sha256 =
        |file: &str| runix_artifacts::sha256_of_bytes(&std::fs::read(there.join(file)).unwrap());

    // One after the other, then back to the first: each time the very files of the release.
    for version in ["1.0.0", "1.1.0", "1.0.0"] {
        let done = deployed(version);
        assert_eq!(done.state, DeploymentState::Succeeded, "{done:?}");
        for file in ["verified", "1", "2"] {
            assert_eq!(sha256(file), published(version), "{version} {file}");
        }
        // Who only stops takes none of them.
        assert_eq!(read(&there, "stopped"), "README.md");
    }
    assert_ne!(published("1.0.0"), published("1.1.0"));
    let view: DeploymentView = {
        let env: EnvironmentView = api.get(&protocol::environment("production"));
        api.get(&protocol::deployment(env.journal[0].id))
    };
    let task = protocol::Task {
        pipeline: view.deployment.pipeline.unwrap(),
        job: 0,
    };
    let said = Api::http()
        .get(format!("{server}{}", protocol::log(task)))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert!(
        said.contains("$ files of release 1.0.0 into dist"),
        "{said}"
    );
    assert!(said.contains("2 files of release 1.0.0, "), "{said}");

    // Nothing to deploy, or two files for one name: refused, before anything starts.
    let (code, why) = api.deploy_raw("production", "2.0.0");
    assert!(
        code == 409 && why.contains("release 2.0.0 has no file"),
        "{code} {why}"
    );
    let (code, why) = api.deploy_raw("production", "3.0.0");
    assert!(
        code == 409 && why.contains("two files named app/when, of jobs one and two"),
        "{code} {why}"
    );

    // Only a folder of the workspace.
    for folder in ["/srv", "../out", ".git", "a//b", "a b", ""] {
        env.files = Some(folder.into());
        let (code, why) = api.put(&protocol::environment("production"), &env);
        assert!(
            code == 400 && why.contains("not a folder"),
            "{folder}: {code} {why}"
        );
    }

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
