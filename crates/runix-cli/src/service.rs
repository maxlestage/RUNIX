//! `runix agent install` and `runix agent uninstall`: the agent as a service of the
//! machine, started with it and started again when it stops. On Linux, a unit of
//! systemd (of the user, or of the system with `--system`); on a Mac, a LaunchAgent of
//! launchd, in the session of the user, where Xcode and the simulators are.
//!
//! The token is never in the command line of the service: in a file only its owner
//! reads (the environment file of the unit, or the property list of the LaunchAgent).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::Paint;

/// The name of the service.
const UNIT: &str = "runix-agent.service";
const LABEL: &str = "org.runix.agent";

/// What the service runs: `runix agent run` and its options.
pub struct Install {
    pub server: String,
    pub token: Option<String>,
    pub name: Option<String>,
    pub capacity: usize,
    pub work: Option<PathBuf>,
    pub keep: bool,
    /// A unit of the system (Linux, as root) rather than of the user.
    pub system: bool,
    /// Started now (and at every start of the machine, or session).
    pub start: bool,
}

/// Where the files of the service go.
struct Files {
    /// The unit, or the property list.
    definition: PathBuf,
    /// The environment file of the unit (Linux).
    environment: Option<PathBuf>,
    /// Where the agent writes what it says (macOS).
    log: Option<PathBuf>,
}

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_owned())
}

fn files(system: bool) -> Result<Files, String> {
    if cfg!(target_os = "macos") {
        if system {
            return Err("the agent of a Mac runs in the session of a user, where Xcode and the simulators are: install it without --system".into());
        }
        let home = home()?;
        return Ok(Files {
            definition: home
                .join("Library/LaunchAgents")
                .join(format!("{LABEL}.plist")),
            environment: None,
            log: Some(home.join("Library/Logs/runix-agent.log")),
        });
    }
    if !cfg!(target_os = "linux") {
        return Err("an agent is installed as a service on Linux (systemd) and macOS (launchd); elsewhere, run `runix agent run`".into());
    }
    if system {
        return Ok(Files {
            definition: PathBuf::from("/etc/systemd/system").join(UNIT),
            environment: Some(PathBuf::from("/etc/runix/agent.env")),
            log: None,
        });
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|c| !c.is_empty())
        .map(PathBuf::from)
        .map_or_else(|| home().map(|h| h.join(".config")), Ok)?;
    Ok(Files {
        definition: config.join("systemd/user").join(UNIT),
        environment: Some(config.join("runix/agent.env")),
        log: None,
    })
}

