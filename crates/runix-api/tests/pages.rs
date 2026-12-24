//! `GET /api/v1/pipelines` filtered (`project`, `branch`, `name`, `state`, `since`) and cut into
//! pages (`page`, `per_page`), with `X-Total-Count` and a `Link` header, on a real server.

use std::time::Duration;

use runix_runner::protocol::{self, PipelineView};
use serde_json::{Value, json};

const OWNER: &str = "pages-owner-token-0123456789";

fn serve() -> String {
    serve_as("filtered")
}

fn serve_as(name: &str) -> String {
    let data = std::env::temp_dir().join(format!("runix-pages-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let config = runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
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
                axum::serve(listener, runix_api::router(config)).await
            })
    });
    address
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

struct Answer {
    code: u16,
    total: Option<String>,
    link: Option<String>,
    body: String,
}

impl Answer {
    fn ids(&self) -> Vec<u64> {
        assert_eq!(self.code, 200, "{}", self.body);
        serde_json::from_str::<Vec<PipelineView>>(&self.body)
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect()
    }
}

fn list(server: &str, token: &str, query: &str) -> Answer {
    let mut r = http()
        .get(format!("{server}{}{query}", protocol::PIPELINES))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .unwrap();
    let header = |name: &str| {
        r.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
    };
    let (total, link) = (header("x-total-count"), header("link"));
    Answer {
        code: r.status().as_u16(),
        total,
        link,
        body: r.body_mut().read_to_string().unwrap(),
    }
}

