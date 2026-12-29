//! The source of a job: its repository cloned, its revision checked out, with its
//! submodules and its files of Git LFS.
//!
//! The address of a submodule is chosen by whoever writes the repository. Of a pull
//! request from a fork, its submodules come from the host of its repository alone, and
//! Git is not told what the user of the agent has of their own (their configuration,
//! their helpers of credentials, their `.netrc`): a stranger is to get nothing the agent
//! may read and they may not.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use runix_executor::{End, Stream, again};

use crate::credentials::{ALIVE, over_ssh as by_ssh};
use crate::protocol::Assignment;

type Got<T = ()> = Result<T, (End, String)>;

fn refused(why: String) -> (End, String) {
    (End::Error(String::new()), why)
}

/// What the commands of Git of a job share.
struct Git<'a> {
    /// Its variables: the credential of the repository, the filters of Git LFS.
    variables: Vec<(String, String)>,
    attempt: &'a str,
    deadline: Option<Instant>,
    cancel: &'a AtomicBool,
    say: &'a dyn Fn(Stream, String),
}

/// The configuration `more`, added to that `variables` give Git.
fn configure(variables: &mut Vec<(String, String)>, more: &[(String, String)]) {
    const COUNT: &str = "GIT_CONFIG_COUNT";
    let first: usize = variables
        .iter()
        .find(|(name, _)| name == COUNT)
        .map(|(_, count)| count.clone())
        .or_else(|| std::env::var(COUNT).ok())
        .and_then(|count| count.parse().ok())
        .unwrap_or(0);
    variables.retain(|(name, _)| name != COUNT);
    for (n, (key, value)) in (first..).zip(more) {
        variables.push((format!("GIT_CONFIG_KEY_{n}"), key.clone()));
        variables.push((format!("GIT_CONFIG_VALUE_{n}"), value.clone()));
    }
    variables.push((COUNT.into(), (first + more.len()).to_string()));
}

/// The start of the addresses of the host of a repository (`https://host/`, `git@host:`),
/// without who asks; none for a path of the machine.
fn host(address: &str) -> Option<String> {
    if let Some((scheme, rest)) = address.split_once("://") {
        let at = rest.split('/').next().unwrap_or_default();
        let named = at.rsplit('@').next().unwrap_or_default();
        return match scheme {
            "http" | "https" if !named.is_empty() => Some(format!("{scheme}://{named}/")),
            "ssh" if !named.is_empty() => Some(format!("{scheme}://{at}/")),
            _ => None,
        };
    }
    let (at, _) = address.split_once(':')?;
    (at.contains('@') && !at.contains('/')).then(|| format!("{at}:"))
}

/// The addresses over SSH of a host reached over HTTP: a submodule written so is asked of
/// it as its repository was, with the same credential.
fn over_ssh(host: &str) -> Vec<String> {
    let Some((_, named)) =
        (host.split_once("://")).filter(|(scheme, _)| scheme.starts_with("http"))
    else {
        return Vec::new();
    };
    let name = named
        .trim_end_matches('/')
        .split(':')
        .next()
        .unwrap_or_default();
    vec![format!("git@{name}:"), format!("ssh://git@{name}/")]
}

/// Whether a submodule at `address` is of that host.
fn of_the_host(address: &str, host: &str) -> bool {
    address.starts_with(host)
        || over_ssh(host)
            .iter()
            .any(|a| address.starts_with(a.as_str()))
}

/// Whether two repositories are of the same host; two of the machine are.
pub fn same_host(one: &str, other: &str) -> bool {
    match (host(one), host(other)) {
        (_, Some(other)) => of_the_host(one, &other),
        (None, None) => !one.contains("://") && !other.contains("://"),
        _ => false,
    }
}

/// The seconds without a byte after which a forge is taken for gone (a machine that sleeps,
/// a router that forgot the connection): Git would wait for it until the end of the job.
/// It says something every five seconds while it prepares what it sends.
const SILENT: u32 = 120;

/// What makes Git give up a silent connection, over HTTPS and SSH; what the machine says of
/// it already (its variables, `said` of its configuration) is kept.
fn patience(address: &str, said: &dyn Fn(&str) -> bool) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if !said("GIT_HTTP_LOW_SPEED_TIME") && !said("http.lowSpeedTime") {
        out.push(("GIT_HTTP_LOW_SPEED_LIMIT", "1".to_owned()));
        out.push(("GIT_HTTP_LOW_SPEED_TIME", SILENT.to_string()));
    }
    let named = ["GIT_SSH_COMMAND", "GIT_SSH", "core.sshCommand"];
    if by_ssh(address) && !named.into_iter().any(said) {
        out.push(("GIT_SSH_COMMAND", format!("ssh {ALIVE}")));
    }
    out
}

