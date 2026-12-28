//! The pull (and merge) requests opened, updated or closed while no server ran: Git does
//! not tell them, the forge does, through its API and with the token of `--forge-token`.
//!
//! As for the pushes ([`crate::missed`]): the server keeps the open ones, and where each
//! was, from what the webhook tells ([`told`]). When it starts, it asks the forge for those
//! open now, twice, [`GRACE`](crate::missed::GRACE) apart. One that is new or moved is taken
//! as its webhook would have been; one that is closed now (the forge is asked for it by its
//! number) loses its previews.

use std::collections::{BTreeMap, HashMap};

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::Shared;
use crate::forge::{ask, bitbucket, gitlab};
use crate::hooks::{BitbucketPullRequest, GitLabProposal, Proposed, PullRequest};
use crate::missed::{About, GRACE, MOST};

/// The most pages of a list read: more is not a list that ends.
const PAGES: usize = 50;

/// The open pull requests known, by number: the repository each comes from, and its commit.
type Known = BTreeMap<u64, (String, String)>;

/// The API of a repository, from where the statuses of its commits go.
fn api(about: &About) -> Option<&str> {
    let url = about.status_url.as_deref()?;
    url.split_once("/commit/{sha}")
        .or_else(|| url.split_once("/statuses/{sha}"))
        .map(|(api, _)| api)
}

/// The same commit: one of them may be abbreviated (Bitbucket).
fn same(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a.starts_with(b) || b.starts_with(a))
}

fn read<T: DeserializeOwned>(item: Value) -> Result<T, String> {
    serde_json::from_value(item).map_err(|e| format!("not a pull request: {e}"))
}

/// The open pull requests of a repository, as its webhook would tell them.
fn listed(
    repository: &str,
    about: &About,
    api: &str,
    token: &str,
) -> Result<Vec<Proposed>, String> {
    let status = about.status_url.as_deref();
    let list = if gitlab(api) {
        format!("{api}/merge_requests?state=opened&per_page=100")
    } else if bitbucket(api) {
        format!("{api}/pullrequests?state=OPEN&pagelen=50")
    } else {
        // `limit` for Gitea and Forgejo.
        format!("{api}/pulls?state=open&per_page=100&limit=50")
    };
    let mut all = Vec::new();
    let mut projects: HashMap<u64, String> = HashMap::new();
    for page in 1..=PAGES {
        let mut said = ask(&format!("{list}&page={page}"), token)?;
        let last = said.is_object() && said["next"].is_null();
        let items = match said.get_mut("values").map(Value::take).unwrap_or(said) {
            Value::Array(items) => items,
            _ => return Err("the forge does not list its pull requests".into()),
        };
        let none = items.is_empty();
        for item in items {
            all.push(if gitlab(api) {
                let mr: GitLabProposal = read(item)?;
                let from = mr.source_project_id.filter(|_| mr.fork());
                let source = match from {
                    None if mr.fork() => String::new(),
                    None => repository.to_owned(),
                    Some(id) => match projects.get(&id) {
                        Some(url) => url.clone(),
                        None => {
                            // A fork out of the reach of the token is not run.
                            let url = api
                                .rsplit_once('/')
                                .and_then(|(base, _)| ask(&format!("{base}/{id}"), token).ok())
                                .and_then(|p| p["http_url_to_repo"].as_str().map(str::to_owned))
                                .unwrap_or_default();
                            projects.insert(id, url.clone());
                            url
                        }
                    },
                };
                mr.proposed(repository, source, api, status)
            } else if bitbucket(api) {
                read::<BitbucketPullRequest>(item)?.proposed(repository, Some(api))
            } else {
                read::<PullRequest>(item)?.proposed(repository, Some(api), status)
            });
        }
        if none || last {
            return Ok(all);
        }
    }
    Err(format!("more than {PAGES} pages of pull requests"))
}

/// Whether a pull request is closed (or merged): asked for by its number.
fn closed(api: &str, number: u64, token: &str) -> Result<bool, String> {
    let kind = if gitlab(api) {
        "merge_requests"
    } else if bitbucket(api) {
        "pullrequests"
    } else {
        "pulls"
    };
    let said = ask(&format!("{api}/{kind}/{number}"), token)?;
    let state = said["state"].as_str().unwrap_or_default().to_lowercase();
    Ok(["closed", "merged", "declined", "superseded", "locked"].contains(&state.as_str()))
}