fn post(server: &str, token: &str, path: &str, body: &Value) -> Value {
    let mut r = http()
        .post(format!("{server}{path}"))
        .header("Authorization", format!("Bearer {token}"))
        .send_json(body)
        .unwrap();
    let text = r.body_mut().read_to_string().unwrap();
    assert!(r.status().is_success(), "{}: {text}", r.status());
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

#[test]
fn the_pipelines_are_filtered_and_cut_into_pages() {
    let server = serve();
    // Seven pipelines, none run (no agent): of two projects, two branches, two names.
    let submit = |repository: &str, branch: &str, name: &str| -> u64 {
        post(
            &server,
            OWNER,
            protocol::PIPELINES,
            &json!({
                "workflow": format!("pipeline:\n  name: {name}\n  jobs:\n    build:\n      runner: linux\n      steps: [{{ run: 'true' }}]\n"),
                "source": { "repository": repository, "revision": "abc123" },
                "branch": branch,
            }),
        )["pipeline"]
            .as_u64()
            .unwrap()
    };
    let app = "https://github.com/acme/app.git";
    let web = "git@github.com:acme/web.git";
    let ids = [
        submit(app, "main", "ci"),
        submit(app, "feature/a b", "ci"),
        submit(web, "main", "ci"),
        submit(app, "main", "nightly"),
        submit(app, "main", "ci"),
        submit(web, "feature/a b", "ci"),
        submit(app, "main", "ci"),
    ];
    // One paused, one cancelled.
    post(
        &server,
        OWNER,
        &format!("/api/v1/pipelines/{}/pause", ids[4]),
        &Value::Null,
    );
    post(
        &server,
        OWNER,
        &format!("/api/v1/pipelines/{}/cancel", ids[6]),
        &Value::Null,
    );

    // As it always was: all of them, how many in a header, no link.
    let all = list(&server, OWNER, "");
    assert_eq!(all.ids(), ids);
    assert_eq!(all.total.as_deref(), Some("7"));
    assert_eq!(all.link, None);
    let views: Vec<PipelineView> = serde_json::from_str(&all.body).unwrap();
    assert!(views[4].paused && !views[0].paused);

    // Each filter, and together; whatever the address of the repository.
    assert_eq!(
        list(&server, OWNER, "?project=acme/web").ids(),
        [ids[2], ids[5]]
    );
    assert_eq!(
        list(&server, OWNER, "?branch=feature%2Fa%20b").ids(),
        [ids[1], ids[5]]
    );
    assert_eq!(list(&server, OWNER, "?name=nightly").ids(), [ids[3]]);
    assert_eq!(list(&server, OWNER, "?state=paused").ids(), [ids[4]]);
    assert_eq!(list(&server, OWNER, "?state=cancelled").ids(), [ids[6]]);
    assert_eq!(
        list(&server, OWNER, "?state=running").ids(),
        [ids[0], ids[1], ids[2], ids[3], ids[5]]
    );
    let both = list(
        &server,
        OWNER,
        "?project=acme/app&branch=main&name=ci&state=running",
    );
    assert_eq!(both.ids(), [ids[0]]);
    assert_eq!(both.total.as_deref(), Some("1"));
    assert!(list(&server, OWNER, "?state=passed").ids().is_empty());

    // Pages: the filters kept in their links.
    let page = list(&server, OWNER, "?project=acme/app&per_page=2&page=2");
    assert_eq!(page.ids(), [ids[3], ids[4]]);
    assert_eq!(page.total.as_deref(), Some("5"));
    let q = "/api/v1/pipelines?project=acme%2Fapp";
    assert_eq!(
        page.link.as_deref(),
        Some(
            format!(
                "<{q}&page=1&per_page=2>; rel=\"first\", <{q}&page=1&per_page=2>; rel=\"prev\", \
                 <{q}&page=3&per_page=2>; rel=\"next\", <{q}&page=3&per_page=2>; rel=\"last\""
            )
            .as_str()
        )
    );
    // Following `next` until there is none walks the whole list once.
    let mut seen = Vec::new();
    let mut next = Some(format!("{}?per_page=3&page=1", protocol::PIPELINES));
    while let Some(path) = next {
        let answer = list(&server, OWNER, path.trim_start_matches(protocol::PIPELINES));
        seen.extend(answer.ids());
        next = answer.link.unwrap().split(", ").find_map(|l| {
            l.strip_suffix("; rel=\"next\"")
                .map(|u| u.trim_matches(['<', '>']).to_owned())
        });
    }
    assert_eq!(seen, ids);
    // `page` alone: 30 a page.
    let first = list(&server, OWNER, "?page=1");
    assert_eq!(first.ids(), ids);
    assert!(
        first
            .link
            .unwrap()
            .ends_with("</api/v1/pipelines?page=1&per_page=30>; rel=\"last\"")
    );
    // Beyond the last: empty.
    assert!(list(&server, OWNER, "?page=5&per_page=2").ids().is_empty());

    // What cannot be asked: 400, said.
    for (query, said) in [
        ("?state=green", "state `green`: one of running, paused"),
        ("?page=0", "page: from 1"),
        ("?per_page=101", "per_page: from 1 to 100"),
        ("?per_page=0", "per_page: from 1 to 100"),
    ] {
        let answer = list(&server, OWNER, query);
        assert_eq!(answer.code, 400, "{query}");
        assert!(answer.body.contains(said), "{query}: {}", answer.body);
    }
    assert_eq!(list(&server, OWNER, "?page=two").code, 400);

    // A token limited to a project: the filters and pages within its pipelines only.
    let token = post(
        &server,
        OWNER,
        protocol::TOKENS,
        &json!({ "name": "web-ci", "role": "developer", "projects": ["acme/web"] }),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = list(&server, &token, "?per_page=1");
    assert_eq!(mine.ids(), [ids[2]]);
    assert_eq!(mine.total.as_deref(), Some("2"));
    assert!(list(&server, &token, "?project=acme/app").ids().is_empty());
}

#[test]
fn the_whole_list_is_every_pipeline_once_and_since_leaves_out_what_was_over() {
    let server = serve_as("whole");
    let submit = |n: usize| {
        let answer = post(
            &server,
            OWNER,
            protocol::PIPELINES,
            &json!({
                "workflow": "pipeline:\n  name: ci\n  jobs:\n    build:\n      runner: linux\n      steps: [{ run: 'true' }]\n",
                "source": { "repository": "https://github.com/acme/app.git", "revision": format!("{n:040x}") },
            }),
        );
        answer["pipeline"].as_u64().unwrap()
    };
    // More than two lots, and less than three.
    let ids: Vec<u64> = (0..230).map(submit).collect();
    let all = list(&server, OWNER, "");
    assert_eq!(all.ids(), ids);
    assert_eq!(all.total.as_deref(), Some("230"));
    assert_eq!(all.link, None);
    // As the pages say each of them.
    let page = list(&server, OWNER, "?per_page=100&page=2");
    let of = |a: &Answer| serde_json::from_str::<Vec<Value>>(&a.body).unwrap();
    assert_eq!(of(&all)[100..200], of(&page));
    // One more than a lot, then a lot exactly.
    for n in [101, 100] {
        for id in &list(&server, OWNER, "?state=running").ids()[n..] {
            post(
                &server,
                OWNER,
                &format!("{}/{id}/cancel", protocol::PIPELINES),
                &json!({}),
            );
        }
        assert_eq!(list(&server, OWNER, "?state=running").ids(), ids[..n]);
    }

    // Over before, they are left out; those that still run are there whatever they are asked.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert_eq!(list(&server, OWNER, "?since=0").ids(), ids);
    let later = now + 3_600_000;
    let recent = list(&server, OWNER, &format!("?since={later}"));
    assert_eq!(recent.ids(), ids[..100]);
    assert_eq!(recent.total.as_deref(), Some("100"));
    let page = list(&server, OWNER, &format!("?since={later}&per_page=10"));
    assert_eq!(page.ids(), ids[..10]);
    let next = format!("since={later}&page=2&per_page=10>; rel=\"next\"");
    assert!(
        page.link.as_ref().is_some_and(|l| l.contains(&next)),
        "{:?}",
        page.link
    );
    assert_eq!(list(&server, OWNER, "?since=yesterday").code, 400);
}
