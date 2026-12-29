//! The agents that wait for a job: `POST /api/v1/agents/jobs/next` with a `wait` is
//! answered at once when a job becomes ready for the agent, and after that time
//! otherwise.
//!
//! The requests wait without the lock of the server, and none of them looks for a job by
//! itself: one task looks for all of them, once something changed ([`Waits::look`]) and
//! every [`TICK`] for what changes with time alone (a job that waited long enough for
//! room, an agent not heard from any more), and wakes only the agents a job would go to.
//! What it finds is no promise: the request looks again, under the lock, and waits on when
//! the job went elsewhere.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use runix_runner::protocol::{JobState, Task};
use runix_scheduler::{Known, Need, Placement, Slot, Taken};
use runix_workflow::Execution;
use tokio::sync::{Notify, watch};

use crate::{
    Agent, Inner, Server, among, is_simulated, job_key, over_quota, ready, room,
    running_by_organisation,
};

/// The longest a request waits, whatever its agent accepts: a proxy in front of the server
/// may cut one that says nothing for 30 seconds.
const LONGEST: Duration = Duration::from_secs(25);

/// How often what changes with time alone is looked at, while an agent waits.
const TICK: Duration = Duration::from_secs(1);

/// How long a request woken for nothing is left alone at first: twice as long each time,
/// up to [`TICK`].
const AGAIN: Duration = Duration::from_millis(20);

/// Set once this process stops serving: nothing waits any more, or it would wait for them.
static STOPPING: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(false));

/// The server stops: the requests that wait are answered now.
pub(crate) fn stop() {
    STOPPING.send_replace(true);
}

/// How long a request of an agent that accepts to wait `asked` seconds waits. Not as long
/// as an agent may say nothing: one whose machine died while it waited is not given a job
/// long after.
pub(crate) fn longest(asked: u64, offline_after: Duration) -> Duration {
    Duration::from_secs(asked)
        .min(LONGEST)
        .min(offline_after / 2)
}

/// How long an agent whose requests wait may have none, and say nothing, before no job is
/// kept for it: it asks anew as soon as one is answered. Its machine stopped, most often,
/// long before it is taken to be offline.
const AWAY: Duration = Duration::from_secs(3);

/// Since when an agent has no request that waits, if it ever had one.
#[derive(Default)]
pub(crate) struct Asks(Mutex<Option<Instant>>);

impl Asks {
    /// Of an agent this server has not heard from yet: it is there once it asks.
    pub(crate) fn none_yet() -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some(Instant::now()))))
    }

    fn set(&self, none_since: Option<Instant>) {
        if let Ok(mut since) = self.0.lock() {
            *since = none_since;
        }
    }

    /// Whether its agent, `last_seen` then, is not there to be given a job.
    pub(crate) fn away(&self, last_seen: Instant) -> bool {
        self.0
            .lock()
            .is_ok_and(|since| since.is_some_and(|t| t.max(last_seen).elapsed() > AWAY))
    }
}

/// The requests that wait.
#[derive(Default)]
pub(crate) struct Waits {
    /// By the order of registration of their agent: one each, the last it sent.
    waiting: Mutex<HashMap<u64, Waiting>>,
    asked: AtomicU64,
    /// Something changed that a job may go to one of them for.
    changed: Notify,
    /// A task looks for them ([`schedule`]).
    looked_for: AtomicBool,
}

struct Waiting {
    request: u64,
    told: Arc<Told>,
    /// Woken for nothing: not before.
    after: Instant,
}

#[derive(Default)]
struct Told {
    woken: Notify,
    over: AtomicBool,
}

/// A request of an agent for a job. Dropped, answered or its client gone, nothing is
/// handed to it.
pub(crate) struct Ask {
    waits: Arc<Waits>,
    /// Its agent, by its order of registration: the secret it came with may be renewed
    /// meanwhile.
    pub(crate) agent: u64,
    request: u64,
    told: Arc<Told>,
    asks: Arc<Asks>,
    /// How many times it was woken for nothing.
    nothing: u32,
}

impl Waits {
    /// Something changed: whether a job is ready for an agent that waits is looked at.
    pub(crate) fn look(&self) {
        // Nobody waits: a request that comes later sees what changed by itself.
        if self.waiting.lock().is_ok_and(|w| w.is_empty()) {
            return;
        }
        self.changed.notify_one();
    }

