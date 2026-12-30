//! RUNIX LAB's controller: a whole CI infrastructure on one computer, started, scaled,
//! broken and destroyed by a command. A process in the background holds it: a real server
//! (`--lab`: it accepts faults), real Linux agents (programs of this computer, or a
//! container for each job with `--docker`) and simulated machines, as many as wanted: they
//! are logical, and only take the jobs marked `execution: simulated`.
//!
//! What is wanted of it is in a file of its folder, which the commands write and the
//! controller follows; what it holds is in another, which it writes. What it started ends
//! with it, however it ends: each reads its input, which closes with the controller.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runix_runner::protocol::{self, AgentView};
use serde::{Deserialize, Serialize};

use crate::remote::{self, Calls};
use crate::{Paint, plural};

/// How big the lab is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// 2 machines: a Linux, a Mac.
    Tiny,
    /// 6 machines.
    Developer,
    /// 16 machines.
    Standard,
    /// 50 machines.
    Large,
    /// 120 machines.
    Stress,
    /// Those of --machine, and no other.
    Custom,
}

/// What a machine of the lab is called on the command line, and the profile it has.
const KINDS: [(&str, &str); 11] = [
    ("linux", REAL),
    ("macos", "mac-mini"),
    ("macos-pro", "mac-pro"),
    ("macos-intel", "mac-intel"),
    ("linux-arm64", "arm"),
    ("linux-tiny", "tiny"),
    ("linux-small", "small"),
    ("linux-medium", "medium"),
    ("linux-large", "large"),
    ("linux-heavy", "heavy"),
    ("this", REAL),
];

/// The project the scenarios run, in the folder of the lab.
const PROJECT: &str = "project";

/// What Git is told in the containers.
const GIT_CONFIG: &str = "gitconfig";

/// Not a profile: a real agent.
const REAL: &str = "real";

/// The real machines a mode has at most: they run jobs for real, here.
fn real_ones() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 8))
}

impl Mode {
    /// Its machines, by kind. The Linux ones beyond what this computer can hold for real
    /// are simulated, as all of them where no Linux job runs.
    fn machines(self, real: bool) -> Vec<(&'static str, usize)> {
        let (linux, more) = match self {
            Mode::Tiny => (1, vec![("macos", 1)]),
            Mode::Developer => (3, vec![("macos", 2), ("linux-arm64", 1)]),
            Mode::Standard => (
                8,
                vec![("macos", 4), ("linux-arm64", 2), ("macos-intel", 2)],
            ),
            Mode::Large => (
                30,
                vec![("macos", 10), ("linux-arm64", 6), ("macos-intel", 4)],
            ),
            Mode::Stress => (
                70,
                vec![("macos", 30), ("linux-arm64", 12), ("macos-intel", 8)],
            ),
            Mode::Custom => (0, Vec::new()),
        };
        let held = if real { real_ones().min(linux) } else { 0 };
        let mut all = vec![("linux", held), ("linux-small", linux - held)];
        all.extend(more);
        all.retain(|(_, n)| *n > 0);
        all
    }
}

/// A machine that is wanted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Wanted {
    name: String,
    /// One of [`KINDS`], or the path of a profile file.
    kind: String,
}

/// What is wanted of a lab: `lab.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Lab {
    /// Names its containers.
    id: String,
    mode: Mode,
    listen: String,
    machines: Vec<Wanted>,
    /// The image of its Linux machines, when they are containers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    docker: Option<String>,
    /// What each of them gets at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    memory: Option<String>,
    /// Where its server keeps its state; in memory otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    database: Option<String>,
    step_ms: u64,
    failure_rate: f64,
    seed: u64,
}

impl Lab {
    fn url(&self) -> String {
        format!("http://{}", self.listen)
    }

    /// Makes `count` machines of a kind: the lowest numbers stay, or come.
    fn scale(&mut self, kind: &str, count: usize) {
        let mut of: Vec<Wanted> = Vec::new();
        let mut others = Vec::new();
        for machine in std::mem::take(&mut self.machines) {
            if machine.kind == kind {
                of.push(machine);
            } else {
                others.push(machine);
            }
        }
        of.truncate(count);
        let stem = stem(kind);
        let mut n = 0;
        while of.len() < count {
            n += 1;
            let name = format!("{stem}-{n:02}");
            if !of.iter().chain(&others).any(|m| m.name == name) {
                of.push(Wanted {
                    name,
                    kind: kind.to_owned(),
                });
            }
        }
        others.append(&mut of);
        self.machines = others;
        // In their order, whatever was scaled last.
        let order = |kind: &str| KINDS.iter().position(|(k, _)| *k == kind);
        self.machines.sort_by(|a, b| {
            (order(&a.kind).is_none(), order(&a.kind), &a.kind, &a.name).cmp(&(
                order(&b.kind).is_none(),
                order(&b.kind),
                &b.kind,
                &b.name,
            ))
        });
    }
}

/// What the machines of a kind are named after.
fn stem(kind: &str) -> String {
    if KINDS.iter().any(|(k, _)| *k == kind) {
        return match kind {
            "this" => std::env::consts::OS.to_owned(),
            kind => kind.to_owned(),
        };
    }
    let stem = Path::new(kind).file_stem().unwrap_or_default();
    let stem = stem.to_string_lossy();
    stem.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Whether it is a real agent.
fn is_real(kind: &str) -> bool {
    KINDS.iter().any(|(k, p)| *k == kind && *p == REAL)
}

/// The profile of a simulated machine of that kind.
fn profile(kind: &str) -> Result<runix_runner_agent::Profile, String> {
    if let Some((_, name)) = KINDS.iter().find(|(k, _)| *k == kind) {
        return runix_simulator::built_in(name).ok_or_else(|| format!("{kind} is not simulated"));
    }
    std::fs::read_to_string(kind)
        .map_err(|e| {
            format!(
                "{kind}: {e} (a kind of machine is {}, or a profile file)",
                KINDS.map(|(k, _)| k).join(", ")
            )
        })
        .and_then(|text| runix_simulator::parse_profile(&text).map_err(|e| format!("{kind}: {e}")))
}

/// What a kind is kept as: that of a file, by its whole path.
fn kept(kind: &str) -> Result<String, String> {
    if KINDS.iter().any(|(k, _)| *k == kind) {
        return Ok(kind.to_owned());
    }
    profile(kind)?;
    let path = std::path::absolute(kind).map_err(|e| format!("{kind}: {e}"))?;
    Ok(path.to_string_lossy().into_owned())
}

/// What the controller says it holds: `state.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct State {
    pid: u32,
    /// Since when (seconds since 1970).
    since: u64,
    server: Held,
    machines: BTreeMap<String, Held>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Held {
    /// Its program, when it has one of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    /// How many times it was started again after it ended by itself.
    #[serde(default)]
    restarts: u32,
    /// How it last ended by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<String>,
}

/// The folder of the lab of this user, when none is given.
fn usual() -> Result<PathBuf, String> {
    let folder = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|d| d.is_absolute())
    };
    if cfg!(windows) {
        folder("LOCALAPPDATA").map(|d| d.join("RUNIX").join("lab"))
    } else if cfg!(target_os = "macos") {
        folder("HOME").map(|d| d.join(".runix/lab"))
    } else {
        folder("XDG_STATE_HOME")
            .or_else(|| folder("HOME").map(|d| d.join(".local/state")))
            .map(|d| d.join("runix/lab"))
    }
    .ok_or_else(|| "this user has no home folder: --dir says where the lab goes".into())
}

