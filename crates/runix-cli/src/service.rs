//! `runix agent install`, `runix server install` and their `uninstall`: the agent, or
//! the server, as a service of the machine, started with it and started again when it
//! stops. On Linux, a unit of systemd (of the user, or of the system with `--system`);
//! on a Mac, a LaunchAgent of launchd, in the session of the user (where Xcode and the
//! simulators are, for an agent); on Windows, a service of its manager, under an account
//! of its own ([`windows`]).
//!
//! A secret (the token, the address of the database) is never in the command line of
//! the service: in a file only its owner reads (the environment file of the unit, or
//! the property list of the LaunchAgent, or what the service of Windows reads).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::Paint;

#[cfg(windows)]
#[path = "windows.rs"]
mod windows;

/// Where there is no Windows: never called, as `cfg!(windows)` is asked first.
#[cfg(not(windows))]
mod windows {
    use super::Kind;
    use std::path::{Path, PathBuf};

    const NONE: &str = "this is not Windows";

    pub fn administrator() -> String {
        NONE.into()
    }
    pub fn allowed() -> Result<(), String> {
        Err(NONE.into())
    }
    pub fn folder(_: Kind) -> PathBuf {
        PathBuf::new()
    }
    pub fn own_folder(_: &Path) -> Result<(), String> {
        Err(NONE.into())
    }
    pub fn install(_: Kind, _: &Path, _: &Path, _: &Path) -> Result<(), String> {
        Err(NONE.into())
    }
    pub fn start(_: Kind, _: &Path) -> Result<(), String> {
        Err(NONE.into())
    }
    pub fn stop(_: Kind) -> Result<(), String> {
        Err(NONE.into())
    }
    pub fn remove(_: Kind) -> Result<(), String> {
        Err(NONE.into())
    }
    pub fn state(_: Kind) -> String {
        NONE.into()
    }
    pub fn hosted() -> Option<std::process::ExitCode> {
        None
    }
}

/// When the manager of the services of Windows started this program: the service, until it
/// is told to stop.
pub fn hosted() -> Option<ExitCode> {
    windows::hosted()
}

/// Which part of RUNIX runs as the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Agent,
    Server,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Agent => "agent",
            Kind::Server => "server",
        }
    }

    fn unit(self) -> String {
        format!("runix-{}.service", self.word())
    }

    fn label(self) -> String {
        format!("org.runix.{}", self.word())
    }
}

/// What the agent service runs: `runix agent run` and its options.
pub struct Install {
    pub server: String,
    pub token: Option<String>,
    pub name: Option<String>,
    /// None: what this machine registered with, else 1.
    pub capacity: Option<usize>,
    /// None: a lasting folder of its own.
    pub work: Option<PathBuf>,
    pub keep: bool,
    /// The organisations it is reserved to; none: shared.
    pub organisations: Vec<String>,
    /// The projects it is reserved to (`acme/api`).
    pub projects: Vec<String>,
    /// Its tags.
    pub tags: Vec<String>,
    /// The most a job gets.
    pub most: crate::JobMost,
    /// Its jobs are kept apart from the machine.
    pub isolate: bool,
    /// On macOS, they use the simulators all the same.
    pub simulators: bool,
    pub container_runtime: Option<String>,
    pub container_apparmor: Option<String>,
    /// A unit of the system (Linux, as root) rather than of the user.
    pub system: bool,
    /// Started now (and at every start of the machine, or session).
    pub start: bool,
}

/// What the server service runs: `runix server` and its options.
pub struct ServerInstall {
    pub listen: String,
    /// Its folder (by default, one of the user's, or `/var/lib/runix` with `--system`).
    pub data: Option<PathBuf>,
    /// The other options of `runix server`, checked already.
    pub options: Vec<String>,
    /// The secrets these options read from the environment (the tokens of the peers).
    pub secrets: Vec<(String, String)>,
    pub system: bool,
    pub start: bool,
}

/// The variables of the environment of the server that are secrets: kept with the
/// service when they are set where it is installed.
const SERVER_SECRETS: [&str; 6] = [
    "RUNIX_DATABASE_URL",
    "RUNIX_WEBHOOK_SECRET",
    "RUNIX_FORGE_TOKEN",
    "RUNIX_SECRETS_KEY",
    "RUNIX_SIGNING_KEY",
    "RUNIX_ASSISTANT_KEY",
];

/// Where the files of the service go.
struct Files {
    /// The unit, or the property list.
    definition: PathBuf,
    /// The environment file of the unit (Linux).
    environment: Option<PathBuf>,
    /// Where it writes what it says (macOS, Windows).
    log: Option<PathBuf>,
}

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_owned())
}

fn files(kind: Kind, system: bool) -> Result<Files, String> {
    let word = kind.word();
    if cfg!(target_os = "macos") {
        if system {
            return Err(format!(
                "the {word} of a Mac runs in the session of a user: install it without --system"
            ));
        }
        let home = home()?;
        return Ok(Files {
            definition: home
                .join("Library/LaunchAgents")
                .join(format!("{}.plist", kind.label())),
            environment: None,
            log: Some(home.join(format!("Library/Logs/runix-{word}.log"))),
        });
    }
    if cfg!(windows) {
        let own = windows::folder(kind);
        return Ok(Files {
            definition: own.join("service.json"),
            environment: None,
            log: Some(own.join("log").join(format!("{word}.log"))),
        });
    }
    if !cfg!(target_os = "linux") {
        return Err(format!(
            "the {word} is installed as a service on Linux (systemd), macOS (launchd) and Windows; elsewhere, run it with `runix {}`",
            if kind == Kind::Agent {
                "agent run"
            } else {
                "server"
            }
        ));
    }
    if system {
        return Ok(Files {
            definition: PathBuf::from("/etc/systemd/system").join(kind.unit()),
            environment: Some(PathBuf::from(format!("/etc/runix/{word}.env"))),
            log: None,
        });
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|c| !c.is_empty())
        .map(PathBuf::from)
        .map_or_else(|| home().map(|h| h.join(".config")), Ok)?;
    Ok(Files {
        definition: config.join("systemd/user").join(kind.unit()),
        environment: Some(config.join(format!("runix/{word}.env"))),
        log: None,
    })
}

