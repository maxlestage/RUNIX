//! Against a real PostgreSQL, in Docker. Skipped where Docker is not available.

use runix_db::scratch::Postgres;
use runix_db::{AgentRow, Db, GroupRow, JobRow, PipelineRow};
use runix_executor::{Status, Stream};
use runix_runner::protocol::{AgentSettings, JobState, Line, Source};
use runix_runner_agent::{Capability, Machine, Profile};
use runix_workflow::Context;

fn database() -> Option<Postgres> {
    match Postgres::start() {
        Ok(db) => Some(db),
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            None
        }
    }
}

fn profile() -> Profile {
    Profile {
        tags: vec!["gpu".into(), "eu-west".into()],
        most: Default::default(),
        machine: Machine {
            gpus: 0,
            name: "mac-mini".into(),
            platform: "macos".into(),
            execution: "real".into(),
            architecture: "arm64".into(),
            os_version: "macOS 26".into(),
            cpus: 10,
            memory: 16 << 30,
            disk_free: 200 << 30,
        },
        capabilities: vec![Capability {
            name: "xcode".into(),
            available: true,
            detail: "Xcode 26".into(),
        }],
        simulators: vec!["iPhone 17".into()],
        pools: vec!["mac-native".into()],
    }
}

fn job(state: JobState) -> JobRow {
    JobRow {
        state,
        agent_id: None,
        agent: None,
        attempts: 0,
        waiting: None,
        artifacts: Vec::new(),
        tools: Vec::new(),
        tests: Vec::new(),
        coverage: None,
        findings: None,
        mutants: None,
        outputs: Default::default(),
        measures: None,
        received: 0,
        queued_at: None,
        started_at: None,
        ended_at: None,
        cache: None,
        usage: None,
        toolchains: Vec::new(),
        images: Vec::new(),
        clean: true,
    }
}

#[tokio::test]
async fn everything_a_server_keeps_comes_back_as_it_was() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();

    let agent = AgentRow {
        id: "agent-1".into(),
        seq: 1,
        name: "mac-mini".into(),
        secret: [7; 32],
        previous: None,
        renewed_at: None,
        certificate: Some([9; 32]),
        profile: profile(),
        capacity: 2,
        organisations: vec!["acme".into()],
        projects: vec!["other/lib".into()],
        paused: true,
        revoked_at: Some(1_700_000_000),
        left: true,
        presence: vec![
            (1_700_000_000_000, 1_700_000_360_000),
            (1_700_000_900_000, 1_700_001_000_000),
        ],
        settings: AgentSettings {
            tags: Some(vec!["gpu".into()]),
            organisations: Some(Vec::new()),
            projects: None,
            group: Some("macs".into()),
            capacity: Some(1),
            quarantine: Some(runix_runner::protocol::Quarantine {
                reason: Some("it answers strangely".into()),
                by: "ops".into(),
                since: 1_700_000_000_000,
            }),
        },
    };
    db.save_agent(&agent).await.unwrap();
    assert_eq!(db.agents().await.unwrap(), vec![agent.clone()]);
    // It renews its secret: the new one is kept, and the one it renewed too.
    let agent = AgentRow {
        secret: [8; 32],
        previous: Some([7; 32]),
        renewed_at: Some(1_700_002_000),
        ..agent
    };
    db.save_agent(&agent).await.unwrap();
    assert_eq!(db.agents().await.unwrap(), vec![agent.clone()]);

    let workflow = runix_workflow::parse(
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: cargo build\n  test:\n    needs: [build]\n    runner: linux\n    steps:\n      - run: cargo test\n",
    )
    .unwrap();
    let pipeline = PipelineRow {
        id: 1,
        source: Source {
            repository: "https://example.org/app.git".into(),
            revision: "0123abcd".into(),
        },
        plan: runix_workflow::plan(&workflow, &Context::default()),
        approve: vec!["deploy".into()],
        branch: Some("main".into()),
        tag: Some("v1.0.0".into()),
        replay_of: None,
        rebuild: Some(runix_runner::protocol::Rebuild {
            job: Some(1),
            on: None,
            away_from: vec![Some("mac-mini".into())],
            automatic: true,
        }),
        paused: false,
        held: true,
        pull_request: None,
        fork: false,
        status_url: None,
        comments_url: None,
        workflow: Some("ab".repeat(32)),
        proven: None,
        attested: None,
        proposal: None,
        untold_status: false,
        untold_comment: false,
        asked: Some(("ci".into(), "key-1".into())),
    };
    db.add_pipeline(&pipeline, &[job(JobState::Queued), job(JobState::Queued)])
        .await
        .unwrap();

    // The first job runs on the agent, prints, and fails.
    let running = JobRow {
        state: JobState::Running,
        agent_id: Some("agent-1".into()),
        agent: Some("mac-mini".into()),
        attempts: 1,
        waiting: None,
        artifacts: Vec::new(),
        tools: vec![runix_runner::protocol::Tool {
            name: "cargo".into(),
            version: "cargo 1.91.0".into(),
        }],
        tests: vec![runix_tests::TestCase {
            flaky: None,
            tried_again: false,
            file: None,
            suite: "app".into(),
            name: "login".into(),
            outcome: runix_tests::Outcome::Failed,
            duration: std::time::Duration::from_millis(420),
            message: Some("timeout".into()),
        }],
        coverage: Some(runix_tests::coverage::Coverage {
            covered: 3,
            lines: 4,
            files: vec![("src/lib.rs".into(), 3, 4)],
            ran: [("src/lib.rs".to_owned(), "2n3cu".to_owned())].into(),
            from: None,
        }),
        findings: Some(runix_tests::sarif::Findings {
            tools: ["Semgrep".to_owned()].into(),
            counts: [(runix_tests::sarif::Severity::High, 1)].into(),
            accepted: 2,
            list: vec![runix_tests::sarif::Finding {
                severity: runix_tests::sarif::Severity::High,
                tool: "Semgrep".into(),
                rule: "no-eval".into(),
                message: "eval of x".into(),
                path: Some("src/run.py".into()),
                line: Some(4),
            }],
        }),
        outputs: [("VERSION".to_owned(), "1.2\n3".to_owned())].into(),
        mutants: Some(runix_tests::mutants::Mutants {
            tools: ["PIT".to_owned()].into(),
            killed: 4,
            survived: 1,
            unseen: 1,
            apart: 2,
            list: vec![runix_tests::mutants::Survivor {
                path: "acme/Shop.java".into(),
                line: 13,
                change: "replaced int return with 0 in unseen".into(),
                unseen: true,
            }],
        }),
        measures: Some(runix_tests::measures::Measures {
            tools: ["go test".to_owned()].into(),
            list: vec![runix_tests::measures::Measure {
                name: "shop.BenchmarkSum".into(),
                unit: "ns".into(),
                value: 289.05,
                more_is_better: false,
                before: Some(1e-7),
            }],
            left_out: 3,
        }),
        received: 2,
        // Milliseconds since 1970: they come back to the millisecond.
        queued_at: Some(1_764_000_000_123),
        started_at: Some(1_764_000_004_567),
        ended_at: None,
        cache: None,
        usage: None,
        toolchains: vec![runix_executor::UsedToolchain {
            language: "node".into(),
            wanted: "lts".into(),
            version: "22.12.0".into(),
            sha256: Some("ab".into()),
            locked: true,
            ..Default::default()
        }],
        images: vec![runix_executor::UsedImage {
            name: "rust:1".into(),
            digest: Some("sha256:ab".into()),
            locked: false,
        }],
        clean: true,
    };
    db.save_job(1, 0, "build", &running).await.unwrap();
    let lines = vec![
        Line {
            stream: Stream::Runix,
            text: "$ cargo build".into(),
            at: Some(1_764_000_004_600),
        },
        Line {
            stream: Stream::Stderr,
            text: "error[E0308]: mismatched types".into(),
            at: None,
        },
    ];
    db.add_lines(1, 0, 0, &lines).await.unwrap();
    // Sent twice (a retried request): kept once.
    db.add_lines(1, 0, 0, &lines).await.unwrap();
    let failed = JobRow {
        state: JobState::Done(Status::Failed {
            step: 1,
            code: Some(101),
        }),
        artifacts: vec![runix_runner::protocol::StoredArtifact {
            name: "logs".into(),
            files: vec![runix_runner::protocol::StoredFile {
                hashes: Default::default(),
                executable: None,
                path: "build/report.txt".into(),
                sha256: "ab".repeat(32),
                size: 42,
            }]
            .into(),
            kept_at: None,
            expires_at: None,
            leaks: Vec::new(),
            signature: None,
        }],
        ended_at: Some(1_764_000_065_890),
        usage: Some(runix_executor::Usage {
            cpu_ms: 61_250,
            memory: 734_003_200,
            disk: Some(12_582_912),
            received: Some(5 << 20),
            sent: Some(1 << 20),
        }),
        ..running
    };
    db.save_job(1, 0, "build", &failed).await.unwrap();
    let waiting = JobRow {
        waiting: Some("1 machine compatible, all busy".into()),
        ..job(JobState::Queued)
    };
    db.save_job(1, 1, "test", &waiting).await.unwrap();

    let stored = db.pipelines().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].pipeline, pipeline);
    assert_eq!(stored[0].jobs[0], (failed, lines));
    assert_eq!(stored[0].jobs[1], (waiting, Vec::new()));

    // A new connection (a server that restarted) sees the same, and the schema is
    // not applied twice.
    let again = Db::connect(&postgres.url).await.unwrap();
    assert_eq!(again.pipelines().await.unwrap(), stored);
    assert_eq!(again.agents().await.unwrap().len(), 1);
    // Approved: no longer held, nor paused.
    db.set_held(pipeline.id, false, false).await.unwrap();
    let approved = &db.pipelines().await.unwrap()[0].pipeline;
    assert!(!approved.held && !approved.paused);

    // Where it comes from, then what the server signed of it, and signs no longer.
    let (proven, signed) = (
        serde_json::json!({ "origin": "commit" }),
        serde_json::json!({ "key": "ab" }),
    );
    for signed in [None, Some(&signed), None] {
        db.save_provenance(pipeline.id, Some(&proven), signed)
            .await
            .unwrap();
        let kept = &db.pipelines().await.unwrap()[0].pipeline;
        assert_eq!(kept.proven.as_ref(), Some(&proven));
        assert_eq!(kept.attested.as_ref(), signed);
    }

    // What the server remembers, replaced under its name.
    for value in [serde_json::json!([1]), serde_json::json!({ "a": 2 })] {
        db.save_state("noticed", &value).await.unwrap();
        let states = db.states().await.unwrap();
        assert_eq!(
            states.into_iter().collect::<Vec<_>>(),
            [("noticed".to_owned(), value)]
        );
    }

    // What the forge has not taken of its end, then has.
    for (status, comment) in [(true, true), (false, true), (false, false)] {
        db.set_untold(pipeline.id, status, comment).await.unwrap();
        let kept = &db.pipelines().await.unwrap()[0].pipeline;
        assert_eq!((kept.untold_status, kept.untold_comment), (status, comment));
    }
    // Its pull request, closed since.
    let closed = serde_json::json!({ "base": "main", "over": true });
    (db.set_pull_request(pipeline.id, Some(&closed)).await).unwrap();
    let kept = &db.pipelines().await.unwrap()[0].pipeline;
    assert_eq!(kept.proposal.as_ref(), Some(&closed));
}

