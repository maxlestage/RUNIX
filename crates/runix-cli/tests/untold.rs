//! The end of a pipeline reaches the forge and the channels whatever happens: the binary,
//! on PostgreSQL, killed (SIGKILL) while they are down, tells them once it runs again, and
//! once only. A weekly digest keeps its day.

#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};

const TOKEN: &str = "untold-test-token-0123456789";
const HOOK: &str = "untold-webhook-secret-01";

/// Killed when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Removed when dropped, whether the test passed or not.
struct Folder(std::path::PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the forge holds.
#[derive(Clone, Default)]
struct Forge {
    down: Arc<AtomicBool>,
    /// The requests it answered with a 503.
    refused: Arc<AtomicUsize>,
    statuses: Arc<Mutex<Vec<Value>>>,
    /// The comments written, one after the other: a comment changed is there again.
    comments: Arc<Mutex<Vec<String>>>,
    /// What the channel got: its `webhook-id` and its title.
    told: Arc<Mutex<Vec<(String, String)>>>,
    /// The ids of what the channel was sent while it was down.
    missed: Arc<Mutex<Vec<String>>>,
}

fn id(headers: &axum::http::HeaderMap) -> Option<String> {
    Some(headers.get("webhook-id")?.to_str().ok()?.to_owned())
}

async fn may_be_down(State(forge): State<Forge>, request: Request, next: Next) -> Response {
    if forge.down.load(Ordering::SeqCst) {
        match id(request.headers()) {
            Some(id) => forge.missed.lock().unwrap().push(id),
            None => _ = forge.refused.fetch_add(1, Ordering::SeqCst),
        }
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    next.run(request).await
}

fn forge() -> (String, Forge) {
    let forge = Forge::default();
    let keep = |comments: &Mutex<Vec<String>>, body: &Value| {
        let text = body["body"].as_str().unwrap().to_owned();
        comments.lock().unwrap().push(text);
        (StatusCode::CREATED, Json(json!({ "id": 100 })))
    };
    let app = axum::Router::new()
        .route(
            "/repos/acme/app/statuses/{sha}",
            post(
                |State(f): State<Forge>, Json(body): Json<Value>| async move {
                    f.statuses.lock().unwrap().push(body);
                    StatusCode::CREATED
                },
            ),
        )
        .route(
            "/repos/acme/app/issues/1/comments",
            get(|State(f): State<Forge>| async move {
                // The last text of each, told by its first line.
                let mut list: Vec<String> = Vec::new();
                for body in f.comments.lock().unwrap().iter() {
                    match list
                        .iter_mut()
                        .find(|b| b.lines().next() == body.lines().next())
                    {
                        Some(before) => before.clone_from(body),
                        None => list.push(body.clone()),
                    }
                }
                let list = list.iter().enumerate();
                Json::<Vec<Value>>(
                    list.map(|(n, body)| json!({ "id": 100 + n, "body": body }))
                        .collect(),
                )
            })
            .post(
                move |State(f): State<Forge>, Json(body): Json<Value>| async move {
                    keep(&f.comments, &body)
                },
            ),
        )
        .route(
            "/repos/acme/app/issues/comments/{id}",
            axum::routing::patch(
                move |State(f): State<Forge>, Json(body): Json<Value>| async move {
                    keep(&f.comments, &body)
                },
            ),
        )
        .route(
            "/channel",
            post(
                |State(f): State<Forge>,
                 headers: axum::http::HeaderMap,
                 Json(body): Json<Value>| async move {
                    let title = body["title"].as_str().unwrap().to_owned();
                    f.told.lock().unwrap().push((id(&headers).unwrap(), title));
                },
            ),
        )
        .layer(from_fn_with_state(forge.clone(), may_be_down))
        .with_state(forge.clone());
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
    (address, forge)
}

/// The server on `listen`, on the database, answering.
fn serve(listen: &str, database: &str, dir: &Path) -> Child {
    let server = Child(
        Command::new(env!("CARGO_BIN_EXE_runix"))
            .args(["server", "--listen", listen, "--data"])
            .arg(dir.join("data"))
            .arg("--notify")
            .arg(dir.join("notify.yml"))
            .env("RUNIX_TOKEN", TOKEN)
            .env("RUNIX_DATABASE_URL", database)
            .env("RUNIX_WEBHOOK_SECRET", HOOK)
            .env("RUNIX_FORGE_TOKEN", "the-token-of-the-forge")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    until("the server never answered", || {
        ureq::get(format!("http://{listen}/health"))
            .call()
            .is_ok()
            .then_some(())
    });
    server
}

/// Waits until `what` gives something.
fn until<T>(why: &str, mut what: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(Instant::now() < deadline, "{why}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=RUNIX", "-c", "user.email=runix@localhost"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A forge with a pull request that adds a file to `main`, and a database.
struct World {
    // Stopped, then removed.
    postgres: runix_db::scratch::Postgres,
    folder: Folder,
    forge: Forge,
    address: String,
    listen: String,
    server: String,
    app: std::path::PathBuf,
    sha: String,
}

fn world(name: &str, command: &str) -> Option<World> {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return None;
        }
    };
    let dir = std::env::temp_dir().join(format!("runix-untold-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let folder = Folder(dir);
    let dir = &folder.0;

    let app = dir.join("app");
    std::fs::create_dir_all(app.join(".runix")).unwrap();
    let os = std::env::consts::OS;
    std::fs::write(
        app.join(".runix/pipeline.yml"),
        format!(
            "pipeline:\n  name: app\n  trigger:\n    pull_request: true\n  jobs:\n    build:\n      runner: {os}\n      steps:\n        - run: {command}\n"
        ),
    )
    .unwrap();
    git(&app, &["init", "--quiet", "--initial-branch=main"]);
    git(&app, &["add", "."]);
    git(&app, &["commit", "--quiet", "-m", "main"]);
    git(&app, &["checkout", "--quiet", "-b", "feature"]);
    std::fs::write(app.join("new.txt"), "one\ntwo\n").unwrap();
    git(&app, &["add", "."]);
    git(&app, &["commit", "--quiet", "-m", "new"]);
    let sha = git(&app, &["rev-parse", "HEAD"]);

    let (address, forge) = forge();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    let server = format!("http://{listen}");
    Some(World {
        postgres,
        folder,
        forge,
        address,
        listen,
        server,
        app,
        sha,
    })
}

impl World {
    fn dir(&self) -> &Path {
        &self.folder.0
    }

    fn serve(&self) -> Child {
        serve(&self.listen, &self.postgres.url, self.dir())
    }

    /// The forge says the pull request was opened.
    fn opened(&self) {
        let (address, app, sha, server) = (&self.address, &self.app, &self.sha, &self.server);
        let repository = json!({
            "clone_url": app.display().to_string(),
            "full_name": "acme/app",
            "statuses_url": format!("{address}/repos/acme/app/statuses/{{sha}}"),
        });
        let body = serde_json::to_vec(&json!({
            "action": "opened",
            "number": 1,
            "pull_request": {
                "number": 1,
                "comments_url": format!("{address}/repos/acme/app/issues/1/comments"),
                "head": { "ref": "feature", "sha": sha, "repo": repository },
                "base": { "ref": "main", "sha": "0", "repo": repository },
            },
            "repository": repository,
        }))
        .unwrap();
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(HOOK.as_bytes()).unwrap();
        mac.update(&body);
        let signature: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let answer = ureq::post(format!("{server}/api/v1/hooks/git"))
            .header("X-GitHub-Event", "pull_request")
            .header("X-Hub-Signature-256", format!("sha256={signature}"))
            .header("Content-Type", "application/json")
            .send(&body[..])
            .unwrap();
        assert_eq!(answer.status(), 201);
    }

    fn agent(&self) -> Child {
        Child(
            Command::new(env!("CARGO_BIN_EXE_runix"))
                .args(["agent", "run", "--server", &self.server, "--work"])
                .arg(self.dir().join("work"))
                .env("RUNIX_TOKEN", TOKEN)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    /// The states the commit was told.
    fn states(&self) -> Vec<String> {
        let statuses = self.forge.statuses.lock().unwrap();
        let state = |s: &Value| s["state"].as_str().unwrap().to_owned();
        statuses.iter().map(state).collect()
    }
}

#[test]
fn who_is_down_when_the_server_is_killed_is_told_later_and_once() {
    let Some(world) = world("end", "echo built") else {
        return;
    };
    let (forge, postgres, server) = (&world.forge, &world.postgres, &world.server);
    let (dir, address) = (world.dir(), &world.address);
    let states = || world.states();
    std::fs::write(
        dir.join("notify.yml"),
        format!(
            "stuck_after: 2s\nchannels:\n  - kind: webhook\n    url: {address}/channel\n    events: [passed]\n  - kind: webhook\n    url: {address}/channel\n    digest: weekly\n"
        ),
    )
    .unwrap();
    let first = world.serve();
    world.opened();
    until("the forge was never told of it", || {
        (states() == ["pending"]).then_some(())
    });

    // The forge goes down, then the pipeline ends.
    forge.down.store(true, Ordering::SeqCst);
    let _agent = world.agent();
    // Its status, its comment and its notification, each on its own way.
    until("the pipeline never ended", || {
        let missed = !forge.missed.lock().unwrap().is_empty();
        (missed && forge.refused.load(Ordering::SeqCst) >= 3).then_some(())
    });
    drop(first);
    forge.down.store(false, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(states(), ["pending"]);
    assert!(forge.comments.lock().unwrap().is_empty());
    assert!(forge.told.lock().unwrap().is_empty());

    // Started again, it tells all, the comment as it would have been, the notification as
    // the one already tried.
    let second = world.serve();
    until("the forge was not told of the end", || {
        let told = !forge.told.lock().unwrap().is_empty();
        (told && states().len() == 2 && !forge.comments.lock().unwrap().is_empty()).then_some(())
    });
    let missed = forge.missed.lock().unwrap()[0].clone();
    let passed = (missed, "app #1 passed".to_owned());
    assert_eq!(*forge.told.lock().unwrap(), std::slice::from_ref(&passed));
    assert_eq!(states(), ["pending", "success"]);
    let comment = forge.comments.lock().unwrap()[0].clone();
    for said in [
        "RUNIX",
        "passed",
        "**Changes** against `main`: 1 commit, 1 file, +2 −0",
    ] {
        assert!(comment.contains(said), "{said}: {comment}");
    }

    // And never again. A week later, whatever starts in between, the digest goes.
    std::thread::sleep(Duration::from_secs(2));
    drop(second);
    postgres
        .psql(
            "UPDATE server_state SET value = (SELECT jsonb_object_agg(key, value::bigint - 8 * 86400000::bigint) FROM jsonb_each_text(value)) WHERE name = 'digests'",
        )
        .unwrap();
    let _third = world.serve();
    until("the digest never went", || {
        (forge.told.lock().unwrap().len() > 1).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    let told = forge.told.lock().unwrap().clone();
    assert_eq!(told.len(), 2, "{told:?}");
    assert_eq!(told[0], passed);
    assert_eq!(told[1].1, "RUNIX weekly digest");
    // The page of the last events still has it.
    let noticed: Value = ureq::get(format!("{server}/api/v1/notifications"))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    assert!(noticed.to_string().contains("app #1 passed"), "{noticed}");
    assert_eq!(states(), ["pending", "success"]);
    assert_eq!(forge.comments.lock().unwrap().len(), 1);
}

#[test]
fn a_preview_made_while_the_forge_is_down_is_told_by_the_server_started_again() {
    let Some(world) = world("preview", "echo built") else {
        return;
    };
    let forge = &world.forge;
    std::fs::write(world.dir().join("notify.yml"), "channels: []\n").unwrap();
    let first = world.serve();
    let deployed = world.dir().join("deployed");
    ureq::put(format!("{}/api/v1/environments/preview", world.server))
        .header("Authorization", format!("Bearer {TOKEN}"))
        .send_json(json!({
            "name": "preview", "strategy": "rolling", "instances": 1,
            "runner": std::env::consts::OS,
            "deploy": format!("cat new.txt > '{}'", deployed.display()),
            "preview": { "url": "https://pr-{number}.example.org", "destroy": "true" },
        }))
        .unwrap();
    world.opened();
    until("the forge was never told of it", || {
        (world.states() == ["pending"]).then_some(())
    });

    // The pipeline ends, then its preview, while the forge is down.
    forge.down.store(true, Ordering::SeqCst);
    let _agent = world.agent();
    until("the preview was never deployed", || {
        let previews: Value = ureq::get(format!("{}/api/v1/previews", world.server))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .unwrap()
            .body_mut()
            .read_json()
            .unwrap();
        (previews[0]["state"] == "succeeded").then_some(())
    });
    assert_eq!(std::fs::read_to_string(&deployed).unwrap(), "one\ntwo\n");
    drop(first);
    forge.down.store(false, Ordering::SeqCst);
    assert!(forge.comments.lock().unwrap().is_empty());

    // Started again, it tells both, each once.
    let second = world.serve();
    until("the pull request was not told", || {
        (forge.comments.lock().unwrap().len() == 2).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    drop(second);
    let _third = world.serve();
    std::thread::sleep(Duration::from_secs(2));
    let comments = forge.comments.lock().unwrap().clone();
    assert_eq!(comments.len(), 2, "{comments:?}");
    let said = format!(
        "**Deployed**: https://pr-1.example.org at `{}`",
        &world.sha[..12]
    );
    let ours: Vec<&String> = comments.iter().filter(|c| c.contains(&said)).collect();
    assert_eq!(ours.len(), 1, "{comments:?}");
    assert!(ours[0].starts_with("<!-- runix:preview:preview -->"));
}

/// The channel is told as soon as the pipeline ends; the server is killed before its
/// database has that end, which its agent tells again to the next one.
#[test]
fn what_was_told_before_the_end_was_kept_is_not_told_again() {
    let Some(world) = world("between", "echo built") else {
        return;
    };
    let (forge, postgres) = (&world.forge, &world.postgres);
    std::fs::write(
        world.dir().join("notify.yml"),
        format!(
            "channels:\n  - kind: webhook\n    url: {}/channel\n    events: [passed, failed]\n",
            world.address
        ),
    )
    .unwrap();
    let first = world.serve();
    world.opened();
    // The database takes for ever to write a job that passed.
    postgres
        .psql(
            "CREATE FUNCTION hang() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep(600); RETURN NEW; END $$; CREATE TRIGGER hang BEFORE UPDATE ON jobs FOR EACH ROW WHEN (NEW.state::text ILIKE '%passed%') EXECUTE FUNCTION hang()",
        )
        .unwrap();
    let _agent = world.agent();
    let told = || {
        let told = forge.told.lock().unwrap();
        told.iter().map(|(_, t)| t.clone()).collect::<Vec<_>>()
    };
    until("the channel was never told", || {
        (!told().is_empty()).then_some(())
    });
    drop(first);
    postgres
        .psql(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND backend_type = 'client backend'; DROP TRIGGER hang ON jobs",
        )
        .unwrap();
    let passed = || {
        let states = postgres.psql("SELECT state::text FROM jobs").unwrap();
        states.to_lowercase().contains("passed")
    };
    assert!(!passed(), "the end was kept");

    let _second = world.serve();
    until("the end was never kept", || passed().then_some(()));
    std::thread::sleep(Duration::from_secs(2));
    let ids: std::collections::HashSet<String> = (forge.told.lock().unwrap().iter())
        .map(|(id, _)| id.clone())
        .collect();
    // The same one may come twice, with the same number: it was taken just before.
    assert_eq!(ids.len(), 1, "{:?}", forge.told.lock().unwrap());
}

/// The server is killed while its database writes that the channel is to be told: the
/// channel was told nothing yet, and is told once by the next server.
#[test]
fn nothing_is_told_before_it_is_kept_that_it_is() {
    let Some(world) = world("kept", "echo built") else {
        return;
    };
    let (forge, postgres) = (&world.forge, &world.postgres);
    std::fs::write(
        world.dir().join("notify.yml"),
        format!(
            "channels:\n  - kind: webhook\n    url: {}/channel\n    events: [passed, failed]\n",
            world.address
        ),
    )
    .unwrap();
    let first = world.serve();
    world.opened();
    // The database takes for ever to write what is on its way.
    postgres
        .psql(
            "CREATE FUNCTION hang() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep(600); RETURN NEW; END $$; CREATE TRIGGER hang BEFORE INSERT OR UPDATE ON server_state FOR EACH ROW WHEN (NEW.name = 'notifications') EXECUTE FUNCTION hang()",
        )
        .unwrap();
    let _agent = world.agent();
    let told = || forge.told.lock().unwrap().clone();
    until("nothing was to be told", || {
        let hangs =
            postgres.psql("SELECT count(*) FROM pg_stat_activity WHERE wait_event = 'PgSleep'");
        hangs.unwrap().contains('1').then_some(())
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(told().is_empty(), "{:?}", told());
    drop(first);
    postgres
        .psql(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND backend_type = 'client backend'; DROP TRIGGER hang ON server_state",
        )
        .unwrap();

    let _second = world.serve();
    until("the channel was never told", || {
        (!told().is_empty()).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(told().len(), 1, "{:?}", told());
}

/// A job that failed, run again by hand and that fails again: its pipeline ends twice, and
/// the channel is told of both, though the server started again in between.
#[test]
fn a_pipeline_run_again_by_hand_tells_how_it_ends_then() {
    let Some(world) = world("again", "exit 1") else {
        return;
    };
    std::fs::write(
        world.dir().join("notify.yml"),
        format!(
            "channels:\n  - kind: webhook\n    url: {}/channel\n    events: [passed, failed]\n",
            world.address
        ),
    )
    .unwrap();
    let ids = || {
        let told = world.forge.told.lock().unwrap();
        let ids: std::collections::BTreeSet<String> =
            told.iter().map(|(id, _)| id.clone()).collect();
        ids.len()
    };
    let run_again = || {
        ureq::post(format!("{}/api/v1/pipelines/1/jobs/0/retry", world.server))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .send_empty()
            .is_ok()
            .then_some(())
    };
    let first = world.serve();
    world.opened();
    let _agent = world.agent();
    until("the end was never told", || (ids() == 1).then_some(()));
    until("the job never ran again", run_again);
    until("the second end was never told", || {
        (ids() == 2).then_some(())
    });
    drop(first);

    let _second = world.serve();
    until("the job never ran a third time", run_again);
    until("the third end was never told", || {
        (ids() == 3).then_some(())
    });
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(ids(), 3, "{:?}", world.forge.told.lock().unwrap());
}