/// Made for this user only: the token of the lab is there.
fn own_folder(path: &Path) -> Result<(), String> {
    let made = std::fs::create_dir_all(path);
    #[cfg(unix)]
    let made = made.and_then(|()| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
    });
    made.map_err(|e| format!("{}: {e}", path.display()))
}

/// The folder of a lab.
struct Home(PathBuf);

impl Home {
    fn new(given: Option<PathBuf>) -> Result<Home, String> {
        let dir = match given {
            Some(dir) => dir,
            None => usual()?,
        };
        std::path::absolute(&dir)
            .map(Home)
            .map_err(|e| format!("{}: {e}", dir.display()))
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn lab(&self) -> Result<Option<Lab>, String> {
        let path = self.at("lab.json");
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn known(&self) -> Result<Lab, String> {
        self.lab()?
            .ok_or_else(|| format!("no lab in {}: runix lab start makes one", self.0.display()))
    }

    fn state(&self) -> State {
        std::fs::read_to_string(self.at("state.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Written whole, then put in its place: who reads it never sees half of it.
    fn write<T: Serialize>(&self, name: &str, what: &T) -> Result<(), String> {
        let path = self.at(name);
        let partial = self.at(&format!("{name}.{}", std::process::id()));
        serde_json::to_string_pretty(what)
            .map_err(std::io::Error::other)
            .and_then(|text| std::fs::write(&partial, text))
            .and_then(|()| std::fs::rename(&partial, &path))
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    fn token(&self) -> Result<String, String> {
        let path = self.at("token");
        std::fs::read_to_string(&path)
            .map(|t| t.trim().to_owned())
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The lock its controller holds as long as it lives; none while one does.
    fn claim(&self) -> Result<Option<File>, String> {
        let path = self.at("lab.lock");
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
        }
    }

    fn runs(&self) -> bool {
        self.at("lab.lock").exists() && matches!(self.claim(), Ok(None))
    }

    fn calls(&self, lab: &Lab, paint: &Paint) -> Result<Calls, String> {
        remote::calls(&lab.url(), Some(self.token()?), paint)
            .ok_or_else(|| "the lab has no token".to_owned())
    }

    /// Removes what the lab made, and nothing else that would be there.
    fn empty(&self, whole: bool) -> Result<(), String> {
        let gone = |path: PathBuf, r: std::io::Result<()>| match r {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", path.display()))
            }
            _ => Ok(()),
        };
        for folder in ["data", "machines", "orders", PROJECT] {
            let path = self.at(folder);
            gone(path.clone(), std::fs::remove_dir_all(&path))?;
        }
        let mut files = vec![
            "state.json",
            "stop",
            "server.log",
            "controller.log",
            GIT_CONFIG,
        ];
        if whole {
            files.extend(["lab.json", "token", "lab.lock"]);
        }
        for file in files {
            let path = self.at(file);
            gone(path.clone(), std::fs::remove_file(&path))?;
        }
        if whole {
            // Kept when it holds something else.
            let _ = std::fs::remove_dir(&self.0);
        }
        Ok(())
    }
}

/// The lab that runs in the usual folder: its server and its token, for the commands that
/// are given none.
pub fn here(dir: Option<PathBuf>) -> Option<(String, String)> {
    let home = Home::new(dir).ok()?;
    let lab = home.lab().ok()??;
    home.runs().then_some(())?;
    Some((lab.url(), home.token().ok()?))
}

/// What `runix lab start` is asked.
pub struct Start {
    pub mode: Option<Mode>,
    /// `KIND=COUNT`.
    pub machines: Vec<String>,
    pub listen: Option<String>,
    pub docker: Option<String>,
    pub cpus: Option<String>,
    pub memory: Option<String>,
    pub database: Option<String>,
    pub step_ms: Option<u64>,
    pub failure_rate: Option<f64>,
    pub seed: Option<u64>,
}

impl Start {
    fn is_empty(&self) -> bool {
        self.mode.is_none()
            && self.machines.is_empty()
            && self.listen.is_none()
            && self.docker.is_none()
            && self.cpus.is_none()
            && self.memory.is_none()
            && self.database.is_none()
            && self.step_ms.is_none()
            && self.failure_rate.is_none()
            && self.seed.is_none()
    }

    /// The lab it describes; what it does not say, as `before`.
    fn lab(self, before: Option<Lab>) -> Result<Lab, String> {
        let docker = self
            .docker
            .or_else(|| before.as_ref().and_then(|b| b.docker.clone()));
        let real = docker.is_some() || cfg!(target_os = "linux");
        let mut lab = match before {
            Some(lab) => lab,
            None => Lab {
                id: random(4)?,
                mode: Mode::Developer,
                listen: "127.0.0.1:7878".into(),
                machines: Vec::new(),
                docker: None,
                cpus: None,
                memory: None,
                database: None,
                step_ms: 200,
                failure_rate: 0.0,
                seed: 0,
            },
        };
        lab.docker = docker;
        lab.cpus = self.cpus.or(lab.cpus);
        lab.memory = self.memory.or(lab.memory);
        lab.database = self.database.or(lab.database);
        lab.listen = self.listen.unwrap_or(lab.listen);
        lab.step_ms = self.step_ms.unwrap_or(lab.step_ms);
        lab.failure_rate = self.failure_rate.unwrap_or(lab.failure_rate);
        lab.seed = self.seed.unwrap_or(lab.seed);
        if !(0.0..=1.0).contains(&lab.failure_rate) {
            return Err("the failure rate is between 0 and 1".into());
        }
        if lab.docker.is_none() && (lab.cpus.is_some() || lab.memory.is_some()) {
            return Err("--cpus and --memory are those of a container: with --docker".into());
        }
        let address = lab
            .listen
            .parse::<std::net::SocketAddr>()
            .map_err(|_| format!("--listen {}: an address and a port", lab.listen))?;
        // Port 0: a free one, the same as long as the lab is there.
        if address.port() == 0 {
            lab.listen = std::net::TcpListener::bind(address)
                .and_then(|l| l.local_addr())
                .map_err(|e| format!("--listen {address}: {e}"))?
                .to_string();
        }
        // A size, the machines given, or both; the first time, a size anyway.
        let mode = match (self.mode, self.machines.is_empty()) {
            (Some(mode), _) => Some(mode),
            (None, true) if lab.machines.is_empty() => Some(Mode::Developer),
            (None, true) => None,
            (None, false) => Some(Mode::Custom),
        };
        if let Some(mode) = mode {
            lab.mode = mode;
            lab.machines.clear();
            for (kind, count) in mode.machines(real) {
                lab.scale(kind, count);
            }
        }
        for given in &self.machines {
            let (kind, count) = given
                .rsplit_once('=')
                .and_then(|(kind, n)| Some((kind, n.parse::<usize>().ok()?)))
                .ok_or_else(|| format!("--machine {given}: KIND=COUNT, e.g. linux=4"))?;
            let kind = kept(kind)?;
            lab.scale(&kind, count);
        }
        lab.check()?;
        Ok(lab)
    }
}

impl Lab {
    fn check(&self) -> Result<(), String> {
        if self.machines.is_empty() {
            return Err("a lab has a machine at least: --machine linux=2, or a --mode".into());
        }
        if !cfg!(target_os = "linux")
            && self.docker.is_none()
            && self.machines.iter().any(|m| m.kind == "linux")
        {
            return Err(format!(
                "a Linux machine is real: on this computer ({}), a container, with --docker; \
                 linux-small and the others are simulated, `this` is this computer itself",
                std::env::consts::OS
            ));
        }
        Ok(())
    }
}

/// `n` random bytes, in hexadecimal.
fn random(n: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).map_err(|e| format!("no random number: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn now() -> u64 {
    protocol::now_millis() / 1000
}

/// The command given failed, or not.
fn ended(result: Result<ExitCode, String>, paint: &Paint) -> ExitCode {
    result.unwrap_or_else(|e| {
        eprintln!("{} {e}", paint.err("✗"));
        ExitCode::FAILURE
    })
}

/// `runix lab start`.
pub fn start(dir: Option<PathBuf>, asked: Start, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            if home.runs() {
                return Err(
                    "the lab runs already: runix lab status; runix lab scale changes its \
                     machines, runix lab stop stops it"
                        .into(),
                );
            }
            let before = home.lab()?;
            let again = before.is_some() && asked.is_empty();
            let lab = asked.lab(before)?;
            if let Some(image) = &lab.docker {
                crate::images::ready(image)?;
            }
            own_folder(&home.0)?;
            if !home.at("token").exists() {
                secret(&home.at("token"), &random(24)?)?;
            }
            home.write("lab.json", &lab)?;
            if again {
                println!("{}", paint.dim("the lab as it was stopped"));
            }
            launch(&home, &lab, paint)
        }),
        paint,
    )
}

/// Writes what only its owner reads.
fn secret(path: &Path, text: &str) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Starts the controller in the background, and waits for all it holds to be there.
fn launch(home: &Home, lab: &Lab, paint: &Paint) -> Result<ExitCode, String> {
    let _ = std::fs::remove_file(home.at("stop"));
    let _ = std::fs::remove_file(home.at("state.json"));
    // Of this start only: what is told below, if it fails.
    let log = File::create(home.at("controller.log"))
        .map_err(|e| format!("{}: {e}", home.at("controller.log").display()))?;
    let program = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let mut command = Command::new(program);
    command
        .args(["lab", "control", "--dir"])
        .arg(&home.0)
        .env_remove("RUNIX_TOKEN")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    // It outlives this command, and its terminal.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x8;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        std::os::windows::process::CommandExt::creation_flags(
            &mut command,
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
        );
    }
    let mut controller = command
        .spawn()
        .map_err(|e| format!("the controller: {e}"))?;
    let calls = home.calls(lab, paint)?;
    let ready = settle(home, lab, &calls, || {
        matches!(controller.try_wait(), Ok(Some(_)))
    });
    if let Err(why) = ready {
        stop_it(home)?;
        return Err(why);
    }
    let agents = agents(&calls)?;
    println!(
        "{} RUNIX LAB runs: {} at {}",
        paint.ok("✓"),
        counted(&agents),
        lab.url()
    );
    let token = home.at("token");
    println!(
        "  {}\n  runix pipeline submit --server {}",
        shell_token(&token),
        lab.url()
    );
    println!(
        "{}",
        paint.dim("  runix lab status · scale · fault · logs · stop · destroy")
    );
    Ok(ExitCode::SUCCESS)
}

/// How a shell gets its token.
fn shell_token(path: &Path) -> String {
    if cfg!(windows) {
        format!("$env:RUNIX_TOKEN = Get-Content \"{}\"", path.display())
    } else {
        format!("export RUNIX_TOKEN=\"$(cat '{}')\"", path.display())
    }
}

/// `3 real machines, 4 simulated`.
fn counted(agents: &[AgentView]) -> String {
    let simulated = agents.iter().filter(|a| a.execution == "simulated").count();
    let real = agents.len() - simulated;
    match (real, simulated) {
        (0, _) => format!("{}, simulated", plural(simulated, "machine")),
        (_, 0) => format!("{}, real", plural(real, "machine")),
        _ => format!("{}, {simulated} simulated", plural(real, "real machine")),
    }
}

fn agents(calls: &Calls) -> Result<Vec<AgentView>, String> {
    let text = calls.get(protocol::AGENTS)?;
    serde_json::from_str(&text).map_err(|e| format!("the server answered: {e}"))
}

/// How long a lab has to be as it is wanted.
const SETTLES: Duration = Duration::from_secs(120);

/// Waits for every machine wanted to be online, and for the others to be gone.
fn settle(
    home: &Home,
    lab: &Lab,
    calls: &Calls,
    mut over: impl FnMut() -> bool,
) -> Result<(), String> {
    let begun = Instant::now();
    loop {
        let over = over();
        let state = home.state();
        let tail = |file: &str| {
            let text = std::fs::read(home.at(file)).unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            let lines: Vec<&str> = text.lines().rev().take(8).collect();
            lines
                .into_iter()
                .rev()
                .fold(String::new(), |all, line| format!("{all}\n    {line}"))
        };
        // It never answered: what it said is why.
        if state.server.restarts > 0 && calls.get(protocol::AGENTS).is_err() {
            return Err(format!(
                "the server does not start ({}):{}",
                state.server.ended.as_deref().unwrap_or("ended"),
                tail("server.log")
            ));
        }
        if over {
            return Err(format!("the controller ended:{}", tail("controller.log")));
        }
        if let Ok(agents) = agents(calls) {
            let online = |name: &str| agents.iter().any(|a| a.name == name && a.online);
            let missing: Vec<&str> = lab
                .machines
                .iter()
                .map(|m| m.name.as_str())
                .filter(|name| !online(name))
                .collect();
            let more = agents.iter().any(|a| {
                a.online && !lab.machines.iter().any(|m| m.name == a.name) && mine(home, &a.name)
            });
            if missing.is_empty() && !more {
                return Ok(());
            }
            let broken = missing.iter().find_map(|name| {
                let held = state.machines.get(*name)?;
                (held.restarts > 2).then(|| (name, held.ended.clone()))
            });
            if let Some((name, ended)) = broken {
                return Err(format!(
                    "{name} does not start ({}):{}",
                    ended.unwrap_or_default(),
                    tail(&format!("machines/{name}/agent.log"))
                ));
            }
            if begun.elapsed() > SETTLES {
                return Err(format!("not online yet: {}", missing.join(", ")));
            }
        } else if begun.elapsed() > SETTLES {
            return Err("the server does not answer".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Whether a machine is one the lab made.
fn mine(home: &Home, name: &str) -> bool {
    home.at("machines").join(name).is_dir()
}

/// Stops the controller, if there is one; whether there was.
fn stop_it(home: &Home) -> Result<bool, String> {
    if !home.runs() {
        return Ok(false);
    }
    std::fs::write(home.at("stop"), "").map_err(|e| format!("{}: {e}", home.0.display()))?;
    let begun = Instant::now();
    while home.runs() {
        if begun.elapsed() > SETTLES {
            return Err(format!(
                "the controller (process {}) does not stop",
                home.state().pid
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_file(home.at("stop"));
    Ok(true)
}

/// `runix lab stop`.
pub fn stop(dir: Option<PathBuf>, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let lab = home.known()?;
            if stop_it(&home)? {
                println!(
                    "{} the lab is stopped; runix lab start starts it again",
                    paint.ok("✓")
                );
                if lab.database.is_none() {
                    println!(
                        "{}",
                        paint.dim("  its pipelines were in memory: --database keeps them")
                    );
                }
            } else {
                println!("the lab was not running");
            }
            Ok(ExitCode::SUCCESS)
        }),
        paint,
    )
}

/// `runix lab restart`.
pub fn restart(dir: Option<PathBuf>, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let lab = home.known()?;
            stop_it(&home)?;
            launch(&home, &lab, paint)
        }),
        paint,
    )
}

/// `runix lab reset`: the same lab, as if it had just been made.
pub fn reset(dir: Option<PathBuf>, yes: bool, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let lab = home.known()?;
            if lab.database.is_some() {
                return Err(
                    "its pipelines are in the database it was given: empty that one, or make \
                     another lab"
                        .into(),
                );
            }
            if !crate::ask::confirm(
                "Reset the lab? Its pipelines, its artifacts and its logs go.",
                yes,
            ) {
                return Ok(crate::ask::declined(paint));
            }
            let ran = stop_it(&home)?;
            home.empty(false)?;
            if ran {
                return launch(&home, &lab, paint);
            }
            println!("{} the lab is as new; it is stopped", paint.ok("✓"));
            Ok(ExitCode::SUCCESS)
        }),
        paint,
    )
}

