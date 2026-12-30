//! Why a job did not pass, read from what RUNIX knows of it: the step it stopped at, what
//! its exit code means, its limits, and the lines of its log that show it. No assistant
//! needed (the optional one, in `assistant.rs`, can go further).

use runix_executor::{Status, Stream, Usage};
use runix_runner::protocol::{Diagnosis, JobState, Line, NumberedLine};
use runix_workflow::model::Network;
use runix_workflow::{Action, PlannedJob};

/// How many lines of the log a diagnosis quotes, at most.
const QUOTED: usize = 12;

/// Why a job that ended badly did: none for a job that did not.
pub(crate) fn diagnose(
    planned: &PlannedJob,
    state: &JobState,
    log: &[Line],
    usage: Option<&Usage>,
) -> Option<Diagnosis> {
    let JobState::Done(status) = state else {
        return None;
    };
    let mut hints = Vec::new();
    let (summary, step, code) = match status {
        Status::Failed { step, code } => {
            let summary = match (*step, code) {
                (0, _) => "failed before its first step".to_owned(),
                (s, Some(c)) => format!("failed at {}, exit code {c}", planned.step(s)),
                (s, None) => format!("failed at {}", planned.step(s)),
            };
            (summary, Some(*step), *code)
        }
        Status::TimedOut { step } => {
            match planned.timeout {
                Some(limit) => hints.push(format!(
                    "Its limit is {}: make the step faster, or raise `timeout:`.",
                    duration(limit)
                )),
                None => hints.push("It reached the longest time a job may run.".to_owned()),
            }
            (
                format!("ran out of time at {}", planned.step(*step)),
                Some(*step),
                None,
            )
        }
        Status::Unavailable(why) => {
            hints.push(
                "No machine could run it: see where it asks to run (`runner:`, `machine:`, its `secrets:`), and the machines of the server.".to_owned(),
            );
            (format!("did not run: {why}"), None, None)
        }
        // By somebody: there is no more to say than that.
        Status::Cancelled(why) if why == "cancelled" => (why.clone(), None, None),
        Status::Cancelled(why) => (format!("cancelled: {why}"), None, None),
        Status::Skipped(why) if why.ends_with(" did not pass") || why.ends_with(" did not run") => {
            hints.push("It did not run: look at the job it waited for.".to_owned());
            (format!("skipped: {why}"), None, None)
        }
        _ => return None,
    };
    let command = step
        .filter(|s| *s > 0)
        .and_then(|s| planned.steps.get(s - 1))
        .cloned();
    // The lines of the step it stopped at: after its `$ command`, up to the next step.
    let range = match &command {
        Some(c) => {
            let start = log
                .iter()
                .rposition(|l| l.stream == Stream::Runix && l.text == format!("$ {c}"))
                .map_or(0, |i| i + 1);
            let end = log[start..]
                .iter()
                .position(|l| l.stream == Stream::Runix && l.text.starts_with("$ "))
                .map_or(log.len(), |i| start + i);
            start..end
        }
        None => 0..log.len(),
    };
    let segment: Vec<(usize, String)> = log[range.clone()]
        .iter()
        .enumerate()
        .map(|(i, l)| (range.start + i + 1, crate::ui::plain(&l.text), l.stream))
        .filter(|(_, text, stream)| {
            // What RUNIX said of the end of the step is in the summary already.
            !(*stream == Stream::Runix
                && ["exit code ", "$ ", "step "]
                    .iter()
                    .any(|told| text.starts_with(told)))
        })
        .map(|(n, text, _)| (n, text))
        .collect();
    let telling: Vec<&(usize, String)> = segment
        .iter()
        .filter(|(n, text)| {
            log[n - 1].stream == Stream::Stderr || {
                let lower = text.to_lowercase();
                [
                    "error",
                    "failed",
                    "failure",
                    "fatal",
                    "panicked",
                    "exception",
                    "traceback",
                    "not found",
                    "denied",
                    "cannot ",
                    "no such file",
                ]
                .iter()
                .any(|w| lower.contains(w))
            }
        })
        .collect();
    let quoted: Vec<&(usize, String)> = if telling.is_empty() {
        segment.iter().collect()
    } else {
        telling
    };
    let lines: Vec<NumberedLine> = quoted[quoted.len().saturating_sub(QUOTED)..]
        .iter()
        .map(|(number, text)| NumberedLine {
            number: *number,
            text: text.clone(),
        })
        .collect();
    if let Some(code) = code {
        hints.extend(meaning(code, &segment, planned, usage));
    } else if matches!(status, Status::Failed { .. }) {
        if let Some((_, why)) = segment
            .iter()
            .rev()
            .find(|(_, t)| t.starts_with("cannot start: "))
        {
            hints.push(format!(
                "Its command could not start ({}).",
                why.trim_start_matches("cannot start: ")
            ));
        } else if let Some(by) =
            (segment.iter().rev()).find_map(|(_, t)| t.strip_prefix("stopped by signal "))
        {
            // As the shell that runs it would have said it; by name, since a Mac and Linux
            // do not number them all the same.
            let code = [
                ("SIGKILL", 137),
                ("SIGSEGV", 139),
                ("SIGTERM", 143),
                ("SIGINT", 130),
            ];
            match code.iter().find(|(name, _)| by.contains(name)) {
                Some((_, code)) => hints.extend(meaning(*code, &segment, planned, usage)),
                None => hints.push(format!("Stopped by signal {by}.")),
            }
        } else if segment.iter().any(|(_, t)| t == "stopped by a signal") {
            hints.push("A signal stopped it: killed from outside, or out of memory.".to_owned());
        }
    }
    if let (Status::Failed { step, .. }, Some(_)) = (status, &command) {
        hints.extend(told(&segment, planned, *step));
    }
    if step == Some(0) && hints.is_empty() {
        hints.push(
            "Its preparation failed (its workspace, container, services or toolchains): the lines below say which.".to_owned(),
        );
    }
    Some(Diagnosis {
        summary,
        step,
        command,
        code,
        hints,
        lines,
    })
}

