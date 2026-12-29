//! Status checks: the state of a pipeline started by a webhook, reported on its commit
//! at the Git forge (GitHub, or Gitea and Forgejo, which take the same request; GitLab,
//! through its API v4; Bitbucket Cloud, through its API 2.0): pending when it is created, then success, failure or error when
//! it ends, with a link to the pipeline. A pull (or merge) request shows it. Needs a
//! token of the forge (`--forge-token`, or `RUNIX_FORGE_TOKEN`) allowed to set commit
//! statuses.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use runix_executor::Outcome;

use crate::Pipeline;
use runix_tests::coverage::Coverage;
use runix_workflow::PlannedJob;

/// How to reach the forge, and the pipelines.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Forge {
    /// A token of the forge that may set commit statuses.
    pub token: Option<String>,
    /// The address of this server as people reach it, for the link of a status.
    pub public_url: Option<String>,
    /// How the provenance of what it builds names this server (`--builder-id`): its
    /// address when absent, or else its key.
    pub builder_id: Option<String>,
}

/// Where the statuses of a commit go: the `statuses_url` of a GitHub repository (a
/// template with `{sha}`), or else the API address of a Gitea or Forgejo repository.
pub(crate) fn status_url(
    statuses_url: Option<&str>,
    api_url: Option<&str>,
    sha: &str,
) -> Option<String> {
    if let Some(template) = statuses_url.filter(|t| t.contains("{sha}")) {
        return Some(template.replace("{sha}", sha));
    }
    api_url
        .filter(|u| u.contains("/api/"))
        .map(|u| format!("{}/statuses/{sha}", u.trim_end_matches('/')))
}

/// The API v4 of GitLab (`…/api/v4/projects/ID/…`), which has its own words.
pub(crate) fn gitlab(url: &str) -> bool {
    url.contains("/api/v4/projects/")
}

/// The API 2.0 of Bitbucket (`…/2.0/repositories/WORKSPACE/REPO/…`), and its words.
pub(crate) fn bitbucket(url: &str) -> bool {
    url.contains("/2.0/repositories/")
}

/// A status: its state, its description, and its context.
pub(crate) struct Status {
    pub(crate) state: &'static str,
    pub(crate) description: String,
    pub(crate) context: String,
    pub(crate) target: Option<String>,
}

/// The status of a pipeline now.
pub(crate) fn status_of(forge: &Forge, pipeline: &Pipeline) -> Status {
    let (state, description) = match crate::outcome(pipeline) {
        None => ("pending", "running".to_owned()),
        Some(Outcome::Passed) => ("success", "passed".to_owned()),
        Some(Outcome::Hybrid) => (
            "success",
            "passed, with simulated jobs (nothing to publish from them)".to_owned(),
        ),
        Some(Outcome::Waiting) => ("pending", "waits for an approval".to_owned()),
        Some(Outcome::Failed) => {
            let failed: Vec<&str> = pipeline
                .jobs
                .iter()
                .zip(&pipeline.plan.jobs)
                .filter(|(j, _)| {
                    matches!(
                        &j.state,
                        runix_runner::protocol::JobState::Done(
                            runix_executor::Status::Failed { .. }
                                | runix_executor::Status::TimedOut { .. }
                                | runix_executor::Status::Unavailable(_)
                        )
                    )
                })
                .map(|(_, p)| p.id.as_str())
                .collect();
            ("failure", format!("failed: {}", failed.join(", ")))
        }
        Some(Outcome::Cancelled) => ("error", "cancelled".to_owned()),
    };
    let mut description = format!("RUNIX #{} {description}", pipeline.id);
    // The forges keep 140 characters.
    if description.chars().count() > 140 {
        description = description.chars().take(139).collect::<String>() + "…";
    }
    Status {
        state,
        description,
        context: format!("runix/{}", pipeline.plan.name),
        target: forge
            .public_url
            .as_deref()
            .map(|u| format!("{}/pipelines/{}", u.trim_end_matches('/'), pipeline.id)),
    }
}

/// What goes to the forge, and where.
enum Outgoing {
    Status {
        url: String,
        token: String,
        status: Status,
        about: Option<About>,
    },
    /// The comment of a pipeline on its pull request: the one that carries `marker`,
    /// replaced, or a new one.
    Comment {
        url: String,
        token: String,
        marker: String,
        body: String,
        /// What is added to its end when its turn comes (what may take time, such as
        /// asking OSV), so the comments still go out in order.
        then: Option<Then>,
        about: Option<About>,
    },
}

/// What the forges answered, until the server reads it.
#[derive(Clone, Default)]
pub(crate) struct News(std::sync::Arc<(std::sync::Mutex<Vec<Told>>, tokio::sync::Notify)>);

impl News {
    fn tell(&self, told: Told) {
        let (list, more) = &*self.0;
        list.lock().unwrap_or_else(|e| e.into_inner()).push(told);
        more.notify_one();
    }