/// The command line of the agent service.
fn arguments(install: &Install, exe: &Path) -> Vec<String> {
    let mut out = vec![
        exe.display().to_string(),
        "agent".into(),
        "run".into(),
        "--server".into(),
        install.server.clone(),
        "--capacity".into(),
        install.capacity.unwrap_or(1).to_string(),
    ];
    if let Some(name) = &install.name {
        out.extend(["--name".into(), name.clone()]);
    }
    if let Some(work) = &install.work {
        out.extend(["--work".into(), work.display().to_string()]);
    }
    if install.keep {
        out.push("--keep".into());
    }
    if !install.organisations.is_empty() {
        out.extend(["--organisations".into(), install.organisations.join(",")]);
    }
    if !install.projects.is_empty() {
        out.extend(["--projects".into(), install.projects.join(",")]);
    }
    if !install.tags.is_empty() {
        out.extend(["--tags".into(), install.tags.join(",")]);
    }
    out.extend(install.most.options());
    if install.isolate {
        out.push("--isolate".into());
    }
    if install.simulators {
        out.push("--simulators".into());
    }
    if let Some(runtime) = &install.container_runtime {
        out.extend(["--container-runtime".into(), runtime.clone()]);
    }
    if let Some(profile) = &install.container_apparmor {
        out.extend(["--container-apparmor".into(), profile.clone()]);
    }
    out
}

