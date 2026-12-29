//! A site that fails now and answers a moment later (a 504, a connection cut in the
//! middle of an archive) fails no job: it is asked again, less and less often.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ureq::{Error, Timeout};

/// The seconds waited before each new try, when the site is there but fails.
const FAILS: &[u64] = &[1, 2, 5, 10, 20];
/// The same when it does not even answer: a machine without network is told so soon.
const SILENT: &[u64] = &[1, 2, 4];

/// Why something was not got.
#[derive(Debug)]
pub(crate) struct Fault {
    why: String,
    /// The waits before each new try; none when asking again would change nothing.
    waits: &'static [u64],
}

impl Fault {
    /// Asked again, it would be the same.
    pub(crate) fn last(why: impl ToString) -> Fault {
        Fault {
            why: why.to_string(),
            waits: &[],
        }
    }

    /// The request `url`, refused.
    pub(crate) fn asked(url: &str, e: &ureq::Error) -> Fault {
        Fault {
            waits: match e {
                Error::StatusCode(408 | 425 | 429 | 500..=599) => FAILS,
                Error::Timeout(Timeout::Global) => &[],
                Error::Timeout(_)
                | Error::Io(_)
                | Error::HostNotFound
                | Error::ConnectionFailed
                | Error::Protocol(_) => SILENT,
                _ => &[],
            },
            why: format!("{url}: {e}"),
        }
    }

    /// The answer of `url`, cut before its end.
    pub(crate) fn cut(url: &str, e: &ureq::Error) -> Fault {
        Fault {
            waits: match e {
                Error::BodyExceedsLimit(_) | Error::Timeout(_) => &[],
                _ => FAILS,
            },
            why: format!("{url}: {e}"),
        }
    }
}

thread_local! {
    /// What is kept on the machine will do: nothing is asked twice.
    static HASTE: Cell<bool> = const { Cell::new(false) };
}

/// While it lives, a site is asked once on this thread, if `kept`: there is a version on
/// the machine to use when it does not answer, sooner than wait for it. Then as before it.
pub(crate) struct Haste(bool);

impl Haste {
    pub(crate) fn when(kept: bool) -> Haste {
        Haste(HASTE.replace(kept))
    }
}

impl Drop for Haste {
    fn drop(&mut self) {
        HASTE.set(self.0);
    }
}

/// What ends a job: set once it is cancelled, and when its time is over.
struct End {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

thread_local! {
    static END: RefCell<Option<End>> = const { RefCell::new(None) };
}

/// While it lives, what is downloaded on this thread stops when its job is cancelled or out
/// of time.
#[must_use]
pub struct Until(());

/// See [`Until`].
pub fn until(cancelled: Arc<AtomicBool>, deadline: Option<Instant>) -> Until {
    END.set(Some(End {
        cancelled,
        deadline,
    }));
    Until(())
}

impl Drop for Until {
    fn drop(&mut self) {
        END.set(None);
    }
}

/// How long the job still has, if it has an end.
pub(crate) fn left() -> Option<Duration> {
    let deadline = END.with_borrow(|end| end.as_ref()?.deadline)?;
    Some(deadline.saturating_duration_since(Instant::now()))
}

/// Whether the job is over: nothing is worth waiting for any more.
pub(crate) fn over() -> bool {
    let cancelled = END.with_borrow(|end| {
        end.as_ref()
            .is_some_and(|end| end.cancelled.load(Ordering::Relaxed))
    });
    cancelled || left().is_some_and(|left| left.is_zero())
}

/// Waits so long, unless the job is over before; whether it goes on.
pub(crate) fn pause(wait: Duration) -> bool {
    let until = Instant::now() + wait;
    loop {
        if over() {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// What `ask` gets, asked again while its failure may pass.
pub(crate) fn patiently<T>(mut ask: impl FnMut() -> Result<T, Fault>) -> Result<T, String> {
    let mut tries = 0;
    loop {
        let fault = match ask() {
            Ok(got) => return Ok(got),
            Err(fault) => fault,
        };
        let wait = fault.waits.get(tries).filter(|_| !HASTE.get());
        tries += 1;
        let Some(wait) = wait else {
            return Err(match tries {
                1 => fault.why,
                _ => format!("{} (asked {tries} times)", fault.why),
            });
        };
        if !pause(Duration::from_secs(*wait)) {
            return Err(format!("{}: not asked again, the job is over", fault.why));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_is_over_waits_for_nothing() {
        let began = Instant::now();
        let ask = || -> Result<(), String> {
            patiently(|| {
                Err(Fault {
                    why: "504".into(),
                    waits: &[30],
                })
            })
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let held = until(cancelled.clone(), None);
        assert!(!over());
        let later = cancelled.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            later.store(true, Ordering::Relaxed);
        });
        assert!(ask().unwrap_err().contains("the job is over"));
        drop(held);
        assert!(!over(), "the thread does something else");
        let _held = until(Arc::default(), Some(began + Duration::from_millis(400)));
        assert!(ask().unwrap_err().contains("the job is over"));
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_haste_within_another_gives_it_back() {
        let kept = Haste::when(true);
        drop(Haste::when(false));
        assert!(HASTE.get());
        drop(Haste::when(true));
        assert!(HASTE.get());
        drop(kept);
        assert!(!HASTE.get());
    }
}