    fn take(&self) -> Vec<Told> {
        std::mem::take(&mut *self.0.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Something was answered, or it has been so long.
    async fn more(&self, within: Duration) {
        let _ = tokio::time::timeout(within, self.0.1.notified()).await;
    }
}

/// What something tells the forge of.
#[derive(Clone, Copy)]
enum Subject {
    /// The end of a pipeline: its comment, or its status.
    Pipeline {
        id: u64,
        /// Which of its ends: a job tried again makes another.
        end: u32,
        comment: bool,
    },
    /// What became of a preview, by its deployment.
    Preview(u64),
}

/// What became of what was told.
pub(crate) struct Told {
    subject: Subject,
    /// Taken, or refused for good; otherwise the forge was down all along.
    settled: bool,
}

/// What something tells of, and where what becomes of it is said.
struct About {
    subject: Subject,
    news: News,
}

impl About {
    fn became(self, settled: bool) {
        self.news.tell(Told {
            subject: self.subject,
            settled,
        });
    }
}

/// What the forge has not taken yet of the end of a pipeline. Kept in the database: a
/// server that stops, or a forge that is down for an hour, leaves no commit pending for
/// ever.
#[derive(Clone, Debug, Default)]
pub(crate) struct Untold {
    status: Part,
    comment: Part,
    end: u32,
    /// When it was last told.
    at: Option<std::time::Instant>,
    /// What the database says: the status, the comment.
    kept: (bool, bool),
}

/// The status or the comment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Part {
    /// Taken, refused for good, or there is none.
    #[default]
    Settled,
    /// To tell.
    Due,
    /// On its way.
    Out,
}

impl Untold {
    /// As the database has it.
    pub(crate) fn kept(status: bool, comment: bool) -> Untold {
        let mut this = Untold {
            kept: (status, comment),
            ..Untold::default()
        };
        this.ends(status, comment);
        this
    }

    /// The pipeline ended: this is to be told.
    pub(crate) fn ends(&mut self, status: bool, comment: bool) {
        let part = |due| if due { Part::Due } else { Part::Settled };
        self.status = part(status);
        self.comment = part(comment);
        self.end = self.end.wrapping_add(1);
        self.at = None;
    }

    /// Nothing to tell any more: it runs again.
    pub(crate) fn forget(&mut self) {
        self.ends(false, false);
    }

    pub(crate) fn status(&self) -> bool {
        self.status != Part::Settled
    }

    pub(crate) fn comment(&self) -> bool {
        self.comment != Part::Settled
    }

    pub(crate) fn unsaved(&self) -> bool {
        self.kept != (self.status(), self.comment())
    }

    pub(crate) fn saved(&mut self) {
        self.kept = (self.status(), self.comment());
    }

    /// Something of it is to tell now.
    fn due(&self) -> bool {
        (self.status == Part::Due || self.comment == Part::Due)
            && self.at.is_none_or(|at| at.elapsed() >= PATIENCE)
    }
}

/// What the database keeps [`Previews`] under.
pub(crate) const PREVIEWS: &str = "previews_untold";

/// The previews whose pull requests the forge has not taken the comment of yet, by
/// deployment. Kept in the database, as [`Untold`].
#[derive(Debug, Default)]
pub(crate) struct Previews {
    owed: std::collections::BTreeMap<u64, (Part, Option<std::time::Instant>)>,
    /// What the database has.
    kept: Vec<u64>,
}

impl Previews {
    /// As the database has them.
    pub(crate) fn kept(ids: Vec<u64>) -> Previews {
        Previews {
            owed: ids.iter().map(|id| (*id, (Part::Due, None))).collect(),
            kept: ids,
        }
    }

    pub(crate) fn owe(&mut self, id: u64) {
        self.owed.insert(id, (Part::Due, None));
    }

    /// Those the database does not know as they are.
    pub(crate) fn unsaved(&self) -> Option<Vec<u64>> {
        (!self.owed.keys().eq(&self.kept)).then(|| self.owed.keys().copied().collect())
    }

    pub(crate) fn saved(&mut self, ids: Vec<u64>) {
        self.kept = ids;
    }

    /// Those never told yet.
    pub(crate) fn news(&self) -> Vec<u64> {
        let owed = self.owed.iter();
        owed.filter(|(_, (part, at))| *part == Part::Due && at.is_none())
            .map(|(id, _)| *id)
            .collect()
    }

    /// Those to tell now.
    fn due(&self) -> Vec<u64> {
        let due = |(part, at): &(Part, Option<std::time::Instant>)| {
            *part == Part::Due && at.is_none_or(|at| at.elapsed() >= PATIENCE)
        };
        let owed = self.owed.iter();
        owed.filter(|(_, o)| due(o)).map(|(id, _)| *id).collect()
    }
}

/// The end of a comment, made when it goes out.
type Then = Box<dyn FnOnce() -> String + Send>;

/// How long a forge that does not answer is asked again, from the first time it did not:
/// after that, what is made for it is tried once.
const PATIENCE: Duration = Duration::from_secs(5 * 60);

/// Why something was not taken by the forge, and whether it may be later: it did not
/// answer, or said to come back (429, 5xx).
struct Refused {
    why: String,
    later: bool,
}

/// What goes to one forge goes out one after the other, in the order it was made: a commit
/// never shows pending after its result. The comments, which take time to make, are not
/// waited for by the statuses, nor a forge that is down by the others.
type Lanes = std::collections::HashMap<(bool, String), std::sync::mpsc::Sender<Outgoing>>;

fn queue(out: Outgoing) {
    static LANES: std::sync::LazyLock<std::sync::Mutex<Lanes>> =
        std::sync::LazyLock::new(Default::default);
    let (comment, url) = match &out {
        Outgoing::Status { url, .. } => (false, url),
        Outgoing::Comment { url, .. } => (true, url),
    };
    // `https://api.github.com` of `https://api.github.com/repos/…`.
    let forge = url.split('/').take(3).collect::<Vec<_>>().join("/");
    let mut lanes = LANES.lock().unwrap_or_else(|e| e.into_inner());
    let lane = lanes.entry((comment, forge)).or_insert_with(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Outgoing>();
        std::thread::spawn(move || {
            let agent: ureq::Agent = runix_trust::config()
                .timeout_global(Some(Duration::from_secs(15)))
                .http_status_as_error(false)
                .build()
                .into();
            let mut down = None;
            for out in rx {
                deliver(&agent, out, &mut down);
            }
        });
        tx
    });
    let _ = lane.send(out);
}