/// A word of a command line of systemd: quoted, its specifiers and variables escaped.
fn systemd_word(word: &str) -> String {
    let escaped = word
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// A value of an environment file of systemd.
fn systemd_value(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The unit of systemd.
fn unit(kind: Kind, arguments: &[String], environment: &Path, system: bool) -> String {
    let command: Vec<String> = arguments.iter().map(|a| systemd_word(a)).collect();
    format!(
        "# Written by `runix {word} install`; removed by `runix {word} uninstall`.\n\
         [Unit]\n\
         Description=RUNIX {word}\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         EnvironmentFile={}\n\
         ExecStart={}\n{}\
         Restart=always\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy={}\n",
        environment.display(),
        command.join(" "),
        // The agent asks its jobs to end itself, then gives them back.
        match kind {
            Kind::Agent => "KillMode=mixed\n",
            Kind::Server => "",
        },
        if system {
            "multi-user.target"
        } else {
            "default.target"
        },
        word = kind.word(),
    )
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The property list of the LaunchAgent.
fn plist(kind: Kind, arguments: &[String], environment: &[(&str, String)], log: &Path) -> String {
    let word = kind.word();
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <!-- Written by `runix {word} install`; removed by `runix {word} uninstall`. -->\n\
         <plist version=\"1.0\">\n<dict>\n"
    );
    out.push_str(&format!(
        "  <key>Label</key>\n  <string>{}</string>\n  <key>ProgramArguments</key>\n  <array>\n",
        kind.label()
    ));
    for a in arguments {
        out.push_str(&format!("    <string>{}</string>\n", xml(a)));
    }
    out.push_str("  </array>\n  <key>EnvironmentVariables</key>\n  <dict>\n");
    for (k, v) in environment {
        out.push_str(&format!(
            "    <key>{}</key>\n    <string>{}</string>\n",
            xml(k),
            xml(v)
        ));
    }
    let log = xml(&log.display().to_string());
    out.push_str(&format!(
        "  </dict>\n  <key>RunAtLoad</key>\n  <true/>\n  <key>KeepAlive</key>\n  <true/>\n  \
         <key>ProcessType</key>\n  <string>Interactive</string>\n  \
         <key>StandardOutPath</key>\n  <string>{log}</string>\n  \
         <key>StandardErrorPath</key>\n  <string>{log}</string>\n</dict>\n</plist>\n"
    ));
    out
}

/// What the service of Windows runs, and with which environment.
fn definition(arguments: &[String], environment: &[(&str, String)]) -> String {
    let environment: std::collections::BTreeMap<_, _> =
        environment.iter().map(|(n, v)| (*n, v)).collect();
    serde_json::json!({ "arguments": arguments, "environment": environment }).to_string()
}

/// The command line and the environment of a service of Windows, as [`definition`] wrote
/// them.
fn definition_parts(text: &str) -> (Vec<String>, Vec<(String, String)>) {
    #[derive(Default, serde::Deserialize)]
    struct Definition {
        arguments: Vec<String>,
        environment: std::collections::BTreeMap<String, String>,
    }
    let read: Definition = serde_json::from_str(text).unwrap_or_default();
    (read.arguments, read.environment.into_iter().collect())
}

/// Writes `text` to `path`, readable by its owner only.
fn private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        // An earlier file keeps its mode: set it again.
        if path.exists() {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    options.open(path)?.write_all(text.as_bytes())
}

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{program} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// The launchd domain of the user: `gui/UID`.
fn domain() -> Result<String, String> {
    let out = std::process::Command::new("id")
        .arg("-u")
        .output()
        .map_err(|e| format!("id: {e}"))?;
    Ok(format!(
        "gui/{}",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

fn systemctl(system: bool, args: &[&str]) -> Result<(), String> {
    let mut all = Vec::new();
    if !system {
        all.push("--user");
    }
    all.extend_from_slice(args);
    run("systemctl", &all)
}

/// The token of the service, from `given` or RUNIX_TOKEN.
fn token(given: Option<String>, what: &str) -> Result<String, String> {
    let token = given
        .or_else(|| std::env::var("RUNIX_TOKEN").ok())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| format!("{what} is needed: RUNIX_TOKEN"))?;
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._~+/=-".contains(&b))
    {
        return Err("the token has characters a token never has".into());
    }
    Ok(token)
}

fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe()
        .and_then(|e| e.canonicalize())
        .map(|e| plain(&e))
        .map_err(|e| format!("where this runix is: {e}"))
}

/// A path of Windows as everyone writes it: `C:\runix.exe`, not `\\?\C:\runix.exe`.
fn plain(path: &Path) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(p) if p.as_bytes().get(1) == Some(&b':') => PathBuf::from(p),
        _ => path.to_owned(),
    }
}

/// How this shell gets out of its network: the service has the same way.
const PROXIES: &[&str] = &[
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "no_proxy",
];

/// What this shell has of the network, for a service that starts without it: its proxies,
/// the authorities it trusts and the certificate it presents, their files found from
/// anywhere.
fn network() -> Vec<(&'static str, String)> {
    let tls = [
        runix_runner::tls::CA,
        runix_runner::tls::CERT,
        runix_runner::tls::KEY,
    ];
    let set = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    // The names of Windows are the same in capitals or not.
    let proxies = PROXIES
        .iter()
        .filter(|n| !cfg!(windows) || n.starts_with(|c: char| c.is_ascii_uppercase()))
        .filter_map(|n| Some((*n, set(n)?)));
    let files = tls
        .iter()
        .chain(runix_sandbox::AUTHORITIES)
        .filter_map(|n| {
            let value = set(n)?;
            // A list of folders (SSL_CERT_DIR) is no path of its own: as it is.
            let found = std::path::absolute(&value)
                .ok()
                .filter(|path| path.exists())
                .map(|path| path.display().to_string());
            Some((*n, found.unwrap_or(value)))
        });
    proxies.chain(files).collect()
}

/// Writes the service `kind` that runs `arguments` with `environment` and works in
/// `folder`, and starts it when asked.
fn write(
    kind: Kind,
    arguments: &[String],
    folder: &Path,
    mut environment: Vec<(&str, String)>,
    system: bool,
    start: bool,
    paint: &Paint,
) -> ExitCode {
    let fail = |why: String| {
        eprintln!("{} {why}", paint.err("✗"));
        ExitCode::FAILURE
    };
    let word = kind.word();
    let files = match files(kind, system) {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    // The service finds the tools this shell finds, and its plugins.
    environment.push(("PATH", std::env::var("PATH").unwrap_or_default()));
    if let Ok(plugins) = std::env::var(runix_plugin::PATH_VARIABLE) {
        environment.push((runix_plugin::PATH_VARIABLE, plugins));
    }
    // And the networks inside its jobs may reach (`network: restricted`).
    if let Ok(internal) = std::env::var(runix_executor::INTERNAL_NETWORKS) {
        environment.push((runix_executor::INTERNAL_NETWORKS, internal));
    }
    environment.extend(network());
    if let Some((name, _)) = environment.iter().find(|(_, v)| v.contains('\n')) {
        return fail(format!("{name} has a line break: it cannot be kept"));
    }
    let written = match (&files.environment, &files.log) {
        (Some(file), _) => {
            let mut text =
                format!("# The environment of the RUNIX {word}: its secrets stay here.\n");
            for (name, value) in &environment {
                text.push_str(&format!("{name}={}\n", systemd_value(value)));
            }
            private(file, &text)
                .and_then(|()| private(&files.definition, &unit(kind, arguments, file, system)))
        }
        (None, Some(_)) if cfg!(windows) => {
            private(&files.definition, &definition(arguments, &environment))
        }
        (None, Some(log)) => private(
            &files.definition,
            &plist(kind, arguments, &environment, log),
        ),
        (None, None) => unreachable!("a unit has its environment, a LaunchAgent its log"),
    };
    if let Err(e) = written {
        return fail(format!("{}: {e}", files.definition.display()));
    }
    if cfg!(windows)
        && let Err(e) = windows::install(kind, Path::new(&arguments[0]), &files.definition, folder)
    {
        return fail(e);
    }
    println!(
        "{} the {word} is installed: {}",
        paint.ok("✓"),
        files.definition.display()
    );
    let secrets: Vec<&str> = environment
        .iter()
        .map(|(n, _)| *n)
        .filter(|n| {
            ![
                "PATH",
                runix_plugin::PATH_VARIABLE,
                runix_executor::INTERNAL_NETWORKS,
            ]
            .contains(n)
        })
        .collect();
    if !secrets.is_empty() {
        println!(
            "  {} in {} ({} only)",
            secrets.join(", "),
            files
                .environment
                .as_ref()
                .map_or_else(|| "it".to_owned(), |file| file.display().to_string()),
            if cfg!(windows) {
                "for administrators and its account"
            } else {
                "yours"
            }
        );
    }
    let label = kind.label();
    let unit_name = kind.unit();
    if !start {
        if cfg!(windows) {
            println!("{}", paint.dim(&format!("start it: runix {word} start")));
        } else if cfg!(target_os = "macos") {
            println!(
                "{}",
                paint.dim(&format!(
                    "start it: launchctl bootstrap {} {}",
                    domain().unwrap_or_default(),
                    files.definition.display()
                ))
            );
        } else {
            let user = if system { "" } else { "--user " };
            println!(
                "{}",
                paint.dim(&format!(
                    "start it: systemctl {user}daemon-reload && systemctl {user}enable {unit_name} && systemctl {user}restart {unit_name}"
                ))
            );
        }
        return ExitCode::SUCCESS;
    }
    let started = if cfg!(windows) {
        // One that runs is replaced by the new one.
        windows::stop(kind).and_then(|()| windows::start(kind, Path::new(&arguments[0])))
    } else if cfg!(target_os = "macos") {
        domain().and_then(|d| {
            // One loaded already is replaced by the new one.
            let _ = run("launchctl", &["bootout", &format!("{d}/{label}")]);
            run(
                "launchctl",
                &["bootstrap", &d, &files.definition.display().to_string()],
            )
        })
    } else {
        systemctl(system, &["daemon-reload"])
            .and_then(|()| systemctl(system, &["enable", "--now", &unit_name]))
            .and_then(|()| systemctl(system, &["restart", &unit_name]))
    };
    match started {
        Ok(()) => {
            println!("{} started, and at every start", paint.ok("✓"));
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("installed, not started: {e}")),
    }
}

/// The folder of an agent installed for the user, or for the system, when it is given
/// none: one that lasts, as its identity is there, and without a space in its path, which
/// builds take badly.
fn default_work(system: bool) -> Result<PathBuf, String> {
    if cfg!(windows) {
        return Ok(windows::folder(Kind::Agent).join("work"));
    }
    if system {
        return Ok(PathBuf::from("/var/lib/runix-agent"));
    }
    if cfg!(target_os = "macos") {
        return Ok(home()?.join(".runix/agent"));
    }
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        // A relative one is ignored, as its standard asks: the service starts elsewhere.
        .filter(|d| d.is_absolute())
        .map(|d| d.join("runix/agent"))
        .map_or_else(|| home().map(|h| h.join(".local/state/runix/agent")), Ok)
}

/// Makes a folder of a service, its owner's only.
fn own_folder(path: &Path) -> Result<(), String> {
    if cfg!(windows) {
        return windows::own_folder(path);
    }
    // Only Unix narrows its permissions: elsewhere the closure does nothing more.
    #[cfg_attr(not(unix), allow(clippy::bind_instead_of_map))]
    std::fs::create_dir_all(path)
        .and_then(|()| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        })
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Takes over, in `work`, the identity this machine has for `servers` in the folder agents
/// were given before when none was named: it stays the agent it is. Only what belongs to
/// this user: anyone may make that folder, in the temporary one of the machine. From where
/// it was taken, if it was.
#[cfg(unix)]
fn take_over(work: &Path, servers: &str) -> Result<Option<PathBuf>, String> {
    use runix_runner::{IDENTITY, Identity};
    use std::os::unix::fs::MetadataExt;

    let to = work.join(IDENTITY);
    let before = crate::remote::default_work();
    let from = before.join(IDENTITY);
    if to.exists() {
        return Ok(None);
    }
    let of = |path: &Path| std::fs::symlink_metadata(path).ok();
    let Some(me) = of(work).map(|m| m.uid()) else {
        return Ok(None);
    };
    let mine = of(&before).is_some_and(|m| m.is_dir() && m.uid() == me)
        && of(&from).is_some_and(|m| m.is_file() && m.uid() == me);
    let Some(identity) = mine
        .then_some(&from)
        .and_then(|from| Identity::of(from, servers))
    else {
        return Ok(None);
    };
    // Not from under an agent that runs with it: two would share one secret.
    let _claim = runix_runner::claim(&before).map_err(|e| e.to_string())?;
    identity
        .save(&to)
        .map_err(|e| format!("{}: {e}", to.display()))?;
    std::fs::remove_file(&from).map_err(|e| format!("{}: {e}", from.display()))?;
    Ok(Some(from))
}

#[cfg(not(unix))]
fn take_over(_: &Path, _: &str) -> Result<Option<PathBuf>, String> {
    Ok(None)
}

/// Registers this machine with the code of an invitation, as its service will run it.
fn enrol(
    install: &Install,
    work: &Path,
    code: String,
) -> Result<crate::remote::Enrolled, runix_runner::Error> {
    crate::remote::enrol(
        crate::remote::AgentRun {
            server: install.server.clone(),
            token: None,
            name: install.name.clone(),
            capacity: install.capacity,
            work: Some(work.to_owned()),
            keep: install.keep,
            organisations: install.organisations.clone(),
            projects: install.projects.clone(),
            tags: install.tags.clone(),
            isolate: install.isolate,
            simulators: install.simulators,
            container_runtime: install.container_runtime.clone(),
            container_apparmor: install.container_apparmor.clone(),
            most: install.most.clone(),
            ephemeral: false,
        },
        code,
    )
}

/// Whether a service can be installed here, by whoever asks.
fn may(kind: Kind, system: bool) -> Result<(), String> {
    files(kind, system)?;
    if cfg!(windows) {
        windows::allowed()?;
        // Where its definition goes.
        windows::own_folder(&windows::folder(kind))?;
    }
    Ok(())
}

/// `runix agent install`.
pub fn install(mut install: Install, paint: &Paint) -> ExitCode {
    let fail = |why: String| {
        eprintln!("{} {why}", paint.err("✗"));
        ExitCode::FAILURE
    };
    // Said now, not by a service that does not start.
    if let Err(e) = install.most.read() {
        return fail(e);
    }
    if let Some(name) = &install.container_runtime
        && let Err(e) = runix_executor::docker::runtime(name)
    {
        return fail(format!("--container-runtime: {e}"));
    }
    if let Some(name) = &install.container_apparmor
        && let Err(e) = runix_executor::docker::apparmor(name)
    {
        return fail(format!("--container-apparmor: {e}"));
    }
    if !(install.server.starts_with("http://") || install.server.starts_with("https://")) {
        return fail(format!(
            "`{}` is not the address of a server: http://… or https://…",
            install.server
        ));
    }
    // The service would only say it in its log, again and again.
    if let Err(e) = runix_runner::tls::config() {
        return fail(e);
    }
    crate::remote::warn_in_the_clear(&install.server, paint);
    // Not where no service can be: before anything is made.
    if let Err(e) = may(Kind::Agent, install.system) {
        return fail(e);
    }
    let exe = match current_exe() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    // Its folder, as the service will find it wherever it starts.
    let (work, taken) = match install.work.take() {
        Some(given) => match std::path::absolute(&given) {
            Ok(work) if cfg!(windows) => match own_folder(&work) {
                Ok(()) => (work, Ok(None)),
                Err(e) => return fail(e),
            },
            Ok(work) => (work, Ok(None)),
            Err(e) => return fail(format!("--work {}: {e}", given.display())),
        },
        None => {
            let made = default_work(install.system).and_then(|w| own_folder(&w).map(|()| w));
            match made {
                Ok(work) => {
                    let taken = take_over(&work, &install.server);
                    (work, taken)
                }
                Err(e) => return fail(e),
            }
        }
    };
    match taken {
        Ok(None) => {}
        Ok(Some(from)) => println!("  its identity was in {}: moved", from.display()),
        Err(e) => return fail(e),
    }
    println!("  its folder: {}", work.display());
    // Registered already, this machine needs no token: none is kept with the service, where
    // its jobs could read it.
    let kept = runix_runner::Identity::of(&work.join(runix_runner::IDENTITY), &install.server);
    let given = install
        .token
        .take()
        .or_else(|| std::env::var("RUNIX_TOKEN").ok())
        .filter(|t| !t.is_empty());
    let mut environment = Vec::new();
    // What its server is told only as it registers.
    let told: Vec<&str> = [
        ("--organisations", !install.organisations.is_empty()),
        ("--projects", !install.projects.is_empty()),
        ("--tags", !install.tags.is_empty()),
        (
            "--name",
            kept.as_ref().is_some_and(|k| {
                k.name.is_some() && install.name.is_some() && install.name != k.name
            }),
        ),
        (
            "--capacity",
            kept.as_ref().is_some_and(|k| {
                k.capacity.is_some() && install.capacity.is_some() && install.capacity != k.capacity
            }),
        ),
    ]
    .into_iter()
    .filter_map(|(option, given)| given.then_some(option))
    .collect();
    // Registered by a version that did not keep them: neither is guessed in silence.
    let unknown: Vec<&str> = kept
        .iter()
        .flat_map(|k| {
            [
                ("--name", k.name.is_none() && install.name.is_none()),
                (
                    "--capacity",
                    k.capacity.is_none() && install.capacity.is_none(),
                ),
            ]
        })
        .filter_map(|(option, missing)| missing.then_some(option))
        .collect();
    let code = given
        .as_ref()
        .is_some_and(|t| t.starts_with(runix_auth::INVITATION_PREFIX));
    if let Some(kept) = kept.as_ref().filter(|_| code || given.is_none()) {
        install.name = install.name.or_else(|| kept.name.clone());
        install.capacity = install.capacity.or(kept.capacity);
    }
    match (kept, given) {
        // The code of an invitation serves once: now, not each time the service starts.
        (kept, Some(given)) if code => match enrol(&install, &work, given) {
            Ok(new) => println!("  {}: no token is kept", new.said()),
            // Installed again with the code it registered with.
            Err(runix_runner::Error::Refused(401, why)) if kept.is_some() => println!(
                "  {why}. This machine is registered already{}: it stays as it is, and no token is kept",
                kept.map(|k| format!(" as {}", k.agent)).unwrap_or_default()
            ),
            Err(e) => return fail(e.to_string()),
        },
        (Some(kept), None) => {
            println!(
                "  registered with {} as {}: no token is kept",
                kept.server, kept.agent
            );
            if !unknown.is_empty() {
                println!(
                    "  {}: not kept by the runix that registered it, so by default here (the name of this machine, 1 job at a time): install it again with what runix agent list says of {}",
                    unknown.join(", "),
                    kept.agent
                );
            }
            // Not to be taken for reserved, when its server gives it the jobs of anyone.
            if !told.is_empty() {
                println!(
                    "  {}: its server knows of it what it registered with, and nothing else; to change that, install it again with a token or the code of an invitation",
                    told.join(", ")
                );
            }
        }
        (_, given) => match token(given, "a registration token, or the code of an invitation,") {
            Ok(token) => environment.push(("RUNIX_TOKEN", token)),
            Err(e) => return fail(e),
        },
    }
    // The name it has now: that of a Mac may change with its network, and what the server
    // remembers of a machine (its caches, the time its jobs take) is under its name.
    install.name = install
        .name
        .or_else(|| Some(runix_runner_agent::host_name()));
    install.work = Some(work.clone());
    write(
        Kind::Agent,
        &arguments(&install, &exe),
        &work,
        environment,
        install.system,
        install.start,
        paint,
    )
}

/// The folder of a server installed for the user, or for the system.
fn default_data(system: bool) -> Result<PathBuf, String> {
    if cfg!(windows) {
        return Ok(windows::folder(Kind::Server).join("work"));
    }
    if system {
        return Ok(PathBuf::from("/var/lib/runix"));
    }
    if cfg!(target_os = "macos") {
        return Ok(home()?.join("Library/Application Support/RUNIX"));
    }
    std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("runix"))
        .map_or_else(|| home().map(|h| h.join(".local/share/runix")), Ok)
}

/// `runix server install`.
pub fn install_server(install: ServerInstall, paint: &Paint) -> ExitCode {
    let fail = |why: String| {
        eprintln!("{} {why}", paint.err("✗"));
        ExitCode::FAILURE
    };
    let token = match token(None, "the token of the server") {
        Ok(t) => t,
        Err(e) => return fail(e),
    };
    if let Err(e) = may(Kind::Server, install.system) {
        return fail(e);
    }
    // The folder, as the service will find it wherever it starts.
    let data = match install
        .data
        .map_or_else(|| default_data(install.system), Ok)
    {
        Ok(d) if d.is_absolute() => d,
        Ok(d) => match std::env::current_dir() {
            Ok(here) => here.join(d),
            Err(e) => return fail(format!("where this is: {e}")),
        },
        Err(e) => return fail(e),
    };
    if let Err(e) = own_folder(&data) {
        return fail(e);
    }
    let exe = match current_exe() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    let mut arguments = vec![
        exe.display().to_string(),
        "server".into(),
        "--listen".into(),
        install.listen,
        "--data".into(),
        data.display().to_string(),
    ];
    arguments.extend(install.options);
    let mut environment = vec![("RUNIX_TOKEN", token)];
    for name in SERVER_SECRETS {
        if let Ok(value) = std::env::var(name)
            && !value.is_empty()
        {
            environment.push((name, value));
        }
    }
    for (name, value) in &install.secrets {
        environment.push((name.as_str(), value.clone()));
    }
    if !environment.iter().any(|(n, _)| *n == "RUNIX_DATABASE_URL") {
        println!(
            "{}",
            paint.dim("no RUNIX_DATABASE_URL: the server will keep its state in memory only")
        );
    }
    println!("  its folder: {}", data.display());
    write(
        Kind::Server,
        &arguments,
        &data,
        environment,
        install.system,
        install.start,
        paint,
    )
}

/// `runix agent uninstall`, `runix server uninstall`.
pub fn uninstall(kind: Kind, system: bool, paint: &Paint) -> ExitCode {
    let word = kind.word();
    let files = match files(kind, system) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if cfg!(windows)
        && let Err(e) = windows::allowed()
    {
        eprintln!("{} {e}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    if !files.definition.exists() {
        println!(
            "{} no {word} is installed here ({})",
            paint.ok("✓"),
            files.definition.display()
        );
        return ExitCode::SUCCESS;
    }
    // Stopped if it runs; not running is not a failure.
    if cfg!(windows) {
        if let Err(e) = windows::remove(kind) {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    } else if cfg!(target_os = "macos") {
        if let Ok(d) = domain() {
            let _ = run("launchctl", &["bootout", &format!("{d}/{}", kind.label())]);
        }
    } else {
        let _ = systemctl(system, &["disable", "--now", &kind.unit()]);
    }
    for path in [Some(&files.definition), files.environment.as_ref()]
        .into_iter()
        .flatten()
    {
        if let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("{} {}: {e}", paint.err("✗"), path.display());
            return ExitCode::FAILURE;
        }
    }
    if cfg!(target_os = "linux") {
        let _ = systemctl(system, &["daemon-reload"]);
    }
    println!(
        "{} the {word} is uninstalled: {} removed",
        paint.ok("✓"),
        files.definition.display()
    );
    if kind == Kind::Server {
        println!(
            "{}",
            paint.dim("its folder and its database are kept: they are its data")
        );
    } else {
        println!(
            "{}",
            paint.dim("its working folder is kept, with its identity: installed again, it is the same agent. To shut it out: runix agent revoke, where the server is managed")
        );
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Install {
        Install {
            server: "https://ci.example.org".into(),
            token: None,
            name: Some("mac mini \"2\"".into()),
            capacity: Some(2),
            work: Some(PathBuf::from("/var/runix 100%")),
            keep: true,
            organisations: vec!["acme".into(), "other".into()],
            projects: vec!["third/app".into()],
            tags: vec!["gpu".into()],
            most: crate::JobMost {
                job_memory: Some("4GB".into()),
                ..Default::default()
            },
            isolate: true,
            simulators: false,
            container_runtime: Some("runsc".into()),
            container_apparmor: Some("ci-jobs".into()),
            system: false,
            start: false,
        }
    }

    #[test]
    fn a_unit_of_systemd_quotes_its_command() {
        let args = arguments(&sample(), Path::new("/usr/local/bin/runix"));
        let text = unit(
            Kind::Agent,
            &args,
            Path::new("/home/me/.config/runix/agent.env"),
            false,
        );
        assert!(text.contains(
            "ExecStart=\"/usr/local/bin/runix\" \"agent\" \"run\" \"--server\" \"https://ci.example.org\" \
             \"--capacity\" \"2\" \"--name\" \"mac mini \\\"2\\\"\" \"--work\" \"/var/runix 100%%\" \"--keep\" \
             \"--organisations\" \"acme,other\" \"--projects\" \"third/app\" \"--tags\" \"gpu\" \"--job-memory\" \"4GB\" \"--isolate\" \"--container-runtime\" \"runsc\" \"--container-apparmor\" \"ci-jobs\"\n"
        ), "{text}");
        assert!(text.contains("EnvironmentFile=/home/me/.config/runix/agent.env\n"));
        assert!(text.contains("WantedBy=default.target\n"));
        assert!(
            text.contains("\nKillMode=mixed\nRestart=always\n"),
            "{text}"
        );
        assert!(
            unit(Kind::Agent, &args, Path::new("/etc/runix/agent.env"), true)
                .contains("multi-user.target")
        );
        assert!(
            unit(
                Kind::Server,
                &args,
                Path::new("/etc/runix/server.env"),
                true
            )
            .contains("Description=RUNIX server\n")
        );
        assert_eq!(systemd_word("$HOME"), "\"$$HOME\"");
    }

    #[test]
    fn a_launch_agent_escapes_its_strings() {
        let args = arguments(&sample(), Path::new("/opt/runix/bin/runix"));
        let text = plist(
            Kind::Agent,
            &args,
            &[("RUNIX_TOKEN", "a&b".into())],
            Path::new("/Users/me/Library/Logs/runix-agent.log"),
        );
        assert!(
            text.contains("<string>mac mini &quot;2&quot;</string>"),
            "{text}"
        );
        assert!(text.contains("<key>RUNIX_TOKEN</key>\n    <string>a&amp;b</string>"));
        assert!(text.contains("<string>org.runix.agent</string>"));
        assert!(text.contains("<key>KeepAlive</key>\n  <true/>"));
    }
}

/// A command line of a unit, as [`unit`] wrote it: each word quoted.
fn systemd_line(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut word = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => word.extend(chars.next()),
                '%' | '$' if chars.peek() == Some(&c) => {
                    chars.next();
                    word.push(c);
                }
                c => word.push(c),
            }
        }
        words.push(word);
    }
    words
}

