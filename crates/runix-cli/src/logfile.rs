//! The log of a server in a file (`--log-file`), turned over once it is full: `FILE`
//! becomes `FILE.1`, which becomes `FILE.2`… and the oldest is deleted.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct LogFile {
    path: PathBuf,
    /// It is turned over rather than grow beyond that.
    most: u64,
    /// How many full ones are kept.
    keep: usize,
    file: File,
    written: u64,
}

fn open(path: &Path) -> std::io::Result<(File, u64)> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The log names projects and people: not for every user of the machine.
        options.mode(0o640);
    }
    let file = options.open(path)?;
    let written = file.metadata()?.len();
    Ok((file, written))
}

impl LogFile {
    pub fn new(path: &Path, most: u64, keep: usize) -> std::io::Result<LogFile> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let (file, written) = open(path)?;
        Ok(LogFile {
            path: path.to_owned(),
            most,
            keep,
            file,
            written,
        })
    }

    fn numbered(&self, n: usize) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(format!(".{n}"));
        name.into()
    }

    /// The full one is put aside, and an empty one takes its place.
    fn turn(&mut self) -> std::io::Result<()> {
        if self.keep == 0 {
            self.file.set_len(0)?;
            self.written = 0;
            return Ok(());
        }
        for n in (1..self.keep).rev() {
            let from = self.numbered(n);
            if from.exists() {
                std::fs::rename(from, self.numbered(n + 1))?;
            }
        }
        std::fs::rename(&self.path, self.numbered(1))?;
        (self.file, self.written) = open(&self.path)?;
        Ok(())
    }
}

impl Write for LogFile {
    /// An event, written whole in one file.
    fn write(&mut self, event: &[u8]) -> std::io::Result<usize> {
        let size = event.len() as u64;
        if self.written > 0 && self.written + size > self.most {
            // It cannot be: the log goes on in the same file rather than be lost.
            let _ = self.turn();
        }
        self.file.write_all(event)?;
        self.written += size;
        Ok(event.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_log_is_put_aside_and_the_oldest_deleted() {
        let dir = std::env::temp_dir().join(format!("runix-logfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("logs/server.log");
        let read = |name: &str| std::fs::read_to_string(dir.join("logs").join(name)).ok();
        let mut log = LogFile::new(&path, 10, 2).unwrap();
        for event in ["one\n", "two\n", "three\n", "four\n"] {
            log.write_all(event.as_bytes()).unwrap();
        }
        assert_eq!(read("server.log").unwrap(), "four\n");
        assert_eq!(read("server.log.1").unwrap(), "three\n");
        assert_eq!(read("server.log.2").unwrap(), "one\ntwo\n");
        drop(log);
        // Started again: it goes on where it was.
        let mut log = LogFile::new(&path, 10, 2).unwrap();
        log.write_all(b"five\n").unwrap();
        assert_eq!(read("server.log").unwrap(), "four\nfive\n");
        // One larger than a file has a file of its own; the oldest is deleted.
        log.write_all(b"a line of its own\n").unwrap();
        assert_eq!(read("server.log").unwrap(), "a line of its own\n");
        assert_eq!(read("server.log.1").unwrap(), "four\nfive\n");
        assert_eq!(read("server.log.2").unwrap(), "three\n");
        assert_eq!(read("server.log.3"), None);
        // None kept: the file starts again.
        let mut log = LogFile::new(&path, 10, 0).unwrap();
        log.write_all(b"six\n").unwrap();
        assert_eq!(read("server.log").unwrap(), "six\n");
        assert_eq!(read("server.log.1").unwrap(), "four\nfive\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
