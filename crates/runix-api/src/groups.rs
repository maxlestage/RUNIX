//! What the server changes of the machines, without a shell on them: the tags, the
//! reservations, the group and the capacity of an agent, and the runner groups, machines
//! reserved or paused together, which a job asks for by name as a pool. Kept apart from
//! what each machine registered, so that one registered again keeps them, and one given
//! back is what its machine says again. The server alone places by them: nothing is sent to
//! the agents, whatever their version.
//!
//! A machine and its group may both be reserved: it takes only the jobs both accept, so a
//! group never opens a machine its owner reserved.
//!
//! Whoever manages runners for some projects only (a token limited to `acme/*`) manages
//! the machines and the groups reserved to these, and opens none of them to others. The
//! rest does not exist for it.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use runix_auth::Identity;
use runix_db::GroupRow;
use runix_runner::protocol::{
    AgentSettings, AgentView, RunnerGroup, SetAgent, SetRunnerGroup, Tools,
};
use runix_runner_agent::Profile;

use crate::{Agent, Inner, Refusal, Shared, access, refuse};

/// What a machine registered of what the server may change.
#[derive(Clone)]
pub(crate) struct Offered {
    pub(crate) tags: Vec<String>,
    pub(crate) pools: Vec<String>,
    pub(crate) capacity: usize,
    pub(crate) organisations: Vec<String>,
    pub(crate) projects: Vec<String>,
}

impl Offered {
    pub(crate) fn of(
        profile: &Profile,
        capacity: usize,
        organisations: &[String],
        projects: &[String],
    ) -> Offered {
        Offered {
            tags: profile.tags.clone(),
            pools: profile.pools.clone(),
            capacity,
            organisations: organisations.to_vec(),
            projects: projects.to_vec(),
        }
    }
}

/// Whether what is reserved so takes the jobs of `project` (`acme/api`).
fn accepts(organisations: &[String], projects: &[String], project: &str) -> bool {
    let organisation = project.split('/').next().unwrap_or_default();
    (organisations.is_empty() && projects.is_empty())
        || organisations.iter().any(|o| o == organisation)
        || (!projects.is_empty() && runix_auth::covers(projects, project))
}

/// Why machines reserved to all of these at once (those of the machine, those of its
/// group) are not for `who` alone to manage, if they are not: one limited to some projects
/// would give them, or take from them, the jobs of others.
fn outside(who: &Identity, reservations: &[(&[String], &[String])]) -> Option<String> {
    let mut reserved = reservations
        .iter()
        .filter(|(o, p)| !o.is_empty() || !p.is_empty())
        .peekable();
    if reserved.peek().is_none() {
        return access::outside(who, &[], &[]);
    }
    reserved.find_map(|(o, p)| access::outside(who, o, p))
}

impl Agent {
    /// What it takes, from what its machine registered, what the server changed of it and
    /// its group: to do again whenever one of them changes.
    pub(crate) fn set_up(&mut self, groups: &[Arc<GroupRow>]) {
        let (offered, set) = (&self.offered, &self.settings);
        self.profile.tags = set.tags.as_ref().unwrap_or(&offered.tags).clone();
        // Its machine may offer less than when it was set.
        self.capacity = set
            .capacity
            .map_or(offered.capacity, |c| c.min(offered.capacity));
        self.organisations = set
            .organisations
            .as_ref()
            .unwrap_or(&offered.organisations)
            .clone();
        self.projects = set.projects.as_ref().unwrap_or(&offered.projects).clone();
        self.group = set
            .group
            .as_ref()
            .and_then(|name| groups.iter().find(|g| g.name == *name))
            .cloned();
        // The name of its group is a pool it is in, as those it joins by what it is.
        self.profile.pools.clone_from(&offered.pools);
        if let Some(group) = &self.group
            && !self.profile.pools.contains(&group.name)
        {
            self.profile.pools.push(group.name.clone());
        }
    }

    /// Its machine runs these tools now: whether that changed. Its pools follow, those it
    /// is in by what it can run; [`Agent::set_up`] comes next.
    pub(crate) fn runs_now(&mut self, tools: Tools) -> bool {
        let before = &self.profile.capabilities;
        if *before == tools.capabilities && self.profile.simulators == tools.simulators {
            return false;
        }
        let known = |name: &str| before.iter().find(|c| c.name == name);
        let changed: Vec<String> = tools
            .capabilities
            .iter()
            .filter(|c| known(&c.name) != Some(*c))
            // It never had it, and said why otherwise.
            .filter(|c| c.available || known(&c.name).is_some_and(|k| k.available))
            .map(|c| {
                format!(
                    "{}: {}{}",
                    c.name,
                    if c.available { "" } else { "gone: " },
                    c.detail
                )
            })
            .collect();
        self.offered.pools = runix_runner_agent::pools_after(
            &self.profile.machine.platform,
            &self.offered.pools,
            before,
            &tools.capabilities,
        );
        self.profile.capabilities = tools.capabilities;
        self.profile.simulators = tools.simulators;
        self.stored = false;
        if !changed.is_empty() {
            self.note(format!("its tools changed: {}", changed.join(" · ")));
        }
        true
    }