/// The jobs of a pipeline are written together, more of them than one request takes: each
/// has its own, and those that did not change stay as they were.
#[tokio::test]
async fn thousands_of_jobs_are_written_together_each_with_its_own() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    const JOBS: usize = 2_500;
    let text: String = (0..JOBS)
        .map(|i| format!("  j{i}: {{ runner: linux, steps: [checkout] }}\n"))
        .collect();
    let workflow = runix_workflow::parse(&format!("jobs:\n{text}")).unwrap();
    let pipeline = PipelineRow {
        id: 1,
        source: Source {
            repository: "https://example.org/app.git".into(),
            revision: "0123abcd".into(),
        },
        plan: runix_workflow::plan(&workflow, &Context::default()),
        approve: Vec::new(),
        branch: None,
        tag: None,
        replay_of: None,
        rebuild: None,
        paused: false,
        held: false,
        pull_request: None,
        fork: false,
        status_url: None,
        comments_url: None,
        workflow: None,
        proven: None,
        attested: None,
        proposal: None,
        untold_status: false,
        untold_comment: false,
        asked: None,
    };
    // What one has another has not, and the other way round.
    let row = |i: usize, attempts: u32| JobRow {
        attempts,
        agent: i.is_multiple_of(2).then(|| format!("agent {i}")),
        waiting: i
            .is_multiple_of(3)
            .then(|| format!("waits, \"{i}\", {{a, b}}")),
        tools: vec![runix_runner::protocol::Tool {
            name: "cargo".into(),
            version: format!("1.{i}"),
        }],
        coverage: i
            .is_multiple_of(5)
            .then(|| runix_tests::coverage::Coverage {
                covered: i as u64,
                lines: JOBS as u64,
                ..Default::default()
            }),
        received: i as u64,
        queued_at: Some(1_764_000_000_000 + i as u64),
        started_at: i.is_multiple_of(7).then_some(1_764_000_100_000),
        usage: i.is_multiple_of(11).then_some(runix_executor::Usage {
            cpu_ms: i as u64,
            memory: 1,
            disk: None,
            received: None,
            sent: None,
        }),
        images: (0..i % 3)
            .map(|n| runix_executor::UsedImage {
                name: format!("rust:{n}"),
                digest: None,
                locked: false,
            })
            .collect(),
        clean: i.is_multiple_of(2),
        ..job(match i % 3 {
            0 => JobState::Queued,
            1 => JobState::Running,
            _ => JobState::Done(Status::Passed),
        })
    };
    let mut rows: Vec<JobRow> = (0..JOBS).map(|i| row(i, 0)).collect();
    db.add_pipeline(&pipeline, &rows).await.unwrap();

    // Of all of them but one in ten: a new state, lines, or both.
    let mut lines: Vec<Vec<Line>> = vec![Vec::new(); JOBS];
    let mut written = Vec::new();
    for i in (0..JOBS).filter(|i| i % 10 != 0) {
        if i % 4 != 1 {
            rows[i] = row(JOBS - i, 2);
        }
        if i % 4 != 2 {
            lines[i] = (0..=i % 3)
                .map(|n| Line {
                    stream: Stream::Stdout,
                    text: format!("line {n} of {i}"),
                    at: None,
                })
                .collect();
        }
        written.push(i);
    }
    let changes: Vec<runix_db::JobChange> = written
        .iter()
        .map(|&i| runix_db::JobChange {
            index: i,
            id: &pipeline.plan.jobs[i].id,
            row: (i % 4 != 1).then(|| rows[i].clone()),
            first: 0,
            lines: &lines[i],
        })
        .collect();
    // Twice, as after an answer that was lost: the same, once.
    db.save_jobs(1, &changes).await.unwrap();
    db.save_jobs(1, &changes).await.unwrap();

    let stored = db.pipelines().await.unwrap();
    assert_eq!(stored[0].jobs.len(), JOBS);
    for (i, kept) in stored[0].jobs.iter().enumerate() {
        assert_eq!((&kept.0, &kept.1), (&rows[i], &lines[i]), "job {i}");
    }
}