/// `runix lab destroy`.
pub fn destroy(dir: Option<PathBuf>, yes: bool, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let lab = home.known()?;
            if !crate::ask::confirm(
                "Destroy the lab? Its machines, its pipelines, its artifacts and its logs go.",
                yes,
            ) {
                return Ok(crate::ask::declined(paint));
            }
            stop_it(&home)?;
            if lab.docker.is_some() {
                sweep(&lab);
            }
            home.empty(true)?;
            println!("{} the lab is destroyed", paint.ok("✓"));
            if lab.database.is_some() {
                println!(
                    "{}",
                    paint.dim("  the database it was given is left as it is")
                );
            }
            Ok(ExitCode::SUCCESS)
        }),
        paint,
    )
}

/// `runix lab scale KIND --count N`.
pub fn scale(dir: Option<PathBuf>, kind: &str, count: usize, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let mut lab = home.known()?;
            let kind = kept(kind)?;
            let before = lab.machines.iter().filter(|m| m.kind == kind).count();
            lab.scale(&kind, count);
            lab.check()?;
            if before != count {
                lab.mode = Mode::Custom;
            }
            home.write("lab.json", &lab)?;
            let said = format!(
                "{}: {} ({before} before)",
                stem(&kind),
                plural(count, "machine")
            );
            if !home.runs() {
                println!("{} {said}, once the lab is started", paint.ok("✓"));
                return Ok(ExitCode::SUCCESS);
            }
            let calls = home.calls(&lab, paint)?;
            settle(&home, &lab, &calls, || !home.runs())?;
            println!(
                "{} {said}: the lab has {}",
                paint.ok("✓"),
                plural(lab.machines.len(), "machine")
            );
            Ok(ExitCode::SUCCESS)
        }),
        paint,
    )
}

