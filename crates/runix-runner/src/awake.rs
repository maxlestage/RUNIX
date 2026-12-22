//! A Mac held awake while its jobs run: left alone, it goes to sleep in the middle of a
//! long build, the server hears nothing more of it and gives the job up. `caffeinate`, of
//! macOS, holds it; it sleeps as its owner wants the rest of the time.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

/// What holds the machine awake, as long as it is asked to: it ends with the agent too,
/// however the agent ends.
pub(crate) struct Awake {
    /// None: a system whose machines are not put to sleep behind a job.
    program: Option<PathBuf>,
    holding: Option<Child>,
}

impl Awake {
    pub(crate) fn here() -> Awake {
        Awake::with(cfg!(target_os = "macos").then(|| "/usr/bin/caffeinate".into()))
    }

    fn with(program: Option<PathBuf>) -> Awake {
        Awake {
            program,
            holding: None,
        }
    }

    /// Holds the machine awake, or no longer. Why it cannot, once.
    pub(crate) fn hold(&mut self, wanted: bool) -> Option<String> {
        if !wanted {
            if let Some(mut child) = self.holding.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return None;
        }
        if self.holding.is_some() {
            return None;
        }
        let program = self.program.clone()?;
        // Against the sleep of a machine nobody uses (-i), until this process ends (-w).
        match Command::new(&program)
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                self.holding = Some(child);
                None
            }
            Err(e) => {
                self.program = None;
                Some(format!(
                    "this machine is not held awake while its jobs run: {}: {e}",
                    program.display()
                ))
            }
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.hold(false);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_machine_is_held_awake_as_long_as_it_is_asked() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("runix-awake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // In the place of the program of macOS: it says how it was started, and stays.
        let program = dir.join("caffeinate");
        let said = dir.join("said");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$@\" >> {}\nexec sleep 600\n",
                said.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut awake = Awake::with(Some(program));
        assert_eq!(awake.hold(false), None);
        assert!(awake.holding.is_none());
        // Asked at each turn of the agent: held once.
        for _ in 0..3 {
            assert_eq!(awake.hold(true), None);
        }
        let pid = awake.holding.as_ref().unwrap().id().to_string();
        let started = Instant::now();
        let wanted = format!("-i -w {}\n", std::process::id());
        while std::fs::read_to_string(&said).unwrap_or_default() != wanted {
            assert!(started.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(20));
        }
        let lives = || {
            Command::new("kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        assert!(lives());
        assert_eq!(awake.hold(false), None);
        assert!(!lives());

        // Where it cannot be: said once, and the jobs run all the same.
        let mut awake = Awake::with(Some(dir.join("nothing")));
        assert!(awake.hold(true).unwrap().contains("not held awake"));
        assert_eq!(awake.hold(true), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