    /// The organisations and projects of its reservation, then those of its group.
    fn reservations(&self) -> [(&[String], &[String]); 2] {
        let of_group: (&[String], &[String]) = self
            .group
            .as_ref()
            .map_or((&[], &[]), |g| (&g.organisations, &g.projects));
        [(&self.organisations, &self.projects), of_group]
    }

    /// It is reserved to some organisations or projects, itself or by its group.
    pub(crate) fn reserved(&self) -> bool {
        self.reservations()
            .iter()
            .any(|(o, p)| !o.is_empty() || !p.is_empty())
    }

    /// Its reservation and that of its group both take the jobs of `project`.
    pub(crate) fn accepts(&self, project: &str) -> bool {
        self.reservations()
            .iter()
            .all(|(o, p)| accepts(o, p, project))
    }

    /// It is reserved to `organisation`, or to projects of it.
    pub(crate) fn reserved_to(&self, organisation: &str) -> bool {
        self.reservations().iter().any(|(o, p)| {
            o.iter().any(|o| o == organisation)
                || p.iter()
                    .any(|p| runix_auth::organisation_of(p) == organisation)
        })
    }

    /// Its group, when it is paused.
    pub(crate) fn paused_group(&self) -> Option<&str> {
        self.group
            .as_ref()
            .filter(|g| g.paused)
            .map(|g| g.name.as_str())
    }

    /// It takes no new job: it is paused or in quarantine, or its group is paused.
    pub(crate) fn on_pause(&self) -> bool {
        self.paused || self.settings.quarantine.is_some() || self.paused_group().is_some()
    }

    /// Whether `who`, who manages runners, manages this one: all of them, or those reserved
    /// to its projects when it is limited to some.
    pub(crate) fn managed_by(&self, who: &Identity) -> bool {
        outside(who, &self.reservations()).is_none()
    }
}

/// `PUT /api/v1/agents/{agent}`: the tags, the reservations, the group and the capacity of
/// an agent, changed at once and kept; only those named change.
pub(crate) async fn set_agent(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(agent): Path<String>,
    Json(set): Json<SetAgent>,
) -> Response {
    match agent_set(&server, &headers, &agent, set).await {
        Ok(view) => Json(view).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn agent_set(
    server: &Shared,
    headers: &HeaderMap,
    agent: &str,
    set: SetAgent,
) -> Result<AgentView, Refusal> {
    let who = access::caller(server, headers)?;
    if set == SetAgent::default() {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "nothing to change: name tags, organisations, projects, group or capacity",
        ));
    }
    let mut guard = server.inner.lock().await;
    let inner = &mut *guard;
    let i = crate::runners::find(inner, &who, agent)?;
    let (settings, changed) = change(inner, &who, i, set)?;
    if let Some(db) = &server.db {
        let mut row = inner.agents[i].row();
        row.settings = settings.clone();
        db.save_agent(&row)
            .await
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    let one = &mut inner.agents[i];
    one.settings = settings;
    one.set_up(&inner.groups);
    one.note(format!("set from the server: {}", changed.join("; ")));
    // The jobs that wait may have a machine now, or no longer one.
    inner.explain();
    server.persist(inner).await;
    let taken = crate::room::taken_by(&inner.agents[i], &inner.pipelines);
    Ok(crate::agent_view(&inner.agents[i], taken))
}

/// The settings of the agent `i` once `set` is applied, and what changes, in words.
fn change(
    inner: &Inner,
    who: &Identity,
    i: usize,
    set: SetAgent,
) -> Result<(AgentSettings, Vec<String>), Refusal> {
    let one = &inner.agents[i];
    let mut settings = one.settings.clone();
    let mut changed = Vec::new();
    let mut say = |what: &str, value: Option<&[String]>| {
        changed.push(match value {
            None => format!("{what} as its machine registered"),
            Some([]) => format!("{what} none"),
            Some(all) => format!("{what} {}", all.join(", ")),
        });
    };
    if let Some(tags) = set.tags {
        settings.tags = tags
            .map(|t| runix_runner_agent::tags(&t))
            .transpose()
            .map_err(|e| refuse(StatusCode::BAD_REQUEST, e))?;
        say("tags", settings.tags.as_deref());
    }
    if let Some(organisations) = set.organisations {
        settings.organisations = organisations
            .map(|o| access::organisations(&o))
            .transpose()?;
        say("organisations", settings.organisations.as_deref());
    }
    if let Some(projects) = set.projects {
        settings.projects = projects.map(|p| access::projects(&p)).transpose()?;
        say("projects", settings.projects.as_deref());
    }
    if let Some(group) = set.group {
        if let Some(name) = &group
            && !inner
                .groups
                .iter()
                .any(|g| g.name == *name && manages(who, g))
        {
            return Err(refuse(
                StatusCode::BAD_REQUEST,
                format!("no runner group {name}: `runix agent group set {name}` makes it"),
            ));
        }
        settings.group = group;
        changed.push(match &settings.group {
            Some(name) => format!("group {name}"),
            None => "in no group".into(),
        });
    }
    if let Some(capacity) = set.capacity {
        let offered = one.offered.capacity;
        match capacity {
            Some(0) => {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    "a capacity of at least 1: `runix agent pause` gives it no job",
                ));
            }
            Some(n) if n > offered => {
                return Err(refuse(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "{} takes {offered} at once at most, as its machine registered: for more, change --capacity on that machine",
                        one.name
                    ),
                ));
            }
            _ => {}
        }
        settings.capacity = capacity;
        changed.push(match capacity {
            Some(n) => format!("capacity {n}"),
            None => format!("capacity {offered}, as its machine registered"),
        });
    }
    // As it would be then: whoever is limited to some projects opens it to no other.
    let mut then = [
        (
            settings
                .organisations
                .as_deref()
                .unwrap_or(&one.offered.organisations),
            settings
                .projects
                .as_deref()
                .unwrap_or(&one.offered.projects),
        ),
        (&[][..], &[][..]),
    ];
    if let Some(group) = inner
        .groups
        .iter()
        .find(|g| Some(&g.name) == settings.group.as_ref())
    {
        then[1] = (&group.organisations, &group.projects);
    }
    if let Some(wrong) = outside(who, &then) {
        return Err(limited(who, &wrong));
    }
    Ok((settings, changed))
}

