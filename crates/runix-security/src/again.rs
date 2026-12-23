//! A registry or an advisory database that fails now and answers a moment later fails no
//! check: it is asked again.

use std::io::ErrorKind::ConnectionRefused;
use std::time::Duration;

use ureq::Error;

/// The seconds waited before each new try.
const WAITS: [u64; 3] = [1, 2, 5];

/// What `ask` gets, asked again while the site fails or cuts its answer. One that cannot
/// be reached at all is not: a machine without network is told so at once.
pub(crate) fn patiently<T>(
    mut ask: impl FnMut() -> Result<T, ureq::Error>,
) -> Result<T, ureq::Error> {
    for wait in WAITS {
        match ask() {
            // Nobody is there.
            Err(Error::Io(e)) if e.kind() == ConnectionRefused => return Err(Error::Io(e)),
            Err(
                Error::StatusCode(408 | 425 | 429 | 500..=599) | Error::Io(_) | Error::Protocol(_),
            ) => std::thread::sleep(Duration::from_secs(wait)),
            done => return done,
        }
    }
    ask()
}