/// The variables of an environment file, as [`write`] wrote it.
fn environment_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(name, value)| {
            let quoted = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
            let mut out = String::new();
            let mut chars = quoted.unwrap_or(value).chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    out.extend(chars.next());
                } else {
                    out.push(c);
                }
            }
            (name.to_owned(), out)
        })
        .collect()
}

fn unxml(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

/// The command line and the environment of a LaunchAgent, as [`plist`] wrote it.
fn plist_parts(text: &str) -> (Vec<String>, Vec<(String, String)>) {
    let strings = |part: &str| -> Vec<String> {
        part.split("<string>")
            .skip(1)
            .filter_map(|s| s.split_once("</string>"))
            .map(|(s, _)| unxml(s))
            .collect()
    };
    let between = |from: &str, to: &str| {
        text.split_once(from)
            .and_then(|(_, rest)| rest.split_once(to))
            .map_or("", |(inside, _)| inside)
    };
    let arguments = strings(between("<key>ProgramArguments</key>", "</array>"));
    let variables = between("<key>EnvironmentVariables</key>", "</dict>");
    let environment = variables
        .split("<key>")
        .skip(1)
        .filter_map(|s| {
            let (key, rest) = s.split_once("</key>")?;
            let value = strings(rest).into_iter().next()?;
            Some((unxml(key), value))
        })
        .collect();
    (arguments, environment)
}

/// A service installed: its files, its command line, its environment.
type Installed = (Files, Vec<String>, Vec<(String, String)>);

/// The service installed here; none when it is not installed.
fn installed(kind: Kind, system: bool) -> Result<Option<Installed>, String> {
    let files = files(kind, system)?;
    let definition = match std::fs::read_to_string(&files.definition) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && cfg!(windows) => {
            return Err(windows::administrator());
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(format!("{}: {e}", files.definition.display()));
        }
        Err(_) => return Ok(None),
    };
    let (arguments, environment) = match &files.environment {
        Some(file) => {
            let arguments = definition
                .lines()
                .find_map(|l| l.strip_prefix("ExecStart="))
                .map(systemd_line)
                .unwrap_or_default();
            let environment = std::fs::read_to_string(file)
                .map(|t| environment_file(&t))
                .map_err(|e| format!("{}: {e}", file.display()))?;
            (arguments, environment)
        }
        None if cfg!(windows) => definition_parts(&definition),
        None => plist_parts(&definition),
    };
    Ok(Some((files, arguments, environment)))
}

