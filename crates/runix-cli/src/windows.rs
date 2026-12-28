//! The agent, or the server, as a service of Windows. Its manager starts this program
//! again (`runix --as-service agent`): it runs the command that was installed, starts it
//! again when it stops, and stops all of it when the manager asks.
//!
//! It runs under an account of its own, which Windows makes with the service (`NT
//! SERVICE\runix-agent`, without a password): neither the system nor an administrator, and
//! it reads nothing of the users of the machine. What it is given is in
//! `C:\ProgramData\RUNIX`, which only administrators, the system and that account open.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
    ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use super::{Kind, definition_parts, files, run};

/// What the manager of the services gives this program, before the word of the service.
const HOSTED: &str = "--as-service";
/// How long before the command that stopped is started again, as with systemd.
const AGAIN: Duration = Duration::from_secs(5);
/// How long a service is given to start, or to stop.
const PATIENCE: Duration = Duration::from_secs(30);
/// A log longer than this is set aside when the command starts.
const LOG: u64 = 10 * 1024 * 1024;

/// What Windows answers whoever may not.
const ACCESS_DENIED: i32 = 5;
const NO_SUCH_SERVICE: i32 = 1060;
const NOT_STARTED: i32 = 1062;
const ALREADY_STARTED: i32 = 1056;

fn name(kind: Kind) -> String {
    format!("runix-{}", kind.word())
}

fn code(e: &windows_service::Error) -> Option<i32> {
    match e {
        windows_service::Error::Winapi(e) => e.raw_os_error(),
        _ => None,
    }
}

/// What Windows refused, said as it says it.
fn refused(e: windows_service::Error) -> String {
    match &e {
        _ if code(&e) == Some(ACCESS_DENIED) => administrator(),
        windows_service::Error::Winapi(why) => why.to_string(),
        _ => e.to_string(),
    }
}

/// Said of what only an administrator does, and reads.
pub fn administrator() -> String {
    "the services of Windows are those of its administrators: open the terminal with `Run as administrator`".into()
}

fn manager(access: ServiceManagerAccess) -> windows_service::Result<ServiceManager> {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | access)
}

fn service(kind: Kind, access: ServiceAccess) -> windows_service::Result<Service> {
    manager(ServiceManagerAccess::empty())?
        .open_service(name(kind), access | ServiceAccess::QUERY_STATUS)
}

/// Whether this terminal may install a service.
pub fn allowed() -> Result<(), String> {
    manager(ServiceManagerAccess::CREATE_SERVICE)
        .map(drop)
        .map_err(refused)
}

/// Where the services of RUNIX keep what is theirs.
fn root() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from("C:\\ProgramData"))
        .join("RUNIX")
}

/// The folder of a service: what it runs, its log, and the one it works in.
pub fn folder(kind: Kind) -> PathBuf {
    root().join(kind.word())
}

/// Makes a folder of a service, open to administrators and to the system only (then to the
/// account of the service, when it is there: [`install`]). One that was there keeps the
/// access it has, but in that of the services: anyone may make a folder in
/// `C:\ProgramData`, and would stay its owner.
pub fn own_folder(path: &Path) -> Result<(), String> {
    let root = root();
    let fail = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    if !path.starts_with(&root) {
        if path.exists() {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| fail(parent, e))?;
        }
        return runix_sandbox::administrators::make(path).map_err(|e| fail(path, e));
    }
    match runix_sandbox::administrators::make(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let theirs = std::fs::symlink_metadata(&root)
                .and_then(|m| Ok(m.is_dir() && runix_sandbox::administrators::own(&root)?))
                .map_err(|e| fail(&root, e))?;
            if !theirs {
                return Err(format!(
                    "{} belongs neither to the administrators of this machine nor to its system: see who made it, and remove it",
                    root.display()
                ));
            }
        }
        Err(e) => return Err(fail(&root, e)),
    }
    std::fs::create_dir_all(path).map_err(|e| fail(path, e))
}

/// Opens a file or a folder to the account of the service.
fn open_to(kind: Kind, path: &Path, access: &str) -> Result<(), String> {
    run(
        "icacls",
        &[
            &path.display().to_string(),
            "/grant:r",
            &format!("NT SERVICE\\{}:{access}", name(kind)),
            "/q",
        ],
    )
}