/// What an exit code most likely means.
fn meaning(
    code: i32,
    segment: &[(usize, String)],
    planned: &PlannedJob,
    usage: Option<&Usage>,
) -> Vec<String> {
    let mut hints = Vec::new();
    match code {
        127 => {
            // Found, but a library it needs is not: `told` says which.
            if segment.iter().any(|(_, t)| missing_library(t).is_some()) {
                return hints;
            }
            let missing = segment.iter().rev().find_map(|(_, t)| missing_command(t));
            hints.push(match missing {
                Some(name) => format!(
                    "Command not found: `{name}` is not on the machine that ran it. Install it there, declare it in `toolchains:`, or run the job in a `container:` that has it."
                ),
                None => "Command not found: a program it calls is not on the machine that ran it.".to_owned(),
            });
        }
        126 => hints.push(
            "Found but not executable: check its permissions (`chmod +x`) or its first line (`#!`)."
                .to_owned(),
        ),
        137 => {
            let mut hint =
                "Killed (SIGKILL): most often out of memory, or stopped from outside.".to_owned();
            if let Some(limit) = planned
                .resources
                .as_ref()
                .and_then(|r| r.memory.as_deref())
            {
                hint.push_str(&format!(" Its memory is limited to {limit}."));
            }
            if let Some(u) = usage.filter(|u| u.memory > 0) {
                hint.push_str(&format!(
                    " It held up to {} MB.",
                    u.memory.div_ceil(1 << 20)
                ));
            }
            hints.push(hint);
        }
        139 => hints.push(
            "Segmentation fault (SIGSEGV): the program read memory it does not own.".to_owned(),
        ),
        143 => hints.push("Stopped (SIGTERM): asked to end from outside.".to_owned()),
        130 => hints.push("Interrupted (SIGINT).".to_owned()),
        c if c > 128 && c < 160 => hints.push(format!("Stopped by signal {}.", c - 128)),
        _ => {}
    }
    hints
}