/// Tries until it is taken, refused for good, or the forge has been down for too long
/// (`down`: since when).
fn until_taken(
    down: &mut Option<std::time::Instant>,
    mut attempt: impl FnMut() -> Result<(), Refused>,
) -> Result<(), Refused> {
    let mut apart = Duration::from_secs(1);
    loop {
        match attempt() {
            Ok(()) => {
                *down = None;
                return Ok(());
            }
            Err(refused) if !refused.later => {
                *down = None;
                return Err(refused);
            }
            Err(refused) => {
                let since = *down.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() + apart > PATIENCE {
                    return Err(refused);
                }
            }
        }
        std::thread::sleep(apart);
        apart = (apart * 2).min(Duration::from_secs(30));
    }
}

/// What a forge says at an address of its API.
pub(crate) fn ask(url: &str, token: &str) -> Result<serde_json::Value, String> {
    let agent: ureq::Agent = runix_trust::config()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    let asked = agent
        .get(url)
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", "runix")
        .header("Accept", "application/json");
    answer(asked.call()).map_err(|e| e.why.chars().take(300).collect())
}

/// The answer of a forge: its JSON, or why it did not take it.
fn answer(
    answered: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<serde_json::Value, Refused> {
    let mut answer = answered.map_err(|e| Refused {
        why: e.to_string(),
        later: true,
    })?;
    let status = answer.status();
    let text = answer.body_mut().read_to_string().unwrap_or_default();
    if status.is_success() {
        return Ok(serde_json::from_str(&text).unwrap_or_default());
    }
    Err(Refused {
        why: format!("{status}: {text}"),
        later: status.as_u16() == 429 || status.is_server_error(),
    })
}

fn deliver(agent: &ureq::Agent, out: Outgoing, down: &mut Option<std::time::Instant>) {
    let (url, token, status, about) = match out {
        Outgoing::Status {
            url,
            token,
            status,
            about,
        } => (url, token, status, about),
        Outgoing::Comment {
            url,
            token,
            marker,
            mut body,
            then,
            about,
        } => {
            // Whatever happens to its end, the comments after it go out.
            if let Some(then) = then {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(then)) {
                    Ok(end) => body.push_str(&end),
                    Err(_) => tracing::error!("the end of the comment of {url} was not made"),
                }
            }
            let taken = until_taken(down, || {
                deliver_comment(agent, &url, &token, &marker, &body)
            });
            if let Err(e) = &taken {
                tracing::warn!("comment not written to {url}: {}", e.why);
            }
            settle(about, &taken);
            return;
        }
    };
    let mut body = if bitbucket(&url) {
        // Its key (40 characters at most) tells one pipeline's statuses from another's;
        // it needs a link (`--public-url`).
        serde_json::json!({
            "state": match status.state {
                "pending" => "INPROGRESS",
                "success" => "SUCCESSFUL",
                "failure" => "FAILED",
                _ => "STOPPED",
            },
            "key": status.context.chars().take(40).collect::<String>(),
            "name": status.context,
            "description": status.description,
        })
    } else if gitlab(&url) {
        serde_json::json!({
            "state": match status.state {
                "failure" => "failed",
                "error" => "canceled",
                other => other,
            },
            "description": status.description,
            "name": status.context,
        })
    } else {
        serde_json::json!({
            "state": status.state,
            "description": status.description,
            "context": status.context,
        })
    };
    if let Some(target) = status.target {
        body[if bitbucket(&url) { "url" } else { "target_url" }] = target.into();
    }
    let told = |url: &str| {
        let sent = agent
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/vnd.github+json")
            .send_json(&body);
        answer(sent).map(|_| ())
    };
    let taken = until_taken(down, || {
        // Where the token may, in the fork: GitLab shows a merge request the statuses of the
        // project it comes from, and those only.
        if let Some(its) = in_the_fork(agent, &url, &token)? {
            match told(&its) {
                Err(refused) if !refused.later => {}
                taken => return taken,
            }
        }
        told(&url)
    });
    if let Err(e) = &taken {
        tracing::warn!("status not reported to {url}: {}", e.why);
    }
    settle(about, &taken);
}

