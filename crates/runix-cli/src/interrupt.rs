//! Ctrl-C, and what else tells a program to end (`SIGTERM` of a manager of services, of
//! `docker stop` or of Kubernetes; `SIGHUP` of a terminal that closes). What runs jobs hears
//! it: the jobs are asked to end, and put things in order. Told again, it does not wait for
//! them any more; and once more, it ends at once.
//!
//! On Windows nothing is heard: the program ends, and its jobs with it.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

static ASKED: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// Hears what tells this program to end from now on: what it returns is set then, as long as
/// something runs jobs ([`runix_executor::Runs`]); else the program ends as if it
/// did not hear.
pub fn heard() -> Arc<AtomicBool> {
    let asked = ASKED.get_or_init(Arc::default).clone();
    #[cfg(unix)]
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only touches atomics, and calls what may be from a handler.
        unsafe {
            let handler = told as extern "C" fn(libc::c_int);
            // Ignored on purpose (`nohup`, a command a script left behind): still so.
            if libc::signal(signal, handler as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
    }
    asked
}

#[cfg(unix)]
extern "C" fn told(signal: libc::c_int) {
    use std::sync::atomic::Ordering;
    if runix_executor::runs_jobs()
        && let Some(asked) = ASKED.get()
        && (!asked.swap(true, Ordering::Relaxed) || runix_executor::hurry())
    {
        return;
    }
    // SAFETY: both may be called from a handler. As without one, so that a shell knows that
    // it was interrupted; the first process of a container has no such end.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
        let mut only: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut only);
        libc::sigaddset(&mut only, signal);
        libc::sigprocmask(libc::SIG_UNBLOCK, &only, std::ptr::null_mut());
        libc::_exit(128 + signal);
    }
}
