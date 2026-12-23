//! The end of a command, learnt as it comes rather than looked for: a job has as many
//! commands as steps, and each would wait for the next look.
//!
//! Linux says it on a file (a pidfd), Windows on the handle of the process; elsewhere,
//! and on a Linux that has no pidfd (before 5.3, or refused by what runs the agent), a
//! thread waits for it. The command is not reaped here: what it consumed is read then,
//! by whoever runs it.

use std::process::Child;
use std::time::Duration;

/// Between two looks at a command whose end nothing says.
const BLIND: Duration = Duration::from_millis(20);

pub struct Ending(Told);

enum Told {
    #[cfg(target_os = "linux")]
    File(std::os::fd::OwnedFd),
    #[cfg(unix)]
    Thread(std::sync::mpsc::Receiver<()>),
    #[cfg(windows)]
    Handle(std::os::windows::io::OwnedHandle),
    /// Nothing does, or it said it already.
    Nothing,
}

impl Ending {
    pub fn of(child: &Child) -> Ending {
        #[cfg(target_os = "linux")]
        if let Some(file) = file(child.id()) {
            return Ending(Told::File(file));
        }
        #[cfg(unix)]
        return Ending(thread(child.id()).map_or(Told::Nothing, Told::Thread));
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle;
            let handle = child.as_handle().try_clone_to_owned();
            Ending(handle.map_or(Told::Nothing, Told::Handle))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = child;
            Ending(Told::Nothing)
        }
    }

    /// Returns once the command has ended, and after `limit` at most; perhaps sooner:
    /// whether it has is for the caller to see.
    pub fn wait(&mut self, limit: Duration) {
        // Said once: were the command not to be found ended then, it is looked for.
        if match &self.0 {
            #[cfg(target_os = "linux")]
            Told::File(file) => readable(file, limit),
            #[cfg(unix)]
            Told::Thread(over) => {
                over.recv_timeout(limit) != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            }
            #[cfg(windows)]
            Told::Handle(handle) => signalled(handle, limit),
            Told::Nothing => {
                std::thread::sleep(limit.min(BLIND));
                false
            }
        } {
            self.0 = Told::Nothing;
        }
    }
}

/// `limit` in milliseconds, never less than it: the time passed when it returns.
#[cfg(any(target_os = "linux", windows))]
fn millis<T: TryFrom<u128>>(limit: Duration, most: T) -> T {
    T::try_from(limit.as_nanos().div_ceil(1_000_000)).unwrap_or(most)
}

/// The file of a process of ours, readable once it has ended.
#[cfg(target_os = "linux")]
fn file(pid: u32) -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: a system call that takes two integers; `pid` is our own child, not reaped.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let fd = std::os::fd::RawFd::try_from(fd)
        .ok()
        .filter(|fd| *fd >= 0)?;
    // SAFETY: a file just opened, that nothing else owns.
    Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
}

/// Whether `file` was readable, or broken, within `limit`.
#[cfg(target_os = "linux")]
fn readable(file: &std::os::fd::OwnedFd, limit: Duration) -> bool {
    use std::os::fd::AsRawFd;
    let mut asked = libc::pollfd {
        fd: file.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one `pollfd`, valid for writes, of an open file.
    let told = unsafe { libc::poll(&mut asked, 1, millis(limit, libc::c_int::MAX)) };
    // Interrupted by a signal: not said, and the caller comes back.
    told > 0 || told < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR)
}

/// A thread that waits for the end of a process of ours, without reaping it. Reaped
/// before it saw it, it ends all the same.
#[cfg(unix)]
fn thread(pid: u32) -> Option<std::sync::mpsc::Receiver<()>> {
    let pid = libc::id_t::from(pid);
    let (over, told) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("runix-ending".into())
        .stack_size(64 << 10)
        .spawn(move || {
            loop {
                // SAFETY: an all-zero siginfo_t is a valid value of that plain C
                // structure.
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                let how = libc::WEXITED | libc::WNOWAIT;
                // SAFETY: `info` is valid for writes.
                let ended = unsafe { libc::waitid(libc::P_PID, pid, &mut info, how) } == 0;
                if ended
                    || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                {
                    let _ = over.send(());
                    return;
                }
            }
        })
        .ok()?;
    Some(told)
}

/// Whether the process of `handle` ended (or its handle is broken) within `limit`.
#[cfg(windows)]
fn signalled(handle: &std::os::windows::io::OwnedHandle, limit: Duration) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    // One less than INFINITE.
    let limit = millis(limit, u32::MAX - 1);
    // SAFETY: the handle is open, and ours.
    let told = unsafe { WaitForSingleObject(handle.as_raw_handle(), limit) };
    told != WAIT_TIMEOUT
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Instant;

    /// Every way to be told, on this machine.
    fn ways(child: &Child) -> Vec<Ending> {
        let mut ways = vec![Ending::of(child)];
        ways.extend(thread(child.id()).map(|told| Ending(Told::Thread(told))));
        #[cfg(target_os = "linux")]
        ways.extend(file(child.id()).map(|file| Ending(Told::File(file))));
        ways
    }

    #[test]
    fn the_end_is_told_when_it_comes_however_long_one_would_wait() {
        for way in 0..3 {
            let mut child = Command::new("sleep").arg("0.3").spawn().unwrap();
            let Some(mut ending) = ways(&child).into_iter().nth(way) else {
                child.wait().unwrap();
                continue;
            };
            let began = Instant::now();
            let mut looks = 0;
            while child.try_wait().unwrap().is_none() {
                ending.wait(Duration::from_secs(20));
                looks += 1;
            }
            let took = began.elapsed();
            assert!(took < Duration::from_secs(10), "way {way}: {took:?}");
            // Told, not looked for every [`BLIND`].
            assert!(looks <= 3, "way {way}: {looks} looks");
        }
    }

    #[test]
    fn a_command_that_runs_is_waited_for_no_longer_than_asked() {
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        for mut ending in ways(&child) {
            let began = Instant::now();
            ending.wait(Duration::from_millis(30));
            let took = began.elapsed();
            assert!(took >= Duration::from_millis(30), "{took:?}");
            assert!(took < Duration::from_secs(20), "{took:?}");
            assert!(child.try_wait().unwrap().is_none());
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