fn limited(who: &Identity, wrong: &str) -> Refusal {
    refuse(
        StatusCode::FORBIDDEN,
        format!(
            "the token `{}` is limited to the projects {}: {wrong}. It manages only machines and groups reserved to its projects",
            who.name,
            who.projects.join(", ")
        ),
    )
}

/// Whether `who`, who manages runners, manages this group.
fn manages(who: &Identity, group: &GroupRow) -> bool {
    access::outside(who, &group.organisations, &group.projects).is_none()
}

/// Where the group `name` is, when `who` manages it: that of others is not there.
fn find(inner: &Inner, who: &Identity, name: &str) -> Result<usize, Refusal> {
    inner
        .groups
        .iter()
        .position(|g| g.name == name && manages(who, g))
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, format!("no runner group {name}")))
}

fn view(inner: &Inner, who: &Identity, group: &GroupRow) -> RunnerGroup {
    let agents: Vec<&Agent> = members(inner, &group.name)
        .filter(|a| a.managed_by(who))
        .collect();
    RunnerGroup {
        name: group.name.clone(),
        organisations: group.organisations.clone(),
        projects: group.projects.clone(),
        paused: group.paused,
        online: agents.iter().filter(|a| a.online).count(),
        running: agents.iter().map(|a| a.running.len()).sum(),
        capacity: agents.iter().map(|a| a.capacity).sum(),
        agents: agents.into_iter().map(|a| a.name.clone()).collect(),
    }
}

fn members<'a>(inner: &'a Inner, name: &'a str) -> impl Iterator<Item = &'a Agent> {
    inner
        .agents
        .iter()
        .filter(move |a| a.settings.group.as_deref() == Some(name))
}

/// `GET /api/v1/runner-groups`: the groups, by name, with their machines.
pub(crate) async fn list(State(server): State<Shared>, headers: HeaderMap) -> Response {
    let who = match access::caller(&server, &headers) {
        Ok(who) => who,
        Err(refusal) => return refusal.into_response(),
    };
    let mut inner = server.inner.lock().await;
    inner.sweep(server.config.offline_after);
    inner.explain();
    server.persist(&mut inner).await;
    let groups: Vec<RunnerGroup> = inner
        .groups
        .iter()
        .filter(|g| manages(&who, g))
        .map(|g| view(&inner, &who, g))
        .collect();
    Json(groups).into_response()
}