/// A backup is restored by later versions too, which have columns it does not: they get
/// what the migration that added them gives to the rows already there.
#[tokio::test(flavor = "multi_thread")]
async fn a_backup_of_an_earlier_version_is_restored() {
    let (Some(old), Some(new)) = (database(), database()) else {
        return;
    };
    let from = Db::connect(&old.url).await.unwrap();
    let workflow = runix_workflow::parse(
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n",
    )
    .unwrap();
    let pipeline = PipelineRow {
        id: 1,
        source: Source {
            repository: "https://example.org/app.git".into(),
            revision: "0123abcd".into(),
        },
        plan: runix_workflow::plan(&workflow, &Context::default()),
        approve: Vec::new(),
        branch: Some("main".into()),
        tag: None,
        replay_of: None,
        rebuild: None,
        paused: false,
        held: false,
        pull_request: Some(3),
        fork: true,
        status_url: None,
        comments_url: None,
        workflow: None,
        proven: None,
        attested: None,
        proposal: None,
        untold_status: false,
        untold_comment: false,
        asked: None,
    };
    from.add_pipeline(&pipeline, &[job(JobState::Queued)])
        .await
        .unwrap();
    let dir = std::env::temp_dir().join(format!("runix-db-earlier-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    from.backup(&dir).await.unwrap();

    // As version 54 wrote it: the later columns of the pipelines are not there.
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    let mut manifest: serde_json::Value = serde_json::from_str(&read("manifest.json")).unwrap();
    manifest["migrations"]
        .as_array_mut()
        .unwrap()
        .retain(|m| m.as_i64().unwrap() <= 54);
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    let mut row: serde_json::Value = serde_json::from_str(read("pipelines.jsonl").trim()).unwrap();
    for later in [
        "held",
        "proven",
        "attested",
        "rebuild",
        "proposal",
        "untold_status",
        "untold_comment",
        "asked_by",
        "asked_key",
    ] {
        assert!(row.as_object_mut().unwrap().remove(later).is_some());
    }
    std::fs::write(dir.join("pipelines.jsonl"), format!("{row}\n")).unwrap();

    let into = Db::connect(&new.url).await.unwrap();
    into.restore(&dir).await.unwrap();
    assert_eq!(
        into.pipelines().await.unwrap(),
        from.pipelines().await.unwrap()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_database_refuses_what_makes_no_sense() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let agent = AgentRow {
        id: "agent-1".into(),
        seq: 1,
        name: "a".into(),
        secret: [1; 32],
        previous: None,
        renewed_at: None,
        certificate: None,
        profile: profile(),
        capacity: 1,
        organisations: Vec::new(),
        projects: Vec::new(),
        paused: false,
        revoked_at: None,
        left: false,
        presence: Vec::new(),
        settings: Default::default(),
    };
    db.save_agent(&agent).await.unwrap();
    // The same secret for another agent.
    let twin = AgentRow {
        id: "agent-2".into(),
        seq: 2,
        ..agent.clone()
    };
    assert!(db.save_agent(&twin).await.is_err());
    // Lines of a job that does not exist.
    let orphan = [Line {
        stream: Stream::Stdout,
        text: "?".into(),
        at: None,
    }];
    assert!(db.add_lines(42, 0, 0, &orphan).await.is_err());
}

#[tokio::test]
async fn secrets_are_kept_sealed_and_replaced() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let vault = runix_secrets::Vault::from_hex(&"11".repeat(32)).unwrap();
    let sealed = vault
        .seal("repo", "DEPLOY_TOKEN", vec!["main".into()], "first-value")
        .unwrap();
    db.save_secret(&sealed).await.unwrap();
    let rotated = vault
        .seal("repo", "DEPLOY_TOKEN", vec![], "second-value")
        .unwrap();
    db.save_secret(&rotated).await.unwrap();
    let all = db.secrets().await.unwrap();
    assert_eq!(all, vec![rotated.clone()]);
    assert_eq!(vault.open_secret(&all[0]).unwrap().0, "second-value");
    // The same name for an environment: beside it, not in its place.
    let production = vault
        .seal_for(
            "repo",
            "DEPLOY_TOKEN",
            vec![],
            Some("production"),
            "prod-value",
        )
        .unwrap();
    db.save_secret(&production).await.unwrap();
    let all = db.secrets().await.unwrap();
    assert_eq!(all, vec![rotated.clone(), production.clone()]);
    assert_eq!(vault.open_secret(&all[1]).unwrap().0, "prod-value");
    assert!(
        db.delete_secret("repo", "DEPLOY_TOKEN", Some("production"))
            .await
            .unwrap()
    );
    assert_eq!(db.secrets().await.unwrap(), vec![rotated.clone()]);
    // A temporary one keeps its time.
    let brief = vault
        .seal_until("repo", "BRIEF", vec![], None, Some(1_900_000_000), "brief")
        .unwrap();
    db.save_secret(&brief).await.unwrap();
    assert_eq!(
        db.secrets().await.unwrap(),
        vec![brief.clone(), rotated.clone()]
    );
    assert_eq!(vault.open_secret(&brief).unwrap().0, "brief");
    assert!(db.delete_secret("repo", "BRIEF", None).await.unwrap());
    // One of an organisation: beside the one of a repository of the same name.
    let acme = vault
        .seal_scoped(
            runix_secrets::Scope {
                organisation: Some("acme".into()),
                ..Default::default()
            },
            "DEPLOY_TOKEN",
            "acme-value",
        )
        .unwrap();
    db.save_secret(&acme).await.unwrap();
    // Kept for some jobs: they come back as they were sealed.
    let signing = vault
        .seal_scoped(
            runix_secrets::Scope {
                repository: "repo".into(),
                jobs: vec!["release-*".into()],
                ..Default::default()
            },
            "SIGNING_KEY",
            "sign",
        )
        .unwrap();
    db.save_secret(&signing).await.unwrap();
    // Given only after a person's approval: it comes back so, and still opens.
    let gated = vault
        .seal_scoped(
            runix_secrets::Scope {
                repository: "repo".into(),
                approval: true,
                pipelines: vec!["release-*".into()],
                external: Some("vault:secret/data/app#token".into()),
                ..Default::default()
            },
            "PUBLISH_TOKEN",
            "publish",
        )
        .unwrap();
    db.save_secret(&gated).await.unwrap();
    let back = db.secrets().await.unwrap();
    assert!(back.contains(&signing), "{back:?}");
    let gated_back = back.iter().find(|s| s.name == "PUBLISH_TOKEN").unwrap();
    assert!(gated_back.approval);
    assert_eq!(gated_back.pipelines, ["release-*"]);
    assert_eq!(
        gated_back.external.as_deref(),
        Some("vault:secret/data/app#token")
    );
    assert_eq!(vault.open_secret(gated_back).unwrap().0, "publish");
    assert_eq!(
        vault
            .open_secret(back.iter().find(|s| s.name == "SIGNING_KEY").unwrap())
            .unwrap()
            .0,
        "sign"
    );
    assert!(db.delete_secret("repo", "SIGNING_KEY", None).await.unwrap());
    assert!(
        db.delete_secret("repo", "PUBLISH_TOKEN", None)
            .await
            .unwrap()
    );
    assert_eq!(
        db.secrets().await.unwrap(),
        vec![rotated.clone(), acme.clone()]
    );
    assert_eq!(vault.open_secret(&acme).unwrap().0, "acme-value");
    assert!(
        db.delete_secret_of("", Some("acme"), "DEPLOY_TOKEN", None)
            .await
            .unwrap()
    );
    assert!(
        db.delete_secret("repo", "DEPLOY_TOKEN", None)
            .await
            .unwrap()
    );
    assert!(
        !db.delete_secret("repo", "DEPLOY_TOKEN", None)
            .await
            .unwrap()
    );
    assert!(db.secrets().await.unwrap().is_empty());
}

#[tokio::test]
async fn releases_are_kept_and_updated() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let mut release = runix_runner::protocol::Release {
        version: "1.0.0".into(),
        state: runix_runner::protocol::ReleaseState::Draft,
        simulated: false,
        notes: "first".into(),
        assets: Vec::new(),
        provenance: runix_runner::protocol::Provenance {
            repository: "repo".into(),
            commit: "abc".into(),
            branch: Some("main".into()),
            tag: Some("v1.0.0".into()),
            pipeline: 1,
            pipeline_name: "app".into(),
            outcome: runix_executor::Outcome::Passed,
            jobs: Vec::new(),
        },
        created_at: 10,
        published_at: None,
        signature: None,
        signed_by: None,
        sbom: None,
        attested: serde_json::from_value(serde_json::json!({
            "key": "ab",
            "envelope": { "payload": "e30=", "payloadType": "t", "signatures": [{ "sig": "AA==" }] },
        }))
        .unwrap(),
        dependencies: serde_json::from_value(serde_json::json!({
            "packages": 2, "list": "abc", "read": ["Cargo.lock"], "unread": ["bun.lock"],
            "not_in_sbom": 1, "missing": ["pkg:npm/chalk@5.6.1"], "unpinned": 1,
        }))
        .unwrap(),
        checked: None,
    };
    db.save_release(&release).await.unwrap();
    release.state = runix_runner::protocol::ReleaseState::Published;
    release.published_at = Some(20);
    release.checked = serde_json::from_value(serde_json::json!({
        "at": 30,
        "findings": [{ "package": "pkg:npm/chalk@5.6.1", "ids": ["MAL-1"], "severity": "unknown",
            "malicious": true, "since": 25 }],
    }))
    .unwrap();
    db.save_release(&release).await.unwrap();
    assert_eq!(db.releases().await.unwrap(), vec![release]);
}

#[tokio::test]
async fn environments_and_the_journal_are_kept() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let env = runix_deploy::Environment {
        name: "production".into(),
        strategy: runix_deploy::Strategy::Canary,
        instances: 3,
        waves: Vec::new(),
        after: Vec::new(),
        window: None,
        deploy: "./deploy.sh".into(),
        verify: None,
        docker: None,
        ssh: None,
        kubernetes: None,
        service: None,
        check: Some("./check.sh".into()),
        stop: None,
        switch: None,
        runner: "linux".into(),
        approval: true,
        locked: false,
        published_only: true,
        check_timeout: None,
        auto_rollback: true,
        active: Some("1.0.0".into()),
        slot: None,
        preview: None,
        plugin: None,
        inputs: Default::default(),
        secrets: Vec::new(),
        files: None,
    };
    db.save_environment(&env).await.unwrap();
    let d = runix_deploy::Deployment {
        id: 1,
        environment: "production".into(),
        version: "1.0.0".into(),
        from: None,
        kind: runix_deploy::Kind::Deploy,
        strategy: runix_deploy::Strategy::Canary,
        state: runix_deploy::DeploymentState::Succeeded,
        pipeline: Some(4),
        rolls_back: None,
        slot: None,
        created_at: 1,
        finished_at: Some(2),
        reason: None,
        pull_request: Some(7),
        url: Some("https://pr-7.example.org".into()),
        repository: Some("https://git.example.org/app.git".into()),
        comments_url: None,
        e2e: Some(runix_deploy::E2e {
            passed: false,
            code: Some(1),
            tests: 3,
            failed: vec!["checkout::pays".into()],
        }),
    };
    db.save_deployment(&d).await.unwrap();
    assert_eq!(db.environments().await.unwrap(), vec![env]);
    assert_eq!(db.deployments().await.unwrap(), vec![d]);
    // An incident, kept then changed.
    let mut incident = runix_deploy::Incident {
        id: 1,
        environment: "production".into(),
        deployment: 9,
        version: "1.1.0".into(),
        from: Some("1.0.0".into()),
        state: runix_deploy::IncidentState::Open,
        opened_at: 10,
        resolved_at: None,
        timeline: vec![runix_deploy::IncidentEvent {
            at: 10,
            what: "deployment #9 of 1.1.0 failed".into(),
            by: None,
        }],
    };
    db.save_incident(&incident).await.unwrap();
    incident.state = runix_deploy::IncidentState::Resolved;
    incident.resolved_at = Some(20);
    incident.timeline.push(runix_deploy::IncidentEvent {
        at: 20,
        what: "resolved".into(),
        by: Some("alice".into()),
    });
    db.save_incident(&incident).await.unwrap();
    assert_eq!(db.incidents().await.unwrap(), vec![incident]);
}

