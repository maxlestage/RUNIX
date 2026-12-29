//! Several RUNIX nodes on one database: one leads and serves, the others stand by.
//!
//! The leader holds an advisory lock of PostgreSQL on a connection of its own. A node
//! on standby answers 503 (saying which node leads) and tries to take the lock every
//! half second: when the leader dies, its connection closes, PostgreSQL releases the
//! lock, a standby takes it, loads the state from the database, and serves. A leader
//! whose lock connection stops answering stops serving at once (it may no longer be
//! the leader). The agents, given every node (`--server URL,URL…`), go to the one that
//! answers, and deliver there what waited (see the recovery of the agent).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use runix_auth::Identity;
use runix_db::{Db, Leadership};
use runix_runner::protocol::{self, NodeView};
use tower::ServiceExt;

use crate::Config;

/// This node: its name in the cluster, and the address the others and the agents
/// reach it at.
#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub address: String,
}

struct Cluster {
    node: Node,
    config: Config,
    url: String,
    db: Db,
    /// The routes of the server, while this node leads, and what tells it that it no
    /// longer does.
    active: RwLock<Option<(Router, Arc<AtomicBool>)>>,
    /// The limits per address, of the routes of this node and of those of the server
    /// while it leads.
    guard: Arc<std::sync::Mutex<crate::guard::Guard>>,
}

/// How often a node says it is there, checks its lock, or tries to take it.
const TICK: Duration = Duration::from_millis(500);

/// How long a leader may take to see that its lock is gone.
const SEES: Duration = Duration::from_secs(2);

/// The routes of a node of a cluster on the database at `url`: it serves once it
/// leads, and stands by until then.
pub async fn node(config: Config, url: &str, node: Node) -> Result<Router, runix_db::Error> {
    let db = Db::connect(url).await?;
    let cluster = Arc::new(Cluster {
        node,
        config,
        url: url.to_owned(),
        db,
        active: RwLock::new(None),
        guard: Default::default(),
    });
    tokio::spawn(elect(cluster.clone()));
    Ok(Router::new()
        .route(
            protocol::NODES,
            get(nodes)
                .layer(axum::middleware::from_fn_with_state(cluster.clone(), limit))
                .layer(axum::middleware::from_fn_with_state(
                    cluster.config.policy.proxies.clone(),
                    crate::proxies::seen_through,
                )),
        )
        .fallback(dispatch)
        .with_state(cluster))
}

/// The limits of the server, around what a node answers itself with a token.
async fn limit(State(cluster): State<Arc<Cluster>>, request: Request, next: Next) -> Response {
    crate::guard::limited(&cluster.guard, cluster.config.limits, request, next).await
}

fn leads(cluster: &Cluster) -> bool {
    cluster.active.read().is_ok_and(|a| a.is_some())
}

/// The state served from now on; that of before is told so: its tasks and what it still
/// has open (events, logs followed) end, and it writes and deletes nothing more.
fn set(cluster: &Cluster, server: Option<(Router, Arc<AtomicBool>)>) {
    if let Ok(mut active) = cluster.active.write()
        && let Some((_, retired)) = std::mem::replace(&mut *active, server)
    {
        retired.store(true, Ordering::Relaxed);
    }
}

/// Waits until the leader of before stopped: it said so, or it said nothing for longer
/// than it takes to see that its lock is gone. Were its connection cut and not itself, it
/// would still write what the state loaded here would not have.
async fn alone(cluster: &Cluster) {
    let started = tokio::time::Instant::now();
    while started.elapsed() < SEES + 2 * TICK {
        let other = cluster.db.nodes().await.is_ok_and(|nodes| {
            nodes.iter().any(|n| {
                n.name != cluster.node.name && n.role == "leader" && n.seen < SEES + 2 * TICK
            })
        });
        if !other {
            return;
        }
        tokio::time::sleep(TICK / 5).await;
    }
}