/// What the lines of the command it failed at (its step `step`, from 1) say most likely, with
/// what the job is given: no file of its project, no network, a small disk.
fn told(segment: &[(usize, String)], planned: &PlannedJob, step: usize) -> Vec<String> {
    let mut hints = Vec::new();
    if !matches!(planned.actions.get(step - 1), Some(Action::Run { .. })) {
        return hints;
    }
    let library = (segment.iter().rev()).find_map(|(_, text)| missing_library(text));
    let says = |words: &[&str]| {
        (segment.iter())
            .filter(|(_, text)| missing_library(text).is_none())
            .any(|(_, text)| words.iter().any(|word| text.contains(word)))
    };
    // What a bare system lacks for what RUNIX, or the job, installs there.
    let elsewhere =
        "Install it on the machine that ran the job, or run the job in a `container:` that has it.";
    if let Some(library) = library {
        let package = match library {
            "libatomic.so.1" => {
                ", which the Node.js published for Linux needs: package `libatomic1` of Debian, Ubuntu and openSUSE, `libatomic` of Fedora and RHEL, `gcc-libs` of Arch"
            }
            "libxml2.so.2" | "libxml2.so.16" | "libncurses.so.6" | "libsqlite3.so.0"
            | "libcurl.so.4" => {
                ", one of the four Swift needs: packages `libxml2` (`libxml2-16` on Ubuntu 26.04), `libncurses6`, `libsqlite3-0` and `libcurl4` of Debian and Ubuntu (a Swift installed before the machine got a newer `libxml2`, as with Ubuntu 26.04, is to be installed again: `runix toolchains prune --unused 0d`), `libxml2`, `ncurses-libs`, `sqlite-libs` and `libcurl` of Fedora and RHEL"
            }
            _ => "",
        };
        hints.push(format!(
            "The library `{library}` is missing{package}. {elsewhere}"
        ));
    }
    if says(&["find a valid ICU package"]) {
        hints.push(format!(
            "The libraries of ICU are missing, which .NET needs: package `libicu…` of Debian and Ubuntu (`apt-cache search libicu`), `libicu` of Fedora and RHEL, `icu-libs` of Alpine. {elsewhere} Without them, a program that needs no language runs with `env: {{ DOTNET_SYSTEM_GLOBALIZATION_INVARIANT: \"1\" }}`."
        ));
    }
    if says(&["linker `cc` not found", "linker `link.exe` not found"]) {
        hints.push(format!(
            "Rust links its programs with the C compiler of the system: package `build-essential` of Debian and Ubuntu, `gcc` of Fedora, RHEL and Arch, `build-base` of Alpine, the build tools of Visual Studio on Windows. {elsewhere}"
        ));
    }
    if (segment.iter())
        .any(|(_, text)| text.contains("version `GLIBC_") && text.contains("not found"))
    {
        hints.push(
            "The program was built for a newer Linux than the machine that ran it: build it on as old a system, or run the job in a `container:` or on a newer machine.".to_owned(),
        );
    }
    // The files of its project come with `checkout`, or by its own hand.
    let has_files = planned.actions[..step - 1]
        .iter()
        .any(|action| match action {
            Action::Builtin { name } => name == "checkout",
            Action::Run { command, .. } => command.contains("git "),
            _ => false,
        });
    if !has_files
        && says(&[
            "No such file or directory",
            "cannot find the file",
            "cannot find the path",
            "Cannot find path",
            "Cannot find module",
            "could not find `Cargo.toml`",
            "does not contain main module",
            "go.mod file not found",
            "no makefile found",
            "not a git repository",
            "existing package-lock.json",
            "ENOENT",
            "there is no POM in this directory",
            "does not contain a Gradle build",
            "Could not open input file",
            "file or directory not found",
        ])
    {
        hints.push(
            "It has no `checkout` step before this one: the files of the project are not in its workspace. Add `- checkout` to the start of its `steps:`.".to_owned(),
        );
    }
    let resources = planned.resources.as_ref();
    let network = resources.and_then(|r| r.network);
    if matches!(network, Some(Network::None | Network::Restricted))
        && says(&[
            "ould not resolve",
            "name resolution",
            "Name or service not known",
            "getaddrinfo",
            "etwork is unreachable",
            "CONNECT tunnel failed",
            "unable to resolve host",
            "no such host",
        ])
    {
        hints.push(match network {
            Some(Network::None) => "It has no network (`network: none`): what it needs is to be there before it, or its `network:` to be `restricted` to the hosts it may reach.".to_owned(),
            _ => "Its network is restricted (`network: restricted`): a host it is to reach has to be in `hosts: { allow: […] }`.".to_owned(),
        });
    }
    if says(&[
        "o space left on device",
        "ENOSPC",
        "not enough space on the disk",
    ]) {
        let limit = resources.and_then(|r| r.disk.as_deref());
        hints.push(match limit {
            Some(limit) => format!("A disk was full: it may use {limit} (`disk:` of its `resources:`), and its machine has to have it free."),
            None => "A disk was full: the one of its machine, most likely. `disk:` in its `resources:` has it given only to a machine with that much free.".to_owned(),
        });
    }
    hints
}