/// What the controller is asked once: a file of the folder `orders`, gone once it is done.
#[derive(Serialize, Deserialize)]
struct Crash {
    /// `server`, or a machine.
    of: String,
    /// The seconds it stays down.
    down: u64,
}

/// The controller makes the server, or a machine, end as when its power is cut; down for
/// that many seconds. Once it is done.
fn order(home: &Home, of: &str, down: u64) -> Result<(), String> {
    let orders = home.at("orders");
    std::fs::create_dir_all(&orders).map_err(|e| format!("{}: {e}", orders.display()))?;
    let name = format!("orders/{}-{}.json", now(), random(4)?);
    let order = Crash {
        of: of.to_owned(),
        down,
    };
    home.write(&name, &order)?;
    let begun = Instant::now();
    while home.at(&name).exists() {
        if begun.elapsed() > Duration::from_secs(20) || !home.runs() {
            let _ = std::fs::remove_file(home.at(&name));
            return Err("the controller does not answer".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// `runix lab scenario run`.
pub fn play(dir: Option<PathBuf>, names: &[String], json: bool, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let lab = home.known()?;
            if !home.runs() {
                return Err("the lab is stopped: runix lab start".into());
            }
            let stage = crate::scenario::Stage {
                calls: home.calls(&lab, paint)?,
                project: home.at(PROJECT),
                kept: lab.database.is_some(),
                crash: &|of| order(&home, of, 0),
                said: !json,
                paint,
            };
            Ok(if crate::scenario::run(&stage, names, json)? {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }),
        paint,
    )
}

/// `runix lab fault machine crash|reboot NAME`, `server crash`: it ends as when its power is
/// cut, and starts again.
pub fn crash(
    dir: Option<PathBuf>,
    of: &str,
    reboot: bool,
    down: Option<&str>,
    paint: &Paint,
) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let lab = home.known()?;
            if !home.runs() {
                return Err("the lab is stopped: runix lab start".into());
            }
            if of != "server" && !lab.machines.iter().any(|m| m.name == of) {
                return Err(format!("no machine {of} in the lab"));
            }
            let down = match down {
                Some(down) => runix_workflow::units::parse_duration(down)?,
                // About what a virtual machine takes.
                None if reboot => 10,
                None => 0,
            };
            order(&home, of, down)?;
            let back = match down {
                0 => "it starts again".to_owned(),
                s => format!("back in {}", protocol::ago(s)),
            };
            println!("{} {of} crashed: {back}", paint.wrap("33", "⚡"));
            Ok(ExitCode::SUCCESS)
        }),
        paint,
    )
}

/// What `runix lab status --json` gives.
#[derive(Serialize)]
struct Status {
    running: bool,
    mode: Mode,
    server: String,
    folder: PathBuf,
    /// Seconds since it was started.
    #[serde(skip_serializing_if = "Option::is_none")]
    up: Option<u64>,
    machines: Vec<Seen>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pipelines: Option<Pipelines>,
    faults: Vec<protocol::Fault>,
}

#[derive(Default, Serialize)]
struct Pipelines {
    running: usize,
    /// The jobs that wait for a machine.
    queued: usize,
}

/// A machine: what is wanted of it, what it is on the server.
#[derive(Serialize)]
struct Seen {
    name: String,
    kind: String,
    execution: &'static str,
    #[serde(flatten)]
    held: Held,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<AgentView>,
}

impl Seen {
    fn online(&self) -> bool {
        self.agent.as_ref().is_some_and(|a| a.online)
    }
}

fn seen(home: &Home, paint: &Paint) -> Result<Status, String> {
    let lab = home.known()?;
    let running = home.runs();
    let state = home.state();
    let calls = running.then(|| home.calls(&lab, paint)).transpose()?;
    let agents = calls.as_ref().and_then(|c| agents(c).ok());
    let mut agents = agents.unwrap_or_default();
    let get = |path: &str| calls.as_ref()?.get(path).ok();
    let faults = get(protocol::FAULTS)
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let pipelines = get(&format!("{}?state=running&brief=true", protocol::PIPELINES))
        .and_then(|t| serde_json::from_str::<Vec<protocol::PipelineView>>(&t).ok())
        .map(|all| Pipelines {
            running: all.len(),
            queued: all
                .iter()
                .flat_map(|p| &p.jobs)
                .filter(|j| j.state == protocol::JobState::Queued)
                .count(),
        });
    let machines = lab
        .machines
        .iter()
        .map(|m| {
            // The one that is there, when an earlier one had its name.
            let at = agents
                .iter()
                .position(|a| a.name == m.name && a.online)
                .or_else(|| agents.iter().rposition(|a| a.name == m.name));
            Seen {
                name: m.name.clone(),
                kind: m.kind.clone(),
                execution: if is_real(&m.kind) {
                    "real"
                } else {
                    "simulated"
                },
                held: state.machines.get(&m.name).cloned().unwrap_or_default(),
                agent: at.map(|at| agents.remove(at)),
            }
        })
        .collect();
    Ok(Status {
        running,
        mode: lab.mode,
        server: lab.url(),
        folder: home.0.clone(),
        up: running.then(|| now().saturating_sub(state.since)),
        machines,
        pipelines,
        faults,
    })
}

fn mode_name(mode: Mode) -> String {
    clap::ValueEnum::to_possible_value(&mode)
        .map(|v| v.get_name().to_owned())
        .unwrap_or_default()
}

