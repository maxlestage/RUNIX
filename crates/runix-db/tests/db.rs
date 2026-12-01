//! Against a real PostgreSQL, in Docker. Skipped where Docker is not available.

use runix_db::scratch::Postgres;
use runix_db::{AgentRow, Db, JobRow, PipelineRow};
use runix_executor::{Status, Stream};
use runix_runner::protocol::{JobState, Line, Source};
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
        machine: Machine {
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
        profile: profile(),
        capacity: 2,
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
    };
    db.save_job(1, 0, "build", &running).await.unwrap();
    let lines = vec![
        Line {
            stream: Stream::Runix,
            text: "$ cargo build".into(),
        },
        Line {
            stream: Stream::Stderr,
            text: "error[E0308]: mismatched types".into(),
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
                path: "build/report.txt".into(),
                sha256: "ab".repeat(32),
                size: 42,
            }],
        }],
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
        profile: profile(),
        capacity: 1,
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
    }];
    assert!(db.add_lines(42, 0, 0, &orphan).await.is_err());
}