/// The library the loader of Linux did not find, in a line such as `node: error while
/// loading shared libraries: libatomic.so.1: cannot open shared object file: …` (`Error
/// loading shared library libatomic.so.1: …`, says that of Alpine).
fn missing_library(line: &str) -> Option<&str> {
    let after = [
        "error while loading shared libraries: ",
        "Error loading shared library ",
    ]
    .into_iter()
    .find_map(|said| line.split(said).nth(1))?;
    let name = after.split(':').next()?.trim();
    // A file that is there, but broken or of another processor, is not missing.
    let missing = after.contains("cannot open shared object file: No such file")
        || after.contains(": No such file or directory (needed by ");
    (missing && !name.is_empty() && !name.contains(' ')).then_some(name)
}

/// The command a shell did not find, in a line such as `sh: 1: cargo: not found`,
/// `bash: cargo: command not found` or `zsh: command not found: cargo`.
fn missing_command(line: &str) -> Option<String> {
    let line = line.trim();
    if let Some(rest) = line.split("command not found: ").nth(1) {
        return Some(rest.trim().to_owned()).filter(|s| !s.is_empty());
    }
    let head = line
        .strip_suffix(": command not found")
        .or_else(|| line.strip_suffix(": not found"))?;
    let name = head.rsplit(": ").next()?.trim();
    (!name.is_empty() && !name.contains(' ')).then(|| name.to_owned())
}