/// `runix lab status`: 0 when it runs and every machine is there, 1 otherwise.
pub fn status(dir: Option<PathBuf>, json: bool, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let status = seen(&home, paint)?;
            let whole = status.running && status.machines.iter().all(Seen::online);
            let code = if whole {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
            if json {
                let text = serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?;
                println!("{text}");
                return Ok(code);
            }
            let up = match status.up {
                Some(up) => format!("up for {}", protocol::ago(up)),
                None => "stopped".to_owned(),
            };
            println!(
                "RUNIX LAB · {} · {} · {up}",
                mode_name(status.mode),
                status.server
            );
            let wide = status.machines.iter().map(|m| m.name.len()).max();
            let wide = wide.unwrap_or(0);
            for m in &status.machines {
                println!("{}", line(m, wide, &status, paint));
            }
            if let Some(p) = &status.pipelines {
                println!(
                    "{} running, {} waiting for a machine",
                    plural(p.running, "pipeline"),
                    plural(p.queued, "job")
                );
            }
            for fault in &status.faults {
                println!("{} {}", paint.wrap("33", "⚡"), remote::fault_line(fault));
            }
            Ok(code)
        }),
        paint,
    )
}

/// A machine, in a line.
fn line(m: &Seen, wide: usize, status: &Status, paint: &Paint) -> String {
    use protocol::FaultKind as K;
    // Its server hears of it no sooner than an outage would be: said here at once.
    let broken = status
        .faults
        .iter()
        .filter(|f| f.target.as_deref() == Some(m.name.as_str()))
        .find_map(|f| match f.kind {
            K::MachineOffline => Some("cut off by a fault"),
            K::MachineUnhealthy => Some("unhealthy by a fault"),
            K::MachineQuarantine => Some("in quarantine by a fault"),
            _ => None,
        });
    let (mark, state) = match &m.agent {
        _ if !status.running => (paint.dim("○"), "stopped".to_owned()),
        Some(a) if a.online && broken.is_some() => {
            (paint.wrap("33", "●"), broken.unwrap_or_default().to_owned())
        }
        // Its server has not missed it yet.
        Some(a) if a.online && m.execution == "real" && m.held.pid.is_none() => {
            (paint.err("○"), "down".to_owned())
        }
        Some(a) if a.online && a.paused => (paint.wrap("33", "●"), "paused".to_owned()),
        Some(a) if a.online && a.running > 0 => (
            paint.ok("●"),
            format!("{}/{} running", a.running, a.capacity),
        ),
        Some(a) if a.online => (paint.ok("●"), "idle".to_owned()),
        Some(a) => (
            paint.err("○"),
            format!("offline for {}", protocol::ago(a.last_seen)),
        ),
        None => (paint.err("○"), "not there yet".to_owned()),
    };
    let what = m.agent.as_ref().map_or_else(
        || m.kind.clone(),
        |a| {
            let memory = match a.memory {
                0 => String::new(),
                bytes => format!(" · {}", crate::size(bytes)),
            };
            format!("{} {} · {} CPU{memory}", a.platform, a.architecture, a.cpus)
        },
    );
    let restarts = match m.held.restarts {
        0 => String::new(),
        n => paint.dim(&format!(" · started again {}", plural(n as usize, "time"))),
    };
    format!(
        "  {mark} {:<wide$}  {:<9}  {what:<32}  {state}{restarts}",
        m.name, m.execution
    )
}

/// `runix lab inspect [NAME]`: how it was made and what it takes; of a machine, what it
/// announces and what it really uses.
pub fn inspect(dir: Option<PathBuf>, name: Option<&str>, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let lab = home.known()?;
            let status = seen(&home, paint)?;
            let state = home.state();
            let Some(name) = name else {
                println!("mode        {}", mode_name(lab.mode));
                println!("address     {}", lab.url());
                println!("folder      {}", home.0.display());
                println!(
                    "state       {}",
                    lab.database.as_deref().map_or_else(
                        || "in memory: it goes when the lab stops".to_owned(),
                        |url| format!("in {}", without_password(url))
                    )
                );
                println!(
                    "controller  {}",
                    program(status.running.then_some(state.pid))
                );
                println!("server      {}", program(state.server.pid));
                println!(
                    "linux       {}",
                    lab.docker.as_deref().map_or_else(
                        || "programs of this computer".to_owned(),
                        |image| format!("containers of {image}, one for each job")
                    )
                );
                println!(
                    "simulated   {} ms a step, {} % of failures, seed {}",
                    lab.step_ms,
                    lab.failure_rate * 100.0,
                    lab.seed
                );
                println!("machines    {}", lab.machines.len());
                let mut kinds: Vec<(&str, usize)> = Vec::new();
                for m in &lab.machines {
                    match kinds.last_mut() {
                        Some((kind, n)) if *kind == m.kind => *n += 1,
                        _ => kinds.push((&m.kind, 1)),
                    }
                }
                for (kind, n) in kinds {
                    println!("  {kind}={n}");
                }
                println!("faults      {}", status.faults.len());
                return Ok(ExitCode::SUCCESS);
            };
            let m = status
                .machines
                .iter()
                .find(|m| m.name == name)
                .ok_or_else(|| {
                    let names: Vec<&str> =
                        status.machines.iter().map(|m| m.name.as_str()).collect();
                    format!("no machine {name}: {}", names.join(", "))
                })?;
            println!("{}", line(m, 0, &status, paint).trim_start());
            let kind = if m.execution == "real" {
                "really here: it runs its jobs"
            } else {
                "a profile: its jobs are played, never run"
            };
            println!("  {} · {kind}", m.kind);
            if m.execution == "real" {
                let used = match (&lab.docker, m.held.pid) {
                    (Some(_), _) => container_uses(&container(&lab, name)),
                    (None, pid) => program(pid),
                };
                println!("  uses      {used}");
            }
            if let Some(ended) = &m.held.ended {
                println!("  ended     {ended}");
            }
            if let Some(a) = &m.agent {
                println!("  pools     {}", a.pools.join(", "));
                let calls = home.calls(&lab, paint)?;
                println!();
                remote::agent_shown(&calls, &a.id, paint)?;
            }
            Ok(ExitCode::SUCCESS)
        }),
        paint,
    )
}

/// An address without the password it has.
fn without_password(url: &str) -> String {
    match (url.split_once("://"), url.rsplit_once('@')) {
        (Some((scheme, _)), Some((_, host))) => format!("{scheme}://…@{host}"),
        _ => url.to_owned(),
    }
}

/// A program, and the memory it takes, where the system says it.
fn program(pid: Option<u32>) -> String {
    let Some(pid) = pid else {
        return "not running".into();
    };
    let memory = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|text| {
            let line = text.lines().find(|l| l.starts_with("VmRSS:"))?;
            line.split_whitespace().nth(1)?.parse::<u64>().ok()
        });
    match memory {
        Some(kb) => format!("process {pid}, {}", crate::size(kb * 1024)),
        None => format!("process {pid}"),
    }
}

fn container_uses(name: &str) -> String {
    let said = Command::new("docker")
        .args(["stats", "--no-stream", "--format"])
        .arg("container {{.Name}}, {{.CPUPerc}} CPU, {{.MemUsage}}")
        .arg(name)
        .output();
    match said {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_owned(),
        _ => format!("container {name}"),
    }
}