    /// A request of `agent`, which may wait (`waits`). It takes the place of the one before
    /// it, answered now: its agent does not listen to that one any more (a connection cut
    /// between a proxy and it).
    pub(crate) fn ask(self: &Arc<Self>, agent: &Agent, waits: bool) -> Ask {
        let asks = agent.asks.clone();
        let agent = agent.seq;
        let ask = Ask {
            asks,
            waits: self.clone(),
            agent,
            request: self.asked.fetch_add(1, Ordering::Relaxed),
            told: Arc::default(),
            nothing: 0,
        };
        self.end(agent);
        ask.asks.set(None);
        if waits && let Ok(mut waiting) = self.waiting.lock() {
            waiting.insert(
                agent,
                Waiting {
                    request: ask.request,
                    told: ask.told.clone(),
                    after: Instant::now(),
                },
            );
        }
        ask
    }

    /// The request of `agent` that waits, if one does, is answered now, without a job.
    pub(crate) fn end(&self, agent: u64) {
        let ended = self.waiting.lock().ok().and_then(|mut w| w.remove(&agent));
        if let Some(ended) = ended {
            ended.told.over();
        }
    }

    fn end_all(&self) {
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.drain().for_each(|(_, w)| w.told.over());
        }
    }

    fn agents(&self) -> HashSet<u64> {
        self.waiting
            .lock()
            .map(|w| w.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Wakes the requests of these agents; how long until the first of those left alone
    /// for now may be.
    fn wake(&self, agents: &[u64]) -> Option<Duration> {
        let waiting = self.waiting.lock().ok()?;
        let now = Instant::now();
        let mut soonest: Option<Duration> = None;
        for w in agents.iter().filter_map(|a| waiting.get(a)) {
            let left = w.after.saturating_duration_since(now);
            if left.is_zero() {
                w.told.woken.notify_one();
            } else {
                soonest = Some(soonest.map_or(left, |s| s.min(left)));
            }
        }
        soonest
    }
}

impl Told {
    fn over(&self) {
        self.over.store(true, Ordering::Relaxed);
        self.woken.notify_one();
    }
}

impl Ask {
    /// It is not to be handed anything any more.
    pub(crate) fn over(&self) -> bool {
        self.told.over.load(Ordering::Relaxed)
    }

    /// Waits until a job may be ready for its agent, or it is answered without one, up to
    /// `until`.
    pub(crate) async fn wait(&self, until: tokio::time::Instant) {
        let mut stopping = STOPPING.subscribe();
        tokio::select! {
            _ = tokio::time::timeout_at(until, self.told.woken.notified()) => {}
            _ = stopping.wait_for(|stopping| *stopping) => {
                self.told.over.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Woken, and the job went elsewhere: left alone a little, so that two ways to see the
    /// same machines never answer each other in circles.
    pub(crate) fn for_nothing(&mut self) {
        let alone = (AGAIN * 2u32.saturating_pow(self.nothing.min(10))).min(TICK);
        self.nothing += 1;
        if let Ok(mut waiting) = self.waits.waiting.lock()
            && let Some(w) = waiting.get_mut(&self.agent)
            && w.request == self.request
        {
            w.after = Instant::now() + alone;
        }
    }
}

impl Drop for Ask {
    fn drop(&mut self) {
        if let Ok(mut waiting) = self.waits.waiting.lock()
            && waiting
                .get(&self.agent)
                .is_some_and(|w| w.request == self.request)
        {
            waiting.remove(&self.agent);
            self.asks.set(Some(Instant::now()));
        }
    }
}

/// Looks for the agents that wait, as long as the server is there and leads; once, however
/// many times it is asked. A server made before there is anything to run it on is asked
/// again by the first agent that waits, which nothing would wake otherwise.
pub(crate) fn schedule(server: Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(waits) = server.upgrade().map(|s| s.waits.clone()) else {
        return;
    };
    if waits.looked_for.swap(true, Ordering::Relaxed) {
        return;
    }
    runtime.spawn(async move {
        let mut ticked = Instant::now();
        let mut pause = TICK;
        loop {
            let _ = tokio::time::timeout(pause, waits.changed.notified()).await;
            pause = TICK;
            let Some(there) = server.upgrade() else {
                break;
            };
            if there.retired() {
                // Another node leads, or will: the agents go to it.
                waits.end_all();
                break;
            }
            let began = Instant::now();
            let tick = began.duration_since(ticked) >= TICK;
            let agents = waits.agents();
            if agents.is_empty() {
                continue;
            }
            let wanted = {
                let mut inner = there.inner.lock().await;
                if tick {
                    ticked = began;
                    inner.sweep(there.config.offline_after);
                    inner.comply(&there.rules());
                    there.persist_quietly(&mut inner).await;
                }
                inner.wanted(&agents)
            };
            if let Some(left) = waits.wake(&wanted) {
                pause = left;
            }
            drop(there);
            // Of a server with much to look at, never more than half of its time.
            let took = began.elapsed();
            if took > Duration::from_millis(1) {
                tokio::time::sleep(took.min(TICK / 10)).await;
            }
        }
    });
}

/// The real machines, or the simulated ones, with what the jobs about to be handed out
/// will hold of them.
struct Machines<'a> {
    slots: Vec<Slot<'a>>,
    agents: Vec<&'a Agent>,
    /// A need already placed since they last changed is placed once.
    placed: Vec<(Need, Known, String, usize, Placement)>,
    /// As they are, no job counted on them that is not theirs yet.
    untouched: bool,
}

impl Inner {
    /// Of the agents that wait, those a job ready now would go to, as `next` places it;
    /// several jobs, one after the other. Notes since when the others wait for room, as
    /// `next` does.
    pub(crate) fn wanted(&mut self, waiting: &HashSet<u64>) -> Vec<u64> {
        let held = crate::turns::held(&self.pipelines, &self.agents);
        let mut by_priority: Vec<usize> = (0..self.pipelines.len())
            .filter(|&p| {
                let p = &self.pipelines[p];
                let theirs = !p.done && !p.paused && !held.contains_key(&p.id);
                theirs && (0..p.jobs.len()).any(|i| ready(p, i))
            })
            .collect();
        // Nothing to hand out: most of the time.
        if by_priority.is_empty() {
            return Vec::new();
        }
        by_priority.sort_by_key(|&p| std::cmp::Reverse(self.pipelines[p].plan.priority));
        let sidelined: Vec<bool> = (0..self.agents.len()).map(|i| self.sidelined(i)).collect();
        let mut running = running_by_organisation(&self.pipelines);
        let taken = room::taken(&self.agents, &self.pipelines);
        let claims = room::claims(self, &sidelined, &taken, &running);
        let reserved = self.agents.iter().any(Agent::restricted);
        let machines = |simulated: bool| {
            let mut order: Vec<usize> = (0..self.agents.len())
                .filter(|&i| is_simulated(&self.agents[i]) == simulated)
                .collect();
            // Between machines equally loaded, the one that asks gets the job.
            order.sort_by_key(|&i| !waiting.contains(&self.agents[i].seq));
            Machines {
                slots: order
                    .iter()
                    .map(|&i| self.agents[i].slot(sidelined[i], taken[i]))
                    .collect(),
                agents: order.iter().map(|&i| &self.agents[i]).collect(),
                placed: Vec::new(),
                untouched: true,
            }
        };
        let mut all = [machines(false), machines(true)];
        let mut wanted = Vec::new();
        for p in by_priority {
            let pipeline = &mut self.pipelines[p];
            let organisation = if reserved {
                runix_auth::project_of(&pipeline.source.repository)
            } else {
                String::new()
            };
            let owner = runix_auth::organisation_of(&pipeline.source.repository);
            for i in 0..pipeline.jobs.len() {
                if !ready(pipeline, i) {
                    continue;
                }
                let planned = &pipeline.plan.jobs[i];
                let simulated = planned.execution == Execution::Simulated;
                if !simulated
                    && over_quota(&self.quotas, &running, &pipeline.source.repository).is_some()
                {
                    continue;
                }
                let machines = &mut all[usize::from(simulated)];
                let kept =
                    reserved.then(|| among(&machines.slots, &machines.agents, &organisation));
                let (slots, agents): (&[Slot], &[&Agent]) = match &kept {
                    Some((slots, agents, _)) => (slots, agents),
                    None => (&machines.slots, &machines.agents),
                };
                let need = Need::cloned(planned);
                let picked = crate::rebuild::chosen(pipeline, i, &need, slots, agents);
                let (slots, agents): (&[Slot], &[&Agent]) = match &picked {
                    Some((slots, agents, _)) => (slots, agents),
                    None => (slots, agents),
                };
                let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
                let known = self.history.known(&job_key(pipeline, i), &names);
                let task = Task {
                    pipeline: pipeline.id,
                    job: i,
                };
                let before = room::before(&claims, task, pipeline.plan.priority);
                let placement = match machines.placed.iter().find(|(n, k, o, b, _)| {
                    picked.is_none()
                        && *n == need
                        && *k == known
                        && *o == organisation
                        && *b == before.len()
                }) {
                    Some((_, _, _, _, placement)) => placement.clone(),
                    None => {
                        let placement = room::place(&need, slots, agents, &known, before);
                        if picked.is_none() {
                            machines.placed.push((
                                need,
                                known,
                                organisation.clone(),
                                before.len(),
                                placement.clone(),
                            ));
                        }
                        placement
                    }
                };
                if machines.untouched {
                    pipeline.jobs[i].waits_for_room(&placement);
                }
                let Placement::On(on) = placement else {
                    continue;
                };
                // The next ones are placed with this one there.
                let seq = agents[on].seq;
                let Some(at) = machines.agents.iter().position(|a| a.seq == seq) else {
                    continue;
                };
                let slot = &mut machines.slots[at];
                slot.running += 1;
                slot.taken = [
                    slot.taken,
                    Taken::by(&pipeline.plan.jobs[i], &slot.profile.most),
                ]
                .into_iter()
                .sum();
                machines.placed.clear();
                machines.untouched = false;
                if !simulated {
                    *running.entry(owner.clone()).or_insert(0) += 1;
                }
                if waiting.contains(&seq) && !wanted.contains(&seq) {
                    wanted.push(seq);
                    if wanted.len() == waiting.len() {
                        return wanted;
                    }
                }
            }
        }
        wanted
    }

    /// Agent `me` asks for a job and says all those it has: one given to it that is not
    /// among them, and of which it never said a word, is in an answer it did not get (the
    /// server was killed as it answered). It goes back to the queue now, not when enough
    /// heartbeats left it out.
    pub(crate) fn never_reached(&mut self, me: usize, has: &[Task]) {
        let agent = &self.agents[me];
        let name = agent.name.clone();
        let lost: Vec<Task> = agent
            .running
            .iter()
            .filter(|t| !has.contains(t))
            .copied()
            .collect();
        for task in lost {
            let why = format!("agent {name} never received it: the job goes back to the queue");
            if self.never_started(task, why) {
                self.agents[me].running.retain(|t| *t != task);
                self.agents[me].unseen.remove(&task);
                self.news = true;
            }
        }
    }

    /// A job its agent never said a word of: neither a line nor a heartbeat of this attempt
    /// was ever received, the answer that gave it was lost on the way (a server killed as
    /// it answered, a machine that died as it waited). Not the fault of the job, which goes
    /// back to the queue whatever its retry (`why`); not for ever, were it to end its agent
    /// each time before a word. Whether it did.
    pub(crate) fn never_started(&mut self, task: Task, why: String) -> bool {
        let Some(pipeline) = self.pipeline(task.pipeline) else {
            return false;
        };
        let most = pipeline.plan.jobs[task.job]
            .retry
            .as_ref()
            .map_or(0, |r| r.max);
        let job = &mut pipeline.jobs[task.job];
        if job.state != JobState::Running
            || job.received > 0
            || job.taken
            || job.attempts > most + crate::UNHEARD_OF
        {
            return false;
        }
        job.state = JobState::Queued;
        job.agent = None;
        job.agent_id = None;
        job.queued_at = Some(Instant::now());
        job.queued = Some(std::time::SystemTime::now());
        job.started = None;
        job.log.push(runix_runner::protocol::Line::now(
            runix_executor::Stream::Runix,
            why,
        ));
        crate::settle(pipeline);
        true
    }
}