/// Makes the service, or changes the one installed before; `definition` is what it runs,
/// `works` the folder it works in.
pub fn install(kind: Kind, exe: &Path, definition: &Path, works: &Path) -> Result<(), String> {
    let name = name(kind);
    let info = ServiceInfo {
        name: OsString::from(&name),
        display_name: OsString::from(format!("RUNIX {}", kind.word())),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.to_owned(),
        launch_arguments: vec![HOSTED.into(), kind.word().into()],
        dependencies: Vec::new(),
        account_name: Some(OsString::from(format!("NT SERVICE\\{name}"))),
        account_password: None,
    };
    let access = ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS;
    let made = manager(ServiceManagerAccess::CREATE_SERVICE).and_then(|manager| {
        let service = match manager.open_service(&name, access) {
            Ok(service) => {
                service.change_config(&info)?;
                service
            }
            Err(e) if code(&e) == Some(NO_SUCH_SERVICE) => manager.create_service(&info, access)?,
            Err(e) => return Err(e),
        };
        service.set_description(format!(
            "Written by `runix {word} install`; removed by `runix {word} uninstall`.",
            word = kind.word()
        ))?;
        // The command is started again by this program; this program, by Windows.
        service.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 3600)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![
                ServiceAction {
                    action_type: ServiceActionType::Restart,
                    delay: AGAIN,
                };
                3
            ]),
        })
    });
    made.map_err(refused)?;
    // Its account is there now.
    let log = folder(kind).join("log");
    std::fs::create_dir_all(&log).map_err(|e| format!("{}: {e}", log.display()))?;
    // The folders its own are in, and nothing else that is in them: `git` looks at each
    // folder of a path before it makes the last one.
    for above in [root(), folder(kind)] {
        open_to(kind, &above, "RX")?;
    }
    open_to(kind, exe, "RX")?;
    open_to(kind, definition, "R")?;
    open_to(kind, &log, "(OI)(CI)M")?;
    open_to(kind, works, "(OI)(CI)F")
}

/// Waits for the service to be in a state; why it is not after a while.
fn wait(kind: Kind, service: &Service, wanted: ServiceState) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let state = service.query_status().map_err(refused)?.current_state;
        if state == wanted {
            return Ok(());
        }
        // Stopped while it starts: it will not.
        if started.elapsed() > PATIENCE || state == ServiceState::Stopped {
            return Err(format!("the service {} is {}", name(kind), said(state)));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Starts the service, which runs `exe`.
pub fn start(kind: Kind, exe: &Path) -> Result<(), String> {
    let service = service(kind, ServiceAccess::START).map_err(refused)?;
    // It may have been replaced by a newer one since the service was installed.
    open_to(kind, exe, "RX")?;
    match service.start(&[] as &[&OsStr]) {
        Err(e) if code(&e) == Some(ALREADY_STARTED) => {}
        started => started.map_err(refused)?,
    }
    wait(kind, &service, ServiceState::Running)
}

pub fn stop(kind: Kind) -> Result<(), String> {
    let service = service(kind, ServiceAccess::STOP).map_err(refused)?;
    match service.stop() {
        Err(e) if code(&e) == Some(NOT_STARTED) => return Ok(()),
        stopped => stopped.map(drop).map_err(refused)?,
    }
    wait(kind, &service, ServiceState::Stopped)
}

/// Removes the service, stopped before.
pub fn remove(kind: Kind) -> Result<(), String> {
    match service(kind, ServiceAccess::DELETE) {
        Err(e) if code(&e) == Some(NO_SUCH_SERVICE) => Ok(()),
        Err(e) => Err(refused(e)),
        Ok(service) => {
            stop(kind)?;
            service.delete().map_err(refused)
        }
    }
}

fn said(state: ServiceState) -> &'static str {
    match state {
        ServiceState::Stopped => "stopped",
        ServiceState::StartPending => "starting",
        ServiceState::StopPending => "stopping",
        ServiceState::Running => "running",
        ServiceState::ContinuePending | ServiceState::PausePending | ServiceState::Paused => {
            "paused"
        }
    }
}

