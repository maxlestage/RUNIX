//! Pipelines cancelled, paused and resumed, with a real agent: a cancelled job is
//! really stopped on its machine.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::{Outcome, Status};
use runix_runner::protocol::{self, JobState, PipelineView, Source, Submit, Submitted};

const TOKEN: &str = "control-test-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-control-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

struct Lab {
    server: String,
    source: Source,
    work: PathBuf,
    stop: Arc<AtomicBool>,
    agent: Option<std::thread::JoinHandle<Result<(), runix_runner::Error>>>,
}

impl Lab {
    fn start(name: &str) -> Lab {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let config = runix_api::Config {
            tokens: vec![TOKEN.to_owned()],
            offline_after: Duration::from_secs(30),
            webhook_secret: None,
            data: temp(&format!("{name}-data")),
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
        let repo = temp(&format!("{name}-repo"));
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
        Lab {
            server,
            source: Source {
                repository: repo.display().to_string(),
                revision: git(&["rev-parse", "HEAD"]),
            },
            work: temp(&format!("{name}-work")),
            stop: Arc::new(AtomicBool::new(false)),
            agent: None,
        }
    }

    fn agent(&mut self) {
        let config = runix_runner::Config {
            projects: Vec::new(),
            server: self.server.clone(),
            token: TOKEN.into(),
            name: "machine-a".into(),
            capacity: 1,
            work: self.work.clone(),
            poll: Duration::from_millis(50),
            keep: false,
            organisations: Vec::new(),
        };
        let profile = runix_runner_agent::detect(&self.work);
        let stop = self.stop.clone();
        self.agent = Some(std::thread::spawn(move || {
            runix_runner::serve(&config, &profile, &stop, &|_| {})
        }));
    }

    fn submit(&self, jobs: &str) -> u64 {
        let mut r = http()
            .post(format!("{}{}", self.server, protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!("jobs:\n{jobs}"),
                source: self.source.clone(),
                branch: None,
                tag: None,
                event: None,
                approve: Vec::new(),
                parameters: Default::default(),
            })
            .unwrap();
        r.body_mut().read_json::<Submitted>().unwrap().pipeline
    }

    fn view(&self, id: u64) -> PipelineView {
        http()
            .get(format!("{}{}", self.server, protocol::pipeline(id)))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap()
    }

    fn post(&self, path: &str) -> (u16, String) {
        let mut r = http()
            .post(format!("{}{path}", self.server))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_empty()
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
    }

    fn wait(&self, what: &str, mut until: impl FnMut() -> bool) -> Duration {
        let started = Instant::now();
        while !until() {
            assert!(started.elapsed() < Duration::from_secs(60), "never: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
        started.elapsed()
    }

    fn log(&self, id: u64, job: usize) -> String {
        http()
            .get(format!(
                "{}{}",
                self.server,
                protocol::log(protocol::Task { pipeline: id, job })
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(agent) = self.agent.take() {
            let _ = agent.join();
        }
    }
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn a_cancelled_pipeline_stops_its_running_job_on_the_machine() {
    let mut lab = Lab::start("cancel");
    lab.agent();
    let os = std::env::consts::OS;
    let pidfile = temp("pid").join("pid");
    let id = lab.submit(&format!(
        "  build:\n    runner: {os}\n    steps:\n      - run: echo $$ > {} && sleep 30\n  test:\n    runner: {os}\n    depends_on: [build]\n    steps:\n      - run: echo never\n",
        pidfile.display()
    ));
    lab.wait("the job runs", || {
        lab.view(id).jobs[0].state == JobState::Running && pidfile.exists()
    });
    let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_owned();
    assert!(alive(&pid));

    let (code, body) = lab.post(&format!("{}/cancel", protocol::pipeline(id)));
    assert_eq!(code, 200, "{body}");
    let v: PipelineView = serde_json::from_str(&body).unwrap();
    assert_eq!(v.outcome, Some(Outcome::Cancelled));
    assert!(matches!(
        &v.jobs[0].state,
        JobState::Done(Status::Cancelled(_))
    ));
    assert!(matches!(
        &v.jobs[1].state,
        JobState::Done(Status::Cancelled(_))
    ));
    // The agent stops it, for real, within a few seconds.
    let took = lab.wait("the process stopped", || !alive(&pid));
    assert!(took < Duration::from_secs(5), "{took:?}");
    lab.wait("the agent reported it", || {
        lab.log(id, 0).contains("the agent stopped it")
    });
    assert!(
        lab.log(id, 0).contains("cancelled: stopped"),
        "{}",
        lab.log(id, 0)
    );
    // Still cancelled, and nothing more to cancel.
    assert!(matches!(
        &lab.view(id).jobs[0].state,
        JobState::Done(Status::Cancelled(_))
    ));
    assert_eq!(
        lab.post(&format!("{}/cancel", protocol::pipeline(id))).0,
        409
    );

    // One job of a pipeline: what depends on it does not run, the rest does.
    let id = lab.submit(&format!(
        "  slow:\n    runner: {os}\n    steps:\n      - run: sleep 30\n  after:\n    runner: {os}\n    depends_on: [slow]\n    steps:\n      - run: echo never\n  other:\n    runner: {os}\n    depends_on: [slow]\n    if: branch == \"nope\"\n    steps:\n      - run: echo never\n"
    ));
    lab.wait("slow runs", || {
        lab.view(id).jobs[0].state == JobState::Running
    });
    let (code, body) = lab.post(&format!("{}/jobs/0/cancel", protocol::pipeline(id)));
    assert_eq!(code, 200, "{body}");
    let v = lab.view(id);
    assert!(matches!(
        &v.jobs[0].state,
        JobState::Done(Status::Cancelled(_))
    ));
    assert!(
        matches!(&v.jobs[1].state, JobState::Done(Status::Skipped(_))),
        "{v:?}"
    );
    assert_eq!(v.outcome, Some(Outcome::Cancelled));

    // The machine is free again: the next pipeline runs.
    let id = lab.submit(&format!(
        "  quick:\n    runner: {os}\n    steps:\n      - run: echo done\n"
    ));
    lab.wait("the next pipeline passes", || {
        lab.view(id).outcome == Some(Outcome::Passed)
    });
}

#[test]
fn a_paused_pipeline_hands_out_nothing_until_resumed() {
    let mut lab = Lab::start("pause");
    let os = std::env::consts::OS;
    let id = lab.submit(&format!(
        "  a:\n    runner: {os}\n    steps:\n      - run: echo a\n  b:\n    runner: {os}\n    depends_on: [a]\n    steps:\n      - run: echo b\n"
    ));
    let (code, body) = lab.post(&format!("{}/pause", protocol::pipeline(id)));
    assert_eq!(code, 200, "{body}");
    lab.agent();
    std::thread::sleep(Duration::from_millis(1500));
    let v = lab.view(id);
    assert_eq!(v.jobs[0].state, JobState::Queued, "{v:?}");
    assert_eq!(v.jobs[0].waiting.as_deref(), Some("the pipeline is paused"));
    let (code, _) = lab.post(&format!("{}/resume", protocol::pipeline(id)));
    assert_eq!(code, 200);
    lab.wait("it passes once resumed", || {
        lab.view(id).outcome == Some(Outcome::Passed)
    });
    // A done pipeline is not paused any more.
    assert_eq!(
        lab.post(&format!("{}/pause", protocol::pipeline(id))).0,
        409
    );
    assert_eq!(
        lab.post(&format!("{}/pause", protocol::pipeline(99))).0,
        404
    );
}

#[test]
fn a_manual_job_approved_afterwards_runs_and_so_does_what_waited_for_it() {
    let mut lab = Lab::start("approve");
    let os = std::env::consts::OS;
    // build → deploy (manual) → smoke → report; lint stands apart.
    let id = lab.submit(&format!(
        "  build:\n    runner: {os}\n    steps:\n      - run: echo build\n  deploy:\n    runner: {os}\n    manual: true\n    depends_on: [build]\n    steps:\n      - run: echo deployed\n  smoke:\n    runner: {os}\n    depends_on: [deploy]\n    steps:\n      - run: echo smoke\n  report:\n    runner: {os}\n    depends_on: [smoke]\n    steps:\n      - run: echo report\n  lint:\n    runner: {os}\n    if: branch == 'never'\n    steps:\n      - run: echo lint\n"
    ));
    lab.agent();
    lab.wait("the pipeline waits for its approval", || {
        lab.view(id).outcome == Some(Outcome::Waiting)
    });
    let v = lab.view(id);
    assert_eq!(v.jobs[1].state, JobState::Done(Status::WaitingApproval));
    assert_eq!(
        v.jobs[2].state,
        JobState::Done(Status::Skipped("deploy waits for an approval".into()))
    );
    assert_eq!(
        v.jobs[3].state,
        JobState::Done(Status::Skipped("smoke did not run".into()))
    );

    // Only a job that waits for an approval is approved.
    let (code, body) = lab.post(&format!("{}/jobs/0/approve", protocol::pipeline(id)));
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("job build does not wait for an approval"),
        "{body}"
    );
    assert_eq!(
        lab.post(&format!("{}/jobs/9/approve", protocol::pipeline(id)))
            .0,
        404
    );
    assert_eq!(
        lab.post(&format!("{}/jobs/1/approve", protocol::pipeline(99)))
            .0,
        404
    );

    // Approved: it is queued, with what was left out because it waited; not the job its
    // own condition skips.
    let (code, body) = lab.post(&format!("{}/jobs/1/approve", protocol::pipeline(id)));
    assert_eq!(code, 200, "{body}");
    let v: PipelineView = serde_json::from_str(&body).unwrap();
    assert_eq!(v.outcome, None, "{v:?}");
    assert!(matches!(
        v.jobs[4].state,
        JobState::Done(Status::Skipped(_))
    ));
    lab.wait("it passes once approved", || {
        lab.view(id).outcome == Some(Outcome::Passed)
    });
    let v = lab.view(id);
    for job in 0..4 {
        assert_eq!(v.jobs[job].state, JobState::Done(Status::Passed), "{v:?}");
        assert!(v.jobs[job].ended_at.is_some(), "{v:?}");
    }
    assert!(lab.log(id, 1).contains("approved: queued"));
    assert!(lab.log(id, 1).contains("deployed"));
    assert!(
        lab.log(id, 3)
            .contains("queued again: what it waited for was approved")
    );
    // Approved once: not again.
    assert_eq!(
        lab.post(&format!("{}/jobs/1/approve", protocol::pipeline(id)))
            .0,
        409
    );

    // The audit trail says who approved what.
    let mut r = http()
        .get(format!(
            "{}{}?action=job.approve",
            lab.server,
            protocol::AUDIT
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let trail: Vec<protocol::AuditEntry> = r.body_mut().read_json().unwrap();
    let ok: Vec<_> = trail.iter().filter(|e| e.status == 200).collect();
    assert_eq!(ok.len(), 1, "{trail:?}");
    assert_eq!(
        ok[0].object.as_deref(),
        Some(format!("job 1 of pipeline {id}").as_str())
    );
}

#[test]
fn a_job_that_failed_runs_again_by_hand_and_so_does_what_it_held_back() {
    let mut lab = Lab::start("retry");
    let os = std::env::consts::OS;
    // flaky fails the first time (its mark not yet there), passes the second.
    let mark = lab.work.join("flaky-ran-once");
    let id = lab.submit(&format!(
        "  flaky:\n    runner: {os}\n    steps:\n      - run: test -f '{0}' || {{ touch '{0}'; echo first try; exit 4; }}\n  after:\n    runner: {os}\n    depends_on: [flaky]\n    steps:\n      - run: echo after\n",
        mark.display()
    ));
    lab.agent();
    lab.wait("the pipeline fails", || {
        lab.view(id).outcome == Some(Outcome::Failed)
    });
    let v = lab.view(id);
    assert_eq!(
        v.jobs[0].state,
        JobState::Done(Status::Failed {
            step: 1,
            code: Some(4)
        })
    );
    assert_eq!(
        v.jobs[1].state,
        JobState::Done(Status::Skipped("flaky did not pass".into()))
    );
    // A job that did not end badly is not run again.
    let (code, body) = lab.post(&format!("{}/jobs/1/retry", protocol::pipeline(id)));
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("job after is skipped: only a job that ended without passing runs again"),
        "{body}"
    );
    assert_eq!(
        lab.post(&format!("{}/jobs/7/retry", protocol::pipeline(id)))
            .0,
        404
    );

    // One that is not there, by its id or its place, however far: said, whatever is asked.
    for job in ["missing", "18446744073709551615"] {
        for what in [
            "retry",
            "cancel",
            "approve",
            "debug",
            "input",
            "explain",
            "log",
            "history",
            "diagnosis",
            "artifacts/a/b",
        ] {
            let path = format!("{}{}/jobs/{job}/{what}", lab.server, protocol::pipeline(id));
            let bearer = format!("Bearer {TOKEN}");
            let answer = if matches!(what, "log" | "history" | "diagnosis" | "artifacts/a/b") {
                http().get(path).header("Authorization", bearer).call()
            } else {
                let typed = serde_json::json!({ "lines": [], "end": false });
                (http().post(path).header("Authorization", bearer)).send_json(typed)
            };
            // No shell is open in this pipeline, whichever the job.
            let refused = if what == "input" { 409 } else { 404 };
            assert_eq!(answer.unwrap().status().as_u16(), refused, "{job} {what}");
        }
    }

    // Run again, by its id in the workflow: a second attempt, then what it held back.
    let (code, body) = lab.post(&format!("{}/jobs/flaky/retry", protocol::pipeline(id)));
    assert_eq!(code, 200, "{body}");
    let v: PipelineView = serde_json::from_str(&body).unwrap();
    assert_eq!(v.outcome, None);
    assert_eq!(v.jobs[1].state, JobState::Queued);
    lab.wait("it passes the second time", || {
        lab.view(id).outcome == Some(Outcome::Passed)
    });
    let v = lab.view(id);
    assert_eq!(v.jobs[0].attempts, 2, "{v:?}");
    assert_eq!(v.jobs[1].state, JobState::Done(Status::Passed));
    // Timed again: its second attempt has its start and its end, so has what it held.
    for job in &v.jobs {
        let (Some(start), Some(end)) = (job.started_at, job.ended_at) else {
            panic!("not timed: {job:?}");
        };
        assert!(end >= start, "{job:?}");
    }
    let log = lab.log(id, 0);
    assert!(log.contains("first try"), "{log}");
    assert!(log.contains("run again by hand: attempt 2 queued"), "{log}");
    assert!(
        lab.log(id, 1)
            .contains("queued again: what it waited for runs again")
    );
    // Passed: not run again.
    assert_eq!(
        lab.post(&format!("{}/jobs/0/retry", protocol::pipeline(id)))
            .0,
        409
    );
    // The audit trail keeps it.
    let mut r = http()
        .get(format!(
            "{}{}?action=job.retry",
            lab.server,
            protocol::AUDIT
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap();
    let trail: Vec<protocol::AuditEntry> = r.body_mut().read_json().unwrap();
    assert_eq!(
        trail
            .iter()
            .filter(|e| e.status == 200)
            .map(|e| e.object.clone().unwrap_or_default())
            .collect::<Vec<_>>(),
        [format!("job flaky of pipeline {id}")]
    );
}

#[test]
fn what_a_job_consumed_on_its_machine_reaches_the_server() {
    let mut lab = Lab::start("usage");
    let os = std::env::consts::OS;
    let id = lab.submit(&format!(
        "  write:\n    runner: {os}\n    steps:\n      - run: head -c 3000000 /dev/zero > big.bin\n"
    ));
    lab.agent();
    lab.wait("it passes", || {
        lab.view(id).outcome == Some(Outcome::Passed)
    });
    let usage = lab.view(id).jobs[0].usage.expect("measured on the agent");
    assert_eq!(usage.disk, Some(3_000_000), "{usage:?}");
    assert!(usage.memory > 0, "{usage:?}");
}

#[test]
fn the_lines_of_a_job_are_dated_by_the_machine_that_runs_it() {
    let mut lab = Lab::start("dated");
    let os = std::env::consts::OS;
    let id = lab.submit(&format!(
        "  dated:\n    runner: {os}\n    steps:\n      - run: echo one && sleep 0.3 && echo two\n"
    ));
    lab.agent();
    lab.wait("it passes", || {
        lab.view(id).outcome == Some(Outcome::Passed)
    });
    let dated = http()
        .get(format!(
            "{}{}?timestamps=true",
            lab.server,
            protocol::log(protocol::Task {
                pipeline: id,
                job: 0
            })
        ))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    // Every line is dated, in order, within the run; two after one, by its sleep.
    let times: Vec<(&str, &str)> = dated.lines().map(|l| (&l[..24], &l[24..])).collect();
    assert!(times.iter().all(|(t, _)| t.ends_with('Z')), "{dated}");
    assert!(times.windows(2).all(|w| w[0].0 <= w[1].0), "{dated}");
    let one = times
        .iter()
        .find(|(_, l)| l.ends_with("out | one"))
        .unwrap()
        .0;
    let two = times
        .iter()
        .find(|(_, l)| l.ends_with("out | two"))
        .unwrap()
        .0;
    let millis = |t: &str| {
        // HH:MM:SS.mmm of the same day.
        let clock = &t[11..23];
        let (h, rest) = clock.split_at(2);
        let m = &rest[1..3];
        let s = &rest[4..6];
        let ms = &rest[7..10];
        ((h.parse::<u64>().unwrap() * 60 + m.parse::<u64>().unwrap()) * 60
            + s.parse::<u64>().unwrap())
            * 1000
            + ms.parse::<u64>().unwrap()
    };
    let gap = millis(two).saturating_sub(millis(one));
    // Dated once read, a little after they were written on a busy machine.
    assert!((100..5000).contains(&gap), "{gap} ms\n{dated}");
}

/// `when:` of a job: what cleans up runs once the others ended, however they did, and again
/// with them; not both at once.
#[test]
fn what_runs_after_a_failure_runs_again_with_the_job_that_failed() {
    let mut lab = Lab::start("after");
    lab.agent();
    let os = std::env::consts::OS;
    let (fixed, hold) = (lab.work.join("fixed"), lab.work.join("hold"));
    std::fs::create_dir_all(&lab.work).unwrap();
    std::fs::write(&hold, "").unwrap();
    let id = lab.submit(&format!(
        r#"  build:
    runner: {os}
    steps: [run: test -e {fixed}]
  test:
    runner: {os}
    depends_on: build
    steps: [run: echo tested]
  clean:
    runner: {os}
    depends_on: test
    when: always
    steps: [run: 'echo "cleaned after $RUNIX_BEFORE_STATUS"; while test -e {hold}; do sleep 0.1; done']
  explain:
    runner: {os}
    depends_on: clean
    when: failure
    steps: [run: echo explained]
"#,
        fixed = fixed.display(),
        hold = hold.display(),
    ));
    lab.wait("it cleans up", || {
        lab.view(id).jobs[2].state == JobState::Running
    });
    assert_eq!(lab.view(id).outcome, None);
    let retry = format!("{}/jobs/0/retry", protocol::pipeline(id));
    let (code, body) = lab.post(&retry);
    assert_eq!(code, 409, "{body}");
    assert!(
        body.contains("job clean runs because of how build ended"),
        "{body}"
    );
    std::fs::remove_file(&hold).unwrap();
    lab.wait("the pipeline fails", || {
        lab.view(id).outcome == Some(Outcome::Failed)
    });
    assert!(lab.log(id, 2).contains("cleaned after failure"));
    let v = lab.view(id);
    assert_eq!(v.jobs[3].state, JobState::Done(Status::Passed));

    std::fs::write(&fixed, "").unwrap();
    let (code, body) = lab.post(&retry);
    assert_eq!(code, 200, "{body}");
    lab.wait("the pipeline passes", || {
        lab.view(id).outcome == Some(Outcome::Passed)
    });
    let v = lab.view(id);
    let left = Status::Skipped("no job before it failed".into());
    assert_eq!(v.jobs[3].state, JobState::Done(left));
    let log = lab.log(id, 2);
    assert!(log.contains("cleaned after success"), "{log}");
}
