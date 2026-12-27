//! What would make the pipelines faster, and how long one still has to go, with the
//! binary: a real server, a real agent, and jobs that really take longer after a commit.
#![cfg(unix)]

mod place;

use std::process::Stdio;
use std::time::{Duration, Instant};

use place::{Place, Running, git};
use serde_json::{Value, json};

const QUICK: &str = "name: site\njobs:\n  web:\n    runner: linux\n    steps: [{ run: 'true' }]\n  after:\n    runner: linux\n    needs: [web]\n    steps: [{ run: 'true' }]\n";

#[test]
fn a_job_slower_since_a_commit_is_said_and_how_long_a_pipeline_has_to_go() {
    // The dependencies take five seconds to come, as a package manager would.
    let slow = QUICK.replacen("'true'", "'npm() { sleep 5.5; }; npm ci'", 1);
    let place = Place::new("advise", &[(".runix/pipeline.yml", QUICK)], &[]);
    // Room for the slow ones to run together.
    let _more = Running(
        place::runix(&place.dir)
            .args(["agent", "run", "--server", &place.address, "--name", "wide"])
            .args(["--work", "work-wide", "--capacity", "6"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let first = git(&place.app(), &["rev-parse", "HEAD"]);
    let cli = |args: &[&str]| {
        let out = place.cli(&[args, &["--server", &place.address]].concat());
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(cli(&["advise"]).contains("nothing to say"));

    let main = json!({ "branch": "main" });
    for _ in 0..5 {
        let id = place.submit(QUICK, &first, main.clone());
        assert_eq!(place.ended(id)["outcome"], "Passed");
    }
    std::fs::write(place.app().join("page.html"), "<p>more</p>\n").unwrap();
    git(&place.app(), &["add", "."]);
    git(&place.app(), &["commit", "--quiet", "-m", "more"]);
    let second = git(&place.app(), &["rev-parse", "HEAD"]);
    let slower: Vec<u64> = (0..6)
        .map(|_| place.submit(&slow, &second, main.clone()))
        .collect();
    for id in &slower {
        assert_eq!(place.ended(*id)["outcome"], "Passed");
    }

    // The job, the commit and the pipeline it began with; and the tool to cache.
    let said: Vec<Value> = serde_json::from_str(&cli(&["advise", "--json"])).unwrap();
    assert_eq!(said.len(), 2, "{said:#?}");
    let of = |about: &str| said.iter().find(|a| a["about"] == about).unwrap();
    let slower_one = of("slower");
    assert_eq!(slower_one["of"], "web");
    assert_eq!(slower_one["workflow"], "site");
    assert_eq!(slower_one["pipeline"], slower[0]);
    let seen = slower_one["seen"].as_str().unwrap();
    assert!(
        seen.contains(&second[..12]) && seen.contains("(5 runs before, 6 since)"),
        "{seen}"
    );
    // Five seconds and a half, and more on a busy machine: what it measured is said.
    let saves = slower_one["saves_ms"].as_u64().unwrap();
    assert!(saves >= 5_000, "{saves}");
    assert_eq!(
        of("cache")["then"],
        "`cache: npm` keeps them from one run to the next"
    );
    let text = cli(&["advise", "--branch", "main"]);
    assert!(
        text.contains(&format!("▲ web slower · saves {}s", saves / 1000))
            && text.contains("→ web cache"),
        "{text}"
    );
    assert!(cli(&["advise", "--branch", "other"]).contains("nothing to say"));
    assert!(cli(&["advise", "--project", "acme/app"]).contains("nothing to say"));

    // A token limited to other projects is told nothing of this one.
    let (code, made) = place.post(
        "/api/v1/tokens",
        &json!({ "name": "elsewhere", "role": "developer", "projects": ["acme/*"] }),
    );
    assert_eq!(code, 201, "{made}");
    let mut answer = place::http()
        .get(format!("{}/api/v1/advice", place.address))
        .header(
            "Authorization",
            format!("Bearer {}", made["token"].as_str().unwrap()),
        )
        .call()
        .unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.body_mut().read_to_string().unwrap(), "[]");

    // Another: about as long as the last ones, less what it ran.
    let id = place.submit(&slow, &second, main);
    let until = Instant::now() + Duration::from_secs(30);
    let running = |view: &Value| view["jobs"][0]["state"]["state"] == "running";
    while !running(&place.pipeline(id)) {
        assert!(Instant::now() < until, "{:#}", place.pipeline(id));
        std::thread::sleep(Duration::from_millis(50));
    }
    let left = |view: Value| view["left_ms"].as_u64().unwrap_or(0);
    let before = left(place.pipeline(id));
    assert!((3_000..=saves + 2_000).contains(&before), "{before}");
    assert!(cli(&["pipeline", "list"]).contains("running, about "));
    std::thread::sleep(Duration::from_secs(1));
    let after = left(place.pipeline(id));
    assert!(after + 900 <= before, "{before} then {after}");
    let view = place.ended(id);
    assert!(view["left_ms"].is_null(), "{view:#}");
}