/// `90s`, `15m`, `2h 30m`.
fn duration(seconds: u64) -> String {
    match seconds {
        s if s < 120 => format!("{s}s"),
        s if s < 3600 || s % 3600 != 0 && s < 7200 => format!("{}m", s / 60),
        s if s % 3600 == 0 => format!("{}h", s / 3600),
        s => format!("{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(workflow: &str) -> PlannedJob {
        runix_workflow::plan(
            &runix_workflow::parse(workflow).unwrap(),
            &runix_workflow::Context::default(),
        )
        .jobs
        .remove(0)
    }

    fn line(stream: Stream, text: &str) -> Line {
        Line {
            stream,
            text: text.into(),
            at: None,
        }
    }

    #[test]
    fn a_command_not_found_is_named_with_the_lines_of_its_step() {
        let planned = job(
            "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: echo first\n      - run: cargo build\n",
        );
        let log = vec![
            line(Stream::Runix, "$ echo first"),
            line(Stream::Stdout, "first"),
            line(Stream::Stderr, "warning from the first step"),
            line(Stream::Runix, "$ cargo build"),
            line(Stream::Stdout, "\u{1b}[1mbuilding\u{1b}[0m"),
            line(Stream::Stderr, "sh: 1: cargo: not found"),
            line(Stream::Runix, "exit code 127"),
        ];
        let d = diagnose(
            &planned,
            &JobState::Done(Status::Failed {
                step: 2,
                code: Some(127),
            }),
            &log,
            None,
        )
        .unwrap();
        assert_eq!(d.summary, "failed at step 2, exit code 127");
        assert_eq!(d.step, Some(2));
        assert_eq!(d.command.as_deref(), Some("cargo build"));
        assert!(
            d.hints[0].contains("`cargo` is not on the machine"),
            "{d:?}"
        );
        // Its error line, numbered as in the whole log; not those of the step before.
        assert_eq!(
            d.lines,
            [NumberedLine {
                number: 6,
                text: "sh: 1: cargo: not found".into()
            }]
        );
    }

    /// What real tools say on a system that has little: that of a slim image.
    #[test]
    fn what_the_machine_lacks_is_named() {
        let hints = |text: &str, code: i32| {
            let planned = job("jobs:\n  t:\n    runner: linux\n    steps:\n      - run: ./build\n");
            let log = [
                line(Stream::Runix, "$ ./build"),
                line(Stream::Stderr, text),
                line(Stream::Runix, &format!("exit code {code}")),
            ];
            let failed = JobState::Done(Status::Failed {
                step: 1,
                code: Some(code),
            });
            diagnose(&planned, &failed, &log, None).unwrap().hints
        };
        for (said, code, named) in [
            (
                "node: error while loading shared libraries: libatomic.so.1: cannot open shared object file: No such file or directory",
                127,
                "The library `libatomic.so.1` is missing, which the Node.js",
            ),
            (
                "swift: error while loading shared libraries: libncurses.so.6: cannot open shared object file: No such file or directory",
                127,
                "`libncurses6`",
            ),
            (
                "Error loading shared library libfoo.so.2: No such file or directory (needed by /usr/bin/foo)",
                127,
                "The library `libfoo.so.2` is missing. Install it",
            ),
            (
                "Couldn't find a valid ICU package installed on the system. Please install libicu (or icu-libs) using your package manager and try again.",
                134,
                "The libraries of ICU are missing",
            ),
            (
                "error: linker `cc` not found",
                1,
                "`build-essential` of Debian",
            ),
            (
                "./tool: /lib/x86_64-linux-gnu/libc.so.6: version `GLIBC_2.38' not found (required by ./tool)",
                1,
                "built for a newer Linux",
            ),
        ] {
            let got = hints(said, code);
            let got: Vec<_> = got
                .iter()
                .filter(|h| !h.starts_with("Stopped by"))
                .collect();
            assert!(
                matches!(&got[..], [h] if h.contains(named)),
                "{said}: {got:?}"
            );
        }
        // There, but not one it can load: nothing to install.
        assert!(
            !hints(
                "a: error while loading shared libraries: libb.so: file too short",
                127
            )
            .iter()
            .any(|h| h.contains("missing"))
        );
    }

    /// What real tools say in an empty workspace, without network, on a full disk.
    #[test]
    fn what_a_job_is_not_given_is_said() {
        let hints = |job_says: &str, before: &str, text: &str| {
            let planned = job(&format!(
                "jobs:\n  t:\n    runner: linux\n{job_says}    steps:\n{before}      - run: ./build\n"
            ));
            let step = planned.steps.len();
            let log = [line(Stream::Runix, "$ ./build"), line(Stream::Stderr, text)];
            let failed = JobState::Done(Status::Failed {
                step,
                code: Some(1),
            });
            diagnose(&planned, &failed, &log, None).unwrap().hints
        };
        for said in [
            "error: could not find `Cargo.toml` in `/work` or any parent directory",
            "make: *** No targets specified and no makefile found.  Stop.",
            "bash: line 1: ./build: No such file or directory",
            "npm error The `npm ci` command can only install with an existing package-lock.json or",
        ] {
            let alone = hints("", "", said);
            assert!(
                matches!(&alone[..], [h] if h.contains("no `checkout` step")),
                "{said}: {alone:?}"
            );
            for before in ["      - checkout\n", "      - run: git clone x .\n"] {
                assert!(hints("", before, said).is_empty(), "{said}: {before}");
            }
        }
        let resolve = "curl: (6) Could not resolve host: example.org";
        assert!(hints("", "", resolve).is_empty());
        for (network, hint) in [("none", "has no network"), ("restricted", "`hosts:")] {
            let resources = format!("    resources: {{ network: {network} }}\n");
            let said = hints(&resources, "", resolve);
            assert!(matches!(&said[..], [h] if h.contains(hint)), "{said:?}");
        }
        let full = "cp: error writing 'a': No space left on device";
        assert!(hints("", "", full)[0].contains("the one of its machine"));
        assert!(hints("    resources: { disk: 5GB }\n", "", full)[0].contains("may use 5GB"));
    }

    #[test]
    fn a_signal_is_explained_by_its_name() {
        let planned = job("jobs:\n  t:\n    runner: linux\n    steps:\n      - run: ./check\n");
        // SIGBUS is 10 on a Mac, 7 on Linux.
        for (said, hint) in [
            ("stopped by signal 11 (SIGSEGV)", "Segmentation fault"),
            ("stopped by signal 9 (SIGKILL)", "out of memory"),
            ("stopped by signal 10 (SIGBUS)", "signal 10 (SIGBUS)"),
            // By an agent of before.
            ("stopped by a signal", "A signal stopped it"),
        ] {
            let log = [line(Stream::Runix, "$ ./check"), line(Stream::Runix, said)];
            let failed = JobState::Done(Status::Failed {
                step: 1,
                code: None,
            });
            let d = diagnose(&planned, &failed, &log, None).unwrap();
            assert!(d.hints[0].contains(hint), "{said}: {:?}", d.hints);
        }
    }

    #[test]
    fn without_an_error_line_the_last_lines_of_the_step_are_quoted() {
        let planned = job("jobs:\n  t:\n    runner: linux\n    steps:\n      - run: ./check.sh\n");
        let mut log = vec![line(Stream::Runix, "$ ./check.sh")];
        log.extend((1..=20).map(|i| line(Stream::Stdout, &format!("\u{1b}[32mstep {i}\u{1b}[0m"))));
        log.push(line(Stream::Runix, "exit code 3"));
        let d = diagnose(
            &planned,
            &JobState::Done(Status::Failed {
                step: 1,
                code: Some(3),
            }),
            &log,
            None,
        )
        .unwrap();
        assert!(d.hints.is_empty());
        assert_eq!(d.lines.len(), QUOTED);
        assert_eq!(d.lines[0].text, "step 9");
        assert_eq!(d.lines.last().unwrap().number, 21);
    }

    #[test]
    fn exit_codes_limits_and_states_are_explained() {
        let planned = job(
            "jobs:\n  t:\n    runner: linux\n    timeout: 15m\n    resources:\n      memory: 512MB\n    steps:\n      - run: ./big\n",
        );
        let usage = Usage {
            cpu_ms: 1,
            memory: 530 << 20,
            disk: None,
            received: None,
            sent: None,
        };
        let killed = diagnose(
            &planned,
            &JobState::Done(Status::Failed {
                step: 1,
                code: Some(137),
            }),
            &[],
            Some(&usage),
        )
        .unwrap();
        assert_eq!(
            killed.hints,
            [
                "Killed (SIGKILL): most often out of memory, or stopped from outside. Its memory is limited to 512MB. It held up to 530 MB."
            ]
        );
        let late = diagnose(
            &planned,
            &JobState::Done(Status::TimedOut { step: 1 }),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(late.summary, "ran out of time at step 1");
        assert_eq!(
            late.hints,
            ["Its limit is 15m: make the step faster, or raise `timeout:`."]
        );
        let gone = diagnose(
            &planned,
            &JobState::Done(Status::Unavailable("no linux machine".into())),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(gone.summary, "did not run: no linux machine");
        // A job that passed, or still runs, has nothing to diagnose.
        assert_eq!(
            diagnose(&planned, &JobState::Done(Status::Passed), &[], None),
            None
        );
        assert_eq!(diagnose(&planned, &JobState::Running, &[], None), None);
    }

    #[test]
    fn the_missing_command_is_read_from_each_shell() {
        assert_eq!(
            missing_command("sh: 1: cargo: not found").as_deref(),
            Some("cargo")
        );
        assert_eq!(
            missing_command("bash: line 1: npm: command not found").as_deref(),
            Some("npm")
        );
        assert_eq!(
            missing_command("zsh: command not found: go").as_deref(),
            Some("go")
        );
        assert_eq!(missing_command("file not found anywhere"), None);
        assert_eq!(duration(90), "90s");
        assert_eq!(duration(900), "15m");
        assert_eq!(duration(7200), "2h");
        assert_eq!(duration(9000), "2h 30m");
    }
}
