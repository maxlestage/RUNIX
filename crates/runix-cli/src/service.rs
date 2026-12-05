//! `runix agent install`, `runix server install` and their `uninstall`: the agent, or
//! the server, as a service of the machine, started with it and started again when it
//! stops. On Linux, a unit of systemd (of the user, or of the system with `--system`);
//! on a Mac, a LaunchAgent of launchd, in the session of the user (where Xcode and the
//! simulators are, for an agent).
//!
//! A secret (the token, the address of the database) is never in the command line of
//! the service: in a file only its owner reads (the environment file of the unit, or
//! the property list of the LaunchAgent).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::Paint;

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
    pub capacity: usize,
    pub work: Option<PathBuf>,
    pub keep: bool,
    /// The organisations it is reserved to; none: shared.
    pub organisations: Vec<String>,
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
    /// Where it writes what it says (macOS).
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
    if !cfg!(target_os = "linux") {
        return Err(format!(
            "the {word} is installed as a service on Linux (systemd) and macOS (launchd); elsewhere, run it with `runix {}`",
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
        install.capacity.to_string(),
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
         ExecStart={}\n\
         Restart=always\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy={}\n",
        environment.display(),
        command.join(" "),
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
        .map_err(|e| format!("where this runix is: {e}"))
}

/// Writes the service `kind` that runs `arguments` with `environment`, and starts it
/// when asked.
fn write(
    kind: Kind,
    arguments: &[String],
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
        (None, Some(log)) => private(
            &files.definition,
            &plist(kind, arguments, &environment, log),
        ),
        (None, None) => unreachable!("a unit has its environment, a LaunchAgent its log"),
    };
    if let Err(e) = written {
        return fail(format!("{}: {e}", files.definition.display()));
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
    match &files.environment {
        Some(file) => println!(
            "  {} in {} (yours only)",
            secrets.join(", "),
            file.display()
        ),
        None => println!("  {} in it (yours only)", secrets.join(", ")),
    }
    let label = kind.label();
    let unit_name = kind.unit();
    if !start {
        if cfg!(target_os = "macos") {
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
                    "start it: systemctl {user}daemon-reload && systemctl {user}enable --now {unit_name}"
                ))
            );
        }
        return ExitCode::SUCCESS;
    }
    let started = if cfg!(target_os = "macos") {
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

/// `runix agent install`.
pub fn install(install: Install, paint: &Paint) -> ExitCode {
    let fail = |why: String| {
        eprintln!("{} {why}", paint.err("✗"));
        ExitCode::FAILURE
    };
    let token = match token(install.token.clone(), "a registration token") {
        Ok(t) => t,
        Err(e) => return fail(e),
    };
    if !(install.server.starts_with("http://") || install.server.starts_with("https://")) {
        return fail(format!(
            "`{}` is not the address of a server: http://… or https://…",
            install.server
        ));
    }
    let exe = match current_exe() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    write(
        Kind::Agent,
        &arguments(&install, &exe),
        vec![("RUNIX_TOKEN", token)],
        install.system,
        install.start,
        paint,
    )
}

/// The folder of a server installed for the user, or for the system.
fn default_data(system: bool) -> Result<PathBuf, String> {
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
    let created = std::fs::create_dir_all(&data).and_then(|()| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    });
    if let Err(e) = created {
        return fail(format!("{}: {e}", data.display()));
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
    if !files.definition.exists() {
        println!(
            "{} no {word} is installed here ({})",
            paint.ok("✓"),
            files.definition.display()
        );
        return ExitCode::SUCCESS;
    }
    // Stopped if it runs; not running is not a failure.
    if cfg!(target_os = "macos") {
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
    if !cfg!(target_os = "macos") {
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
            capacity: 2,
            work: Some(PathBuf::from("/var/runix 100%")),
            keep: true,
            organisations: vec!["acme".into(), "other".into()],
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
             \"--organisations\" \"acme,other\"\n"
        ), "{text}");
        assert!(text.contains("EnvironmentFile=/home/me/.config/runix/agent.env\n"));
        assert!(text.contains("WantedBy=default.target\n"));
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