/// The command line of the service.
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
pub fn unit(arguments: &[String], environment: &Path, system: bool) -> String {
    let command: Vec<String> = arguments.iter().map(|a| systemd_word(a)).collect();
    format!(
        "# Written by `runix agent install`; removed by `runix agent uninstall`.\n\
         [Unit]\n\
         Description=RUNIX agent\n\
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
        }
    )
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The property list of the LaunchAgent.
pub fn plist(arguments: &[String], environment: &[(&str, String)], log: &Path) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <!-- Written by `runix agent install`; removed by `runix agent uninstall`. -->\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    out.push_str(&format!(
        "  <key>Label</key>\n  <string>{LABEL}</string>\n  <key>ProgramArguments</key>\n  <array>\n"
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

/// `runix agent install`.
pub fn install(install: Install, paint: &Paint) -> ExitCode {
    let fail = |why: String| {
        eprintln!("{} {why}", paint.err("✗"));
        ExitCode::FAILURE
    };
    let Some(token) = install
        .token
        .clone()
        .or_else(|| std::env::var("RUNIX_TOKEN").ok())
        .filter(|t| !t.is_empty())
    else {
        return fail("a registration token is needed: RUNIX_TOKEN (or --token)".into());
    };
    if !token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._~+/=-".contains(&b))
    {
        return fail("the token has characters a token never has".into());
    }
    if !(install.server.starts_with("http://") || install.server.starts_with("https://")) {
        return fail(format!(
            "`{}` is not the address of a server: http://… or https://…",
            install.server
        ));
    }
    let files = match files(install.system) {
        Ok(f) => f,
        Err(e) => return fail(e),
    };
    let exe = match std::env::current_exe().and_then(|e| e.canonicalize()) {
        Ok(e) => e,
        Err(e) => return fail(format!("where this runix is: {e}")),
    };
    let arguments = arguments(&install, &exe);
    // The service finds the tools this shell finds.
    let path = std::env::var("PATH").unwrap_or_default();
    let written = match (&files.environment, &files.log) {
        (Some(environment), _) => private(
            environment,
            &format!(
                "# The environment of the RUNIX agent: its token stays here.\nRUNIX_TOKEN={}\nPATH={}\n",
                systemd_value(&token),
                systemd_value(&path)
            ),
        )
        .and_then(|()| {
            private(
                &files.definition,
                &unit(&arguments, environment, install.system),
            )
        }),
        (None, Some(log)) => private(
            &files.definition,
            &plist(
                &arguments,
                &[("RUNIX_TOKEN", token.clone()), ("PATH", path)],
                log,
            ),
        ),
        (None, None) => unreachable!("a unit has its environment, a LaunchAgent its log"),
    };
    if let Err(e) = written {
        return fail(format!("{}: {e}", files.definition.display()));
    }
    println!(
        "{} the agent is installed: {}",
        paint.ok("✓"),
        files.definition.display()
    );
    if let Some(environment) = &files.environment {
        println!("  its token in {} (yours only)", environment.display());
    }
    let label = format!("{}/{LABEL}", domain().unwrap_or_default());
    if !install.start {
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
            let user = if install.system { "" } else { "--user " };
            println!(
                "{}",
                paint.dim(&format!(
                    "start it: systemctl {user}daemon-reload && systemctl {user}enable --now {UNIT}"
                ))
            );
        }
        return ExitCode::SUCCESS;
    }
    let started = if cfg!(target_os = "macos") {
        // A LaunchAgent loaded already is replaced by the new one.
        let _ = run("launchctl", &["bootout", &label]);
        domain().and_then(|d| {
            run(
                "launchctl",
                &["bootstrap", &d, &files.definition.display().to_string()],
            )
        })
    } else {
        systemctl(install.system, &["daemon-reload"])
            .and_then(|()| systemctl(install.system, &["enable", "--now", UNIT]))
            .and_then(|()| systemctl(install.system, &["restart", UNIT]))
    };
    match started {
        Ok(()) => {
            println!("{} started, and at every start", paint.ok("✓"));
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("installed, not started: {e}")),
    }
}

/// `runix agent uninstall`.
pub fn uninstall(system: bool, paint: &Paint) -> ExitCode {
    let files = match files(system) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if !files.definition.exists() {
        println!(
            "{} no agent is installed here ({})",
            paint.ok("✓"),
            files.definition.display()
        );
        return ExitCode::SUCCESS;
    }
    // Stopped if it runs; not running is not a failure.
    if cfg!(target_os = "macos") {
        if let Ok(d) = domain() {
            let _ = run("launchctl", &["bootout", &format!("{d}/{LABEL}")]);
        }
    } else {
        let _ = systemctl(system, &["disable", "--now", UNIT]);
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
        "{} the agent is uninstalled: {} removed",
        paint.ok("✓"),
        files.definition.display()
    );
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
            system: false,
            start: false,
        }
    }

    #[test]
    fn a_unit_of_systemd_quotes_its_command() {
        let args = arguments(&sample(), Path::new("/usr/local/bin/runix"));
        let text = unit(&args, Path::new("/home/me/.config/runix/agent.env"), false);
        assert!(text.contains(
            "ExecStart=\"/usr/local/bin/runix\" \"agent\" \"run\" \"--server\" \"https://ci.example.org\" \
             \"--capacity\" \"2\" \"--name\" \"mac mini \\\"2\\\"\" \"--work\" \"/var/runix 100%%\" \"--keep\"\n"
        ), "{text}");
        assert!(text.contains("EnvironmentFile=/home/me/.config/runix/agent.env\n"));
        assert!(text.contains("WantedBy=default.target\n"));
        assert!(unit(&args, Path::new("/etc/runix/agent.env"), true).contains("multi-user.target"));
        assert_eq!(systemd_word("$HOME"), "\"$$HOME\"");
    }

    #[test]
    fn a_launch_agent_escapes_its_strings() {
        let args = arguments(&sample(), Path::new("/opt/runix/bin/runix"));
        let text = plist(
            &args,
            &[("RUNIX_TOKEN", "a&b".into())],
            Path::new("/Users/me/Library/Logs/runix-agent.log"),
        );
        assert!(
            text.contains("<string>mac mini &quot;2&quot;</string>"),
            "{text}"
        );
        assert!(text.contains("<key>RUNIX_TOKEN</key>\n    <string>a&amp;b</string>"));
        assert!(text.contains(&format!("<string>{LABEL}</string>")));
        assert!(text.contains("<key>KeepAlive</key>\n  <true/>"));
    }
}