/// Where a server listening on `listen` is reached from this machine.
fn local_url(listen: &str) -> String {
    let reached = match listen.rsplit_once(':') {
        Some(("0.0.0.0", port)) => format!("127.0.0.1:{port}"),
        Some(("[::]", port)) => format!("[::1]:{port}"),
        _ => listen.to_owned(),
    };
    format!("http://{reached}")
}

/// The address the server of `arguments` listens on.
fn listen_of(arguments: &[String]) -> String {
    arguments
        .iter()
        .enumerate()
        .find_map(|(i, a)| {
            a.strip_prefix("--listen=")
                .map(str::to_owned)
                .or_else(|| (a == "--listen").then(|| arguments.get(i + 1).cloned())?)
        })
        .unwrap_or_else(|| "127.0.0.1:7878".to_owned())
}

/// The state its manager gives the service: `active`, `inactive`, `failed`…, or why
/// none could be had.
fn state(kind: Kind, system: bool) -> String {
    if cfg!(windows) {
        return windows::state(kind);
    }
    let out = if cfg!(target_os = "macos") {
        match domain() {
            Ok(d) => std::process::Command::new("launchctl")
                .args(["print", &format!("{d}/{}", kind.label())])
                .output(),
            Err(e) => return format!("unknown ({e})"),
        }
    } else {
        let mut command = std::process::Command::new("systemctl");
        if !system {
            command.arg("--user");
        }
        command.args(["is-active", &kind.unit()]).output()
    };
    match out {
        Err(e) => format!("unknown ({e})"),
        Ok(out) if cfg!(target_os = "macos") => {
            let text = String::from_utf8_lossy(&out.stdout);
            if !out.status.success() {
                "not loaded".to_owned()
            } else {
                text.lines()
                    .find_map(|l| l.trim().strip_prefix("state = "))
                    .unwrap_or("loaded")
                    .to_owned()
            }
        }
        // `is-active` says the state, and fails when it is not active.
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if said.is_empty() {
                format!("unknown ({})", String::from_utf8_lossy(&out.stderr).trim())
            } else {
                said
            }
        }
    }
}