/// The address of the status `url` in the project of the fork a merge request of GitLab
/// comes from: `url` names that merge request (`?ref=refs/merge-requests/N/head`). None for
/// any other status, or when that project is not told (gone, or closed to the token).
fn in_the_fork(agent: &ureq::Agent, url: &str, token: &str) -> Result<Option<String>, Refused> {
    let named = || {
        let (address, of) = url.split_once("?ref=refs/merge-requests/")?;
        let (project, sha) = address.split_once("/statuses/")?;
        Some((project, sha, of.strip_suffix("/head")?))
    };
    let Some((project, sha, number)) = named().filter(|_| gitlab(url)) else {
        return Ok(None);
    };
    let asked = agent
        .get(format!("{project}/merge_requests/{number}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json");
    let request = match answer(asked.call()) {
        Ok(request) => request,
        Err(refused) if refused.later => return Err(refused),
        Err(_) => return Ok(None),
    };
    let from = request["source_project_id"].as_u64();
    let projects = project.rsplit_once('/').map(|(projects, _)| projects);
    Ok(from
        .zip(projects)
        .map(|(id, projects)| format!("{projects}/{id}/statuses/{sha}")))
}

/// Says what became of the end of a pipeline.
fn settle(about: Option<About>, taken: &Result<(), Refused>) {
    if let Some(about) = about {
        about.became(!matches!(taken, Err(Refused { later: true, .. })));
    }
}

/// What the forges answered since.
pub(crate) fn heed(server: &crate::Server, inner: &mut crate::Inner) {
    for told in server.told.take() {
        let (id, end, comment) = match told.subject {
            Subject::Pipeline { id, end, comment } => (id, end, comment),
            Subject::Preview(id) if told.settled => {
                inner.previews.owed.remove(&id);
                continue;
            }
            Subject::Preview(id) => {
                if let Some((part, _)) = inner.previews.owed.get_mut(&id) {
                    *part = Part::Due;
                }
                continue;
            }
        };
        let Some(p) = inner.pipelines.iter_mut().find(|p| p.id == id) else {
            continue;
        };
        if p.untold.end != end {
            continue;
        }
        let part = if comment {
            &mut p.untold.comment
        } else {
            &mut p.untold.status
        };
        *part = if told.settled {
            Part::Settled
        } else {
            Part::Due
        };
    }
}

/// Tells the forge how pipeline `id` ended, or what it has not taken of it: its status, and
/// its comment on its pull request, compared with the branch it targets. Not in the place
/// of a later pipeline, whose status or comment is the same one: a push tested twice, or
/// tested after the push that followed it.
pub(crate) fn tell(server: &crate::Server, inner: &mut crate::Inner, id: u64) {
    let forge = &server.config.forge;
    let Some(at) = inner.pipelines.iter().position(|p| p.id == id) else {
        return;
    };
    let p = &inner.pipelines[at];
    let later = |same: &dyn Fn(&Pipeline) -> bool| {
        inner.pipelines[at + 1..]
            .iter()
            .any(|q| q.plan.name == p.plan.name && same(q))
    };
    let about = |comment| {
        Some(About {
            subject: Subject::Pipeline {
                id,
                end: p.untold.end,
                comment,
            },
            news: server.told.clone(),
        })
    };
    let (mut status, mut comment) = (p.untold.status, p.untold.comment);
    if status == Part::Due {
        status = Part::Settled;
        if let (Some(url), Some(token)) = (&p.status_url, &forge.token)
            && !later(&|q| q.status_url.as_ref() == Some(url))
        {
            status = Part::Out;
            queue(Outgoing::Status {
                url: url.clone(),
                token: token.clone(),
                status: status_of(forge, p),
                about: about(false),
            });
        }
    }
    if comment == Part::Due {
        comment = Part::Settled;
        if let (Some(url), Some(token)) = (&p.comments_url, &forge.token)
            && !later(&|q| q.done && q.comments_url.as_ref() == Some(url))
        {
            comment = Part::Out;
            // The release policies, applied to it: decided when the comment goes out.
            let then = crate::compliance::gather(server, p)
                .map(|check| Box::new(move || check.run()) as Then);
            queue(Outgoing::Comment {
                url: url.clone(),
                token: token.clone(),
                marker: marker(&p.plan.name),
                body: comment_of(forge, p, base_of(&inner.pipelines, p)),
                then,
                about: about(true),
            });
        }
    }
    let untold = &mut inner.pipelines[at].untold;
    (untold.status, untold.comment) = (status, comment);
    untold.at = Some(std::time::Instant::now());
}

/// Tells a pull request what became of its preview, by the deployment that ended. Not in
/// the place of one that ended after it for the same preview, whose comment is the same.
pub(crate) fn tell_preview(server: &crate::Server, inner: &mut crate::Inner, id: u64) {
    let forge = &server.config.forge;
    let oldest = SystemTime::now()
        .checked_sub(TOLD_WITHIN)
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let ended = |id: u64| {
        let at = inner.deployments.iter().position(|d| d.id == id)?;
        let d = &inner.deployments[at];
        let (url, token) = (d.comments_url.as_ref()?, forge.token.as_ref()?);
        let same = |o: &runix_deploy::Deployment| {
            o.finished_at.is_some()
                && o.environment == d.environment
                && o.comments_url.as_ref() == Some(url)
        };
        // One that runs, as it did when the server was killed, is told once it ends.
        let told = d.finished_at.is_some_and(|at| at >= oldest)
            && !inner.deployments[at + 1..].iter().any(same);
        told.then(|| (url.clone(), token.clone(), d))
    };
    let Some((url, token, d)) = ended(id) else {
        inner.previews.owed.remove(&id);
        return;
    };
    queue(Outgoing::Comment {
        url,
        token,
        marker: marker(&format!("preview:{}", d.environment)),
        body: crate::deploys::preview_comment(forge, d),
        then: None,
        about: Some(About {
            subject: Subject::Preview(id),
            news: server.told.clone(),
        }),
    });
    let now = std::time::Instant::now();
    inner.previews.owed.insert(id, (Part::Out, Some(now)));
}

/// How often what the forges have not taken is looked at, whatever they answer.
const TICK: Duration = Duration::from_secs(30);

/// How long after its end a pipeline is still told of.
const TOLD_WITHIN: Duration = Duration::from_secs(24 * 3600);

/// Tells the forges again what they have not taken, as long as the server is there: at
/// once when it starts, then every [`PATIENCE`].
pub(crate) fn follow(server: std::sync::Weak<crate::Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        loop {
            let Some(server) = crate::there(&server) else {
                break;
            };
            if server.config.forge.token.is_some() {
                again(&server).await;
            }
            let news = server.told.clone();
            drop(server);
            news.more(TICK).await;
        }
    });
}

async fn again(server: &crate::Server) {
    let mut inner = server.inner.lock().await;
    heed(server, &mut inner);
    let due: Vec<(u64, bool)> = inner
        .pipelines
        .iter()
        .filter(|p| p.traced && p.untold.due())
        .map(|p| {
            let ended = p.jobs.iter().filter_map(|j| j.ended).max();
            let old = ended.and_then(|at| at.elapsed().ok()) > Some(TOLD_WITHIN);
            (p.id, old)
        })
        .collect();
    for (id, old) in due {
        if !old {
            tell(server, &mut inner, id);
        } else if let Some(p) = inner.pipelines.iter_mut().find(|p| p.id == id) {
            p.untold.forget();
        }
    }
    for id in inner.previews.due() {
        tell_preview(server, &mut inner, id);
    }
    if inner.previews.unsaved().is_some()
        || inner
            .pipelines
            .iter()
            .any(|p| p.stored && p.untold.unsaved())
    {
        server.persist_quietly(&mut inner).await;
    }
}