#[tokio::test]
async fn teams_are_kept_changed_and_removed() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let mut team = runix_auth::Team {
        name: "backend".into(),
        role: runix_auth::Role::Developer,
        projects: vec!["acme/api".into()],
        created_at: 100,
        created_by: "server".into(),
        members: Vec::new(),
    };
    db.save_team(&team).await.unwrap();
    assert_eq!(db.teams().await.unwrap(), vec![team.clone()]);
    team.role = runix_auth::Role::Maintainer;
    db.save_team(&team).await.unwrap();
    assert_eq!(db.teams().await.unwrap(), vec![team]);
    db.delete_team("backend").await.unwrap();
    assert!(db.teams().await.unwrap().is_empty());
}

#[tokio::test]
async fn projects_are_kept_and_removed() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let project = runix_auth::Project {
        name: "acme/app".into(),
        repository: "https://github.com/acme/app.git".into(),
        description: Some("The app".into()),
        created_at: 100,
        created_by: "server".into(),
        pipelines: 0,
    };
    db.save_project(&project).await.unwrap();
    assert_eq!(db.projects().await.unwrap(), vec![project]);
    db.delete_project("acme/app").await.unwrap();
    assert!(db.projects().await.unwrap().is_empty());
}

#[tokio::test]
async fn policies_are_kept_and_changed() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    assert!(db.policies().await.unwrap().is_empty());
    db.save_policies(&[
        ("require_sbom", serde_json::json!(true)),
        ("block_vulnerabilities", serde_json::json!("high")),
    ])
    .await
    .unwrap();
    db.save_policies(&[("require_sbom", serde_json::json!(false))])
        .await
        .unwrap();
    assert_eq!(
        db.policies().await.unwrap(),
        vec![
            (
                "block_vulnerabilities".to_owned(),
                serde_json::json!("high")
            ),
            ("require_sbom".to_owned(), serde_json::json!(false)),
        ]
    );
}

