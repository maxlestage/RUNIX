//! Notifications through a plugin of the machine of the server: a real server, a real
//! agent, and the plugin run with each notification it asked for.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, Source, Submit, Submitted};

const TOKEN: &str = "notify-plugin-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("runix-notify-plugin-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn serve(app: axum::Router) -> String {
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

/// The lines the plugin wrote, once there are `count` of them.
fn wait(log: &Path, count: usize) -> Vec<String> {
    let started = Instant::now();
    loop {
        let lines: Vec<String> = std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        if lines.len() >= count {
            return lines;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "{lines:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
#[test]
fn a_plugin_of_the_server_gets_the_notifications_it_asked_for() {
    let plugins = temp("plugins");
    let out = temp("out");
    let pager = plugins.join("pager");
    std::fs::create_dir_all(&pager).unwrap();
    std::fs::write(
        pager.join("plugin.yml"),
        "name: pager\nversion: 1.4.0\nrun: sh \"$RUNIX_PLUGIN_DIR/page.sh\"\ninputs:\n  team:\n    required: true\n  out:\n    required: true\n",
    )
    .unwrap();
    // It keeps what it is given: its standard input, and its environment.
    std::fs::write(
        pager.join("page.sh"),
        "cat > \"$RUNIX_INPUT_OUT/$RUNIX_EVENT.json\"\necho \"$RUNIX_EVENT|$RUNIX_TITLE|$RUNIX_BRANCH|$RUNIX_LINK|$RUNIX_INPUT_TEAM|$(basename \"$PWD\")\" >> \"$RUNIX_INPUT_OUT/log\"\n",
    )
    .unwrap();
    // A plugin that fails stops no other channel.
    let broken = plugins.join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(
        broken.join("plugin.yml"),
        "name: broken\nversion: 0.1.0\nrun: echo nobody answers >&2; exit 3\n",
    )
    .unwrap();

    let mut settings = runix_notifications::settings(&format!(
        "channels:\n  - kind: plugin\n    plugin: broken\n    events: [failed, passed]\n  - kind: plugin\n    plugin: pager@1\n    events: [failed, passed]\n    branches: [main]\n    with:\n      team: infra\n      out: {}\n",
        out.display()
    ))
    .unwrap();
    // A plugin the machine does not have, or an input it does not take: refused.
    let folders = [(plugins.clone(), runix_plugin::Origin::Machine)];
    let mut missing =
        runix_notifications::settings("channels:\n  - kind: plugin\n    plugin: pager@2\n")
            .unwrap();
    let e = runix_notifications::resolve(&mut missing, &folders).unwrap_err();
    assert!(
        e.contains("channel 1: no version of the plugin `pager` matches `^2`"),
        "{e}"
    );
    let mut wrong = runix_notifications::settings(
        "channels:\n  - kind: plugin\n    plugin: pager\n    with: { team: infra, out: /tmp, colour: red }\n",
    )
    .unwrap();
    let e = runix_notifications::resolve(&mut wrong, &folders).unwrap_err();
    assert!(e.contains("has no input `colour`"), "{e}");
    runix_notifications::resolve(&mut settings, &folders).unwrap();

    let config = runix_api::Config {
        tokens: vec![TOKEN.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data: temp("data"),
        lab: false,
        limits: runix_api::Limits::default(),
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge {
            token: None,
            public_url: Some("https://ci.example.org".into()),
            builder_id: None,
        },
        oidc: None,
        github: None,
        bucket: None,
        notify: settings,
    };
    let server = serve(runix_api::router(config));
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
    let submit = |branch: &str, run: &str| -> u64 {
        ureq::post(format!("{server}{}", protocol::PIPELINES))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_json(Submit {
                workflow: format!(
                    "pipeline:\n  name: app\n  jobs:\n    test:\n      runner: {os}\n      steps:\n        - run: {run}\n"
                ),
                source: source.clone(),
                branch: Some(branch.into()),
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
    };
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

    let log = out.join("log");
    let failed = submit("main", "exit 2");
    let lines = wait(&log, 1);
    assert_eq!(
        lines[0],
        format!(
            "failed|app #{failed} failed|main|https://ci.example.org/pipelines/{failed}|infra|pager"
        )
    );
    let body: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("failed.json")).unwrap()).unwrap();
    assert_eq!(body["event"], "failed");
    assert_eq!(body["pipeline"], "app");
    assert!(
        body["text"]
            .as_str()
            .unwrap()
            .contains("test: failed at step 1 (exit code 2)"),
        "{body}"
    );

    // Another branch: not for it.
    submit("feature/x", "exit 1");
    let passed = submit("main", "echo ok");
    let lines = wait(&log, 2);
    assert_eq!(
        lines[1],
        format!(
            "passed|app #{passed} passed|main|https://ci.example.org/pipelines/{passed}|infra|pager"
        )
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(wait(&log, 2).len(), 2, "each event once, on main only");

    stop.store(true, Ordering::Relaxed);
    agent.join().unwrap().unwrap();
}
