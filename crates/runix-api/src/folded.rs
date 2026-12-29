//! The tests and the coverage of a job in the memory of the server. A server keeps the
//! pipelines of years, and hardly anyone reads those of the week before: a report nobody
//! read for a while is kept folded (compressed), with what is asked of all of them at once
//! beside it, and opened when someone reads it.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use runix_tests::coverage::Coverage;
use runix_tests::{Outcome, Summary, TestCase};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// How long a report stays open after the last time it was read.
const IDLE: Duration = Duration::from_secs(300);

/// How often those left open are looked at.
const LOOK: Duration = Duration::from_secs(30);

/// What a job reported, that can be folded.
pub(crate) trait Report:
    Clone + Default + Serialize + DeserializeOwned + Send + Sync
{
    /// What is known of it without opening it.
    type Brief: Default + Send + Sync;

    fn brief(&self) -> Self::Brief;

    /// Whether it takes enough room to be folded.
    fn large(&self) -> bool;
}

/// What is known of the tests of a job without opening them.
#[derive(Default)]
pub(crate) struct Told {
    pub(crate) summary: Summary,
    pub(crate) failed: Vec<TestCase>,
}

impl Report for Vec<TestCase> {
    type Brief = Told;

    fn brief(&self) -> Told {
        let failed = self.iter().filter(|t| t.outcome == Outcome::Failed);
        Told {
            summary: runix_tests::summary(self),
            failed: failed.cloned().collect(),
        }
    }

    fn large(&self) -> bool {
        self.len() > 20
    }
}

impl Report for Coverage {
    /// Its totals.
    type Brief = Coverage;

    fn brief(&self) -> Coverage {
        Coverage {
            covered: self.covered,
            lines: self.lines,
            ..Coverage::default()
        }
    }

    fn large(&self) -> bool {
        self.files.len() > 20
    }
}

/// A report, folded or not. Its copies are the same one.
pub(crate) struct Folded<R: Report> {
    brief: Arc<R::Brief>,
    held: Arc<Held<R>>,
}

pub(crate) type Tests = Folded<Vec<TestCase>>;

struct Held<R> {
    /// As it is, and when it was last read.
    open: Mutex<Option<(Arc<R>, Instant)>>,
    folded: OnceLock<Box<[u8]>>,
}

impl<R: Report> Clone for Folded<R> {
    fn clone(&self) -> Self {
        Folded {
            brief: self.brief.clone(),
            held: self.held.clone(),
        }
    }
}

impl<R: Report + 'static> Default for Folded<R> {
    fn default() -> Self {
        R::default().into()
    }
}

impl<R: Report + 'static> From<R> for Folded<R> {
    fn from(report: R) -> Self {
        let large = report.large();
        let new = Folded {
            brief: Arc::new(report.brief()),
            held: Arc::new(Held {
                open: Mutex::new(Some((Arc::new(report), Instant::now()))),
                folded: OnceLock::new(),
            }),
        };
        if large {
            opened(&new.held);
        }
        new
    }
}

impl<R: Report + 'static> Folded<R> {
    /// What is known of it without opening it.
    pub(crate) fn brief(&self) -> &R::Brief {
        &self.brief
    }

    /// It, that stays open for the next one who reads it.
    pub(crate) fn open(&self) -> Arc<R> {
        let mut open = self.held.lock();
        if let Some((report, read)) = open.as_mut() {
            *read = Instant::now();
            return report.clone();
        }
        let report = Arc::new(self.held.unfold());
        *open = Some((report.clone(), Instant::now()));
        drop(open);
        opened(&self.held);
        report
    }

    /// It, folded again at once when it was: for who goes through very many.
    pub(crate) fn glance(&self) -> Arc<R> {
        if let Some((report, _)) = self.held.lock().as_ref() {
            return report.clone();
        }
        Arc::new(self.held.unfold())
    }

    /// Folds it now, whoever read it.
    pub(crate) fn fold(&self) {
        if self.held.lock().as_ref().is_some_and(|(r, _)| r.large()) {
            self.held.fold(Duration::ZERO);
        }
    }

    #[cfg(test)]
    fn is_folded(&self) -> bool {
        self.held.lock().is_none()
    }
}

/// The coverage of several jobs added up, line by line; none when none has any.
pub(crate) fn covered<'a>(jobs: impl Iterator<Item = &'a Folded<Coverage>>) -> Option<Coverage> {
    let open: Vec<Arc<Coverage>> = jobs.map(Folded::open).collect();
    Coverage::together(open.iter().map(|c| &**c))
}

/// The same, its totals only: that of one job alone is not opened.
pub(crate) fn percent<'a>(jobs: impl Iterator<Item = &'a Folded<Coverage>>) -> Option<Coverage> {
    let jobs: Vec<&Folded<Coverage>> = jobs.collect();
    match jobs[..] {
        [one] => Some(one.brief().clone()).filter(|c| c.lines > 0),
        _ => covered(jobs.into_iter()),
    }
}

impl Tests {
    pub(crate) fn summary(&self) -> Summary {
        self.brief.summary
    }

    pub(crate) fn failed(&self) -> &[TestCase] {
        &self.brief.failed
    }