/// The state Windows gives the service.
pub fn state(kind: Kind) -> String {
    match service(kind, ServiceAccess::empty()).and_then(|s| s.query_status()) {
        Ok(status) => said(status.current_state).to_owned(),
        Err(e) if code(&e) == Some(NO_SUCH_SERVICE) => "not installed".to_owned(),
        Err(e) => format!("unknown ({})", refused(e)),
    }
}

/// The service this program runs as.
static RUNS: OnceLock<Kind> = OnceLock::new();

/// When the manager of the services started this program: runs the service until it is told
/// to stop. Otherwise `None`.
pub fn hosted() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != HOSTED {
        return None;
    }
    let word = args.next()?;
    let kind = *[Kind::Agent, Kind::Server]
        .iter()
        .find(|k| word == k.word())?;
    let _ = RUNS.set(kind);
    match service_dispatcher::start(name(kind), started) {
        Ok(()) => Some(ExitCode::SUCCESS),
        Err(e) => {
            eprintln!(
                "✗ {HOSTED} is for the manager of the services of Windows (runix {} install): {}",
                kind.word(),
                refused(e)
            );
            Some(ExitCode::FAILURE)
        }
    }
}

define_windows_service!(started, serve);

/// What the service is told: by its manager, or by the command it runs, which ended.
enum Told {
    Stop,
    Ended(String),
}

fn serve(_: Vec<OsString>) {
    let Some(kind) = RUNS.get().copied() else {
        return;
    };
    let (tell, told) = channel();
    let from_manager = tell.clone();
    let handler = service_control_handler::register(name(kind), move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = from_manager.send(Told::Stop);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    });
    let Ok(handler) = handler else { return };
    let say = |current_state, controls_accepted| {
        let _ = handler.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state,
            controls_accepted,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::ZERO,
            process_id: None,
        });
    };
    say(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
    );
    keep_running(kind, &tell, &told);
    say(ServiceState::Stopped, ServiceControlAccept::empty());
}

/// Runs the command of the service, again each time it ends, until told to stop.
fn keep_running(kind: Kind, tell: &Sender<Told>, told: &Receiver<Told>) {
    let log = folder(kind)
        .join("log")
        .join(format!("{}.log", kind.word()));
    loop {
        let why = match begin(kind, &log) {
            Err(e) => e,
            Ok((mut child, together)) => {
                let tell = tell.clone();
                std::thread::spawn(move || {
                    let ended = child
                        .wait()
                        .map_or_else(|e| e.to_string(), |s| s.to_string());
                    let _ = tell.send(Told::Ended(ended));
                });
                match told.recv() {
                    Ok(Told::Ended(why)) => why,
                    // All it started stops with it.
                    _ => {
                        drop(together);
                        let _ = told.recv_timeout(AGAIN);
                        return;
                    }
                }
            }
        };
        note(
            &log,
            &format!(
                "the {} stopped ({why}): started again in {} s",
                kind.word(),
                AGAIN.as_secs()
            ),
        );
        if !matches!(told.recv_timeout(AGAIN), Err(RecvTimeoutError::Timeout)) {
            return;
        }
    }
}

fn append(log: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
}

fn note(log: &Path, what: &str) {
    use std::io::Write as _;
    if let Ok(mut file) = append(log) {
        let _ = writeln!(file, "runix: {what}");
    }
}

/// Starts the command of the service, all it starts kept together.
fn begin(kind: Kind, log: &Path) -> Result<(Child, runix_sandbox::Together), String> {
    let definition = files(kind, true)?.definition;
    let text = std::fs::read_to_string(&definition)
        .map_err(|e| format!("{}: {e}", definition.display()))?;
    let (arguments, environment) = definition_parts(&text);
    let (program, arguments) = arguments
        .split_first()
        .ok_or_else(|| format!("{} says nothing to run", definition.display()))?;
    if std::fs::metadata(log).is_ok_and(|m| m.len() > LOG) {
        let _ = std::fs::rename(log, log.with_extension("log.1"));
    }
    let output = append(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let errors = output.try_clone().map_err(|e| e.to_string())?;
    let mut child = Command::new(program)
        .args(arguments)
        .envs(environment)
        .current_dir(log.parent().unwrap_or(log))
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(errors)
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    match runix_sandbox::Together::with(&child) {
        Ok(together) => Ok((child, together)),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(e)
        }
    }
}