/// `runix lab logs [NAME]`: of the server, of the controller (what it started, what ended)
/// or of a machine.
pub fn logs(dir: Option<PathBuf>, of: &str, lines: usize, follow: bool, paint: &Paint) -> ExitCode {
    ended(
        Home::new(dir).and_then(|home| {
            let lab = home.known()?;
            let path = match of {
                "server" => home.at("server.log"),
                "controller" => home.at("controller.log"),
                name if lab.machines.iter().any(|m| m.name == name) => {
                    home.at("machines").join(name).join("agent.log")
                }
                _ => return Err(format!("{of}: server, controller, or a machine of the lab")),
            };
            let mut file = match File::open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(format!("{of} has said nothing yet"));
                }
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            let mut text = Vec::new();
            file.read_to_end(&mut text).map_err(|e| e.to_string())?;
            let mut read = text.len() as u64;
            let text = String::from_utf8_lossy(&text);
            let all: Vec<&str> = text.lines().collect();
            for line in &all[all.len().saturating_sub(lines)..] {
                println!("{line}");
            }
            if !follow {
                return Ok(ExitCode::SUCCESS);
            }
            loop {
                std::thread::sleep(Duration::from_millis(200));
                let Ok(mut file) = File::open(&path) else {
                    // The lab is gone.
                    return Ok(ExitCode::SUCCESS);
                };
                let len = file.metadata().map_or(0, |m| m.len());
                if len < read {
                    // Another start, another log.
                    read = 0;
                }
                let mut more = Vec::new();
                if len > read
                    && file.seek(SeekFrom::Start(read)).is_ok()
                    && file.read_to_end(&mut more).is_ok()
                {
                    read += more.len() as u64;
                    let _ = std::io::stdout().write_all(&more);
                    let _ = std::io::stdout().flush();
                }
            }
        }),
        paint,
    )
}

// ---------- the controller ----------

/// `runix lab child -- COMMAND…`: what the controller starts, a command like another but
/// that ends with the controller. The command, if this program was told so.
pub fn child() -> Option<Vec<std::ffi::OsString>> {
    let mut told = std::env::args_os();
    let program = told.next()?;
    for word in ["lab", "child", "--"] {
        if told.next()? != word {
            return None;
        }
    }
    ends_with_its_input();
    Some(std::iter::once(program).chain(told).collect())
}

/// This program ends, in order, once its input is closed: however who started it ended.
fn ends_with_its_input() {
    std::thread::spawn(|| {
        let mut one = [0u8; 64];
        let mut input = std::io::stdin();
        while matches!(input.read(&mut one), Ok(n) if n > 0) {}
        #[cfg(unix)]
        {
            let me = rustix::process::getpid();
            let _ = rustix::process::kill_process(me, rustix::process::Signal::TERM);
        }
        #[cfg(not(unix))]
        std::process::exit(0);
    });
}

/// A program the controller started, and what it takes to start it again.
struct Running {
    child: Option<Child>,
    held: Held,
    /// When it may be started again.
    next: Instant,
    begun: Instant,
}

impl Running {
    fn new() -> Running {
        Running {
            child: None,
            held: Held::default(),
            next: Instant::now(),
            begun: Instant::now(),
        }
    }