/// Sends a status, after those made before it; a failure is only said.
pub(crate) fn send(forge: &Forge, url: &str, status: Status) {
    let Some(token) = forge.token.clone() else {
        return;
    };
    queue(Outgoing::Status {
        url: url.to_owned(),
        token,
        status,
        about: None,
    });
}

/// What tells the comment of a pipeline from the others.
pub(crate) fn marker(pipeline: &str) -> String {
    format!("<!-- runix:{pipeline} -->")
}

fn deliver_comment(
    agent: &ureq::Agent,
    url: &str,
    token: &str,
    marker: &str,
    body: &str,
) -> Result<(), Refused> {
    let auth = format!("Bearer {token}");
    // The comment written before, if any: replaced, so a pull request keeps one.
    // Bitbucket lists them in pages (`values`), their text as `content.raw`.
    let existing = answer(
        agent
            .get(if bitbucket(url) {
                format!("{url}?pagelen=100")
            } else {
                format!("{url}?per_page=100")
            })
            .header("Authorization", &auth)
            .header("Accept", "application/vnd.github+json")
            .call(),
    )?;
    let listed = existing
        .as_array()
        .or_else(|| existing["values"].as_array());
    let found = listed.into_iter().flatten().find_map(|c| {
        c["body"]
            .as_str()
            .or_else(|| c["content"]["raw"].as_str())
            .filter(|b| b.contains(marker))
            .and(c["id"].as_u64())
    });
    let payload = if bitbucket(url) {
        serde_json::json!({ "content": { "raw": body } })
    } else {
        serde_json::json!({ "body": body })
    };
    // GitLab: the notes of the merge request, one changed by its own address; Bitbucket:
    // the same, for the comments of the pull request.
    if gitlab(url) || bitbucket(url) {
        return match found {
            Some(id) => answer(
                agent
                    .put(format!("{}/{id}", url.trim_end_matches('/')))
                    .header("Authorization", &auth)
                    .send_json(&payload),
            ),
            None => answer(
                agent
                    .post(url)
                    .header("Authorization", &auth)
                    .send_json(&payload),
            ),
        }
        .map(|_| ());
    }
    let edit = found.and_then(|id| {
        let (base, _) = url.trim_end_matches('/').rsplit_once("/issues/")?;
        Some(format!("{base}/issues/comments/{id}"))
    });
    match edit {
        Some(edit) => answer(
            agent
                .patch(&edit)
                .header("Authorization", &auth)
                .header("Accept", "application/vnd.github+json")
                .send_json(&payload),
        ),
        None => answer(
            agent
                .post(url)
                .header("Authorization", &auth)
                .header("Accept", "application/vnd.github+json")
                .send_json(&payload),
        ),
    }
    .map(|_| ())
}

/// The last pipeline that ended on the branch a pull request targets, of the same
/// workflow and repository (its statuses go to the same place, its commit aside).
pub(crate) fn base_of<'a>(pipelines: &'a [Pipeline], pipeline: &Pipeline) -> Option<&'a Pipeline> {
    let branch = pipeline.base.as_deref()?;
    let place = crate::measured::place;
    let mine = place(pipeline)?;
    pipelines.iter().rev().find(|p| {
        p.id != pipeline.id
            && p.done
            && p.pull_request.is_none()
            && p.branch.as_deref() == Some(branch)
            && p.plan.name == pipeline.plan.name
            && place(p).as_deref() == Some(mine.as_str())
    })
}

/// How long a job took, when it ran.
fn took(job: &crate::Job) -> Option<std::time::Duration> {
    job.ended?.duration_since(job.started?).ok()
}

/// How long a pipeline took: from its first job that started to its last that ended.
fn lasted(pipeline: &Pipeline) -> Option<std::time::Duration> {
    let first = pipeline.jobs.iter().filter_map(|j| j.started).min()?;
    let last = pipeline.jobs.iter().filter_map(|j| j.ended).max()?;
    last.duration_since(first).ok()
}

fn passed(job: &crate::Job) -> bool {
    matches!(
        job.state,
        runix_runner::protocol::JobState::Done(runix_executor::Status::Passed)
    )
}