#[tokio::test]
async fn quotas_are_kept_changed_and_removed() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    assert!(db.quotas().await.unwrap().is_empty());
    db.save_quota("acme", Some(4)).await.unwrap();
    db.save_quota("*", Some(8)).await.unwrap();
    db.save_quota("acme", Some(6)).await.unwrap();
    db.save_quota("other", None).await.unwrap();
    assert_eq!(
        db.quotas().await.unwrap(),
        vec![
            ("*".to_owned(), Some(8)),
            ("acme".to_owned(), Some(6)),
            ("other".to_owned(), None),
        ]
    );
}

#[tokio::test]
async fn runner_groups_are_kept_changed_and_removed() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    assert!(db.groups().await.unwrap().is_empty());
    let macs = GroupRow {
        name: "macs".into(),
        organisations: vec!["acme".into()],
        projects: vec!["other/lib".into()],
        paused: false,
    };
    let builders = GroupRow {
        name: "builders".into(),
        ..GroupRow::default()
    };
    db.save_group(&macs).await.unwrap();
    db.save_group(&builders).await.unwrap();
    let macs = GroupRow {
        projects: Vec::new(),
        paused: true,
        ..macs
    };
    db.save_group(&macs).await.unwrap();
    assert_eq!(db.groups().await.unwrap(), vec![builders.clone(), macs]);
    db.delete_group("macs").await.unwrap();
    assert_eq!(db.groups().await.unwrap(), vec![builders]);
}

#[tokio::test]
async fn invitations_are_kept_by_their_hash_only() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let mut info = runix_auth::InvitationInfo {
        id: "a1b2c3d4e5f6".into(),
        role: runix_auth::Role::Developer,
        projects: vec!["acme/*".into()],
        team: None,
        created_at: 100,
        created_by: "server".into(),
        expires_at: 200,
        accepted_by: None,
        accepted_at: None,
        revoked_at: None,
    };
    let hash = [9u8; 32];
    db.save_invitation(&info, &hash).await.unwrap();
    assert_eq!(
        db.invitations().await.unwrap(),
        vec![(info.clone(), hash.to_vec())]
    );
    // Taken: the same row, changed.
    info.accepted_by = Some("alice".into());
    info.accepted_at = Some(150);
    db.save_invitation(&info, &hash).await.unwrap();
    assert_eq!(db.invitations().await.unwrap(), vec![(info, hash.to_vec())]);
}

#[tokio::test]
async fn named_tokens_are_kept_by_their_hash_only() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let mut info = runix_auth::TokenInfo {
        name: "ci-bot".into(),
        role: runix_auth::Role::Developer,
        created_at: 100,
        created_by: "server".into(),
        expires_at: Some(200),
        revoked_at: None,
        projects: vec!["acme/*".into()],
        team: Some("backend".into()),
    };
    let hash = [7u8; 32];
    db.save_token(&info, &hash).await.unwrap();
    assert_eq!(
        db.tokens().await.unwrap(),
        vec![(info.clone(), hash.to_vec())]
    );
    // Revoked: the same row, changed.
    info.revoked_at = Some(150);
    db.save_token(&info, &hash).await.unwrap();
    let kept = db.tokens().await.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].0.revoked_at, Some(150));
    // Another name with the same hash is refused.
    let mut other = info.clone();
    other.name = "copy".into();
    assert!(db.save_token(&other, &hash).await.is_err());
}