/// `runix agent stop`, `runix server stop`: stops the service installed here, which
/// stays installed (it starts again with its machine, or with `start`).
pub fn stop(kind: Kind, system: bool, paint: &Paint) -> ExitCode {
    let fail = |why: String| {
        eprintln!("{} {why}", paint.err("✗"));
        ExitCode::FAILURE
    };
    let word = kind.word();
    match installed(kind, system) {
        Ok(Some(_)) => {}
        Ok(None) => return fail(format!("no {word} is installed here: runix {word} install")),
        Err(e) => return fail(e),
    }
    let stopped = if cfg!(windows) {
        windows::stop(kind)
    } else if cfg!(target_os = "macos") {
        domain().and_then(|d| run("launchctl", &["bootout", &format!("{d}/{}", kind.label())]))
    } else {
        systemctl(system, &["stop", &kind.unit()])
    };
    if let Err(e) = stopped {
        return fail(e);
    }
    println!("{} the {word} is stopped", paint.ok("✓"));
    ExitCode::SUCCESS
}

/// `runix agent start`, `runix server start`: starts the service installed here.
pub fn start(kind: Kind, system: bool, paint: &Paint) -> ExitCode {
    let fail = |why: String| {
        eprintln!("{} {why}", paint.err("✗"));
        ExitCode::FAILURE
    };
    let word = kind.word();
    let (files, arguments, _) = match installed(kind, system) {
        Ok(Some(found)) => found,
        Ok(None) => {
            return fail(format!("no {word} is installed here: runix {word} install"));
        }
        Err(e) => return fail(e),
    };
    let started = if cfg!(windows) {
        let exe = arguments.first().map(PathBuf::from).unwrap_or_default();
        windows::start(kind, &exe)
    } else if cfg!(target_os = "macos") {
        domain().and_then(|d| {
            let target = format!("{d}/{}", kind.label());
            // Loaded already: started again.
            run(
                "launchctl",
                &["bootstrap", &d, &files.definition.display().to_string()],
            )
            .or_else(|_| run("launchctl", &["kickstart", &target]))
        })
    } else {
        systemctl(system, &["start", &kind.unit()])
    };
    if let Err(e) = started {
        return fail(e);
    }
    print!("{} the {word} is started", paint.ok("✓"));
    if kind == Kind::Server {
        print!(": {}", local_url(&listen_of(&arguments)));
    }
    println!();
    ExitCode::SUCCESS
}