/// The open pull requests of a repository, asked of its forge.
async fn open(server: &Shared, repository: &str, about: &About) -> Result<Vec<Proposed>, String> {
    let (Some(api), Some(token)) = (api(about), server.config.forge.token.clone()) else {
        return Err("no token of its forge (--forge-token)".into());
    };
    let (repository, about, api) = (repository.to_owned(), about.clone(), api.to_owned());
    tokio::task::spawn_blocking(move || listed(&repository, &about, &api, &token))
        .await
        .map_err(|e| e.to_string())?
}

/// The webhook of a repository told of a pull request, and it was answered: where it comes
/// from and where it is now (nowhere: closed).
pub(crate) async fn told(
    server: &Shared,
    repository: &str,
    about: &About,
    number: u64,
    at: Option<(&str, &str)>,
) {
    let Some(db) = &server.db else {
        return;
    };
    let said = serde_json::to_value(about).unwrap_or_default();
    match db.saw_proposal(repository, &said, number, at).await {
        Ok(true) => {}
        Ok(false) if server.config.forge.token.is_none() || api(about).is_none() => {}
        // The first one, or the first for long: the others.
        Ok(false) => {
            let (server, repository) = (server.clone(), repository.to_owned());
            let about = about.clone();
            tokio::spawn(async move {
                if let Err(e) = know(&server, &repository, &about).await {
                    // The next one tries again.
                    tracing::warn!("the pull requests open in {repository} are not known: {e}");
                }
            });
        }
        Err(e) => tracing::warn!("pull request {number} of {repository} is not noted: {e}"),
    }
}

/// All the open pull requests of a repository, kept.
async fn know(server: &Shared, repository: &str, about: &About) -> Result<(), String> {
    let Some(db) = &server.db else {
        return Ok(());
    };
    let now = open(server, repository, about).await?;
    let now: Vec<(u64, &str, &str)> = (now.iter())
        .map(|pr| (pr.number, pr.clone_url.as_str(), pr.head_sha.as_str()))
        .collect();
    (db.save_proposals(repository, &now).await).map_err(|e| e.to_string())
}

/// Those new or moved since, and those no longer there.
fn changed(seen: &Known, now: Vec<Proposed>) -> (Vec<Proposed>, Vec<u64>) {
    let gone = (seen.keys())
        .filter(|n| !now.iter().any(|pr| pr.number == **n))
        .copied()
        .collect();
    let moved = (now.into_iter())
        .filter(|pr| !(seen.get(&pr.number)).is_some_and(|(_, hash)| same(hash, &pr.head_sha)))
        .collect();
    (moved, gone)
}

/// What changed in the pull requests of a repository and nobody told, in the time a
/// webhook has: those to run, and those closed, with the repository each came from.
async fn untold(
    server: &Shared,
    repository: &str,
    about: &About,
) -> Result<(Vec<Proposed>, Vec<(u64, String)>), String> {
    let (Some(db), Some(token)) = (&server.db, server.config.forge.token.clone()) else {
        return Ok(Default::default());
    };
    let seen = || async { (db.proposals(repository).await).map_err(|e| e.to_string()) };
    // In this order: one its webhook tells in between is not taken for one gone.
    let before = seen().await?;
    let (first, gone) = changed(&before, open(server, repository, about).await?);
    if first.is_empty() && gone.is_empty() {
        return Ok(Default::default());
    }
    tokio::time::sleep(GRACE).await;
    let before = seen().await?;
    let (mut moved, mut over) = changed(&before, open(server, repository, about).await?);
    // Moved again meanwhile: its webhook is on its way, the server being there.
    moved.retain(|pr| (first.iter()).any(|f| f.number == pr.number && f.head_sha == pr.head_sha));
    over.retain(|number| gone.contains(number));
    let api = api(about).unwrap_or_default().to_owned();
    let over = tokio::task::spawn_blocking(move || {
        over.retain(|number| match closed(&api, *number, &token) {
            Ok(closed) => closed,
            Err(e) => {
                tracing::warn!("pull request {number} at {api}: {e}");
                false
            }
        });
        over
    })
    .await
    .map_err(|e| e.to_string())?;
    let over = (over.into_iter())
        .filter_map(|number| Some((number, before.get(&number)?.0.clone())))
        .collect();
    Ok((moved, over))
}