    pub(crate) fn len(&self) -> usize {
        let s = self.summary();
        s.passed + s.failed + s.skipped
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<R: Report> Held<R> {
    fn lock(&self) -> MutexGuard<'_, Option<(Arc<R>, Instant)>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unfold(&self) -> R {
        let read = |folded: &[u8]| {
            let gz = std::io::BufReader::new(flate2::read::GzDecoder::new(folded));
            serde_json::from_reader(gz)
        };
        match self.folded.get().map(|folded| read(folded)) {
            Some(Ok(report)) => report,
            Some(Err(e)) => {
                tracing::error!("a report kept folded cannot be opened: {e}");
                R::default()
            }
            None => R::default(),
        }
    }
}

/// A report left open, whatever it is.
pub(crate) trait Open: Send + Sync {
    /// Folds it when nobody read it for `idle`; whether it is still open.
    fn fold(&self, idle: Duration) -> bool;
}

impl<R: Report> Open for Held<R> {
    fn fold(&self, idle: Duration) -> bool {
        let Some((report, read)) = self.lock().clone() else {
            return false;
        };
        if read.elapsed() < idle {
            return true;
        }
        // Compressed while whoever wants it can still read it.
        if self.folded.get().is_none() {
            let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            let written = serde_json::to_writer(std::io::BufWriter::new(&mut gz), &*report)
                .map_err(std::io::Error::from)
                .and_then(|()| gz.flush())
                .and_then(|()| gz.finish());
            match written {
                Ok(folded) => drop(self.folded.set(folded.into())),
                // Kept as it is.
                Err(e) => {
                    tracing::warn!("a report is not folded: {e}");
                    return true;
                }
            }
        }
        let mut open = self.lock();
        if open.as_ref().is_some_and(|(_, now)| *now != read) {
            return true;
        }
        *open = None;
        freed();
        false
    }
}

/// Those that are open, to be folded.
static OPENED: Mutex<Vec<Weak<dyn Open>>> = Mutex::new(Vec::new());

/// It is open from now on: it is folded once nobody reads it.
pub(crate) fn opened<O: Open + 'static>(held: &Arc<O>) {
    let held: Weak<O> = Arc::downgrade(held);
    let mut all = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
    all.push(held);
}

/// Whether memory was freed since it was last given back to the system.
static FREED: AtomicBool = AtomicBool::new(false);

/// Much of the memory of the server was freed: it is given back at the next look.
pub(crate) fn freed() {
    FREED.store(true, Ordering::Relaxed);
}

/// Folds those nobody read for a while.
fn fold_idle(idle: Duration) {
    let lock = || OPENED.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all = std::mem::take(&mut *lock());
    all.retain(|held| held.upgrade().is_some_and(|held| held.fold(idle)));
    lock().append(&mut all);
}

/// Folds what nobody reads any more, as long as the server is there.
pub(crate) fn schedule(server: Weak<crate::Server>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        loop {
            tokio::time::sleep(LOOK).await;
            if crate::there(&server).is_none() {
                return;
            }
            crate::aside(|| {
                fold_idle(IDLE);
                if FREED.swap(false, Ordering::Relaxed) {
                    runix_executor::give_back_memory();
                }
            })
            .await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(n: usize) -> TestCase {
        TestCase {
            suite: format!("suite{}", n / 100),
            name: format!("test_number_{n}"),
            outcome: match n % 50 {
                7 => Outcome::Failed,
                8 => Outcome::Skipped,
                _ => Outcome::Passed,
            },
            duration: Duration::from_micros(n as u64 * 37),
            message: (n % 50 == 7).then(|| format!("not {n}")),
            file: None,
            flaky: (n == 3).then(|| "timed out".to_owned()),
            tried_again: false,
        }
    }

    #[test]
    fn tests_nobody_reads_are_folded_and_read_the_same() {
        let all: Vec<TestCase> = (0..1000).map(case).collect();
        let tests = Tests::from(all.clone());
        let copy = tests.clone();
        // Someone read it a moment ago.
        assert!(tests.held.fold(Duration::from_secs(60)));
        assert!(!tests.is_folded());
        assert!(!tests.held.fold(Duration::ZERO));
        assert!(tests.is_folded() && copy.is_folded(), "kept twice");
        let folded = tests.held.folded.get().unwrap().len();
        assert!(folded < 20_000, "{folded} bytes");

        // What is known without opening it.
        assert_eq!((tests.len(), tests.failed().len()), (1000, 20));
        assert_eq!((tests.summary().passed, tests.summary().skipped), (960, 20));
        assert_eq!(tests.failed()[0], all[7]);
        assert!(tests.is_folded());

        // A glance leaves it folded; read, it stays open for the next one, copies too.
        assert_eq!(*copy.glance(), all);
        assert!(copy.is_folded());
        assert_eq!(*copy.open(), all);
        assert!(!tests.is_folded());
        assert!(Arc::ptr_eq(&tests.open(), &copy.open()));
        tests.fold();
        assert!(copy.is_folded());
    }

    #[test]
    fn those_left_open_are_looked_at_and_the_small_ones_stay_as_they_are() {
        let large = Tests::from((0..200).map(case).collect::<Vec<_>>());
        let small = Tests::from(vec![case(7)]);
        let gone = Tests::from((0..200).map(case).collect::<Vec<_>>());
        let here = |held: &Arc<Held<Vec<TestCase>>>| {
            let held = Arc::as_ptr(held).cast::<()>();
            let all = OPENED.lock().unwrap();
            all.iter().any(|w| w.as_ptr().cast::<()>() == held)
        };
        assert!(here(&large.held) && here(&gone.held) && !here(&small.held));
        drop(gone);
        fold_idle(Duration::ZERO);
        small.fold();
        assert!(large.is_folded() && !small.is_folded());
        assert!(!here(&large.held));
        // Opened again, it is looked at again.
        large.open();
        assert!(here(&large.held));

        let files = (0..500).map(|n| (format!("src/file{n}.rs"), n, 2 * n));
        let coverage = Coverage {
            covered: 5,
            lines: 10,
            files: files.collect(),
            ..Coverage::default()
        };
        let folded = Folded::from(coverage.clone());
        folded.fold();
        assert!(folded.is_folded());
        assert_eq!((folded.brief().covered, folded.brief().lines), (5, 10));
        assert_eq!(*folded.open(), coverage);
    }
}