/// The comment of a pipeline that ended: its result and how long it took, each job,
/// the tests that failed, its artifacts, how it compares with the last pipeline of the
/// branch its pull request targets, and what the scans found.
pub(crate) fn comment_of(forge: &Forge, pipeline: &Pipeline, base: Option<&Pipeline>) -> String {
    use std::fmt::Write;
    let status = status_of(forge, pipeline);
    let mut out = marker(&pipeline.plan.name);
    let title = match &status.target {
        Some(link) => format!("[pipeline #{}]({link})", pipeline.id),
        None => format!("pipeline #{}", pipeline.id),
    };
    let word = status.description.splitn(3, ' ').nth(2).unwrap_or("");
    let total = lasted(pipeline)
        .map(|d| format!(" · {}", crate::ui::took(d)))
        .unwrap_or_default();
    let _ = write!(
        out,
        "\n### RUNIX · `{}` · {title} · {word}{total}\n\n| Job | Result | Duration | Tests | Coverage |\n|---|---|---|---|---|\n",
        pipeline.plan.name
    );
    let mut failed_tests = Vec::new();
    for (job, planned) in pipeline.jobs.iter().zip(&pipeline.plan.jobs) {
        let result = match &job.state {
            runix_runner::protocol::JobState::Done(s) => crate::replay::ended(s, planned),
            other => format!("{other:?}").to_lowercase(),
        };
        let t = runix_tests::summary(&job.tests);
        let tests = if t.passed + t.failed + t.skipped == 0 {
            "–".to_owned()
        } else {
            let mut parts = vec![format!("{} passed", t.passed)];
            if t.failed > 0 {
                parts.push(format!("{} failed", t.failed));
            }
            if t.skipped > 0 {
                parts.push(format!("{} skipped", t.skipped));
            }
            parts.join(", ")
        };
        let coverage = job.coverage.as_ref().map_or("–".to_owned(), |c| {
            format!("{:.1} % ({}/{} lines)", c.percent(), c.covered, c.lines)
        });
        let duration = took(job).map_or("–".to_owned(), crate::ui::took);
        let _ = writeln!(
            out,
            "| {} | {} | {duration} | {tests} | {coverage} |",
            planned.id,
            result.replace('|', "/")
        );
        failed_tests.extend(
            job.tests
                .iter()
                .filter(|c| c.outcome == runix_tests::Outcome::Failed)
                .map(|c| (planned.id.clone(), c)),
        );
    }
    // Of several jobs, the parts of one perhaps: none of them says what they cover.
    let reports = || pipeline.jobs.iter().filter_map(|j| j.coverage.as_ref());
    if reports().count() > 1
        && let Some(all) = Coverage::together(reports())
    {
        let _ = writeln!(
            out,
            "\n**Coverage**, the jobs together: {:.1} % ({}/{} lines)",
            all.percent(),
            all.covered,
            all.lines
        );
    }
    if !failed_tests.is_empty() {
        out.push_str("\n**Failed tests**\n\n");
        for (job, case) in failed_tests.iter().take(10) {
            let why = case
                .message
                .as_deref()
                .and_then(|m| m.lines().next())
                .map(|m| format!(" — {}", m.chars().take(200).collect::<String>()))
                .unwrap_or_default();
            let _ = writeln!(out, "- `{}::{}` ({job}){why}", case.suite, case.name);
        }
        if failed_tests.len() > 10 {
            let _ = writeln!(out, "- … and {} more", failed_tests.len() - 10);
        }
    }
    // What the jobs kept.
    let kept: Vec<String> = pipeline
        .jobs
        .iter()
        .zip(&pipeline.plan.jobs)
        .flat_map(|(j, p)| {
            j.artifacts.iter().map(move |a| {
                format!(
                    "`{}` ({}, {} file{}, {})",
                    a.name,
                    p.id,
                    a.files.len(),
                    if a.files.len() == 1 { "" } else { "s" },
                    crate::folders::bytes(a.size())
                )
            })
        })
        .collect();
    if !kept.is_empty() {
        let _ = writeln!(
            out,
            "
**Artifacts**: {}.",
            kept.join(", ")
        );
    }
    if let Some(changes) = &pipeline.changes {
        changes.summary(&mut out);
    }
    if let Some(branch) = &pipeline.base {
        compare(&mut out, forge, pipeline, branch, base);
    }
    if let Some(found) = crate::compliance::analysed(pipeline) {
        analysis(&mut out, &found, pipeline.base.as_deref(), base);
    }
    if let Some(mutants) = crate::compliance::mutants(pipeline) {
        unnoticed(&mut out, &mutants, pipeline.base.as_deref(), base);
    }
    measured(&mut out, pipeline);
    // The scans of the server: credentials in the logs and the artifacts.
    let in_logs: Vec<&str> = pipeline
        .jobs
        .iter()
        .zip(&pipeline.plan.jobs)
        .filter(|(j, _)| j.log.leaked())
        .map(|(_, p)| p.id.as_str())
        .collect();
    let in_artifacts: Vec<String> = pipeline
        .jobs
        .iter()
        .flat_map(|j| j.artifacts.iter())
        .filter(|a| !a.leaks.is_empty())
        .map(|a| a.name.clone())
        .collect();
    out.push_str("\n**Scans**: ");
    if in_logs.is_empty() && in_artifacts.is_empty() {
        out.push_str("no credential found in the logs and the artifacts.\n");
    } else {
        let mut said = Vec::new();
        if !in_logs.is_empty() {
            said.push(format!("in the log of {} (redacted)", in_logs.join(", ")));
        }
        if !in_artifacts.is_empty() {
            said.push(format!("in the artifacts {}", in_artifacts.join(", ")));
        }
        let _ = writeln!(out, "credentials found {}: to revoke.", said.join(" and "));
    }
    out
}

/// What its jobs measured: the measures that are not what they usually are on the branch it
/// is compared with, the worst first.
fn measured(out: &mut String, pipeline: &Pipeline) {
    use std::fmt::Write;
    let (mut all, mut compared) = (0, 0);
    for (_, measures) in crate::measured::of(pipeline) {
        all += measures.list.len() as u64 + measures.left_out;
        compared += measures.list.iter().filter(|m| m.before.is_some()).count();
    }
    if all == 0 {
        return;
    }
    let s = if all == 1 { "" } else { "s" };
    let _ = write!(out, "\n**Measures**: {all} measure{s}");
    let branch = pipeline.base.as_deref().or(pipeline.branch.as_deref());
    let Some(branch) = branch.filter(|_| compared > 0) else {
        out.push_str(", nothing to compare them with yet.\n");
        return;
    };
    let changed = crate::measured::changed(pipeline);
    let than = runix_tests::measures::NOTABLE;
    if changed.is_empty() {
        let _ = writeln!(
            out,
            "; none changed by {than} % or more against what `{branch}` usually gives."
        );
        return;
    }
    let worse = changed.iter().filter(|(_, _, worse)| *worse > 0.0).count();
    let _ = writeln!(
        out,
        "; {worse} worse and {} better, by {than} % or more, than what `{branch}` usually gives:\n",
        changed.len() - worse
    );
    for (job, measure, worse) in changed.iter().take(10) {
        let _ = writeln!(
            out,
            "- {} · `{}` ({job}): {}",
            if *worse > 0.0 { "worse" } else { "better" },
            measure.name.replace('`', "'"),
            measure.compared()
        );
    }
    if changed.len() > 10 {
        let _ = writeln!(out, "- … and {} more", changed.len() - 10);
    }
}

