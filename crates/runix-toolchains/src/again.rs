//! A site that fails now and answers a moment later (a 504, a connection cut in the
//! middle of an archive) fails no job: it is asked again, less and less often.

use std::cell::Cell;
use std::time::Duration;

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
        std::thread::sleep(Duration::from_secs(*wait));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