    /// Starts it if it does not run: later and later when it ends as soon as it starts.
    fn watch(
        &mut self,
        name: &str,
        planned: bool,
        command: impl FnOnce() -> std::io::Result<Child>,
    ) {
        if let Some(child) = &mut self.child {
            let (well, how) = match child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => (status.success(), status.to_string()),
                Err(e) => (false, e.to_string()),
            };
            self.child = None;
            self.held.pid = None;
            let lived = self.begun.elapsed();
            // A container ends with its job.
            if planned && well {
                self.next = Instant::now();
            } else {
                say(&format!("{name} ended after {lived:.1?}: {how}"));
                self.held.restarts += 1;
                self.held.ended = Some(how);
                let wait = match lived {
                    l if l > Duration::from_secs(30) => 0,
                    _ => u64::from(self.held.restarts.min(6)) * 500,
                };
                self.next = Instant::now() + Duration::from_millis(wait);
            }
        }
        if Instant::now() < self.next {
            return;
        }
        self.begun = Instant::now();
        match command() {
            Ok(child) => {
                self.held.pid = Some(child.id());
                self.child = Some(child);
            }
            Err(e) => {
                say(&format!("{name} does not start: {e}"));
                self.held.restarts += 1;
                self.held.ended = Some(e.to_string());
                self.next = Instant::now() + Duration::from_secs(3);
            }
        }
    }

    /// Ends now, as when its power is cut; down for that long.
    fn crash(&mut self, down: Duration) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.held.pid = None;
        self.held.restarts += 1;
        self.held.ended = Some("crashed by a fault".into());
        self.next = Instant::now() + down;
    }

    /// Its input closes: it ends its jobs, then itself.
    fn ask_to_end(&mut self) {
        if let Some(child) = &mut self.child {
            drop(child.stdin.take());
        }
    }

    /// Waits for it until `last`, then no longer.
    fn end(&mut self, last: Instant) {
        self.ask_to_end();
        let Some(mut child) = self.child.take() else {
            return;
        };
        while matches!(child.try_wait(), Ok(None)) {
            if Instant::now() > last {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A machine the controller holds.
enum Machine {
    Real(Running),
    Simulated {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
        held: Arc<Mutex<Held>>,
    },
}

/// Written in the log of the controller.
fn say(text: &str) {
    let at = runix_api::instant(protocol::now_millis());
    let _ = writeln!(std::io::stdout(), "{at} {text}");
}

fn log_file(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    File::options().create(true).append(true).open(path)
}

fn container(lab: &Lab, name: &str) -> String {
    format!("runix-lab-{}-{name}", lab.id)
}

/// Removes the containers of a lab, of a controller that was killed too.
fn sweep(lab: &Lab) {
    let docker = |args: &[&str]| Command::new("docker").args(args).output();
    let label = format!("label=runix.lab={}", lab.id);
    if let Ok(out) = docker(&["ps", "-aq", "--filter", &label]) {
        let ids = String::from_utf8_lossy(&out.stdout).into_owned();
        let ids: Vec<&str> = ids.split_whitespace().collect();
        if !ids.is_empty() {
            let _ = docker(&[&["rm", "-f"], ids.as_slice()].concat());
        }
    }
}

/// The controller itself: `runix lab control`, started by `runix lab start`.
pub fn control(dir: Option<PathBuf>, paint: &Paint) -> ExitCode {
    ended(Home::new(dir).and_then(|home| hold(&home)), paint)
}

fn hold(home: &Home) -> Result<ExitCode, String> {
    let Some(_lock) = home.claim()? else {
        return Err("another controller holds this lab".into());
    };
    // Told to end, it ends all it holds first.
    let _runs = runix_executor::Runs::new();
    let asked = crate::interrupt::heard();
    let program = std::env::current_exe().map_err(|e| format!("this program: {e}"))?;
    let token = home.token()?;
    let mut lab = home.known()?;
    if lab.docker.is_some() {
        sweep(&lab);
    }
    say(&format!("the lab starts at {}", lab.url()));
    let mut state = State {
        pid: std::process::id(),
        since: now(),
        ..State::default()
    };
    let mut server = Running::new();
    let mut machines: BTreeMap<String, (Wanted, Machine)> = BTreeMap::new();
    // The simulated ones that crashed, until they start again.
    let mut resting: BTreeMap<String, Resting> = BTreeMap::new();
    let mut written = String::new();
    let mut answers = false;
    while !asked.load(Ordering::Relaxed) && !home.at("stop").exists() {
        // Read again as the commands write it; not half of it, nor wrong.
        if let Ok(Some(now)) = home.lab() {
            lab = now;
        }
        server.watch("the server", false, || {
            let log = log_file(&home.at("server.log"))?;
            let mut command = Command::new(&program);
            command
                .args([
                    "lab",
                    "child",
                    "--",
                    "server",
                    "--lab",
                    "--listen",
                    &lab.listen,
                ])
                .arg("--data")
                .arg(home.at("data"))
                .env("RUNIX_TOKEN", &token)
                .env_remove("RUNIX_DATABASE_URL")
                .stdin(Stdio::piped())
                .stdout(log.try_clone()?)
                .stderr(log);
            if let Some(url) = &lab.database {
                command.env("RUNIX_DATABASE_URL", url);
            }
            command.spawn()
        });
        // Agents that find no server say so, and wait: they come once it is there.
        answers = answers || std::net::TcpStream::connect(&lab.listen).is_ok();
        for order in orders(home) {
            say(&format!("{} crashes, down for {} s", order.of, order.down));
            let down = Duration::from_secs(order.down);
            match machines.get_mut(&order.of).map(|(_, m)| m) {
                _ if order.of == "server" => server.crash(down),
                Some(Machine::Real(running)) => {
                    if lab.docker.is_some() {
                        // What Docker holds does not end with who asked for it.
                        let _ = Command::new("docker")
                            .args(["kill", &container(&lab, &order.of)])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                    running.crash(down);
                }
                Some(Machine::Simulated { .. }) => {
                    if let Some((_, machine)) = machines.remove(&order.of) {
                        resting
                            .insert(order.of.clone(), fall(home, &lab, &order.of, down, machine));
                    }
                }
                None => {}
            }
        }
        // Those that are not wanted any more end together, and leave the server.
        let gone: Vec<String> = machines
            .iter()
            .filter(|(_, (was, _))| !lab.machines.contains(was))
            .map(|(name, _)| name.clone())
            .collect();
        let gone: Vec<(String, Machine)> = gone
            .into_iter()
            .filter_map(|name| {
                let (_, machine) = machines.remove(&name)?;
                Some((name, machine))
            })
            .collect();
        if !gone.is_empty() {
            retire(home, &lab, gone);
        }
        if answers {
            for wanted in &lab.machines {
                let mut held = Held::default();
                if let Some(rest) = resting.get(&wanted.name) {
                    let there = rest.thread.as_ref().is_some_and(|t| !t.is_finished());
                    if there || Instant::now() < rest.until {
                        continue;
                    }
                    held = rest.held.clone();
                    resting.remove(&wanted.name);
                }
                let (_, machine) = machines.entry(wanted.name.clone()).or_insert_with(|| {
                    let machine = if is_real(&wanted.kind) {
                        Machine::Real(Running::new())
                    } else {
                        simulate(home, &lab, wanted, &token, held)
                    };
                    (wanted.clone(), machine)
                });
                if let Machine::Real(running) = machine {
                    running.watch(&wanted.name, lab.docker.is_some(), || {
                        real(home, &lab, wanted, &token, &program)
                    });
                }
            }
        }
        state.server = server.held.clone();
        state.machines = machines
            .iter()
            .map(|(name, (_, machine))| {
                let held = match machine {
                    Machine::Real(running) => running.held.clone(),
                    Machine::Simulated { held, .. } => {
                        held.lock().map(|h| h.clone()).unwrap_or_default()
                    }
                };
                (name.clone(), held)
            })
            .chain(
                resting
                    .iter()
                    .map(|(name, r)| (name.clone(), r.held.clone())),
            )
            .collect();
        let text = serde_json::to_string(&state).unwrap_or_default();
        if text != written {
            match home.write("state.json", &state) {
                Ok(()) => written = text,
                Err(e) => say(&e),
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    say("the lab stops");
    // The machines first: they give their jobs back to the server.
    finish(
        machines
            .into_iter()
            .map(|(name, (_, m))| (name, m))
            .collect(),
    );
    server.end(Instant::now() + Duration::from_secs(20));
    if lab.docker.is_some() {
        sweep(&lab);
    }
    let _ = std::fs::remove_file(home.at("state.json"));
    say("the lab is stopped");
    Ok(ExitCode::SUCCESS)
}

/// A real Linux machine: an agent of this computer, or a container that takes one job and
/// is replaced by a new one, ready for the next.
fn real(
    home: &Home,
    lab: &Lab,
    wanted: &Wanted,
    token: &str,
    program: &Path,
) -> std::io::Result<Child> {
    let folder = home.at("machines").join(&wanted.name);
    let log = log_file(&folder.join("agent.log"))?;
    let mut command = match &lab.docker {
        Some(image) if wanted.kind == "linux" => {
            let name = container(lab, &wanted.name);
            // One of before that did not go yet.
            let _ = Command::new("docker")
                .args(["rm", "-f", &name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let mut command = Command::new("docker");
            command.args(["run", "--rm", "-i", "--init", "--name", &name]);
            command.args(["--label", &format!("runix.lab={}", lab.id)]);
            command.args(["--hostname", &wanted.name, "-e", "RUNIX_TOKEN"]);
            for (option, value) in [("--cpus", &lab.cpus), ("--memory", &lab.memory)] {
                if let Some(value) = value {
                    command.args([option, value]);
                }
            }
            // Docker Desktop has a machine of its own, that knows this one by that name.
            let port = lab.listen.rsplit(':').next().unwrap_or_default();
            // The project of the scenarios is there; whoever runs Git in the container does
            // not own it.
            let project = home.at(PROJECT);
            std::fs::create_dir_all(&project)?;
            let project = project.to_string_lossy();
            command.args(["-v", &format!("{project}:{project}:ro")]);
            let trusted = home.at(GIT_CONFIG);
            std::fs::write(&trusted, "[safe]\n\tdirectory = *\n")?;
            command.args(["-v", &format!("{}:/etc/gitconfig:ro", trusted.display())]);
            let server = if cfg!(target_os = "linux") {
                command.args(["--network", "host"]);
                lab.url()
            } else {
                format!("http://host.docker.internal:{port}")
            };
            command.arg(image).args(["lab", "child", "--"]);
            command.args(["agent", "run", "--ephemeral", "--server", &server]);
            command.args(["--name", &wanted.name]);
            command
        }
        _ => {
            let mut command = Command::new(program);
            command.args(["lab", "child", "--", "agent", "run", "--capacity", "1"]);
            command.args(["--server", &lab.url(), "--name", &wanted.name]);
            command.arg("--work").arg(folder.join("work"));
            command
        }
    };
    command
        .env("RUNIX_TOKEN", token)
        .stdin(Stdio::piped())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
}

/// What the controller is asked, each once.
fn orders(home: &Home) -> Vec<Crash> {
    let Ok(folder) = std::fs::read_dir(home.at("orders")) else {
        return Vec::new();
    };
    folder
        .flatten()
        .map(|f| f.path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .filter_map(|path| {
            let order = std::fs::read_to_string(&path).ok()?;
            std::fs::remove_file(&path).ok()?;
            serde_json::from_str(&order).ok()
        })
        .collect()
}

/// A simulated machine that crashed.
struct Resting {
    until: Instant,
    /// What played it, until it hears that it is over.
    thread: Option<std::thread::JoinHandle<()>>,
    held: Held,
}

/// A simulated machine crashes: cut off first, so that its server does not hear it stop.
fn fall(home: &Home, lab: &Lab, name: &str, down: Duration, machine: Machine) -> Resting {
    // As long as its server counts in seconds, and it needs to stop.
    let down = down.max(Duration::from_secs(2));
    let cut = protocol::FaultRequest {
        kind: protocol::FaultKind::MachineOffline,
        target: Some(name.to_owned()),
        ms: None,
        code: None,
        percent: None,
        duration: Some(format!("{}s", down.as_secs())),
    };
    let cut = home
        .calls(lab, &Paint(false))
        .and_then(|calls| calls.post(protocol::FAULTS, &cut));
    if let Err(e) = cut {
        say(&format!("{name} is not cut off: {e}"));
    }
    let (thread, mut held) = match machine {
        Machine::Simulated { stop, thread, held } => {
            stop.store(true, Ordering::Relaxed);
            (thread, held.lock().map(|h| h.clone()).unwrap_or_default())
        }
        Machine::Real(running) => (None, running.held),
    };
    held.restarts += 1;
    held.ended = Some("crashed by a fault".into());
    Resting {
        until: Instant::now() + down + Duration::from_secs(1),
        thread,
        held,
    }
}

/// A simulated machine: a thread of the controller.
fn simulate(home: &Home, lab: &Lab, wanted: &Wanted, token: &str, held: Held) -> Machine {
    let stop = Arc::new(AtomicBool::new(false));
    let held = Arc::new(Mutex::new(held));
    let folder = home.at("machines").join(&wanted.name);
    let config = runix_runner::Config {
        server: lab.url(),
        token: token.to_owned(),
        name: wanted.name.clone(),
        capacity: 2,
        work: folder.join("work"),
        poll: Duration::from_secs(1),
        keep: false,
        organisations: Vec::new(),
        projects: Vec::new(),
    };
    let settings = runix_simulator::Settings {
        step: Duration::from_millis(lab.step_ms),
        failure_rate: lab.failure_rate,
        seed: lab.seed,
        machine: None,
    };
    let (kind, stopped, held_by) = (wanted.kind.clone(), stop.clone(), held.clone());
    let play = move || {
        let log = Mutex::new(log_file(&folder.join("agent.log")).ok());
        let tell = |text: &str| {
            if let Ok(mut log) = log.lock()
                && let Some(log) = log.as_mut()
            {
                let at = runix_api::instant(protocol::now_millis());
                let _ = writeln!(log, "{at} {text}");
            }
        };
        let mut wait = 0;
        while !stopped.load(Ordering::Relaxed) {
            let ended = profile(&kind).and_then(|mut machine| {
                machine.machine.name = config.name.clone();
                let settings = runix_simulator::Settings {
                    machine: Some(machine.clone()),
                    ..settings.clone()
                };
                let play = runix_simulator::player(settings);
                let identity = folder.join(runix_runner::IDENTITY);
                runix_runner::serve_as(&config, &machine, Some(&identity), &stopped, &tell, play)
                    .map_err(|e| e.to_string())
            });
            if stopped.load(Ordering::Relaxed) {
                break;
            }
            let how = ended.err().unwrap_or_else(|| "it left".into());
            tell(&how);
            if let Ok(mut held) = held_by.lock() {
                held.restarts += 1;
                held.ended = Some(how);
            }
            wait = (wait + 5).min(50);
            for _ in 0..wait {
                if !stopped.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    };
    let thread = std::thread::Builder::new()
        .name(wanted.name.clone())
        .spawn(play);
    if let Err(e) = &thread {
        say(&format!("{} does not start: {e}", wanted.name));
    }
    Machine::Simulated {
        stop,
        thread: thread.ok(),
        held,
    }
}

/// Ends machines, all at once.
fn finish(mut machines: Vec<(String, Machine)>) {
    for (_, machine) in &mut machines {
        match machine {
            Machine::Real(running) => running.ask_to_end(),
            Machine::Simulated { stop, .. } => stop.store(true, Ordering::Relaxed),
        }
    }
    // As long as a job that is asked to end has, and a little more.
    let last = Instant::now() + Duration::from_secs(20);
    for (_, machine) in machines {
        match machine {
            Machine::Real(mut running) => running.end(last),
            Machine::Simulated { thread, .. } => {
                if let Some(thread) = thread {
                    let _ = thread.join();
                }
            }
        }
    }
}

/// Ends machines that are not wanted any more: the server forgets them too.
fn retire(home: &Home, lab: &Lab, machines: Vec<(String, Machine)>) {
    let names: Vec<String> = machines.iter().map(|(name, _)| name.clone()).collect();
    finish(machines);
    for name in names {
        let folder = home.at("machines").join(&name);
        for identity in [
            folder.join(runix_runner::IDENTITY),
            folder.join("work").join(runix_runner::IDENTITY),
        ] {
            if let Some(kept) = runix_runner::Identity::load(&identity) {
                let client = runix_runner::Client::resume(&lab.url(), &kept.secret);
                if let Err(e) = client.leave() {
                    say(&format!("{name} did not leave the server: {e}"));
                }
            }
        }
        if let Err(e) = std::fs::remove_dir_all(&folder)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            say(&format!("{}: {e}", folder.display()));
        }
        say(&format!("{name} is gone"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(mode: Option<Mode>, machines: &[&str]) -> Start {
        Start {
            mode,
            machines: machines.iter().map(|m| (*m).to_owned()).collect(),
            // Real or not: the same everywhere this runs.
            docker: Some("runix-agent".into()),
            listen: None,
            cpus: None,
            memory: None,
            database: None,
            step_ms: None,
            failure_rate: None,
            seed: None,
        }
    }

    fn names(lab: &Lab) -> Vec<&str> {
        lab.machines.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn a_lab_has_the_machines_of_its_size_and_those_asked() {
        let lab = asked(Some(Mode::Tiny), &[]).lab(None).unwrap();
        assert_eq!(names(&lab), ["linux-01", "macos-01"]);
        let lab = asked(Some(Mode::Tiny), &["macos=2", "linux-arm64=1"])
            .lab(None)
            .unwrap();
        assert_eq!(
            names(&lab),
            ["linux-01", "macos-01", "macos-02", "linux-arm64-01"]
        );
        // Without a size, the machines given only.
        let only = asked(None, &["macos=1"]).lab(None).unwrap();
        assert_eq!((names(&only), only.mode), (vec!["macos-01"], Mode::Custom));
        // Nothing said: as it was before.
        let again = asked(None, &[]).lab(Some(lab.clone())).unwrap();
        assert_eq!(again.machines, lab.machines);
        for (mode, all) in [
            (Mode::Developer, 6),
            (Mode::Standard, 16),
            (Mode::Large, 50),
            (Mode::Stress, 120),
        ] {
            let lab = asked(Some(mode), &[]).lab(None).unwrap();
            assert_eq!(lab.machines.len(), all);
        }
        for wrong in ["linux", "linux=many", "cray=1"] {
            assert!(asked(None, &[wrong]).lab(None).is_err(), "{wrong}");
        }
        assert!(asked(None, &["linux=0"]).lab(None).is_err());
    }

    #[test]
    fn scaled_the_lowest_machines_stay_and_the_holes_are_filled() {
        let mut lab = asked(None, &["linux=4"]).lab(None).unwrap();
        lab.scale("linux", 2);
        assert_eq!(names(&lab), ["linux-01", "linux-02"]);
        lab.machines.remove(0);
        lab.scale("linux", 3);
        assert_eq!(names(&lab), ["linux-01", "linux-02", "linux-03"]);
        lab.scale("linux", 0);
        assert!(lab.machines.is_empty());
    }

    #[test]
    fn port_0_is_a_free_one_kept() {
        let lab = Start {
            listen: Some("127.0.0.1:0".into()),
            ..asked(None, &[])
        }
        .lab(None)
        .unwrap();
        assert!(!lab.listen.ends_with(":0"), "{}", lab.listen);
        let again = asked(None, &[]).lab(Some(lab.clone())).unwrap();
        assert_eq!(again.listen, lab.listen);
    }
}