/// What the tests let through: the mutants none noticed that are not in the branch the
/// pull request targets, when that is known; or else the first.
fn unnoticed(
    out: &mut String,
    mutants: &runix_tests::mutants::Mutants,
    branch: Option<&str>,
    base: Option<&Pipeline>,
) {
    use std::fmt::Write;
    let _ = write!(out, "\n**Mutants**: {}", mutants.summary());
    let before = base.and_then(crate::compliance::mutants);
    let new = before.as_ref().and_then(|b| mutants.new_since(b));
    let shown: Vec<&runix_tests::mutants::Survivor> = match (new, branch) {
        (Some(new), Some(branch)) => {
            let _ = match new.len() {
                0 => writeln!(out, "; none that `{branch}` does not have."),
                n => writeln!(out, "; {n} not noticed that `{branch}` does not have:\n"),
            };
            new
        }
        _ if mutants.list.is_empty() => {
            out.push_str(".\n");
            Vec::new()
        }
        _ => {
            out.push_str(":\n\n");
            mutants.list.iter().collect()
        }
    };
    let quoted = |text: &str| format!("`{}`", text.replace('`', "'"));
    for survivor in shown.iter().take(10) {
        let _ = writeln!(
            out,
            "- {} · {}{}",
            quoted(&survivor.place()),
            quoted(&survivor.change),
            if survivor.unseen {
                " · no test runs it"
            } else {
                ""
            }
        );
    }
    if shown.len() > 10 {
        let _ = writeln!(out, "- … and {} more", shown.len() - 10);
    }
}

/// What the analyses of the code found: those that are not in the branch the pull request
/// targets, when that is known; or else the most serious.
fn analysis(
    out: &mut String,
    found: &runix_tests::sarif::Findings,
    branch: Option<&str>,
    base: Option<&Pipeline>,
) {
    use std::fmt::Write;
    let tools: Vec<&str> = found.tools.iter().map(String::as_str).collect();
    let _ = write!(
        out,
        "\n**Analysis of the code** ({}): {}",
        tools.join(", "),
        found.summary()
    );
    let before = base.and_then(crate::compliance::analysed);
    let new = before.and_then(|b| found.new_since(&b));
    let shown: Vec<&runix_tests::sarif::Finding> = match (&new, branch) {
        (Some(new), Some(branch)) => {
            let _ = match new.len() {
                0 => writeln!(out, "; none that `{branch}` does not have."),
                n => writeln!(out, "; {n} that `{branch}` does not have:\n"),
            };
            new.clone()
        }
        _ if found.list.is_empty() => {
            out.push_str(".\n");
            Vec::new()
        }
        _ => {
            out.push_str(":\n\n");
            found.list.iter().collect()
        }
    };
    // What a tool wrote stays text: no mention, no link, no picture.
    let quoted = |text: &str| format!("`{}`", text.replace('`', "'"));
    for finding in shown.iter().take(10) {
        let _ = writeln!(
            out,
            "- {} · {}{} ({})",
            finding.severity.name(),
            finding
                .place()
                .map_or(String::new(), |p| format!("{} · ", quoted(&p))),
            quoted(&finding.message.chars().take(200).collect::<String>()),
            quoted(&finding.rule)
        );
    }
    if shown.len() > 10 {
        let _ = writeln!(out, "- … and {} more", shown.len() - 10);
    }
}