async fn elect(cluster: Arc<Cluster>) {
    let mut leadership: Option<Leadership> = None;
    loop {
        match &mut leadership {
            Some(held) => {
                let alive = tokio::time::timeout(SEES, held.held())
                    .await
                    .unwrap_or(false);
                if !alive {
                    // Perhaps no longer the leader: stop serving now.
                    set(&cluster, None);
                    leadership = None;
                    tracing::warn!("node {}: lost the lead, standing by", cluster.node.name);
                }
            }
            None => {
                if let Ok(Ok(Some(taken))) =
                    tokio::time::timeout(Duration::from_secs(5), Leadership::take(&cluster.url))
                        .await
                {
                    // The state as the previous leader left it.
                    alone(&cluster).await;
                    let retired = Arc::new(AtomicBool::new(false));
                    match crate::open_with(
                        cluster.config.clone(),
                        cluster.db.clone(),
                        cluster.guard.clone(),
                        retired.clone(),
                    )
                    .await
                    {
                        Ok(router) => {
                            set(&cluster, Some((router, retired)));
                            leadership = Some(taken);
                            tracing::info!("node {}: leads", cluster.node.name);
                        }
                        Err(e) => {
                            tracing::error!(
                                "node {}: cannot load the state: {e}",
                                cluster.node.name
                            )
                        }
                    }
                }
            }
        }
        let role = if leads(&cluster) { "leader" } else { "standby" };
        let _ = cluster
            .db
            .node_seen(&cluster.node.name, &cluster.node.address, role)
            .await;
        tokio::time::sleep(TICK).await;
    }
}

async fn views(cluster: &Cluster) -> Vec<NodeView> {
    cluster
        .db
        .nodes()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|n| NodeView {
            online: n.seen < Duration::from_secs(5),
            name: n.name,
            address: n.address,
            role: n.role,
            seen: n.seen.as_secs(),
            up: n.up.as_secs(),
        })
        .collect()
}

/// Who sent the request: a token the nodes start with, or a named one, as the database has
/// it (a node on standby holds nothing else). A valid token is never a failed
/// authentication: those lock the address out of the whole node.
async fn caller(cluster: &Cluster, headers: &HeaderMap) -> Result<Identity, crate::Refusal> {
    let nobody = || crate::refuse(StatusCode::UNAUTHORIZED, "a token of the server is needed");
    let given = crate::hash(&crate::bearer(headers).ok_or_else(nobody)?);
    if cluster.config.starts_with(&given) {
        return Ok(Identity::server());
    }
    let unknown = |e: runix_db::Error| {
        crate::refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("the database does not say whose token it is: {e}"),
        )
    };
    let named = crate::access::loaded(cluster.db.tokens().await.map_err(unknown)?);
    let teams = cluster.db.teams().await.map_err(unknown)?;
    crate::access::holder(&named, &teams, &given).ok_or_else(nobody)
}

/// `GET /api/v1/nodes`: answered by any node, leader or not.
async fn nodes(State(cluster): State<Arc<Cluster>>, headers: HeaderMap) -> Response {
    match caller(&cluster, &headers).await {
        Err(refusal) => refusal.into_response(),
        Ok(who) if !who.role.can(runix_auth::Permission::Read) => crate::refuse(
            StatusCode::FORBIDDEN,
            format!(
                "the token `{}` ({}) may not read this: it needs the `read` permission",
                who.name, who.role
            ),
        )
        .into_response(),
        // The nodes belong to every project, as the agents do.
        Ok(who) if !who.projects.is_empty() => crate::refuse(
            StatusCode::FORBIDDEN,
            format!(
                "the token `{}` is limited to the projects {}: it reaches only their pipelines",
                who.name,
                who.projects.join(", ")
            ),
        )
        .into_response(),
        Ok(_) => Json(views(&cluster).await).into_response(),
    }
}

/// Everything else: served while this node leads; on standby, 503 and who leads.
async fn dispatch(State(cluster): State<Arc<Cluster>>, request: Request) -> Response {
    let active = cluster.active.read().ok().and_then(|a| a.clone());
    if let Some((router, retired)) = active {
        let response = match router.oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        // Stopped meanwhile: what it answered may not be what the next leader has.
        return if retired.load(Ordering::Relaxed) && response.status().is_success() {
            crate::away()
        } else {
            response
        };
    }
    let leader = views(&cluster)
        .await
        .into_iter()
        .find(|n| n.role == "leader" && n.online);
    let why = match leader {
        Some(l) => format!(
            "node {} stands by: node {} leads, at {}",
            cluster.node.name, l.name, l.address
        ),
        None => format!("node {} stands by: no node leads yet", cluster.node.name),
    };
    let mut response = crate::refuse(StatusCode::SERVICE_UNAVAILABLE, why).into_response();
    response
        .headers_mut()
        .insert("retry-after", axum::http::HeaderValue::from_static("1"));
    response
}