/// `runix server status`: the service installed here, its state, and the health of the
/// server it runs, asked with its own token.
pub fn status(system: bool, paint: &Paint) -> ExitCode {
    let (files, arguments, environment) = match installed(Kind::Server, system) {
        Ok(Some(found)) => found,
        Ok(None) => {
            eprintln!(
                "{} no server is installed here: runix server install",
                paint.err("✗")
            );
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let url = local_url(&listen_of(&arguments));
    let state = state(Kind::Server, system);
    let mark = if state == "active" || state == "running" {
        paint.ok("✓")
    } else {
        paint.err("✗")
    };
    println!(
        "{} {:<15} {}",
        paint.ok("✓"),
        "installed",
        paint.dim(&files.definition.display().to_string())
    );
    println!("{mark} {:<15} {}", "service", paint.dim(&state));
    println!("{} {:<15} {}", paint.ok("✓"), "address", paint.dim(&url));
    let token = environment
        .into_iter()
        .find_map(|(name, value)| (name == "RUNIX_TOKEN").then_some(value));
    crate::remote::status(&url, token, false, paint)
}

#[cfg(test)]
mod reading {
    use super::*;

    #[test]
    fn a_unit_is_read_back_as_it_was_written() {
        let words = [
            "/usr/bin/runix",
            "server",
            "--listen",
            "0.0.0.0:7878",
            "a \"quoted\" \\ word",
            "50%",
            "$HOME",
        ]
        .map(str::to_owned);
        let text = unit(
            Kind::Server,
            &words,
            Path::new("/etc/runix/server.env"),
            true,
        );
        let line = text
            .lines()
            .find_map(|l| l.strip_prefix("ExecStart="))
            .unwrap();
        assert_eq!(systemd_line(line), words);
        assert_eq!(listen_of(&words), "0.0.0.0:7878");
        assert_eq!(local_url(&listen_of(&words)), "http://127.0.0.1:7878");
        assert_eq!(local_url("[::]:80"), "http://[::1]:80");
        assert_eq!(listen_of(&[]), "127.0.0.1:7878");
        assert_eq!(
            listen_of(&["--listen=10.0.0.1:9000".to_owned()]),
            "10.0.0.1:9000"
        );
    }

    #[test]
    fn what_a_service_of_windows_runs_is_read_back() {
        let arguments = [r"C:\Program Files\RUNIX\runix.exe", "agent", "a \"b\" é"]
            .map(str::to_owned)
            .to_vec();
        let text = definition(
            &arguments,
            &[
                ("RUNIX_TOKEN", "t".to_owned()),
                ("PATH", r"C:\Windows;D:\a b".to_owned()),
            ],
        );
        let (read, environment) = definition_parts(&text);
        assert_eq!(read, arguments);
        assert_eq!(
            environment,
            [
                ("PATH".to_owned(), r"C:\Windows;D:\a b".to_owned()),
                ("RUNIX_TOKEN".to_owned(), "t".to_owned())
            ]
        );
        assert_eq!(definition_parts("not one"), Default::default());
        for (long, short) in [
            (r"\\?\C:\runix.exe", r"C:\runix.exe"),
            (r"\\?\UNC\server\runix.exe", r"\\?\UNC\server\runix.exe"),
            ("/usr/bin/runix", "/usr/bin/runix"),
        ] {
            assert_eq!(plain(Path::new(long)), Path::new(short));
        }
    }

    #[test]
    fn an_environment_and_a_launch_agent_are_read_back() {
        let file = format!(
            "# a comment\nRUNIX_TOKEN={}\nPATH={}\n",
            systemd_value("tok\"en\\x"),
            systemd_value("/bin:/usr/bin")
        );
        assert_eq!(
            environment_file(&file),
            [
                ("RUNIX_TOKEN".to_owned(), "tok\"en\\x".to_owned()),
                ("PATH".to_owned(), "/bin:/usr/bin".to_owned())
            ]
        );
        let arguments = ["/opt/runix".to_owned(), "a <b> & \"c\"".to_owned()];
        let text = plist(
            Kind::Server,
            &arguments,
            &[
                ("RUNIX_TOKEN", "t&<>".to_owned()),
                ("PATH", "/bin".to_owned()),
            ],
            Path::new("/tmp/log"),
        );
        let (args, env) = plist_parts(&text);
        assert_eq!(args, arguments);
        assert_eq!(
            env,
            [
                ("RUNIX_TOKEN".to_owned(), "t&<>".to_owned()),
                ("PATH".to_owned(), "/bin".to_owned())
            ]
        );
    }
}