#[tokio::test]
async fn the_audit_trail_is_narrowed_and_expires() {
    use runix_runner::protocol::{AuditEntry, AuditFilter};
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let entry = |at: u64, actor: &str, action: &str, object: Option<&str>| AuditEntry {
        at,
        actor: actor.into(),
        ip: "203.0.113.0/24".into(),
        method: "POST".into(),
        route: "/api/v1/x".into(),
        path: "/api/v1/x".into(),
        status: 200,
        action: action.into(),
        object: object.map(str::to_owned),
        origin: "api".into(),
        project: object
            .filter(|o| o.starts_with("pipeline"))
            .map(|_| "acme/app".to_owned()),
    };
    let kept = [
        entry(1_000, "token:ci-bot", "pipeline.create", Some("pipeline 1")),
        entry(
            2_000,
            "token:auditor",
            "secret.set",
            Some("secret DEPLOY_KEY"),
        ),
        entry(3_000, "token:ci-bot", "pipeline.cancel", Some("pipeline 1")),
        entry(4_000, "web:alice", "token.revoke", Some("token ci-bot")),
    ];
    for e in &kept {
        db.audit(e).await.unwrap();
    }
    let all = db.audit_trail(10, &AuditFilter::default()).await.unwrap();
    assert_eq!(
        all.iter().map(|e| e.at).collect::<Vec<_>>(),
        [4_000, 3_000, 2_000, 1_000]
    );
    assert_eq!(all[0], kept[3]);
    let ci = AuditFilter {
        actor: Some("token:ci-bot".into()),
        ..AuditFilter::default()
    };
    assert_eq!(
        db.audit_trail(10, &ci).await.unwrap(),
        vec![kept[2].clone(), kept[0].clone()]
    );
    let window = AuditFilter {
        since: Some(2_000),
        until: Some(4_000),
        ..AuditFilter::default()
    };
    let seen = db.audit_trail(10, &window).await.unwrap();
    assert_eq!(
        seen.iter().map(|e| e.at).collect::<Vec<_>>(),
        [3_000, 2_000]
    );
    let action = AuditFilter {
        action: Some("secret.set".into()),
        ..AuditFilter::default()
    };
    assert_eq!(
        db.audit_trail(10, &action).await.unwrap(),
        vec![kept[1].clone()]
    );
    // About a project, whatever the case of its name: its origin and project kept.
    let project = AuditFilter {
        project: Some("ACME/app".into()),
        ..AuditFilter::default()
    };
    let about = db.audit_trail(10, &project).await.unwrap();
    assert_eq!(about, vec![kept[2].clone(), kept[0].clone()]);
    assert_eq!(
        (about[0].origin.as_str(), about[0].project.as_deref()),
        ("api", Some("acme/app"))
    );
    assert_eq!(
        db.audit_trail(1, &AuditFilter::default())
            .await
            .unwrap()
            .len(),
        1
    );
    // Older than 2500: two removed, two left.
    assert_eq!(db.expire_audit(2_500).await.unwrap(), 2);
    let left = db.audit_trail(10, &AuditFilter::default()).await.unwrap();
    assert_eq!(
        left.iter().map(|e| e.at).collect::<Vec<_>>(),
        [4_000, 3_000]
    );
}

#[tokio::test]
async fn the_crates_of_the_registry_are_kept_in_order_and_yanked_in_place() {
    use runix_registry::cargo::{IndexEntry, Published};
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let published = |vers: &str, seq: u64| Published {
        entry: IndexEntry {
            name: "hello-runix".into(),
            vers: vers.into(),
            deps: Vec::new(),
            cksum: "0".repeat(64),
            features: Default::default(),
            features2: None,
            yanked: false,
            links: None,
            rust_version: None,
            v: 1,
        },
        description: Some("Says hello".into()),
        by: "ci-bot".into(),
        at: 100 + seq,
        seq,
    };
    // Published 0.10.0 before 0.9.0: the order is that of publication.
    let mut first = published("0.10.0", 1);
    db.save_crate(&first).await.unwrap();
    db.save_crate(&published("0.9.0", 2)).await.unwrap();
    first.entry.yanked = true;
    db.save_crate(&first).await.unwrap();
    let kept = db.crates().await.unwrap();
    assert_eq!(kept, vec![first, published("0.9.0", 2)]);
}

#[tokio::test]
async fn only_the_last_durations_of_a_job_on_a_machine_stay() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let run = |job: &str, machine: &str, millis| runix_db::DurationRow {
        repository: "repo".into(),
        pipeline: "ci".into(),
        job: job.into(),
        machine: machine.into(),
        millis,
    };
    for millis in 1..=8 {
        db.save_duration(&run("build", "mac-mini", millis * 1000))
            .await
            .unwrap();
    }
    db.save_duration(&run("build", "linux-01", 500))
        .await
        .unwrap();
    db.save_duration(&run("test", "mac-mini", 700))
        .await
        .unwrap();
    let kept = db.durations().await.unwrap();
    let on = |job: &str, machine: &str| -> Vec<u64> {
        kept.iter()
            .filter(|r| r.job == job && r.machine == machine)
            .map(|r| r.millis)
            .collect()
    };
    assert_eq!(on("build", "mac-mini"), [4000, 5000, 6000, 7000, 8000]);
    assert_eq!(on("build", "linux-01"), [500]);
    assert_eq!(on("test", "mac-mini"), [700]);
    assert_eq!(kept.len(), 7);
}

#[tokio::test]
async fn the_machines_that_hold_a_cache_are_kept_until_it_expires() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let row = |machine: &str, kept_at| runix_db::CacheRow {
        repository: "repo".into(),
        pipeline: "ci".into(),
        job: "build".into(),
        machine: machine.into(),
        kept_at,
    };
    db.save_cache(&row("mac-mini", 100)).await.unwrap();
    db.save_cache(&row("linux-01", 50)).await.unwrap();
    // Kept again: once, at its last time.
    db.save_cache(&row("mac-mini", 200)).await.unwrap();
    assert_eq!(
        db.caches(0).await.unwrap(),
        [row("linux-01", 50), row("mac-mini", 200)]
    );
    // Older than the cache keeps them: forgotten.
    assert_eq!(db.caches(60).await.unwrap(), [row("mac-mini", 200)]);
    assert_eq!(db.caches(0).await.unwrap(), [row("mac-mini", 200)]);
}

#[tokio::test]
async fn only_the_last_results_of_a_job_stay() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let row = |job: &str, passed| runix_db::OutcomeRow {
        repository: "repo".into(),
        pipeline: "ci".into(),
        job: job.into(),
        passed,
    };
    for i in 0..12 {
        db.save_outcome(&row("build", i % 3 != 0)).await.unwrap();
    }
    db.save_outcome(&row("lint", false)).await.unwrap();
    let kept = db.outcomes().await.unwrap();
    let build: Vec<bool> = kept
        .iter()
        .filter(|r| r.job == "build")
        .map(|r| r.passed)
        .collect();
    // The last ten of 0..12: from 2 on.
    assert_eq!(build, (2..12).map(|i| i % 3 != 0).collect::<Vec<_>>());
    assert_eq!(kept.last(), Some(&row("lint", false)));
}