impl Git<'_> {
    fn command(&self, args: &[&str], within: Option<&Path>) -> Command {
        let mut cmd = Command::new("git");
        cmd.args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            // Its errors are read: in English.
            .env("LC_ALL", "C")
            .env(runix_executor::leftovers::ATTEMPT, self.attempt)
            .envs(self.variables.iter().map(|(k, v)| (k, v)));
        if let Some(within) = within {
            cmd.current_dir(within);
        }
        cmd
    }

    fn run(&self, args: &[&str], within: Option<&Path>) -> Got {
        let cmd = self.command(args, within);
        match runix_executor::run_quietly(cmd, self.deadline, self.cancel) {
            (End::Exited(0), _) => Ok(()),
            (End::Error(e), _) => Err(refused(format!("git: {e}"))),
            (end @ End::TimedOut, _) => Err((end, "git: out of time: stopped".into())),
            (end @ End::Cancelled, _) => Err((end, "git: cancelled: stopped".into())),
            (end, why) => Err((end, why)),
        }
    }

    /// As [`Git::run`], asked again when the forge fails for now, `before` each time.
    fn ask(&self, args: &[&str], within: Option<&Path>, before: &dyn Fn()) -> Got {
        let mut tries = 0;
        while let Err((end, why)) = self.run(args, within) {
            let wait = match end {
                End::Exited(_) => again::wait(&why, tries),
                _ => None,
            };
            let Some(wait) = wait else {
                return Err(match tries {
                    0 => (end, why),
                    _ => (end, format!("{why} (asked {} times)", tries + 1)),
                });
            };
            tries += 1;
            (self.say)(
                Stream::Runix,
                format!(
                    "{}: asked again in {} s",
                    // What was cut, rather than what Git could not do for it.
                    why.lines()
                        .find(|line| line.contains("RPC failed") || line.contains("not responding"))
                        .or(why.lines().last())
                        .unwrap_or_default(),
                    wait.as_secs()
                ),
            );
            again::pause(wait, &|| {
                self.cancel.load(Ordering::Relaxed)
                    || self.deadline.is_some_and(|d| Instant::now() >= d)
            });
            before();
        }
        Ok(())
    }

    /// What a command that reads the clone says, in the pieces between its NUL.
    fn read(&self, args: &[&str], within: &Path) -> Vec<String> {
        let soon = Instant::now() + Duration::from_secs(60);
        let until = self.deadline.map_or(soon, |d| d.min(soon));
        let (_, said, _) =
            runix_executor::run_read(self.command(args, Some(within)), until, 16 << 20);
        said.split(|b| *b == 0)
            .filter(|piece| !piece.is_empty())
            .map(|piece| String::from_utf8_lossy(piece).into_owned())
            .collect()
    }

    /// The submodules of the repository checked out in `at`, and theirs. With `only`, from
    /// this host and no other. `shown` is where `at` is in the project.
    fn submodules(&self, at: &Path, shown: &str, only: Option<&str>) -> Got {
        if !at.join(".gitmodules").is_file() {
            return Ok(());
        }
        let within = Some(at);
        self.run(&["submodule", "--quiet", "init"], within)?;
        if let Some(only) = only {
            let of = r"^submodule\..*\.url$";
            for set in self.read(&["config", "--local", "--null", "--get-regexp", of], at) {
                let (key, address) = set.split_once('\n').unwrap_or((&set, ""));
                if !of_the_host(address, only) {
                    let name = key
                        .trim_start_matches("submodule.")
                        .trim_end_matches(".url");
                    return Err(refused(format!(
                        "the submodule {shown}{name} is not at {only}: a pull request from a fork gets no other"
                    )));
                }
            }
        }
        self.ask(
            &["submodule", "--quiet", "update", "--jobs", "4"],
            within,
            &|| {},
        )
        .map_err(|(end, why)| (end, format!("its submodules: {why}")))?;
        for entry in self.read(&["ls-files", "--stage", "-z"], at) {
            // `160000 COMMIT 0<TAB>PATH`
            let Some((what, path)) = entry.split_once('\t') else {
                continue;
            };
            let folder = at.join(path);
            if !what.starts_with("160000 ") || !folder.join(".git").exists() {
                continue;
            }
            let commit = what.split(' ').nth(1).unwrap_or_default();
            (self.say)(Stream::Runix, format!("submodule {shown}{path} @ {commit}"));
            self.submodules(&folder, &format!("{shown}{path}/"), only)?;
        }
        Ok(())
    }
}

/// Why a revision was not checked out: Git says of one that is not there that it is `not a
/// tree`, or no file.
fn missing(why: String, revision: &str) -> String {
    let there = !why.contains("is not a tree")
        && !why.contains("did not match any file")
        && !why.contains("unable to read tree");
    if there {
        return why;
    }
    format!(
        "{why}\n{revision} is not in this repository: it was not pushed there, or no branch nor tag has it any more"
    )
}