/// `PUT /api/v1/runner-groups/{name}`: a group made, or reserved to others than it was;
/// paused, it stays so.
pub(crate) async fn set(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(set): Json<SetRunnerGroup>,
) -> Response {
    match group_set(&server, &headers, name, set).await {
        Ok((code, group)) => (code, Json(group)).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn group_set(
    server: &Shared,
    headers: &HeaderMap,
    name: String,
    set: SetRunnerGroup,
) -> Result<(StatusCode, RunnerGroup), Refusal> {
    let who = access::caller(server, headers)?;
    if !runix_auth::valid_name(&name) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "a group name is in lowercase letters, digits, `-`, `_` and `.` (64 at most)",
        ));
    }
    if runix_runner_agent::POOLS.contains(&name.as_str()) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            format!("{name} is a pool machines join by what they are: name the group otherwise"),
        ));
    }
    let organisations = access::organisations(&set.organisations)?;
    let projects = access::projects(&set.projects)?;
    if let Some(wrong) = access::outside(&who, &organisations, &projects) {
        return Err(limited(&who, &wrong));
    }
    let mut guard = server.inner.lock().await;
    let inner = &mut *guard;
    let before = inner.groups.iter().find(|g| g.name == name);
    if before.is_some_and(|g| !manages(&who, g)) {
        return Err(refuse(
            StatusCode::CONFLICT,
            format!("the name {name} is taken: name the group otherwise"),
        ));
    }
    let code = if before.is_some() {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    let group = GroupRow {
        paused: before.is_some_and(|g| g.paused),
        name,
        organisations,
        projects,
    };
    let view = keep(server, inner, &who, group).await?;
    Ok((code, view))
}

/// A group as it is now: written, then in force for its machines and the jobs that wait.
async fn keep(
    server: &Shared,
    inner: &mut Inner,
    who: &Identity,
    group: GroupRow,
) -> Result<RunnerGroup, Refusal> {
    if let Some(db) = &server.db {
        db.save_group(&group)
            .await
            .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    let group = Arc::new(group);
    inner.groups.retain(|g| g.name != group.name);
    inner.groups.push(group.clone());
    inner.groups.sort_by(|a, b| a.name.cmp(&b.name));
    for one in &mut inner.agents {
        if one.settings.group.as_ref() == Some(&group.name) {
            one.set_up(&inner.groups);
        }
    }
    inner.explain();
    server.persist(inner).await;
    Ok(view(inner, who, &group))
}

/// `POST /api/v1/runner-groups/{name}/pause`: its machines take no new job, and finish
/// those they run.
pub(crate) async fn pause(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    set_paused(&server, &headers, &name, true).await
}

/// `POST /api/v1/runner-groups/{name}/resume`: they take jobs again, but those paused
/// themselves.
pub(crate) async fn resume(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    set_paused(&server, &headers, &name, false).await
}

async fn set_paused(server: &Shared, headers: &HeaderMap, name: &str, paused: bool) -> Response {
    let turned = async {
        let who = access::caller(server, headers)?;
        let mut guard = server.inner.lock().await;
        let inner = &mut *guard;
        let i = find(inner, &who, name)?;
        let was = inner.groups[i].paused;
        let group = GroupRow {
            paused,
            ..(*inner.groups[i]).clone()
        };
        let view = keep(server, inner, &who, group).await?;
        if was != paused {
            for one in &mut inner.agents {
                if one.settings.group.as_deref() == Some(name) {
                    one.note(if paused {
                        format!("its group {name} is paused: it takes no new job")
                    } else {
                        format!("its group {name} is resumed")
                    });
                }
            }
        }
        Ok::<_, Refusal>(view)
    };
    match turned.await {
        Ok(view) => Json(view).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// `DELETE /api/v1/runner-groups/{name}`: removed, once it has no machine left: what it
/// kept others from would be open to them.
pub(crate) async fn remove(
    State(server): State<Shared>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let removed = async {
        let who = access::caller(&server, &headers)?;
        let mut inner = server.inner.lock().await;
        let i = find(&inner, &who, &name)?;
        let machines = members(&inner, &name).count();
        if machines > 0 {
            return Err(refuse(
                StatusCode::CONFLICT,
                format!(
                    "{machines} machine{} in {name}: take {} out first (`runix agent set NAME --reset group`)",
                    if machines == 1 { " is" } else { "s are" },
                    if machines == 1 { "it" } else { "them" }
                ),
            ));
        }
        if let Some(db) = &server.db {
            db.delete_group(&name)
                .await
                .map_err(|e| refuse(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        let group = inner.groups.remove(i);
        Ok(view(&inner, &who, &group))
    };
    match removed.await {
        Ok(view) => Json(view).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}