/// How a pipeline compares with the last one of the branch its pull request targets:
/// the jobs it broke or fixed, the tests that fail here only, how long it took, and the
/// coverage.
fn compare(
    out: &mut String,
    forge: &Forge,
    pipeline: &Pipeline,
    branch: &str,
    base: Option<&Pipeline>,
) {
    use std::fmt::Write;
    fn job<'a>(p: &'a Pipeline, id: &str) -> Option<&'a crate::Job> {
        p.plan
            .jobs
            .iter()
            .position(|j| j.id == id)
            .map(|i| &p.jobs[i])
    }
    let Some(base) = base else {
        let _ = writeln!(
            out,
            "\n**Compared with `{branch}`**: no pipeline of it ended yet."
        );
        return;
    };
    let link = match &status_of(forge, base).target {
        Some(link) => format!("[pipeline #{}]({link})", base.id),
        None => format!("pipeline #{}", base.id),
    };
    let _ = writeln!(out, "\n**Compared with `{branch}`** ({link}):\n");
    let mut broken = Vec::new();
    let mut fixed = Vec::new();
    let mut new = Vec::new();
    for (j, planned) in pipeline.jobs.iter().zip(&pipeline.plan.jobs) {
        match job(base, &planned.id) {
            Some(before) if passed(before) && !passed(j) => broken.push(planned.id.as_str()),
            Some(before) if !passed(before) && passed(j) => fixed.push(planned.id.as_str()),
            Some(_) => {}
            None => new.push(planned.id.as_str()),
        }
    }
    let gone: Vec<&str> = base
        .plan
        .jobs
        .iter()
        .filter(|b| !pipeline.plan.jobs.iter().any(|j| j.id == b.id))
        .map(|b| b.id.as_str())
        .collect();
    if broken.is_empty() && fixed.is_empty() {
        out.push_str("- jobs: the same results\n");
    }
    if !broken.is_empty() {
        let _ = writeln!(out, "- failing here, passed there: {}", broken.join(", "));
    }
    if !fixed.is_empty() {
        let _ = writeln!(out, "- passing here, failed there: {}", fixed.join(", "));
    }
    if !new.is_empty() {
        let _ = writeln!(out, "- new jobs: {}", new.join(", "));
    }
    if !gone.is_empty() {
        let _ = writeln!(out, "- jobs no longer there: {}", gone.join(", "));
    }
    // Tests that fail here and did not there.
    let failing = |p: &Pipeline| -> std::collections::BTreeSet<String> {
        p.jobs
            .iter()
            .flat_map(|j| j.tests.iter())
            .filter(|c| c.outcome == runix_tests::Outcome::Failed)
            .map(|c| format!("{}::{}", c.suite, c.name))
            .collect()
    };
    let before = failing(base);
    let now = failing(pipeline);
    let started: Vec<&String> = now.difference(&before).collect();
    let stopped = before.difference(&now).count();
    if !started.is_empty() {
        let shown: Vec<String> = started.iter().take(5).map(|t| format!("`{t}`")).collect();
        let _ = writeln!(
            out,
            "- tests failing here only: {}{}",
            shown.join(", "),
            if started.len() > 5 {
                format!(" and {} more", started.len() - 5)
            } else {
                String::new()
            }
        );
    }
    if stopped > 0 {
        let _ = writeln!(
            out,
            "- tests that failed there and pass or are gone here: {stopped}"
        );
    }
    if let (Some(here), Some(there)) = (lasted(pipeline), lasted(base)) {
        let (h, t) = (here.as_secs_f64(), there.as_secs_f64());
        // Nothing is told of a difference too small to be written.
        let change = if crate::ui::took(here) == crate::ui::took(there) {
            let _ = writeln!(out, "- duration: the same ({})", crate::ui::took(here));
            None
        } else if t > 0.0 {
            Some(format!(", {:+.0} %", (h - t) / t * 100.0))
        } else {
            Some(String::new())
        };
        let sign = if here >= there { "+" } else { "−" };
        if let Some(change) = change {
            let _ = writeln!(
                out,
                "- duration: {} against {} ({sign}{}{change})",
                crate::ui::took(here),
                crate::ui::took(there),
                crate::ui::took(here.abs_diff(there))
            );
        }
    }
    // The parts of a job (`parallel:`) are not the same ones from run to run: together.
    let covered = |of: &Pipeline, planned: &PlannedJob| {
        let jobs = of.jobs.iter().zip(&of.plan.jobs);
        let same = jobs.filter(|(_, p)| match planned.shard {
            Some(_) => p.job == planned.job && p.shard.is_some(),
            None => p.id == planned.id,
        });
        Coverage::together(same.filter_map(|(j, _)| j.coverage.as_ref()))
    };
    let mut told = std::collections::BTreeSet::new();
    for planned in &pipeline.plan.jobs {
        let name = planned.shard.map_or(&planned.id, |_| &planned.job);
        if !told.insert(name) {
            continue;
        }
        if let (Some(c), Some(b)) = (covered(pipeline, planned), covered(base, planned)) {
            let _ = writeln!(
                out,
                "- coverage of {name}: {:.1} % against {:.1} % ({:+.1})",
                c.percent(),
                b.percent(),
                c.percent() - b.percent()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_the_statuses_go() {
        assert_eq!(
            status_url(
                Some("https://api.github.com/repos/acme/app/statuses/{sha}"),
                Some("https://api.github.com/repos/acme/app"),
                "abc"
            )
            .as_deref(),
            Some("https://api.github.com/repos/acme/app/statuses/abc")
        );
        assert_eq!(
            status_url(
                None,
                Some("https://git.example.org/api/v1/repos/acme/app"),
                "abc"
            )
            .as_deref(),
            Some("https://git.example.org/api/v1/repos/acme/app/statuses/abc")
        );
        assert_eq!(
            status_url(None, Some("https://example.org/acme/app"), "abc"),
            None
        );
    }
}

#[cfg(test)]
mod delivery {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answers each request with the next of `codes`, and gives when it came.
    fn forge(codes: &[u16]) -> (String, std::sync::mpsc::Receiver<std::time::Instant>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let codes = codes.to_vec();
        std::thread::spawn(move || {
            for code in codes {
                let (mut stream, _) = listener.accept().unwrap();
                let mut text = Vec::new();
                let mut buffer = [0; 4096];
                while !text.ends_with(b"}") {
                    let n = stream.read(&mut buffer).unwrap();
                    text.extend_from_slice(&buffer[..n]);
                    if n == 0 {
                        break;
                    }
                }
                let _ = tx.send(std::time::Instant::now());
                write!(
                    stream,
                    "HTTP/1.1 {code} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                )
                .unwrap();
            }
        });
        (address, rx)
    }

    #[test]
    fn a_forge_that_is_down_is_asked_again_and_holds_back_no_other() {
        let settings = Forge {
            token: Some("t".into()),
            ..Forge::default()
        };
        let to = |address: &str| {
            let status = Status {
                state: "success",
                description: "passed".into(),
                context: "runix/main".into(),
                target: None,
            };
            send(
                &settings,
                &format!("{address}/repos/a/b/statuses/1"),
                status,
            );
        };
        // Down for good, down twice, and one that answers.
        to("http://127.0.0.1:1");
        let (twice, asked) = forge(&[503, 429, 201]);
        let (well, at_once) = forge(&[201]);
        let started = std::time::Instant::now();
        to(&twice);
        to(&well);
        let wait = Duration::from_secs(20);
        assert!(at_once.recv_timeout(wait).unwrap() - started < Duration::from_secs(1));
        let times: Vec<_> = (0..3).map(|_| asked.recv_timeout(wait).unwrap()).collect();
        assert!(times[2] - times[0] >= Duration::from_secs(3));

        // Refused for good: not asked again. Down for too long: tried once.
        let refuse = |later| {
            move || {
                Err(Refused {
                    why: "no".into(),
                    later,
                })
            }
        };
        let started = std::time::Instant::now();
        assert!(until_taken(&mut None, refuse(false)).is_err());
        if let Some(long_ago) = started.checked_sub(PATIENCE) {
            assert!(until_taken(&mut Some(long_ago), refuse(true)).is_err());
        }
        assert!(started.elapsed() < Duration::from_millis(500));
    }
}