/// `git clone` of the repository, then the revision checked out with its submodules; a
/// private repository with the credential the server gave, which Git gets through its
/// environment. Stopped at the deadline, or once the job is cancelled: a server may take
/// the connection and never answer. One that fails for now is asked again.
///
/// The jobs of a pull request from a fork are never given what opens a private repository:
/// the server, which has it, then gives the repository itself (`from_server`, a bundle of
/// Git written to the path it is given).
pub(crate) fn clone(
    assignment: &Assignment,
    attempt: &str,
    into: &Path,
    deadline: Option<Instant>,
    cancel: &AtomicBool,
    say: &dyn Fn(Stream, String),
    from_server: &dyn Fn(&Path) -> Result<(), String>,
) -> Got {
    let source = &assignment.source;
    // Its key and the hosts it trusts, over SSH, removed once the clone is done.
    let prepared = (assignment.git.as_ref())
        .map(crate::credentials::GitCredential::prepare)
        .transpose()
        .map_err(refused)?;
    let mut git = Git {
        variables: prepared
            .as_ref()
            .map(|p| p.environment().to_vec())
            .unwrap_or_default(),
        attempt,
        deadline,
        cancel,
        say,
    };
    let more = patience(&source.repository, &|name| {
        if !name.contains('.') {
            return std::env::var_os(name).is_some()
                || git.variables.iter().any(|(known, _)| known == name);
        }
        !git.read(&["config", "--null", "--get", name], Path::new("."))
            .is_empty()
    });
    git.variables.extend(
        more.into_iter()
            .map(|(name, value)| (name.to_owned(), value)),
    );
    let lfs = runix_executor::on_path("git-lfs");
    if lfs {
        // As `git lfs install` does, which nobody may have run there.
        configure(
            &mut git.variables,
            &[
                ("filter.lfs.smudge", "git-lfs smudge -- %f"),
                ("filter.lfs.process", "git-lfs filter-process"),
                ("filter.lfs.required", "true"),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned())),
        );
    }
    let target = into.to_string_lossy();
    let cloned = git.ask(
        &[
            "clone",
            "--quiet",
            "--no-checkout",
            &source.repository,
            &target,
        ],
        None,
        // Git removes what it cloned, but when it was stopped.
        &|| {
            let _ = runix_executor::remove(into);
        },
    );
    let mut lfs_here = lfs;
    match cloned {
        Err((End::Exited(_), why)) if assignment.source_here => {
            say(
                Stream::Runix,
                "the repository is private, and a pull request from a fork gets nothing that opens it: the server gives its source".into(),
            );
            let _ = runix_executor::remove(into);
            let bundle = into.with_extension("bundle");
            let given = from_server(&bundle)
                .map_err(|said| {
                    (
                        End::Error(String::new()),
                        format!("{why}\nthe server: {said}"),
                    )
                })
                .and_then(|()| {
                    let from = bundle.to_string_lossy();
                    git.run(&["clone", "--quiet", "--no-checkout", &from, &target], None)
                });
            let _ = std::fs::remove_file(&bundle);
            given?;
            let set = ["remote", "set-url", "origin", &source.repository];
            git.run(&set, Some(into))?;
            // The bundle has none of the files kept beside the repository.
            git.variables
                .push(("GIT_LFS_SKIP_SMUDGE".into(), "1".into()));
            lfs_here = false;
        }
        cloned => cloned?,
    }
    git.ask(
        &[
            "checkout",
            "--quiet",
            "--detach",
            "--force",
            &source.revision,
        ],
        Some(into),
        &|| {},
    )
    .map_err(|(end, why)| (end, missing(why, &source.revision)))?;
    let at = host(&source.repository);
    if let Some(at) = &at {
        let ssh = over_ssh(at);
        let instead: Vec<_> = (ssh.into_iter())
            .map(|from| (format!("url.{at}.insteadOf"), from))
            .collect();
        if !instead.is_empty() {
            configure(&mut git.variables, &instead);
        }
    }
    // An empty home, for a fork.
    let home: PathBuf = into.with_extension("home");
    if assignment.fork && into.join(".gitmodules").is_file() {
        std::fs::create_dir_all(&home).map_err(|e| refused(format!("{}: {e}", home.display())))?;
        let nothing = home.join("gitconfig").display().to_string();
        let empty = home.display().to_string();
        git.variables.extend(
            [
                ("GIT_CONFIG_GLOBAL", &nothing),
                ("HOME", &empty),
                ("USERPROFILE", &empty),
                ("XDG_CONFIG_HOME", &empty),
            ]
            .map(|(k, v)| (k.to_owned(), v.clone())),
        );
        // No host: a path of the machine, and nothing beside it.
        git.submodules(into, "", Some(at.as_deref().unwrap_or("its repository")))?;
    } else {
        git.submodules(into, "", None)?;
    }
    if !lfs_here {
        let asked = &[
            "grep",
            "-z",
            "-l",
            "filter=lfs",
            "--",
            ".gitattributes",
            "**/.gitattributes",
        ];
        if !git.read(asked, into).is_empty() {
            say(
                Stream::Runix,
                match lfs {
                    true => "warning: this repository has files in Git LFS, which the server does not give: the job gets their pointers instead",
                    false => "warning: this repository has files in Git LFS, and this machine has no git-lfs: its jobs get their pointers instead",
                }
                .into(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_submodule_is_of_the_host_of_its_repository_or_not() {
        for (repository, at) in [
            (
                "https://git.example.org/acme/app.git",
                Some("https://git.example.org/"),
            ),
            (
                "https://ci:token@git.example.org:8443/a",
                Some("https://git.example.org:8443/"),
            ),
            (
                "ssh://git@git.example.org:22/acme/app",
                Some("ssh://git@git.example.org:22/"),
            ),
            (
                "git@git.example.org:acme/app.git",
                Some("git@git.example.org:"),
            ),
            ("/srv/git/app.git", None),
            ("file:///srv/git/app.git", None),
            ("C:\\git\\app", None),
        ] {
            assert_eq!(host(repository).as_deref(), at, "{repository}");
        }
        let at = "https://git.example.org/";
        for yes in [
            "https://git.example.org/acme/lib.git",
            "git@git.example.org:acme/lib.git",
            "ssh://git@git.example.org/acme/lib.git",
        ] {
            assert!(of_the_host(yes, at), "{yes}");
        }
        for no in [
            "https://git.example.org.evil.test/lib.git",
            "https://git.example.org@evil.test/lib.git",
            "http://git.example.org/lib.git",
            "https://git.example.org:8080/lib.git",
            "ssh://git@git.example.org:2222/lib.git",
            "ssh://root@git.example.org/lib.git",
            "git@10.0.0.7:secret.git",
            "http://169.254.169.254/latest",
            "/srv/git/lib.git",
            "ext::sh -c x",
            "",
        ] {
            assert!(!of_the_host(no, at), "{no}");
        }
        assert!(!of_the_host(
            "https://git.example.org/a",
            "git@git.example.org:"
        ));
    }

    #[test]
    fn a_revision_that_is_not_there_is_told_as_such() {
        for why in [
            "fatal: reference is not a tree: 548143b",
            "error: pathspec 'v9' did not match any file(s) known to git",
        ] {
            assert!(missing(why.into(), "v9").contains("v9 is not in this repository"));
        }
        let other = "fatal: the remote end hung up unexpectedly";
        assert_eq!(missing(other.into(), "v9"), other);
    }

    #[test]
    fn a_silent_connection_has_an_end_unless_the_machine_says_when() {
        let names = |address: &str, said: &[&str]| -> Vec<&str> {
            (patience(address, &|name| said.contains(&name)).iter())
                .map(|(name, _)| *name)
                .collect()
        };
        let http = "https://git.example.org/a.git";
        let slow = ["GIT_HTTP_LOW_SPEED_LIMIT", "GIT_HTTP_LOW_SPEED_TIME"];
        assert_eq!(names(http, &[]), slow);
        assert_eq!(names(http, &["http.lowSpeedTime"]), [""; 0]);
        assert_eq!(names(http, &["GIT_HTTP_LOW_SPEED_TIME"]), [""; 0]);
        for ssh in [
            "git@git.example.org:a.git",
            "ssh://git@git.example.org/a.git",
        ] {
            // Its submodules may be over HTTPS.
            assert_eq!(names(ssh, &[]), [slow[0], slow[1], "GIT_SSH_COMMAND"]);
            assert_eq!(names(ssh, &["GIT_SSH_COMMAND"]), slow);
            assert_eq!(names(ssh, &["core.sshCommand"]), slow);
        }
    }

    #[test]
    fn a_configuration_is_added_to_the_one_there_is() {
        let of = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            (pairs.iter())
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let mut variables = of(&[
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "a.b"),
            ("GIT_CONFIG_VALUE_0", "c"),
        ]);
        configure(&mut variables, &of(&[("d.e", "f"), ("d.e", "g")]));
        variables.sort();
        assert_eq!(
            variables,
            of(&[
                ("GIT_CONFIG_COUNT", "3"),
                ("GIT_CONFIG_KEY_0", "a.b"),
                ("GIT_CONFIG_KEY_1", "d.e"),
                ("GIT_CONFIG_KEY_2", "d.e"),
                ("GIT_CONFIG_VALUE_0", "c"),
                ("GIT_CONFIG_VALUE_1", "f"),
                ("GIT_CONFIG_VALUE_2", "g"),
            ])
        );
    }
}