#[tokio::test]
async fn the_log_of_a_job_that_ended_is_kept_compressed() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let workflow = runix_workflow::parse(
        "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n",
    )
    .unwrap();
    let pipeline = PipelineRow {
        id: 7,
        source: Source {
            repository: "https://example.org/app.git".into(),
            revision: "0123abcd".into(),
        },
        plan: runix_workflow::plan(&workflow, &Context::default()),
        approve: Vec::new(),
        branch: None,
        tag: None,
        replay_of: None,
        rebuild: None,
        paused: false,
        held: false,
        pull_request: None,
        fork: false,
        status_url: None,
        comments_url: None,
        workflow: None,
        proven: None,
        attested: None,
        proposal: None,
        untold_status: false,
        untold_comment: false,
        asked: None,
    };
    db.add_pipeline(&pipeline, &[job(JobState::Queued)])
        .await
        .unwrap();
    let line = |n: usize| Line {
        stream: if n.is_multiple_of(7) {
            Stream::Stderr
        } else {
            Stream::Stdout
        },
        text: format!("   Compiling crate-{n} v1.0.{} (registry)", n % 10),
        at: (!n.is_multiple_of(3)).then_some(1_764_000_000_000 + n as u64),
    };
    let first: Vec<Line> = (0..2000).map(line).collect();
    db.add_lines(7, 0, 0, &first).await.unwrap();
    // Nothing packed yet: all its lines one by one.
    let stored = db.pipelines().await.unwrap();
    assert_eq!(stored[0].log(0).unwrap(), first);
    assert_eq!(stored[0].packed, [None]);

    // Packed: the same lines, in a fraction of their size.
    let packed = db.pack_lines(7, 0).await.unwrap().expect("lines to pack");
    assert_eq!(packed.lines, 2000);
    assert!(packed.raw > 100_000, "{packed:?}");
    assert!(packed.stored * 5 < packed.raw, "{packed:?}");
    let stored = db.pipelines().await.unwrap();
    assert_eq!(stored[0].log(0).unwrap(), first);
    assert_eq!(stored[0].packed, [Some(packed.clone())]);
    // Packed once.
    assert_eq!(db.pack_lines(7, 0).await.unwrap(), None);

    // Once what is asked of it is known, the server that starts leaves it there, and reads
    // it when someone does.
    let kept = async || {
        let some = db.read_pipelines().await.unwrap().next().await.unwrap();
        some.unwrap()[0].packed[0].clone().unwrap()
    };
    assert_eq!(kept().await, packed);
    let said = serde_json::json!({ "leaked": false });
    // Of other lines than those there are: not kept.
    db.say_log(7, 0, 1999, &said).await.unwrap();
    assert_eq!(kept().await, packed);
    db.say_log(7, 0, 2000, &said).await.unwrap();
    let left = kept().await;
    assert_eq!((left.data, left.said), (None, Some(said)));
    assert_eq!(
        (left.lines, left.raw, left.stored),
        (2000, packed.raw, packed.stored)
    );
    assert_eq!(db.log(7, 0).await.unwrap(), Some(packed.clone()));
    assert_eq!(db.log(7, 1).await.unwrap(), None);
    // A server of before packs more of them, and says nothing of it.
    postgres.psql("UPDATE job_logs SET lines = 1500").unwrap();
    assert!(kept().await.data.is_some());
    postgres.psql("UPDATE job_logs SET lines = 2000").unwrap();
    assert!(kept().await.data.is_none());

    // Retried: the lines of its new attempt come after, then join the others; a line
    // of before sent again is not kept twice.
    let second: Vec<Line> = (2000..2003).map(line).collect();
    db.add_lines(7, 0, 2000, &second).await.unwrap();
    db.add_lines(7, 0, 0, &first[..2]).await.unwrap();
    let all: Vec<Line> = first.iter().chain(&second).cloned().collect();
    assert!(
        kept().await.data.is_some(),
        "more came than what was said of"
    );
    let stored = db.pipelines().await.unwrap();
    assert_eq!(stored[0].log(0).unwrap(), all);
    assert_eq!(stored[0].packed, [Some(packed.clone())]);
    let again = db.pack_lines(7, 0).await.unwrap().expect("the new lines");
    assert_eq!(again.lines, 2003);
    let stored = Db::connect(&postgres.url)
        .await
        .unwrap()
        .pipelines()
        .await
        .unwrap();
    assert_eq!(stored[0].log(0).unwrap(), all);
    assert_eq!(stored[0].packed, [Some(again.clone())]);
    // What was known was of the first attempt.
    assert_eq!(kept().await, again);

    // Lines a server of before wrote one by one, then others, at once: read in order, and
    // packed together.
    postgres
        .psql("INSERT INTO job_lines (pipeline, index, line, stream, text) VALUES (7, 0, 2003, 'stdout', 'of before'), (7, 0, 2004, 'stderr', 'too')")
        .unwrap();
    let mut all = all;
    for (stream, text) in [(Stream::Stdout, "of before"), (Stream::Stderr, "too")] {
        let text = text.to_owned();
        all.push(Line {
            stream,
            text,
            at: None,
        });
    }
    all.extend((2005..2010).map(line));
    db.add_lines(7, 0, 2005, &all[2005..2008]).await.unwrap();
    // The answer was lost: written again, with what came since.
    db.add_lines(7, 0, 2005, &all[2005..]).await.unwrap();
    db.add_lines(7, 0, 2005, &all[2005..2008]).await.unwrap();
    assert_eq!(db.pipelines().await.unwrap()[0].log(0).unwrap(), all);
    let packed = db.pack_lines(7, 0).await.unwrap().unwrap();
    assert_eq!((packed.lines, packed.open().unwrap()), (2010, all.clone()));

    // Many at once: joined as they are, end to end, whatever is packed before them.
    for (from, to) in [(2010, 5000), (5000, 9000)] {
        all.extend((from..to).map(line));
        db.add_lines(7, 0, from, &all[from..]).await.unwrap();
    }
    assert_eq!(db.pipelines().await.unwrap()[0].log(0).unwrap(), all);
    let joined = db.pack_lines(7, 0).await.unwrap().unwrap();
    let (joined_data, data) = (joined.data.as_ref().unwrap(), packed.data.as_ref().unwrap());
    assert!(joined_data.starts_with(data), "compressed again");
    assert_eq!((joined.lines, joined.open().unwrap()), (9000, all.clone()));
    // One line far after them: it waits for those before it.
    db.add_lines(7, 0, 9500, &all[..1]).await.unwrap();
    assert_eq!(db.pack_lines(7, 0).await.unwrap(), None);
    let left = "SELECT (SELECT count(*) FROM job_lines), (SELECT count(*) FROM job_chunks)";
    assert_eq!(postgres.psql(left).unwrap(), "0|1");
}

