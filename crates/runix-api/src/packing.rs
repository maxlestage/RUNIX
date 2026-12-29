//! The logs of the jobs that ended, packed by the database apart from the requests: it reads
//! the lines again, compresses them together and writes them, which nobody has to wait for.
//! Without a database, they are packed in memory the same way.
//! A log only grows: what comes meanwhile is packed the next time.

use std::collections::BTreeSet;
use std::sync::{Mutex, Weak};
use std::time::Duration;

use runix_db::Packed;
use runix_runner::protocol::Task;

use crate::{Inner, Server};

type Guard<'a> = tokio::sync::MutexGuard<'a, Inner>;

/// How long to wait before a log the database did not pack is packed again.
const AGAIN: Duration = Duration::from_secs(5);

/// The jobs whose log is to be packed: found again when the server starts, had it stopped
/// before.
#[derive(Default)]
pub(crate) struct Packing {
    jobs: Mutex<BTreeSet<(u64, usize)>>,
    asked: std::sync::Arc<tokio::sync::Notify>,
}

impl Packing {
    pub(crate) fn ask(&self, tasks: impl IntoIterator<Item = Task>) {
        let mut tasks = tasks.into_iter().peekable();
        if tasks.peek().is_some()
            && let Ok(mut jobs) = self.jobs.lock()
        {
            jobs.extend(tasks.map(|t| (t.pipeline, t.job)));
            self.asked.notify_one();
        }
    }

    fn next(&self) -> Option<(u64, usize)> {
        self.jobs.lock().ok()?.pop_first()
    }
}

pub(crate) fn schedule(server: Weak<Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some(asked) = server.upgrade().map(|s| s.packing.asked.clone()) else {
        return;
    };
    runtime.spawn(async move {
        // What a server of before did not write of the logs it packed.
        if let Some(server) = crate::there(&server).filter(|s| s.db.is_some()) {
            let inner = server.inner.lock().await;
            let jobs = inner.pipelines.iter().flat_map(|p| {
                let untold = p.jobs.iter().enumerate();
                let untold = untold.filter(|(_, job)| job.log.is_untold());
                untold.map(|(job, _)| Task {
                    pipeline: p.id,
                    job,
                })
            });
            server.packing.ask(jobs);
        }
        loop {
            // From time to time, to end with the server.
            let _ = tokio::time::timeout(AGAIN, asked.notified()).await;
            loop {
                let Some(server) = crate::there(&server) else {
                    return;
                };
                let Some((pipeline, job)) = server.packing.next() else {
                    break;
                };
                if !pack(&server, pipeline, job).await {
                    server.packing.ask(std::iter::once(Task { pipeline, job }));
                    drop(server);
                    tokio::time::sleep(AGAIN).await;
                }
            }
        }
    });
}

/// Packs the log of a job; whether there is nothing left to do for it now.
async fn pack(server: &Server, pipeline: u64, index: usize) -> bool {
    let (written, lines) = {
        let inner = server.inner.lock().await;
        let job = inner.pipelines.iter().find(|p| p.id == pipeline);
        match job.and_then(|p| p.jobs.get(index)) {
            Some(job) if job.to_pack() => {
                let lines = server.db.is_none().then(|| job.log.lines().into_owned());
                (job.saved_lines, lines)
            }
            // Packed since it was asked for (what is known of it may be left to say), or gone.
            _ => return say(server, inner, pipeline, index).await,
        }
    };
    let packed = match (&server.db, lines) {
        (Some(db), _) => db.pack_lines(pipeline, index).await,
        // Kept in memory only.
        (None, lines) => {
            let lines = lines.unwrap_or_default();
            crate::aside(move || Packed::of(&lines).map(Some)).await
        }
    };
    let packed = match packed {
        Ok(packed) => packed,
        Err(e) => {
            tracing::warn!("the log of a job is not packed yet, tried again: {e}");
            return false;
        }
    };
    let mut inner = server.inner.lock().await;
    let Some(p) = inner.pipelines.iter_mut().find(|p| p.id == pipeline) else {
        return true;
    };
    // Nothing of it is to be written for that.
    let Some(job) = p.jobs.list.get_mut(index) else {
        return true;
    };
    job.packed_upto = match packed {
        Some(packed) => {
            let lines = packed.lines;
            let place = server.place(pipeline, index);
            (job.log).pack(packed, job.ended.map(crate::epoch_millis), place);
            crate::folded::freed();
            lines
        }
        None => written,
    };
    // Lines came meanwhile.
    !job.to_pack() && say(server, inner, pipeline, index).await
}

/// Writes what is known of a log that is packed, for the server not to read it to know it
/// when it starts; whether there is nothing left to do for it now.
async fn say(server: &Server, inner: Guard<'_>, pipeline: u64, index: usize) -> bool {
    let Some(db) = &server.db else { return true };
    let job = inner.pipelines.iter().find(|p| p.id == pipeline);
    let untold = job.and_then(|p| p.jobs.get(index)?.log.untold());
    drop(inner);
    let Some((lines, said)) = untold else {
        return true;
    };
    if let Err(e) = db.say_log(pipeline, index, lines, &said).await {
        tracing::warn!("what is known of a log is not written yet, tried again: {e}");
        return false;
    }
    let mut inner = server.inner.lock().await;
    let job = inner.pipelines.iter_mut().find(|p| p.id == pipeline);
    // Nothing of it is to be written for that.
    if let Some(job) = job.and_then(|p| p.jobs.list.get_mut(index)) {
        job.log.told(lines);
    }
    true
}