/// The pull requests a repository had while no server ran, as if its webhook told them now.
pub(crate) async fn catch_up(
    server: &Shared,
    repository: &str,
    about: &About,
) -> Result<(), String> {
    let Some(db) = &server.db else {
        return Ok(());
    };
    let (moved, over) = untold(server, repository, about).await?;
    let mut noted = Vec::new();
    for (number, source) in &over {
        crate::hooks::close(server, *number, source).await;
        tracing::info!("pull request {number} of {repository} was closed while no server ran");
        noted.push(db.set_proposal(repository, *number, None).await);
    }
    if moved.len() > MOST {
        tracing::warn!(
            "{repository}: {} pull requests changed while no server ran: the first {MOST} are run",
            moved.len()
        );
    }
    for (count, pr) in moved.into_iter().enumerate() {
        let (number, source, hash) = (pr.number, pr.clone_url.clone(), pr.head_sha.clone());
        // The repository of one that has no more address is gone.
        if count < MOST && !source.is_empty() {
            crate::hooks::missed_proposal(server, pr).await;
        }
        let at = Some((source.as_str(), hash.as_str()));
        noted.push(db.set_proposal(repository, number, at).await);
    }
    for e in noted.into_iter().filter_map(Result::err) {
        tracing::warn!("the pull requests of {repository} are not noted: {e}");
    }
    Ok(())
}

