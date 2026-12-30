//! Programs put in place while other jobs start theirs. A process that starts holds, until
//! its program runs, all the files that were open here at that moment; and a system refuses
//! to run a program somebody still has open to write (`Text file busy`, exit code 126).

use std::io::{PipeReader, PipeWriter, Read};
use std::sync::mpsc::channel;
use std::time::Duration;

/// Nobody takes so long to start.
const MOST: Duration = Duration::from_secs(5);

/// Files are being written, that may be run once this is dropped: it waits then until no
/// process that was starting meanwhile holds them. Such a process holds the end of this
/// pipe as well, which was open all along: its other end says when nobody does.
pub struct Placing(Option<(PipeReader, PipeWriter)>);

/// Files are to be written from now on: see [`Placing`].
#[must_use]
pub fn placing() -> Placing {
    // Windows gives a process what it is told to, and nothing else.
    Placing(if cfg!(unix) {
        std::io::pipe().ok()
    } else {
        None
    })
}

impl Drop for Placing {
    fn drop(&mut self) {
        let Some((mut reader, writer)) = self.0.take() else {
            return;
        };
        drop(writer);
        let (over, ends) = channel();
        std::thread::spawn(move || {
            let _ = reader.read(&mut [0]);
            let _ = over.send(());
        });
        let _ = ends.recv_timeout(MOST);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::time::Instant;

    #[test]
    fn a_program_runs_as_soon_as_it_is_placed_whatever_starts_meanwhile() {
        let path = std::env::temp_dir().join(format!("runix-placing-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let placing = placing();
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&path)
            .unwrap();
        file.write_all(b"#!/bin/sh\necho it runs\n").unwrap();
        // Another job, that is slow to start.
        let other = std::thread::spawn(|| {
            let mut slow = Command::new("true");
            // SAFETY: it only sleeps.
            unsafe {
                slow.pre_exec(|| {
                    std::thread::sleep(Duration::from_millis(700));
                    Ok(())
                });
            }
            slow.status().unwrap()
        });
        std::thread::sleep(Duration::from_millis(200));
        drop(file);
        let early = Command::new(&path).output().unwrap_err();
        assert_eq!(early.kind(), ErrorKind::ExecutableFileBusy);
        drop(placing);
        let out = Command::new(&path).output().unwrap();
        assert_eq!(out.stdout, b"it runs\n");
        assert!(other.join().unwrap().success());
        let _ = std::fs::remove_file(&path);

        // Nobody else starts anything: no wait.
        let started = Instant::now();
        drop(super::placing());
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