#[tokio::test]
async fn an_idempotency_key_is_kept_begun_then_answered_then_forgotten() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    let begun = runix_db::IdempotentAnswer {
        caller: "ci".into(),
        key: "k-1".into(),
        request: [7; 32],
        status: None,
        content_type: String::new(),
        body: Vec::new(),
        object: None,
        created_at: 100,
    };
    db.save_idempotent_answer(&begun).await.unwrap();
    assert_eq!(
        db.idempotent_answers(0).await.unwrap(),
        std::slice::from_ref(&begun)
    );
    let answered = runix_db::IdempotentAnswer {
        status: Some(201),
        content_type: "application/json".into(),
        body: b"{}".to_vec(),
        object: Some("pipeline 1".into()),
        created_at: 101,
        ..begun
    };
    db.save_idempotent_answer(&answered).await.unwrap();
    let other = runix_db::IdempotentAnswer {
        key: "k-0".into(),
        created_at: 200,
        ..answered.clone()
    };
    db.save_idempotent_answer(&other).await.unwrap();
    // The oldest first, whatever their names.
    assert_eq!(
        db.idempotent_answers(0).await.unwrap(),
        [answered.clone(), other.clone()]
    );
    db.expire_idempotent_answers(200).await.unwrap();
    assert_eq!(
        db.idempotent_answers(0).await.unwrap(),
        std::slice::from_ref(&other)
    );
    // The keys of that caller only.
    let keys = ["k-0".to_owned()];
    db.forget_idempotent_keys("someone-else", &keys)
        .await
        .unwrap();
    assert_eq!(db.idempotent_answers(0).await.unwrap(), [other]);
    db.forget_idempotent_keys("ci", &keys).await.unwrap();
    assert!(db.idempotent_answers(0).await.unwrap().is_empty());
}

/// Read some at a time, several at once: each pipeline once, in order, with what is its
/// own, whatever the holes left by those forgotten.
#[tokio::test]
async fn pipelines_read_some_at_a_time_are_all_there_in_order() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    assert!(
        db.read_pipelines()
            .await
            .unwrap()
            .next()
            .await
            .unwrap()
            .is_none()
    );
    let workflow = runix_workflow::parse(
        "jobs:\n  a:\n    runner: linux\n    steps:\n      - run: \"true\"\n",
    )
    .unwrap();
    let plan = runix_workflow::plan(&workflow, &Context::default());
    let mut ids = Vec::new();
    for id in (1..=1100).filter(|id| id % 7 != 0) {
        let pipeline = PipelineRow {
            id,
            source: Source {
                repository: format!("https://example.org/{id}.git"),
                revision: "0123abcd".into(),
            },
            plan: plan.clone(),
            approve: Vec::new(),
            branch: None,
            tag: None,
            replay_of: None,
            rebuild: None,
            paused: false,
            held: false,
            pull_request: None,
            fork: false,
            status_url: None,
            comments_url: None,
            workflow: None,
            proven: None,
            attested: None,
            proposal: None,
            untold_status: false,
            untold_comment: false,
            asked: None,
        };
        let row = JobRow {
            agent: Some(format!("machine-{id}")),
            ..job(JobState::Queued)
        };
        db.add_pipeline(&pipeline, &[row]).await.unwrap();
        ids.push(id);
    }
    let mut reading = db.read_pipelines().await.unwrap();
    let mut read = Vec::new();
    while let Some(some) = reading.next().await.unwrap() {
        assert!(some.len() <= 200, "{} at once", some.len());
        read.extend(some);
    }
    assert_eq!(read.iter().map(|s| s.pipeline.id).collect::<Vec<_>>(), ids);
    for stored in &read {
        let id = stored.pipeline.id;
        assert_eq!(
            stored.pipeline.source.repository,
            format!("https://example.org/{id}.git")
        );
        assert_eq!(stored.jobs.len(), 1);
        assert_eq!(stored.jobs[0].0.agent, Some(format!("machine-{id}")));
    }
    // Left in the middle, nothing of it goes on.
    let mut left = db.read_pipelines().await.unwrap();
    assert_eq!(left.next().await.unwrap().unwrap().len(), 200);
    drop(left);
    assert_eq!(db.pipelines().await.unwrap(), read);
}

/// An older version started on a database a later one brought further says so, rather than
/// name a migration it does not have.
#[tokio::test]
async fn a_database_of_a_later_version_is_refused_in_plain_words() {
    let Some(postgres) = database() else { return };
    Db::connect(&postgres.url).await.unwrap();
    let later = "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
                 VALUES (9999, 'later', TRUE, '', 0)";
    postgres.psql(later).unwrap();
    let said = Db::connect(&postgres.url).await.err().unwrap().to_string();
    assert!(
        said.contains("a later RUNIX wrote this database (its migration 9999"),
        "{said}"
    );
}

/// A cluster is upgraded node by node: the older leader goes on with the database of the new
/// version until it stops. A migration only adds, then, and what it adds to a table is
/// filled in by itself for the rows the older one writes.
#[test]
fn the_migrations_only_add_so_that_an_older_leader_goes_on() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut seen = 0;
    for entry in std::fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        // Those before were made when every node stopped first.
        if name[..4].parse::<u32>().unwrap() < 63 {
            continue;
        }
        seen += 1;
        let text = std::fs::read_to_string(entry.path()).unwrap();
        let code: Vec<&str> = (text.lines())
            .map(|l| l.split("--").next().unwrap_or_default())
            .collect();
        for statement in code.join(" ").to_uppercase().split(';') {
            let words = statement.split_whitespace().collect::<Vec<_>>().join(" ");
            for taken in ["DROP ", "RENAME ", "TRUNCATE ", " TYPE ", "SET NOT NULL"] {
                assert!(!words.contains(taken), "{name}: {words}");
            }
            for column in words.split("ADD COLUMN ").skip(1) {
                assert!(
                    !column.contains("NOT NULL") || column.contains("DEFAULT"),
                    "{name}: {column}"
                );
            }
        }
    }
    assert!(seen >= 18, "{seen}");
}

#[tokio::test]
async fn a_database_lost_by_a_fault_refuses_at_once_and_comes_back() {
    let Some(postgres) = database() else { return };
    let db = Db::connect(&postgres.url).await.unwrap();
    assert!(db.agents().await.is_ok());
    db.lose(u64::MAX);
    let begun = std::time::Instant::now();
    assert!(db.agents().await.is_err());
    // As a network cut, not as a query that hangs for ever.
    assert!(begun.elapsed() < std::time::Duration::from_secs(40));
    db.lose(0);
    assert!(db.agents().await.is_ok());
    // And by itself, once its time is over.
    db.lose(runix_runner::protocol::now_millis() + 300);
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(db.agents().await.is_ok());
}