/// Whether the webhook of a repository still tells of its pull requests: if it does not,
/// they are forgotten until it does.
pub(crate) async fn look(server: &Shared, repository: &str, about: &About) {
    let Ok((moved, over)) = untold(server, repository, about).await else {
        return;
    };
    let one = (moved.first().map(|pr| pr.number)).or(over.first().map(|(number, _)| *number));
    if let (Some(number), Some(db)) = (one, &server.db) {
        tracing::warn!(
            "pull request {number} of {repository} changed and its webhook did not tell: they are not looked for until it does"
        );
        if let Err(e) = db.forget_proposals(repository).await {
            tracing::warn!("{repository}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::Query;
    use axum::routing::get;
    use serde_json::json;

    const REPOSITORY: &str = "https://forge.example.org/acme/app.git";

    /// What each forge lists, in its own words, two pages of it; asked for with the token.
    #[test]
    fn the_open_ones_are_read_from_every_forge() {
        type Asked = Query<HashMap<String, String>>;
        fn page(asked: &Asked, first: Value, second: Value) -> axum::Json<Value> {
            axum::Json(match asked["page"].as_str() {
                "1" => first,
                "2" => second,
                _ => json!([]),
            })
        }
        let github = |number: u64, from: Value| {
            json!({ "number": number, "state": "open",
                "head": { "ref": "topic", "sha": format!("{number}{}", "a".repeat(39)), "repo": from },
                "base": { "ref": "main", "sha": "0", "repo": { "clone_url": REPOSITORY, "full_name": "acme/app" } } })
        };
        let gitlab = |iid: u64, from: Value| {
            json!({ "iid": iid, "source_branch": "topic", "target_branch": "main",
                "source_project_id": from, "target_project_id": 42, "sha": format!("{iid}bbbbbb") })
        };
        let bitbucket = |id: u64, from: &str| {
            let repository = |name: &str| {
                json!({ "full_name": name,
                    "links": { "html": { "href": format!("https://bitbucket.org/{name}") } } })
            };
            json!({ "id": id,
                "source": { "branch": { "name": "topic" }, "commit": { "hash": "cccccccccccc" },
                    "repository": repository(from) },
                "destination": { "branch": { "name": "main" }, "repository": repository("acme/app") } })
        };
        let fork =
            json!({ "clone_url": "https://forge.example.org/zoe/app.git", "full_name": "zoe/app" });
        let ours = json!({ "clone_url": REPOSITORY, "full_name": "acme/app" });
        let app = axum::Router::new()
            .route(
                "/api/v1/repos/acme/app/pulls",
                get(move |asked: Asked| async move {
                    let first = json!([github(1, ours), github(2, fork)]);
                    page(&asked, first, json!([github(3, Value::Null)]))
                }),
            )
            .route(
                "/api/v4/projects/42/merge_requests",
                get(move |asked: Asked| async move {
                    let first = json!([gitlab(1, json!(42)), gitlab(2, json!(7))]);
                    page(
                        &asked,
                        first,
                        json!([gitlab(3, Value::Null), gitlab(4, json!(8))]),
                    )
                }),
            )
            .route(
                "/api/v4/projects/7",
                get(|| async {
                    axum::Json(
                        json!({ "http_url_to_repo": "https://forge.example.org/zoe/app.git" }),
                    )
                }),
            )
            .route(
                "/2.0/repositories/acme/app/pullrequests",
                get(move |asked: Asked| async move {
                    // The last page has no `next`: the one after is an error there.
                    let first = json!({ "values": [bitbucket(1, "acme/app")], "next": "…" });
                    page(
                        &asked,
                        first,
                        json!({ "values": [bitbucket(2, "zoe/app")] }),
                    )
                }),
            )
            .route(
                "/2.0/repositories/acme/app/pullrequests/9",
                get(|| async { axum::Json(json!({ "state": "MERGED" })) }),
            )
            .route(
                "/api/v4/projects/42/merge_requests/9",
                get(|| async { axum::Json(json!({ "state": "opened" })) }),
            );
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let at = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await });
            format!("http://{at}")
        });
        let read = |status: &str| {
            let about = About {
                status_url: Some(format!("{at}{status}")),
                default_branch: None,
            };
            let base = api(&about).unwrap();
            let all = listed(REPOSITORY, &about, base, "t").unwrap();
            (all.into_iter())
                .map(|pr| (pr.number, pr.fork, pr.clone_url, pr.comments_url.unwrap()))
                .collect::<Vec<_>>()
        };
        let zoe = "https://forge.example.org/zoe/app.git";
        let (gone, here) = (String::new(), REPOSITORY.to_owned());

        let base = format!("{at}/api/v1/repos/acme/app/issues");
        assert_eq!(
            read("/api/v1/repos/acme/app/statuses/{sha}"),
            [
                (1, false, here.clone(), format!("{base}/1/comments")),
                (2, true, zoe.to_owned(), format!("{base}/2/comments")),
                (3, true, gone.clone(), format!("{base}/3/comments")),
            ]
        );
        let base = format!("{at}/api/v4/projects/42/merge_requests");
        assert_eq!(
            read("/api/v4/projects/42/statuses/{sha}"),
            [
                (1, false, here, format!("{base}/1/notes")),
                (2, true, zoe.to_owned(), format!("{base}/2/notes")),
                (3, true, gone.clone(), format!("{base}/3/notes")),
                (4, true, gone, format!("{base}/4/notes")),
            ]
        );
        let base = format!("{at}/2.0/repositories/acme/app/pullrequests");
        let from = |name: &str| format!("https://bitbucket.org/{name}");
        assert_eq!(
            read("/2.0/repositories/acme/app/commit/{sha}/statuses/build"),
            [
                (1, false, from("acme/app"), format!("{base}/1/comments")),
                (2, true, from("zoe/app"), format!("{base}/2/comments")),
            ]
        );
        let of = |path: &str| closed(&format!("{at}{path}"), 9, "t");
        assert_eq!(of("/2.0/repositories/acme/app"), Ok(true));
        assert_eq!(of("/api/v4/projects/42"), Ok(false));
        assert!(of("/api/v1/repos/acme/app").is_err());
        // One the forge does not list is an error, not a repository without any.
        let about = About::default();
        assert!(listed(REPOSITORY, &about, &format!("{at}/repos/else"), "t").is_err());
    }

    #[test]
    fn what_changed_is_told_from_what_did_not() {
        let pr = |number: u64, sha: &str| {
            let mr: GitLabProposal = serde_json::from_value(json!({
                "iid": number, "source_branch": "topic", "target_branch": "main",
                "source_project_id": 1, "target_project_id": 1, "sha": sha,
            }))
            .unwrap();
            mr.proposed(REPOSITORY, REPOSITORY.into(), "", None)
        };
        let seen: Known = [(1, "aaaa1111"), (2, "bbbb"), (3, "cccc")]
            .map(|(n, hash)| (n, (REPOSITORY.to_owned(), hash.to_owned())))
            .into();
        // The first is abbreviated, the second moved, the third is gone, the fourth new.
        let (moved, gone) = changed(&seen, vec![pr(1, "aaaa"), pr(2, "dddd"), pr(4, "eeee")]);
        let moved: Vec<u64> = moved.iter().map(|pr| pr.number).collect();
        assert_eq!((moved, gone), (vec![2, 4], vec![3]));
    }
}
