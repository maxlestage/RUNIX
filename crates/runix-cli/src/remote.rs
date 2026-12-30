//! `runix server`, `runix agent run` and `runix pipeline submit`: a RUNIX server, the
//! agents of the machines, and the pipelines sent to it.

use crate::plural;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use runix_executor::{Outcome, Status};
use runix_runner::protocol::{self, JobState, PipelineView, Source, Submit, Submitted, Task};

use crate::Paint;

/// The token, from the option or from `RUNIX_TOKEN` (better: it stays out of the list
/// of processes); to talk to a server, else that of the profile of `runix login` when it
/// is of that server.
fn token(given: Option<String>, server: Option<&str>, paint: &Paint) -> Option<String> {
    let token = given
        .or_else(|| std::env::var("RUNIX_TOKEN").ok())
        .filter(|t| !t.is_empty())
        .or_else(|| server.and_then(crate::profile::token_for));
    if token.is_none() {
        eprintln!(
            "{} a token is needed: set RUNIX_TOKEN (or pass --token){}",
            paint.err("✗"),
            if server.is_some() {
                ", or sign in with runix login"
            } else {
                ""
            }
        );
    }
    token
}

pub struct ServerOptions {
    pub listen: String,
    pub offline_after: u64,
    pub renew_agent_credentials: String,
    pub backup_dir: Option<PathBuf>,
    pub backup_every: String,
    pub backup_keep: u32,
    pub tls: Option<runix_api::tls::Tls>,
    pub token: Option<String>,
    pub database: Option<String>,
    pub webhook_secret: Option<String>,
    pub data: PathBuf,
    pub lab: bool,
    pub node: Option<String>,
    pub advertise: Option<String>,
    pub limits: runix_api::Limits,
    pub artifact_retention: String,
    pub artifact_quota: Option<String>,
    pub cache_retention: String,
    pub cache_quota: Option<String>,
    pub audit_retention: String,
    pub pipeline_retention: String,
    pub log_retention: String,
    pub audit_addresses: String,
    pub otlp_endpoint: Option<String>,
    pub require_sbom: bool,
    pub block_vulnerabilities: Option<String>,
    pub block_findings: Option<String>,
    pub osv: String,
    pub trusted_proxies: String,
    /// `--recheck-every`.
    pub recheck_every: String,
    pub block_leaks: bool,
    /// `--allow-licenses`, `--deny-licenses`.
    pub allow_licenses: Vec<String>,
    pub deny_licenses: Vec<String>,
    /// `--min-tests`, `--min-coverage`.
    pub min_tests: Option<u64>,
    pub min_coverage: Option<u8>,
    /// `--runner-capabilities`, `--min-agent-version`.
    pub runner_capabilities: Vec<String>,
    pub min_agent_version: Option<String>,
    /// `--offline-jobs`.
    pub offline_jobs: Vec<String>,
    pub require_signed_artifacts: bool,
    pub isolate_forks: bool,
    pub approve_forks: bool,
    /// `--fork-network`: `none` or `restricted`.
    pub fork_network: Option<String>,
    /// `--fork-hosts`.
    pub fork_hosts: Vec<String>,
    /// `--quota`.
    pub quotas: Vec<runix_api::Quota>,
    pub public_badges: bool,
    /// `--artifact-hashes`.
    pub artifact_hashes: Vec<runix_artifacts::Hash>,
    pub forge_token: Option<String>,
    pub public_url: Option<String>,
    pub builder_id: Option<String>,
    pub notify: Option<PathBuf>,
    /// `--oidc-issuer` and the rest.
    pub oidc: Option<runix_api::Oidc>,
    /// `--github-client-id` and the rest.
    pub github: Option<runix_api::GitHubLogin>,
    /// `--bucket` and `--bucket-replica`: where the artifacts are also kept.
    pub copies: runix_artifacts::Copies,
    /// `--store-check-every` and `--store-check-rate`.
    pub store_check_every: String,
    pub store_check_rate: String,
    pub assistant: Option<runix_api::Assistant>,
    /// The file of the peers (`--peers`).
    pub peers: Option<std::path::PathBuf>,
    /// The file of the credentials of the private repositories (`--git-credentials`).
    pub git_credentials: Option<std::path::PathBuf>,
    /// `--log-format`: `text` or `json`.
    pub log_format: String,
    /// `--log-level`, or RUNIX_LOG: a level or directives.
    pub log_level: String,
    /// `--log-file`, `--log-rotate` and `--log-keep`.
    pub log_file: Option<(std::path::PathBuf, String, usize)>,
}

/// SPDX licence ids, each an id and not an expression (`MIT`, `LicenseRef-…`).
fn license_ids(option: &str, given: &[String]) -> Result<Vec<String>, String> {
    given
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .map(|id| match runix_security::licenses::parse(id) {
            Ok(runix_security::licenses::Expr::License(id)) => Ok(id),
            _ => Err(format!("{option}: `{id}` is not an SPDX licence id")),
        })
        .collect()
}

/// The log of the server, on the standard error or in a file: as text, or one JSON
/// object a line.
fn log(
    format: &str,
    level: &str,
    file: Option<(std::path::PathBuf, String, usize)>,
) -> Result<(), String> {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::builder()
        .parse(level)
        .map_err(|e| format!("--log-level {level}: {e}"))?;
    use tracing_subscriber::fmt::writer::BoxMakeWriter;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    // Kept by the server too, to be read from it (`runix server logs`), behind the same
    // filter.
    let colours = file.is_none() && std::io::IsTerminal::is_terminal(&std::io::stderr());
    let to = match file {
        None => BoxMakeWriter::new(std::io::stderr),
        Some((path, most, keep)) => {
            let most = runix_workflow::units::parse_size(&most)
                .map_err(|e| format!("--log-rotate {most}: {e}"))?;
            if most < 1000 {
                return Err("--log-rotate: 1 KB at least".into());
            }
            let file = crate::logfile::LogFile::new(&path, most, keep)
                .map_err(|e| format!("--log-file {}: {e}", path.display()))?;
            BoxMakeWriter::new(std::sync::Mutex::new(file))
        }
    };
    let written = tracing_subscriber::fmt::layer().with_writer(to);
    let registry = tracing_subscriber::registry()
        .with(filter)
        .with(runix_api::SystemLog);
    let set = match format {
        "text" => registry.with(written.with_ansi(colours)).try_init(),
        "json" => registry.with(written.json().flatten_event(true)).try_init(),
        other => return Err(format!("--log-format {other}: text or json")),
    };
    set.map_err(|e| e.to_string())
}

/// The most files the server asks to open at once, connections included: what systemd
/// allows a service that asks.
#[cfg(unix)]
const OPEN_FILES: u64 = 524_288;

/// Lets this process open as many files as the machine allows it to: most give 1,024 to
/// one that does not ask, which a few hundred agents take, each with a request open. The
/// programs it starts may too.
#[cfg(unix)]
fn open_files() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let limit = getrlimit(Resource::Nofile);
    let Some(now) = limit.current else {
        return;
    };
    let mut wanted = limit.maximum.unwrap_or(OPEN_FILES).min(OPEN_FILES);
    // A Mac says there is no limit, then refuses more than it can.
    while wanted > now {
        let asked = Rlimit {
            current: Some(wanted),
            maximum: limit.maximum,
        };
        if setrlimit(Resource::Nofile, asked).is_ok() {
            break;
        }
        wanted /= 2;
    }
    let now = getrlimit(Resource::Nofile).current;
    tracing::debug!("open files, connections included: {now:?} at most");
}

pub fn server(options: ServerOptions, paint: &Paint) -> ExitCode {
    let ServerOptions {
        listen,
        offline_after,
        renew_agent_credentials,
        backup_dir,
        backup_every,
        backup_keep,
        tls,
        token: given,
        database,
        webhook_secret,
        data,
        lab,
        node,
        advertise,
        limits,
        artifact_retention,
        artifact_quota,
        cache_retention,
        cache_quota,
        audit_retention,
        pipeline_retention,
        log_retention,
        audit_addresses,
        trusted_proxies,
        otlp_endpoint,
        require_sbom,
        block_vulnerabilities,
        block_findings,
        osv,
        recheck_every,
        block_leaks,
        allow_licenses,
        deny_licenses,
        min_tests,
        min_coverage,
        runner_capabilities,
        min_agent_version,
        offline_jobs,
        require_signed_artifacts,
        isolate_forks,
        approve_forks,
        fork_network,
        fork_hosts,
        quotas,
        public_badges,
        artifact_hashes,
        forge_token,
        public_url,
        builder_id,
        notify,
        oidc,
        github,
        copies,
        store_check_every,
        store_check_rate,
        assistant,
        peers,
        git_credentials,
        log_format,
        log_level,
        log_file,
    } = options;
    if let Err(e) = log(&log_format, &log_level, log_file) {
        eprintln!("{} {e}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    #[cfg(unix)]
    open_files();
    let peers = match peers.as_deref().map(crate::read_peers).transpose() {
        Ok(peers) => peers.unwrap_or_default(),
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let git_credentials = match git_credentials
        .as_deref()
        .map(crate::read_git_credentials)
        .transpose()
    {
        Ok(found) => found.unwrap_or_default(),
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let notify = match notify {
        None => runix_notifications::Settings::default(),
        Some(path) => match std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|t| runix_notifications::settings(&t))
            .and_then(|mut settings| {
                // Its plugins, on this machine.
                runix_notifications::resolve(&mut settings, &runix_plugin::folders(None))
                    .map(|()| settings)
            }) {
            Ok(settings) => settings,
            Err(e) => {
                eprintln!("{} {}: {e}", paint.err("✗"), path.display());
                return ExitCode::FAILURE;
            }
        },
    };
    let forge = runix_api::Forge {
        token: forge_token
            .or_else(|| std::env::var("RUNIX_FORGE_TOKEN").ok())
            .filter(|t| !t.is_empty()),
        public_url,
        builder_id: builder_id.filter(|id| !id.is_empty()),
    };
    let block = match block_vulnerabilities.as_deref() {
        None => None,
        Some(level) => match runix_security::vulns::Severity::parse(level) {
            Some(s) if s > runix_security::vulns::Severity::Unknown => Some(s),
            _ => {
                eprintln!(
                    "{} --block-vulnerabilities: critical, high, medium or low",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            }
        },
    };
    let block_findings = match block_findings.as_deref() {
        None => None,
        Some(level) => match runix_tests::sarif::Severity::parse(level) {
            Some(level) => Some(level),
            None => {
                eprintln!(
                    "{} --block-findings: critical, high, medium or low",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            }
        },
    };
    let (fork_network, fork_hosts) = match fork_network_policy(fork_network.as_deref(), fork_hosts)
    {
        Ok(policy) => policy,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let licenses = match (
        license_ids("--allow-licenses", &allow_licenses),
        license_ids("--deny-licenses", &deny_licenses),
    ) {
        (Ok(allow), Ok(deny)) => runix_security::licenses::Policy { allow, deny },
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if let Some(v) = &min_agent_version
        && runix_api::parse_version(v).is_none()
    {
        eprintln!(
            "{} --min-agent-version: `{v}` is not a version (0.2.0)",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    let recheck_every = match runix_workflow::units::parse_duration(&recheck_every) {
        Ok(seconds) if seconds > 0 => Duration::from_secs(seconds),
        Ok(_) | Err(_) => {
            eprintln!(
                "{} --recheck-every: `{recheck_every}` is not a duration (24h, 7d)",
                paint.err("✗")
            );
            return ExitCode::FAILURE;
        }
    };
    if let Some(wrong) = runix_trust::wrong() {
        eprintln!("{} {wrong}", paint.wrap("33", "!"));
    }
    let proxies = match runix_api::Proxies::parse(&trusted_proxies) {
        Ok(proxies) => proxies,
        Err(e) => {
            eprintln!("{} --trusted-proxies: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let policy = runix_api::Policy {
        proxies,
        require_sbom,
        block_vulnerabilities: block,
        block_findings,
        osv,
        recheck_every,
        block_leaks,
        licenses,
        min_tests: min_tests.filter(|n| *n > 0),
        min_coverage,
        runner_capabilities: runner_capabilities
            .into_iter()
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty())
            .collect(),
        min_agent_version,
        offline_jobs: offline_jobs
            .into_iter()
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect(),
        require_signed_artifacts,
        isolate_forks,
        approve_forks,
        fork_network,
        fork_hosts,
        public_badges,
        assistant,
        peers,
        git_credentials,
        quotas,
        artifact_hashes,
        make_room_after: runix_api::MAKE_ROOM_AFTER,
        renew_agent_credentials: if renew_agent_credentials == "never" {
            None
        } else {
            match runix_workflow::units::parse_duration(&renew_agent_credentials) {
                Ok(seconds) if seconds > 0 => Some(Duration::from_secs(seconds)),
                Ok(_) => {
                    eprintln!(
                        "{} --renew-agent-credentials: no time at all",
                        paint.err("✗")
                    );
                    return ExitCode::FAILURE;
                }
                Err(e) => {
                    eprintln!("{} --renew-agent-credentials: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            }
        },
        backups: match backup_dir {
            None => None,
            Some(dir) => match runix_workflow::units::parse_duration(&backup_every) {
                Ok(seconds) if seconds > 0 => Some(runix_api::backups::Backups {
                    dir,
                    every: Duration::from_secs(seconds),
                    keep: backup_keep as usize,
                }),
                Ok(_) => {
                    eprintln!("{} --backup-every: no time at all", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
                Err(e) => {
                    eprintln!("{} --backup-every: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            },
        },
    };
    // As the OpenTelemetry SDKs read it: the traces endpoint, or the base endpoint.
    let otlp = otlp_endpoint
        .or_else(|| std::env::var("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT").ok())
        .or_else(|| std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok())
        .filter(|e| !e.is_empty());
    let keep = if artifact_retention == "never" {
        None
    } else {
        match runix_workflow::units::parse_duration(&artifact_retention) {
            Ok(seconds) if seconds > 0 => Some(Duration::from_secs(seconds)),
            Ok(_) => {
                eprintln!("{} --artifact-retention: no time at all", paint.err("✗"));
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("{} --artifact-retention: {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        }
    };
    let quota = match artifact_quota
        .as_deref()
        .map(runix_workflow::units::parse_size)
    {
        None => None,
        Some(Ok(bytes)) => Some(bytes),
        Some(Err(e)) => {
            eprintln!("{} --artifact-quota: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let cache_keep = if cache_retention == "never" {
        None
    } else {
        match runix_workflow::units::parse_duration(&cache_retention) {
            Ok(seconds) if seconds > 0 => Some(Duration::from_secs(seconds)),
            Ok(_) => {
                eprintln!("{} --cache-retention: no time at all", paint.err("✗"));
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("{} --cache-retention: {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        }
    };
    let cache_quota = match cache_quota
        .as_deref()
        .map(runix_workflow::units::parse_size)
    {
        None => None,
        Some(Ok(bytes)) => Some(bytes),
        Some(Err(e)) => {
            eprintln!("{} --cache-quota: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let store_check = match store_check_every.as_str() {
        "0" | "never" => None,
        every => match runix_workflow::units::parse_duration(every) {
            Ok(seconds) => Some(Duration::from_secs(seconds)).filter(|d| !d.is_zero()),
            Err(e) => {
                eprintln!("{} --store-check-every: {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        },
    };
    let store_check_rate = match runix_workflow::units::parse_size(&store_check_rate) {
        Ok(bytes) if bytes > 0 => bytes,
        Ok(_) => {
            eprintln!("{} --store-check-rate: nothing at all", paint.err("✗"));
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("{} --store-check-rate: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let audit = if audit_retention == "never" {
        None
    } else {
        match runix_workflow::units::parse_duration(&audit_retention) {
            Ok(seconds) if seconds > 0 => Some(Duration::from_secs(seconds)),
            Ok(_) => {
                eprintln!("{} --audit-retention: no time at all", paint.err("✗"));
                return ExitCode::FAILURE;
            }
            Err(e) => {
                eprintln!("{} --audit-retention: {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        }
    };
    let pipeline_retention = match kept_for("--pipeline-retention", &pipeline_retention, paint) {
        Ok(keep) => keep,
        Err(code) => return code,
    };
    let log_retention = match kept_for("--log-retention", &log_retention, paint) {
        Ok(keep) => keep,
        Err(code) => return code,
    };
    let Some(audit_addresses) = runix_api::Addresses::parse(&audit_addresses) else {
        eprintln!("{} --audit-addresses: full, masked or none", paint.err("✗"));
        return ExitCode::FAILURE;
    };
    let retention = runix_api::Retention {
        keep,
        quota,
        audit,
        pipelines: pipeline_retention,
        logs: log_retention,
        audit_addresses,
        cache_keep,
        cache_quota,
        store_check,
        store_check_rate,
        ..runix_api::Retention::default()
    };
    let listen = listen.as_str();
    let webhook_secret = webhook_secret
        .or_else(|| std::env::var("RUNIX_WEBHOOK_SECRET").ok())
        .filter(|s| !s.is_empty());
    if webhook_secret.as_ref().is_some_and(|s| s.len() < 16) {
        eprintln!(
            "{} the webhook secret must be at least 16 characters long",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    let database = database
        .or_else(|| std::env::var("RUNIX_DATABASE_URL").ok())
        .filter(|d| !d.is_empty());
    let Some(token) = token(given, None, paint) else {
        return ExitCode::FAILURE;
    };
    if token.len() < 16 {
        eprintln!(
            "{} the token must be at least 16 characters long",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    let hooks = webhook_secret.is_some();
    let config = runix_api::Config {
        tokens: vec![token],
        offline_after: Duration::from_secs(offline_after.max(1)),
        webhook_secret,
        data,
        lab,
        limits,
        retention,
        otlp,
        policy,
        forge,
        notify,
        oidc,
        github,
        bucket: Some(copies.clone()),
    };
    match copies.ready() {
        Ok(away) => {
            for place in away {
                eprintln!(
                    "{} {place}: it does not answer; it is sent what it lacks once it does",
                    paint.err("!")
                );
            }
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    }
    // Written without failing: nobody may be reading the output of a server.
    let scheme = if tls.is_some() { "https" } else { "http" };
    let mutual = tls.as_ref().is_some_and(|t| t.agent_ca.is_some());
    let ready = |address| {
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = writeln!(
            out,
            "{} RUNIX server on {scheme}://{address}",
            paint.ok("✓")
        );
        let _ = writeln!(
            out,
            "  agents: runix agent run --server {scheme}://{address}   (with RUNIX_TOKEN set{})",
            if mutual {
                ", and RUNIX_TLS_CERT, RUNIX_TLS_KEY: mutual TLS"
            } else {
                ""
            }
        );
        let _ = writeln!(out, "  web: {scheme}://{address}/");
        if hooks {
            let _ = writeln!(out, "  git webhooks: {scheme}://{address}/api/v1/hooks/git");
        }
    };
    if node.is_some() && database.is_none() {
        eprintln!(
            "{} a node of a cluster needs a database (--database or RUNIX_DATABASE_URL)",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    if config.policy.backups.is_some() && database.is_none() {
        eprintln!(
            "{} --backup-dir backs up a database (--database or RUNIX_DATABASE_URL): there is none",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    let node = node.map(|name| runix_api::Node {
        name,
        address: advertise.unwrap_or_else(|| format!("{scheme}://{listen}")),
    });
    if let Some(node) = &node {
        let _ = writeln_err(
            paint,
            &format!(
                "node {} of a cluster: it serves once it leads; the agents take every node (--server URL,URL…)",
                node.name
            ),
        );
    }
    if database.is_none() {
        let _ = writeln_err(
            paint,
            "no database (--database or RUNIX_DATABASE_URL): the state is lost when the server stops",
        );
    }
    match runix_api::run_with(listen, config, database.as_deref(), node, tls, ready) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} cannot serve on {listen}: {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

fn writeln_err(paint: &Paint, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    writeln!(std::io::stderr(), "{} {text}", paint.wrap("33", "!"))
}

pub struct AgentRun {
    pub server: String,
    pub token: Option<String>,
    pub name: Option<String>,
    /// None: what it registered with, when it is resumed without a token; else 1.
    pub capacity: Option<usize>,
    pub work: Option<PathBuf>,
    pub keep: bool,
    /// The organisations it is reserved to; none: shared.
    pub organisations: Vec<String>,
    /// The projects it is reserved to (`acme/api`).
    pub projects: Vec<String>,
    /// Its tags, as given.
    pub tags: Vec<String>,
    /// Its jobs are kept apart from the machine.
    pub isolate: bool,
    /// On macOS, its jobs kept apart use the simulators all the same.
    pub simulators: bool,
    pub container_runtime: Option<String>,
    pub container_apparmor: Option<String>,
    /// The most a job gets.
    pub most: crate::JobMost,
    /// One job, then it leaves.
    pub ephemeral: bool,
}

/// The servers of the list reached without TLS, elsewhere than on this machine.
fn in_the_clear(servers: &str) -> Vec<&str> {
    servers
        .split(',')
        .map(str::trim)
        .filter(|server| {
            server.parse::<ureq::http::Uri>().is_ok_and(|uri| {
                let host = uri.host().unwrap_or_default().trim_matches(['[', ']']);
                uri.scheme_str() == Some("http")
                    && !host.eq_ignore_ascii_case("localhost")
                    && !host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            })
        })
        .collect()
}

/// Says that what an agent sends its server, and gets from it, can be read on the way.
/// Not refused: the network between them may be trusted.
pub fn warn_in_the_clear(servers: &str, paint: &Paint) {
    for server in in_the_clear(servers) {
        let _ = writeln_err(
            paint,
            &format!(
                "{server}: not encrypted. The credentials of this agent, and the secrets and the results of its jobs, can be read on the way: use an https:// address (runix server --tls-cert --tls-key, or a proxy that serves HTTPS in front of it)"
            ),
        );
    }
}

/// Where an agent works when it is not told: gone when the machine empties its temporary
/// folder, so `runix agent install` has another one.
pub fn default_work() -> PathBuf {
    std::env::temp_dir().join("runix-agent")
}

pub fn agent_run(options: AgentRun, paint: &Paint) -> ExitCode {
    warn_in_the_clear(&options.server, paint);
    let work = options.work.clone().unwrap_or_else(default_work);
    if let Err(e) = std::fs::create_dir_all(&work) {
        eprintln!("{} cannot use {}: {e}", paint.err("✗"), work.display());
        return ExitCode::FAILURE;
    }
    let shared = work.clone();
    // A user without a home has this folder at least.
    let toolchains = std::path::absolute(&shared)
        .unwrap_or_else(|_| shared.clone())
        .join("toolchains");
    if let Some(usual) = runix_toolchains::or_in(toolchains.clone()) {
        eprintln!(
            "{} {} cannot be written to: the toolchains of the jobs are kept in {}",
            paint.wrap("33", "!"),
            usual.display(),
            toolchains.display()
        );
    }
    // Ephemeral: a folder of its own, removed once it leaves; registered with the token.
    let (work, mine) = if options.ephemeral {
        let mine = work.join(format!("ephemeral-{}", std::process::id()));
        if let Err(e) = std::fs::create_dir_all(&mine) {
            eprintln!("{} cannot use {}: {e}", paint.err("✗"), mine.display());
            return ExitCode::FAILURE;
        }
        (mine.clone(), Some(mine))
    } else {
        (work, None)
    };
    // If it is killed, the next agent removes that folder.
    let _marker = mine.as_ref().filter(|_| !options.keep).and_then(|mine| {
        let attempt = format!(
            "ephemeral-{}{}",
            std::process::id(),
            runix_executor::leftovers::tag()
        );
        std::fs::write(mine.join(runix_executor::leftovers::OWN), &attempt).ok()?;
        runix_executor::leftovers::Left {
            attempt: Some(attempt),
            work: Some(std::path::absolute(mine).ok()?),
            ..Default::default()
        }
        .mark()
    });
    // What it has besides that folder, hidden from the jobs it keeps apart: the folder it
    // shares with other agents, its key and its certificate.
    let mut besides = vec![shared];
    besides.extend(
        [
            runix_runner::tls::KEY,
            runix_runner::tls::CERT,
            runix_runner::tls::CA,
        ]
        .iter()
        .filter_map(std::env::var_os)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from),
    );
    let isolate = runix_runner::Isolate {
        more: besides,
        simulators: options.simulators,
    };
    // Its identity, kept in its folder: registered before, it needs no token.
    let identity = work.join(runix_runner::IDENTITY);
    let given = options
        .token
        .clone()
        .or_else(|| std::env::var("RUNIX_TOKEN").ok())
        .filter(|t| !t.is_empty());
    let token = if !options.ephemeral
        // The code of an invitation served to register it: nobody takes it twice.
        && given.is_none_or(|t| t.starts_with(runix_auth::INVITATION_PREFIX))
        && runix_runner::Identity::of(&identity, &options.server).is_some()
    {
        String::new()
    } else {
        match token(options.token, Some(&options.server), paint) {
            Some(token) => token,
            None => return ExitCode::FAILURE,
        }
    };
    // The token is the agent's: no job it runs finds it in its environment, nor reads
    // it from the agent. Before any thread starts.
    runix_sandbox::hide(&["RUNIX_TOKEN"]);
    // Jobs kept apart: said now, not at the first job, when this machine cannot.
    if options.isolate
        && let Err(why) = std::fs::create_dir_all(&work)
            .map_err(|e| format!("{}: {e}", work.display()))
            .and_then(|()| runix_runner::private(&work, &isolate))
            .and_then(|view| runix_sandbox::can_keep_apart(&view))
    {
        eprintln!(
            "{} --isolate: this machine cannot keep a job apart: {why}",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    // The same for the runtime of their containers: never the usual one in its place.
    if let Some(name) = &options.container_runtime
        && let Err(why) = runix_executor::docker::runtime(name)
    {
        eprintln!("{} --container-runtime: {why}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    if let Some(name) = &options.container_apparmor
        && let Err(why) = runix_executor::docker::apparmor(name)
    {
        eprintln!("{} --container-apparmor: {why}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    let mut profile = runix_runner_agent::detect(&work);
    profile.tags = match runix_runner_agent::tags(&options.tags) {
        Ok(tags) => tags,
        Err(e) => {
            eprintln!("{} --tags: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    profile.most = match options.most.read() {
        Ok(most) => most,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    // Resumed without a token, it still gives its jobs no more than its registration said,
    // and goes by its name and its capacity. With one, what it is told now is all there
    // is: a limit left out is lifted.
    let registered = token
        .is_empty()
        .then_some(&identity)
        .and_then(|path| runix_runner::Identity::of(path, &options.server));
    let mut kept = false;
    if let Some(registered) = &registered {
        let told = profile.most;
        profile.most = runix_runner_agent::Most {
            cpus: told.cpus.or(registered.most.cpus),
            memory: told.memory.or(registered.most.memory),
            disk: told.disk.or(registered.most.disk),
        };
        kept = profile.most != told;
    }
    let config = runix_runner::Config {
        server: options.server,
        token,
        name: options
            .name
            .or_else(|| registered.as_ref()?.name.clone())
            .unwrap_or_else(|| profile.machine.name.clone()),
        capacity: options
            .capacity
            .or_else(|| registered.as_ref()?.capacity)
            .unwrap_or(1)
            .max(1),
        work,
        poll: Duration::from_secs(1),
        keep: options.keep,
        organisations: options.organisations,
        projects: options.projects,
    };
    println!(
        "{} agent {} · {} {} · pools [{}]{} · {} · {}",
        paint.ok("●"),
        config.name,
        profile.machine.platform,
        profile.machine.architecture,
        profile.pools.join(", "),
        if profile.tags.is_empty() {
            String::new()
        } else {
            format!(" · tags [{}]", profile.tags.join(", "))
        },
        if options.ephemeral {
            "ephemeral: one job, then it leaves".to_owned()
        } else {
            format!("{} at a time", config.capacity)
        },
        if config.organisations.is_empty() && config.projects.is_empty() {
            "shared".to_owned()
        } else {
            format!(
                "reserved to {}",
                config
                    .organisations
                    .iter()
                    .chain(&config.projects)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    );
    if let Some(git) = (profile.capabilities.iter()).find(|c| c.name == "git" && !c.available) {
        println!(
            "! {}: every job starts by cloning its repository, none comes here until Git does",
            git.detail
        );
    }
    let stop = AtomicBool::new(false);
    let say = |text: &str| {
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), "{} {text}", paint.dim("│"));
    };
    if let Some(most) = most_text(&profile.most) {
        say(&format!(
            "a job gets {most} at most{}",
            if kept {
                ", as this machine was registered"
            } else {
                ""
            }
        ));
    }
    // What an agent stopped without warning left here: the processes of its jobs,
    // their containers, their folders. Nobody's; a job given again would run beside them.
    let left = runix_executor::leftovers::sweep(options.keep);
    if !left.nothing() {
        say(&format!(
            "cleaned what an agent stopped here left: {} process(es) of jobs, {} container(s), {} folder(s)",
            left.processes, left.containers, left.folders
        ));
    }
    if let Some(name) = &options.container_runtime {
        say(&format!("the containers of its jobs are run by {name}"));
    }
    if let Some(name) = &options.container_apparmor {
        say(&format!(
            "the containers of its jobs are held by the AppArmor profile {name}"
        ));
    }
    runix_runner::halted_by(crate::interrupt::heard());
    let play = runix_runner::real(
        options.isolate.then_some(isolate),
        profile.most,
        runix_executor::docker::Apart {
            runtime: options.container_runtime,
            apparmor: options.container_apparmor,
            asked_again: true,
        },
    );
    let served = if options.ephemeral {
        runix_runner::serve_once_with(&config, &profile, &stop, &say, play)
    } else {
        runix_runner::serve_as(&config, &profile, Some(&identity), &stop, &say, play)
    };
    // What an ephemeral agent made goes with it.
    if let Some(mine) = mine
        && !options.keep
    {
        let _ = std::fs::remove_dir_all(mine);
    }
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// The limits its owner gives a job, in words: none when a job may use all the machine.
fn most_text(most: &runix_runner_agent::Most) -> Option<String> {
    let size = |what: &str, bytes: Option<u64>| {
        bytes.map(|b| format!("{} of {what}", runix_workflow::units::size_text(b)))
    };
    let limits: Vec<String> = [
        most.cpus
            .map(|n| format!("{n} CPU{}", if n == 1 { "" } else { "s" })),
        size("memory", most.memory),
        size("disk", most.disk),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!limits.is_empty()).then(|| limits.join(", "))
}

/// `runix agent register`: this machine registered with a server, its identity kept in
/// its working folder for `runix agent run`.
pub fn agent_register(mut options: AgentRun, paint: &Paint) -> ExitCode {
    let Some(token) = token(options.token.take(), Some(&options.server), paint) else {
        return ExitCode::FAILURE;
    };
    let server = options.server.clone();
    warn_in_the_clear(&server, paint);
    match enrol(options, token) {
        Ok(new) => {
            println!(
                "{} {} · its identity in {}",
                paint.ok("✓"),
                new.said(),
                new.work.join(runix_runner::IDENTITY).display()
            );
            if let Some(most) = most_text(&new.identity.most) {
                println!("  a job gets {most} at most");
            }
            println!(
                "  runix agent run --server {server} --work {} needs no token now",
                new.work.display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// This machine registered with a server.
pub struct Enrolled {
    pub identity: runix_runner::Identity,
    /// Its folder, where its identity is kept.
    work: PathBuf,
    name: String,
    capacity: usize,
    machine: String,
}

impl Enrolled {
    /// As what, in words.
    pub fn said(&self) -> String {
        format!(
            "{} registered with {} as {} · {} · {} at a time",
            self.name, self.identity.server, self.identity.agent, self.machine, self.capacity
        )
    }
}

/// Registers this machine with `token` (a token, or the code of an invitation), its
/// identity kept in its folder.
pub fn enrol(options: AgentRun, token: String) -> Result<Enrolled, runix_runner::Error> {
    let wrong = |why: String| runix_runner::Error::Refused(0, why);
    let work = options.work.unwrap_or_else(default_work);
    std::fs::create_dir_all(&work)
        .map_err(|e| wrong(format!("cannot use {}: {e}", work.display())))?;
    let mut profile = runix_runner_agent::detect(&work);
    profile.tags =
        runix_runner_agent::tags(&options.tags).map_err(|e| wrong(format!("--tags: {e}")))?;
    profile.most = options.most.read().map_err(wrong)?;
    let config = runix_runner::Config {
        server: options.server,
        token,
        name: options.name.unwrap_or_else(|| profile.machine.name.clone()),
        capacity: options.capacity.unwrap_or(1).max(1),
        work,
        poll: Duration::from_secs(1),
        keep: false,
        organisations: options.organisations,
        projects: options.projects,
    };
    let path = config.work.join(runix_runner::IDENTITY);
    let identity = runix_runner::register_kept(&config, &profile, &path)?;
    Ok(Enrolled {
        identity,
        machine: format!(
            "{} {}",
            profile.machine.platform, profile.machine.architecture
        ),
        work: config.work,
        name: config.name,
        capacity: config.capacity,
    })
}

pub struct SubmitOptions {
    pub file: PathBuf,
    pub server: String,
    pub token: Option<String>,
    pub repository: Option<String>,
    pub revision: Option<String>,
    pub branch: Option<String>,
    pub tag: Option<String>,
    pub event: String,
    pub parameters: Vec<(String, String)>,
    pub approve: Vec<String>,
    pub wait: bool,
    /// Simulated only (as JSON or not): nothing is submitted.
    pub simulate: Option<bool>,
}

fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// What the server sees of the `runix` command (its audit trail says `cli`).
const USER_AGENT: &str = concat!("runix/", env!("CARGO_PKG_VERSION"));

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        // RUNIX_TLS_CA, RUNIX_TLS_CERT: as the agents (wrong files: said by the requests
        // of the agents; here, the usual TLS).
        .tls_config(runix_runner::tls::config().unwrap_or_default())
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into()
}

/// An answer read whole, however long: the pipelines of years are more than the 10 MB
/// read by default. Cut on the way, it is said, and never taken for an answer.
fn whole(answer: &mut ureq::http::Response<ureq::Body>) -> Result<String, String> {
    answer
        .body_mut()
        .with_config()
        .limit(1 << 30)
        .read_to_string()
        .map_err(|e| format!("the answer of the server was cut: {e}"))
}

/// What a server is asked again and again, by who waits for the end of something.
struct Waiting<'a> {
    server: &'a str,
    auth: String,
    /// Since when it does not answer: what is waited for goes on without it.
    away: Option<std::time::Instant>,
    paint: &'a Paint,
}

impl<'a> Waiting<'a> {
    fn on(server: &'a str, auth: String, paint: &'a Paint) -> Self {
        Waiting {
            server,
            auth,
            away: None,
            paint,
        }
    }

    /// What it answers; none when it is to be asked again (it restarts, a node stands by:
    /// a second was waited), for [`AWAY`]. Then the exit code is 4: how `what` ends is not
    /// known here.
    fn ask<T: serde::de::DeserializeOwned>(
        &mut self,
        path: &str,
        what: &str,
    ) -> Result<Option<T>, ExitCode> {
        let paint = self.paint;
        let asked = http()
            .get(format!("{}{path}", self.server))
            .header("Authorization", &self.auth)
            .call();
        let why = match asked {
            Ok(mut r) => {
                let status = r.status().as_u16();
                match r.body_mut().with_config().limit(1 << 30).read_to_string() {
                    Ok(body) if status == 200 => {
                        if self.away.take().is_some() {
                            eprintln!("{} the server answers again", paint.dim("…"));
                        }
                        return serde_json::from_str(&body).map(Some).map_err(|e| {
                            eprintln!("{} an answer that is not read: {e}", paint.err("✗"));
                            ExitCode::FAILURE
                        });
                    }
                    Ok(body) if !matches!(status, 429 | 502..=504) => {
                        eprintln!("{} refused ({status}): {body}", paint.err("✗"));
                        return Err(ExitCode::FAILURE);
                    }
                    Ok(body) if body.is_empty() => format!("it answers {status}"),
                    Ok(body) => body,
                    Err(e) => e.to_string(),
                }
            }
            Err(e) => e.to_string(),
        };
        let since = *self.away.get_or_insert_with(|| {
            eprintln!(
                "{} the server does not answer ({why}): asked again, for {} minutes",
                paint.wrap("33", "!"),
                AWAY.as_secs() / 60
            );
            std::time::Instant::now()
        });
        if since.elapsed() < AWAY {
            std::thread::sleep(Duration::from_secs(1));
            return Ok(None);
        }
        eprintln!(
            "{} {why}: how {what} ends is not known here (it goes on without this command)",
            paint.err("✗")
        );
        Err(ExitCode::from(4))
    }
}

fn remote_log(server: &str, token: &str, task: Task) -> String {
    http()
        .get(format!("{server}{}", protocol::log(task)))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .ok()
        .and_then(|mut r| r.body_mut().read_to_string().ok())
        .unwrap_or_default()
}

pub fn submit(options: SubmitOptions, paint: &Paint) -> ExitCode {
    let Some(token) = token(options.token, Some(&options.server), paint) else {
        return ExitCode::FAILURE;
    };
    // Read by the server, which says what is wrong with it; the files it includes, here.
    let read = std::fs::read_to_string(&options.file)
        .map_err(|e| format!("cannot read {}: {e}", options.file.display()))
        .and_then(|text| {
            crate::included::whole(&options.file, &text)
                .map_err(|e| format!("{}: {}", options.file.display(), e.problems().join("; ")))
        });
    let workflow = match read {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    // By default: this repository, at its current commit.
    let repository = options
        .repository
        .or_else(|| git(&["rev-parse", "--show-toplevel"]));
    let revision = options.revision.or_else(|| git(&["rev-parse", "HEAD"]));
    let (Some(repository), Some(revision)) = (repository, revision) else {
        eprintln!(
            "{} not in a Git repository with a commit: pass --repository and --revision",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    };
    if Path::new(&repository).exists()
        && git(&["-C", &repository, "status", "--porcelain"]).is_some()
    {
        println!(
            "{} uncommitted changes are not part of the pipeline: it runs commit {}",
            paint.wrap("33", "!"),
            &revision[..revision.len().min(12)]
        );
    }
    let server = options.server.trim_end_matches('/').to_owned();
    let request = Submit {
        workflow,
        source: Source {
            repository,
            revision,
        },
        branch: options
            .branch
            .or_else(|| git(&["rev-parse", "--abbrev-ref", "HEAD"])),
        tag: options.tag,
        event: Some(options.event),
        approve: options.approve,
        parameters: options.parameters.into_iter().collect(),
    };
    if let Some(json) = options.simulate {
        return simulate(&server, &token, &request, json, paint);
    }
    let done = "submitted";
    send(
        &server,
        &token,
        protocol::PIPELINES,
        &request,
        done,
        options.wait,
        paint,
    )
}

/// `runix pipeline start`.
pub fn start(
    server: &str,
    token: Option<String>,
    repository: Option<String>,
    reference: Option<String>,
    parameters: std::collections::BTreeMap<String, String>,
    wait: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(token) = self::token(token, Some(server), paint) else {
        return ExitCode::FAILURE;
    };
    let origin = || git(&["remote", "get-url", "origin"]);
    let Some(repository) = repository.or_else(origin) else {
        eprintln!(
            "{} not in a Git repository with an `origin`: pass --repository",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    };
    let request = protocol::Start {
        repository,
        reference,
        parameters,
    };
    let server = server.trim_end_matches('/');
    send(
        server,
        &token,
        protocol::START,
        &request,
        "started",
        wait,
        paint,
    )
}

/// Asks a server for a pipeline, then follows it if asked to.
fn send(
    server: &str,
    token: &str,
    path: &str,
    request: &impl serde::Serialize,
    done: &str,
    wait: bool,
    paint: &Paint,
) -> ExitCode {
    // A key of its own: sent again after a network error, the request gets the pipeline
    // it made, never a second one.
    let key = runix_cache::sha256(
        format!(
            "{}:{}:{:?}",
            std::process::id(),
            serde_json::to_string(request).unwrap_or_default(),
            std::time::SystemTime::now()
        )
        .as_bytes(),
    );
    let mut tries = 0;
    // How many times it is sent, and why it is not enough: a server that is there, and says
    // it is not ready or is cut as it answers, comes back sooner or later.
    let mut again = |most: u32, why: &str| {
        tries += 1;
        if tries < most {
            println!(
                "{} {why}: sent again, with the same Idempotency-Key",
                paint.wrap("33", "!")
            );
            std::thread::sleep(Duration::from_secs(1 << (tries - 1)));
        }
        tries < most
    };
    let (response, submitted) = loop {
        let mut response = http()
            .post(format!("{server}{}", path))
            .header("Authorization", format!("Bearer {token}"))
            .header("Idempotency-Key", &key)
            .send_json(request);
        let (most, why) = match &mut response {
            Err(e) => (SUBMIT_TRIES, format!("cannot reach {server} ({e})")),
            Ok(r) if r.status() == 200 => match r.body_mut().read_json::<Submitted>() {
                Ok(submitted) => break (response, Some(submitted)),
                Err(e) => (AWAY_TRIES, format!("the answer of {server} is cut ({e})")),
            },
            Ok(r) if matches!(r.status().as_u16(), 429 | 502..=504) => (
                AWAY_TRIES,
                format!("{server} is not available ({})", r.status()),
            ),
            Ok(_) => break (response, None),
        };
        if !again(most, &why) {
            break (response, None);
        }
    };
    let submitted: Submitted = match response {
        _ if let Some(submitted) = submitted => submitted,
        Ok(r) if r.status() == 200 => {
            eprintln!(
                "{} the answer of {server} is cut each time: `runix pipeline list --server {server}` tells whether it is there",
                paint.err("✗")
            );
            return ExitCode::FAILURE;
        }
        Ok(mut r) => {
            let status = r.status();
            let text = runix_runner::refusal(&mut r);
            eprintln!("{} refused by the server ({status}):", paint.err("✗"));
            for line in text.lines() {
                eprintln!("  - {line}");
            }
            // Sent again to a server that stopped while it took it.
            if status == 409 {
                eprintln!(
                    "  `runix pipeline list --server {server}` tells whether it is there; if not, submit it again"
                );
            }
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("{} cannot reach {server}: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    println!(
        "{} pipeline #{} {done} · {}",
        paint.ok("✓"),
        submitted.pipeline,
        plural(submitted.jobs, "job")
    );
    if !wait {
        return ExitCode::SUCCESS;
    }
    follow(server, token, submitted.pipeline, paint)
}

/// How many times `runix pipeline submit` sends its request when the server cannot be
/// reached: after 1 s, then 2 s.
const SUBMIT_TRIES: u32 = 3;

/// The same, of a server that is there and not available now: 15 s in all.
const AWAY_TRIES: u32 = 5;

/// How long a server that does not answer is asked again, by who waits for a pipeline.
const AWAY: Duration = Duration::from_secs(300);

/// Prints each job as its state changes, until the pipeline ends.
fn follow(server: &str, token: &str, id: u64, paint: &Paint) -> ExitCode {
    let mut seen: Vec<Option<(JobState, Option<String>)>> = Vec::new();
    let mut waiting = Waiting::on(server, format!("Bearer {token}"), paint);
    loop {
        let view: PipelineView = match waiting.ask(&protocol::brief(id), &format!("pipeline #{id}"))
        {
            Ok(Some(view)) => view,
            Ok(None) => continue,
            Err(code) => return code,
        };
        seen.resize(view.jobs.len(), None);
        for (i, job) in view.jobs.iter().enumerate() {
            let now = Some((job.state.clone(), job.waiting.clone()));
            if seen[i] == now {
                continue;
            }
            seen[i] = now;
            let on = job
                .agent
                .as_deref()
                .map(|a| format!(" on {a}"))
                .unwrap_or_default();
            let line = match &job.state {
                JobState::Queued => match &job.waiting {
                    Some(why) => format!("{} {} waits: {why}", paint.dim("…"), job.id),
                    None => continue,
                },
                JobState::Running => format!("{} {} running{on}", paint.wrap("36", "▶"), job.id),
                JobState::Done(status) => match status {
                    Status::Passed => format!("{} {} passed{on}", paint.ok("✓"), job.id),
                    Status::Failed { step, code } => format!(
                        "{} {} failed at {}{}{on}",
                        paint.err("✗"),
                        job.id,
                        job.step(*step),
                        code.map(|c| format!(" (exit code {c})"))
                            .unwrap_or_default()
                    ),
                    Status::TimedOut { step } => {
                        format!(
                            "{} {} ran out of time at {}{on}",
                            paint.err("✗"),
                            job.id,
                            job.step(*step)
                        )
                    }
                    Status::Simulated => format!("{} {} simulated", paint.wrap("35", "◇"), job.id),
                    Status::Skipped(why) => format!("{} {} skipped: {why}", paint.dim("○"), job.id),
                    Status::Unavailable(why) => {
                        format!("{} {} unavailable: {why}", paint.err("⊘"), job.id)
                    }
                    Status::WaitingApproval => {
                        format!("{} {} waits for an approval", paint.wrap("33", "‖"), job.id)
                    }
                    Status::Reused(run) => {
                        format!("{} {} reused from #{run}", paint.ok("↺"), job.id)
                    }
                    Status::Cancelled(why) => {
                        format!("{} {} cancelled: {why}", paint.dim("⊗"), job.id)
                    }
                },
            };
            if job.allow_failure && matches!(&job.state, JobState::Done(s) if s.is_failure()) {
                println!("{line} {}", paint.dim("(allowed to fail)"));
            } else {
                println!("{line}");
            }
            if matches!(
                job.state,
                JobState::Done(Status::Failed { .. } | Status::TimedOut { .. })
            ) {
                let log = remote_log(
                    server,
                    token,
                    Task {
                        pipeline: id,
                        job: i,
                    },
                );
                for text in log
                    .lines()
                    .rev()
                    .take(20)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                {
                    println!("  {}", paint.dim(text));
                }
            }
        }
        if let Some(outcome) = view.outcome {
            let (mark, word, code) = match outcome {
                Outcome::Passed => (paint.ok("✓"), "passed", ExitCode::SUCCESS),
                Outcome::Hybrid => (paint.wrap("35", "◐"), "hybrid", ExitCode::SUCCESS),
                Outcome::Failed => (paint.err("✗"), "failed", ExitCode::FAILURE),
                Outcome::Waiting => (
                    paint.wrap("33", "‖"),
                    "waiting for an approval",
                    ExitCode::from(3),
                ),
                Outcome::Cancelled => (paint.dim("⊗"), "cancelled", ExitCode::FAILURE),
            };
            println!("{mark} pipeline #{id} {word}");
            return code;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// `runix secret set|list|delete`.
pub fn secret(command: crate::SecretCommand, paint: &Paint) -> ExitCode {
    if let crate::SecretCommand::Delete {
        name,
        repository,
        organisation,
        yes,
        ..
    } = &command
        && !crate::ask::confirm(
            &format!(
                "Remove the secret {name} of {}? The jobs that name it no longer run.",
                organisation
                    .as_ref()
                    .map(|o| format!("the organisation {o}"))
                    .or_else(|| repository.clone())
                    .unwrap_or_default()
            ),
            *yes,
        )
    {
        return crate::ask::declined(paint);
    }
    use crate::SecretCommand;
    let (server, token) = match &command {
        SecretCommand::Set { server, token, .. }
        | SecretCommand::List { server, token, .. }
        | SecretCommand::Delete { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(token) = self::token(token, Some(&server), paint) else {
        return ExitCode::FAILURE;
    };
    let server = server.trim_end_matches('/').to_owned();
    let auth = format!("Bearer {token}");
    let result = match command {
        SecretCommand::Set {
            name,
            repository,
            organisation,
            branch,
            jobs,
            pipelines,
            environment,
            expires,
            approval,
            from_vault,
            dynamic_from_vault,
            ..
        } => {
            let expires_in = match expires
                .as_deref()
                .map(runix_workflow::units::parse_duration)
                .transpose()
            {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("{} --expires: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            let until = expires
                .as_ref()
                .map(|e| format!(", for {e}"))
                .unwrap_or_default();
            let of = environment
                .as_ref()
                .map(|e| format!(" of {e}"))
                .unwrap_or_default();
            // Kept in Vault: the server reads it there.
            let from = from_vault
                .map(|reference| format!("vault:{reference}"))
                .or_else(|| dynamic_from_vault.map(|r| format!("vault-dynamic:{r}")));
            let mut value = String::new();
            if from.is_none() {
                if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut value) {
                    eprintln!("{} cannot read the value: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
                // A trailing new line typed or added by `echo` is not part of the value.
                value = value.strip_suffix('\n').unwrap_or(&value).to_owned();
                if value.is_empty() {
                    eprintln!("{} no value on the standard input", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            }
            http()
                .put(format!("{server}{}", protocol::secret(&name)))
                .header("Authorization", &auth)
                .send_json(protocol::SetSecret {
                    repository: repository.unwrap_or_default(),
                    organisation,
                    branches: branch,
                    jobs,
                    pipelines,
                    environment,
                    expires_in,
                    approval,
                    from,
                    value: runix_secrets::Value(value),
                })
                .map(|mut r| (r.status().as_u16(), runix_runner::refusal(&mut r)))
                .map(|(code, text)| match code {
                    200 => Ok(format!(
                        "{} secret {name}{of} replaced{until}",
                        paint.ok("✓")
                    )),
                    201 => Ok(format!("{} secret {name}{of} set{until}", paint.ok("✓"))),
                    _ => Err(format!("refused ({code}): {text}")),
                })
        }
        SecretCommand::List { json, .. } => http()
            .get(format!("{server}{}", protocol::SECRETS))
            .header("Authorization", &auth)
            .call()
            .map(|mut r| {
                if r.status() != 200 {
                    return Err(format!(
                        "refused ({}): {}",
                        r.status(),
                        runix_runner::refusal(&mut r)
                    ));
                }
                let text = whole(&mut r)?;
                let value: serde_json::Value =
                    serde_json::from_str(&text).map_err(|e| e.to_string())?;
                if json {
                    return Ok(serde_json::to_string_pretty(&value).expect("JSON serializes"));
                }
                let list: Vec<protocol::SecretView> =
                    serde_json::from_value(value).map_err(|e| e.to_string())?;
                if list.is_empty() {
                    return Ok("no secret".to_owned());
                }
                Ok(list
                    .iter()
                    .map(|s| {
                        let branches = if let Some(e) = &s.environment {
                            format!("deployments to {e}")
                        } else if s.branches.is_empty() {
                            "every branch".to_owned()
                        } else {
                            s.branches.join(", ")
                        };
                        let expires = s
                            .expires_at
                            .map(|at| match crate::within(at).as_str() {
                                "now" => " · expired".to_owned(),
                                left => format!(" · expires {left}"),
                            })
                            .unwrap_or_default();
                        let of = s
                            .organisation
                            .as_ref()
                            .map(|o| format!("organisation {o}"))
                            .unwrap_or_else(|| s.repository.clone());
                        let jobs = if s.jobs.is_empty() {
                            String::new()
                        } else {
                            format!(" · jobs {}", s.jobs.join(", "))
                        };
                        let pipelines = if s.pipelines.is_empty() {
                            String::new()
                        } else {
                            format!(" · pipelines {}", s.pipelines.join(", "))
                        };
                        let from = s
                            .from
                            .as_deref()
                            .map(|f| {
                                if let Some(reference) = f.strip_prefix("vault:") {
                                    format!(" · from Vault {reference}")
                                } else if let Some(reference) = f.strip_prefix("vault-dynamic:") {
                                    format!(" · issued by Vault {reference} for each job")
                                } else {
                                    format!(" · from {f}")
                                }
                            })
                            .unwrap_or_default();
                        let approval = if s.approval {
                            " · after a person's approval"
                        } else {
                            ""
                        };
                        format!(
                            "{}  {of} · {branches}{pipelines}{jobs}{approval}{from}{expires}",
                            s.name
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }),
        SecretCommand::Delete {
            name,
            repository,
            organisation,
            environment,
            ..
        } => http()
            .delete(format!(
                "{server}{}?{}{}",
                protocol::secret(&name),
                match &organisation {
                    Some(o) => format!("organisation={}", protocol::encode(o)),
                    None => format!(
                        "repository={}",
                        protocol::encode(repository.as_deref().unwrap_or_default())
                    ),
                },
                environment
                    .as_ref()
                    .map(|e| format!("&environment={}", protocol::encode(e)))
                    .unwrap_or_default()
            ))
            .header("Authorization", &auth)
            .call()
            .map(|mut r| match r.status().as_u16() {
                204 => Ok(format!("{} secret {name} removed", paint.ok("✓"))),
                code => Err(format!(
                    "refused ({code}): {}",
                    runix_runner::refusal(&mut r)
                )),
            }),
    };
    match result {
        Ok(Ok(text)) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Ok(Err(e)) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{} cannot reach {server}: {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix pipeline replay`.
pub fn replay(
    id: u64,
    server: &str,
    token: Option<String>,
    wait: bool,
    asked: &protocol::Replaying,
    paint: &Paint,
) -> ExitCode {
    let Some(token) = self::token(token, Some(server), paint) else {
        return ExitCode::FAILURE;
    };
    let server = server.trim_end_matches('/');
    let auth = format!("Bearer {token}");
    let request = http()
        .post(format!("{server}{}", protocol::replay(id)))
        .header("Authorization", &auth);
    // Nothing asked: as before, for an older server.
    let started = if *asked == protocol::Replaying::default() {
        request.send_empty()
    } else {
        request.send_json(asked)
    };
    let submitted: Submitted = match started {
        Ok(mut r) if r.status() == 201 => match r.body_mut().read_json() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        },
        Ok(mut r) => {
            eprintln!(
                "{} refused ({}): {}",
                paint.err("✗"),
                r.status(),
                runix_runner::refusal(&mut r)
            );
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("{} cannot reach {server}: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    println!(
        "{} pipeline #{} replays #{id} · {}",
        paint.ok("✓"),
        submitted.pipeline,
        plural(submitted.jobs, "job")
    );
    if !wait {
        return ExitCode::SUCCESS;
    }
    let mut waiting = Waiting::on(server, auth.clone(), paint);
    let comparison: protocol::Comparison = loop {
        match waiting.ask::<protocol::Comparison>(
            &protocol::compare(submitted.pipeline),
            &format!("pipeline #{}", submitted.pipeline),
        ) {
            Ok(Some(c)) if c.done() => break c,
            Ok(Some(_)) => std::thread::sleep(Duration::from_millis(500)),
            Ok(None) => {}
            Err(code) => return code,
        }
    };
    for job in &comparison.jobs {
        let mark = match job.verdict {
            protocol::Verdict::Identical => paint.ok("="),
            protocol::Verdict::Different => paint.err("≠"),
            protocol::Verdict::NothingToCompare | protocol::Verdict::NotComparable => {
                paint.wrap("33", "?")
            }
            protocol::Verdict::Pending => paint.dim("…"),
        };
        let beside = [
            match job.verdict {
                protocol::Verdict::NothingToCompare => Some("no file to compare".to_owned()),
                protocol::Verdict::NotComparable => Some("not comparable".to_owned()),
                _ => None,
            },
            job.on(),
        ];
        let beside: String = beside
            .into_iter()
            .flatten()
            .map(|said| format!(" · {said}"))
            .collect();
        println!("{mark} {}{}", job.id, paint.dim(&beside));
        for difference in &job.differences {
            println!("    {}", paint.dim(difference));
        }
        for cause in &job.causes {
            println!("    {} {cause}", paint.wrap("33", "why:"));
        }
    }
    let replay = comparison.pipeline;
    match comparison.reproducible {
        Some(true) => {
            println!("{} #{replay} reproduces #{id}", paint.ok("✓"));
            ExitCode::SUCCESS
        }
        Some(false) => {
            println!("{} #{replay} does not reproduce #{id}", paint.err("✗"));
            ExitCode::FAILURE
        }
        None => {
            println!(
                "{} #{replay} says nothing of what #{id} built: no file of the two could be compared",
                paint.wrap("33", "?")
            );
            ExitCode::from(5)
        }
    }
}

/// `runix simulator run`.
pub fn simulator(command: crate::SimulatorCommand, paint: &Paint) -> ExitCode {
    let crate::SimulatorCommand::Run {
        server,
        profile,
        token,
        capacity,
        step_ms,
        failure_rate,
        seed,
    } = command;
    let Some(token) = self::token(token, Some(&server), paint) else {
        return ExitCode::FAILURE;
    };
    let machine = match runix_simulator::built_in(&profile) {
        Some(p) => Ok(p),
        None => std::fs::read_to_string(&profile)
            .map_err(|e| {
                format!(
                    "{profile}: {e} (built-in profiles: {})",
                    runix_simulator::BUILT_IN.join(", ")
                )
            })
            .and_then(|text| runix_simulator::parse_profile(&text)),
    };
    let machine = match machine {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if !(0.0..=1.0).contains(&failure_rate) {
        eprintln!("{} the failure rate is between 0 and 1", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    let config = runix_runner::Config {
        projects: Vec::new(),
        server,
        token,
        name: machine.machine.name.clone(),
        capacity: capacity.max(1),
        work: std::env::temp_dir().join("runix-simulator"),
        poll: Duration::from_secs(1),
        keep: false,
        organisations: Vec::new(),
    };
    println!(
        "{} simulated machine {} · {} {} · pools [{}] · only jobs marked simulated",
        paint.wrap("35", "◇"),
        config.name,
        machine.machine.platform,
        machine.machine.architecture,
        machine.pools.join(", ")
    );
    let settings = runix_simulator::Settings {
        step: Duration::from_millis(step_ms),
        failure_rate,
        seed,
        machine: Some(machine.clone()),
    };
    let stop = AtomicBool::new(false);
    let say = |text: &str| {
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), "{} {text}", paint.dim("│"));
    };
    match runix_runner::serve_with(
        &config,
        &machine,
        &stop,
        &say,
        runix_simulator::player(settings),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix tests --server`: what the server remembers of the tests; on an error, it
/// is said, and the exit code is returned.
pub fn tests(
    server: &str,
    token: Option<String>,
    runs: usize,
    branch: Option<String>,
    runner: Option<String>,
    platform: Option<String>,
    paint: &Paint,
) -> Result<runix_tests::Report, ExitCode> {
    let Some(token) = self::token(token, Some(server), paint) else {
        return Err(ExitCode::FAILURE);
    };
    let mut query = vec![format!("runs={runs}")];
    for (key, value) in [
        ("branch", branch),
        ("runner", runner),
        ("platform", platform),
    ] {
        if let Some(value) = value {
            query.push(format!("{key}={}", protocol::encode(&value)));
        }
    }
    let url = format!(
        "{}{}?{}",
        server.trim_end_matches('/'),
        protocol::TESTS,
        query.join("&")
    );
    let report = http()
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .map_err(|e| e.to_string())
        .and_then(|mut r| {
            if r.status() == 200 {
                r.body_mut()
                    .read_json::<runix_tests::Report>()
                    .map_err(|e| e.to_string())
            } else {
                Err(format!(
                    "refused ({}): {}",
                    r.status(),
                    runix_runner::refusal(&mut r)
                ))
            }
        });
    report.map_err(|e| {
        eprintln!("{} {e}", paint.err("✗"));
        ExitCode::FAILURE
    })
}

/// `runix pipeline cancel|pause|resume|approve ID --server …`.
pub fn control(
    pipeline: u64,
    action: &str,
    job: Option<String>,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<protocol::PipelineView, String> {
        let path = match &job {
            None => format!("{}/{action}", protocol::pipeline(pipeline)),
            Some(name) => {
                let view: protocol::PipelineView = parse(calls.get(&protocol::brief(pipeline))?)?;
                let index = view
                    .jobs
                    .iter()
                    .position(|j| j.id == *name)
                    .ok_or_else(|| format!("pipeline #{pipeline} has no job {name}"))?;
                format!("{}/jobs/{index}/cancel", protocol::pipeline(pipeline))
            }
        };
        parse(calls.post(&path, &serde_json::json!({}))?)
    })();
    match result {
        Ok(view) => {
            let word = match action {
                "cancel" => "cancelled",
                "pause" => "paused",
                "approve" => "approved: its jobs run",
                _ => "resumed",
            };
            match &job {
                Some(name) => println!("{} pipeline #{pipeline}: {name} {word}", paint.ok("✓")),
                None => println!("{} pipeline #{pipeline} {word}", paint.ok("✓")),
            }
            for j in &view.jobs {
                if let JobState::Done(Status::Cancelled(why)) = &j.state {
                    println!("  {} {} cancelled: {why}", paint.dim("⊗"), j.id);
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix job explain PIPELINE JOB --server …`: why a job failed, from the assistant of
/// the server.
pub fn explain(
    pipeline: u64,
    job: &str,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<protocol::Explanation, String> {
        let view: protocol::PipelineView = parse(calls.get(&protocol::brief(pipeline))?)?;
        let index = view
            .jobs
            .iter()
            .position(|j| j.id == job)
            .ok_or_else(|| format!("pipeline #{pipeline} has no job {job}"))?;
        parse(calls.post_to_a_model(
            &format!("{}/jobs/{index}/explain", protocol::pipeline(pipeline)),
            &serde_json::json!({}),
        )?)
    })();
    match result {
        Ok(answer) => {
            println!(
                "{} {job} of pipeline #{pipeline}, as {} explains it from {} of its log:\n",
                paint.ok("✓"),
                answer.model,
                plural(answer.lines, "line")
            );
            println!("{}", answer.explanation);
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix pipeline summary`, `runix release summary`: what the assistant of the server says
/// of `what`.
pub fn summary(
    what: &str,
    path: &str,
    sent: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = calls
        .post_to_a_model(path, &serde_json::json!({}))
        .and_then(parse::<protocol::Summary>);
    match result {
        Ok(answer) => {
            println!(
                "{} {what}, as {} sums it up:\n",
                paint.ok("✓"),
                answer.model
            );
            println!("{}", answer.summary);
            if sent {
                println!("\n{}\n\n{}", paint.dim("It was sent:"), answer.sent.trim());
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix pipeline write WISH`: a workflow the assistant of the server writes, on the
/// standard output alone, to be kept in a file.
pub fn write_workflow(
    wish: String,
    from: Option<&Path>,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<protocol::Written, String> {
        let current = from
            .map(|file| {
                std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))
            })
            .transpose()?;
        let written: protocol::Written =
            parse(calls.post_to_a_model(protocol::WRITE, &protocol::Wish { wish, current })?)?;
        // The server says it reads it; this command too.
        runix_workflow::parse(&written.workflow).map_err(|e| e.problems().join("\n"))?;
        Ok(written)
    })();
    match result {
        Ok(written) => {
            print!("{}", written.workflow);
            eprintln!(
                "{} written by {}, a model: RUNIX reads it, but read it before you use it (`runix pipeline inspect` shows what it does)",
                paint.ok("✓"),
                written.model
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix job diagnose PIPELINE JOB --server …`: why a job did not pass.
pub fn diagnose(
    pipeline: u64,
    job: &str,
    json: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<protocol::Diagnosis, String> {
        let view: protocol::PipelineView = parse(calls.get(&protocol::brief(pipeline))?)?;
        let index = view
            .jobs
            .iter()
            .position(|j| j.id == job)
            .ok_or_else(|| format!("pipeline #{pipeline} has no job {job}"))?;
        parse(calls.get(&protocol::job_diagnosis(pipeline, index))?)
    })();
    let d = match result {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&d).expect("a diagnosis serializes")
        );
        return ExitCode::SUCCESS;
    }
    println!(
        "{} {job} of pipeline #{pipeline} {}",
        paint.err("✗"),
        d.summary
    );
    if let Some(command) = &d.command {
        println!("  step: {command}");
    }
    for hint in &d.hints {
        println!("  {hint}");
    }
    if !d.lines.is_empty() {
        println!();
        let width = d
            .lines
            .iter()
            .map(|l| l.number)
            .max()
            .unwrap_or(0)
            .to_string()
            .len();
        for line in &d.lines {
            println!(
                "  {} {}",
                paint.dim(&format!("{:>width$} │", line.number)),
                line.text
            );
        }
    }
    ExitCode::SUCCESS
}

/// `runix job follow PIPELINE JOB --server …`: the log of a job as it is written, then
/// how the job ended.
#[allow(clippy::too_many_arguments)]
pub fn follow_log(
    pipeline: u64,
    job: &str,
    timestamps: bool,
    level: Option<&str>,
    json: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    use std::io::{Read, Write};
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let index = match calls
        .get(&protocol::brief(pipeline))
        .and_then(parse::<protocol::PipelineView>)
        .and_then(|view| {
            view.jobs
                .iter()
                .position(|j| j.id == job)
                .ok_or_else(|| format!("pipeline #{pipeline} has no job {job}"))
        }) {
        Ok(index) => index,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    // No overall time limit: a job runs as long as it runs.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(runix_runner::tls::config().unwrap_or_default())
        .timeout_connect(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = agent
        .get(format!(
            "{server}{}",
            protocol::log(protocol::Task {
                pipeline,
                job: index
            })
        ))
        .header("Authorization", &calls.auth)
        .query("follow", "true");
    if timestamps {
        request = request.query("timestamps", "true");
    }
    if let Some(level) = level {
        request = request.query("level", level);
    }
    if json {
        request = request.query("format", "jsonl");
    }
    let mut response = match request.call() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{} cannot reach {server}: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let code = response.status().as_u16();
    if !(200..300).contains(&code) {
        let text = runix_runner::refusal(&mut response);
        eprintln!("{} refused ({code}): {text}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    let mut body = response.body_mut().as_reader();
    let mut out = std::io::stdout().lock();
    let mut chunk = [0u8; 8192];
    loop {
        match body.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out
                    .write_all(&chunk[..n])
                    .and_then(|()| out.flush())
                    .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            Err(e) => {
                eprintln!("{} the log was cut: {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        }
    }
    drop(out);
    let state = match calls
        .get(&protocol::brief(pipeline))
        .and_then(parse::<protocol::PipelineView>)
    {
        Ok(view) => view.jobs.get(index).map(|j| j.state.clone()),
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    match state {
        Some(protocol::JobState::Done(Status::Passed)) => {
            eprintln!("{} {job} passed", paint.ok("✓"));
            ExitCode::SUCCESS
        }
        Some(state) => {
            eprintln!("{} {job} {}", paint.err("✗"), state_word(&state));
            ExitCode::FAILURE
        }
        None => ExitCode::FAILURE,
    }
}

/// `runix job history PIPELINE JOB --server …`: the runs of a job, newest first.
pub fn history(
    pipeline: u64,
    job: &str,
    json: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<Vec<protocol::JobRun>, String> {
        let view: protocol::PipelineView = parse(calls.get(&protocol::brief(pipeline))?)?;
        let index = view
            .jobs
            .iter()
            .position(|j| j.id == job)
            .ok_or_else(|| format!("pipeline #{pipeline} has no job {job}"))?;
        parse(calls.get(&protocol::job_history(pipeline, index))?)
    })();
    let runs = match result {
        Ok(runs) => runs,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&runs).expect("runs serialize")
        );
        return ExitCode::SUCCESS;
    }
    println!("{job}: {}", plural(runs.len(), "run"));
    for run in &runs {
        let mut line = format!("  #{:<6} {:<10}", run.pipeline, state_word(&run.state));
        if let (Some(started), Some(ended)) = (run.started_at, run.ended_at) {
            line.push_str(&format!(
                " {:>8}",
                format!("{:.1}s", ended.saturating_sub(started) as f64 / 1000.0)
            ));
        }
        if run.attempts > 1 {
            line.push_str(&format!(" · {} attempts", run.attempts));
        }
        if let Some(branch) = &run.branch {
            line.push_str(&format!(" · {branch}"));
        }
        if let Some(agent) = &run.agent {
            line.push_str(&format!(" · on {agent}"));
        }
        if run.pipeline == pipeline {
            line.push_str(" ← this one");
        }
        println!("{}", line.trim_end());
    }
    ExitCode::SUCCESS
}

/// `runix events`: what changes on a server, read from its WebSocket as it happens.
pub fn events(
    server: &str,
    token: Option<String>,
    pipeline: Option<u64>,
    logs: bool,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let server = server.trim_end_matches('/');
    let Some(token) = self::token(token, Some(server), paint) else {
        return ExitCode::FAILURE;
    };
    let mut query = vec![];
    if let Some(id) = pipeline {
        query.push(format!("pipeline={id}"));
    }
    if logs {
        query.push("logs=true".into());
    }
    let path = if query.is_empty() {
        protocol::EVENTS.to_owned()
    } else {
        format!("{}?{}", protocol::EVENTS, query.join("&"))
    };
    let mut socket = match crate::socket::open(server, &path, &token) {
        Ok(socket) => socket,
        Err(crate::socket::Closed::Refused(code, body)) => {
            let said = runix_runner::told(code, body);
            // A proxy that hands over the request, but not that it is to become a WebSocket.
            let proxy = if said.contains("header did not include") {
                ": a proxy before the server does not let WebSockets through (it has to pass the headers `Upgrade` and `Connection`)"
            } else {
                ""
            };
            eprintln!("{} refused ({code}): {said}{proxy}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
        Err(crate::socket::Closed::Unreachable(e)) => {
            eprintln!("{} cannot reach {server}: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let width = 12;
    loop {
        let text = match socket.read() {
            Ok(tungstenite::Message::Text(text)) => text,
            Ok(tungstenite::Message::Close(why)) => {
                let why = why
                    .filter(|w| !w.reason.is_empty())
                    .map(|w| format!(": {}", w.reason))
                    .unwrap_or_default();
                eprintln!("{} the server closed the connection{why}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
            Err(tungstenite::Error::ConnectionClosed) => {
                eprintln!("{} the server closed the connection", paint.err("✗"));
                return ExitCode::FAILURE;
            }
            Ok(_) => continue,
            // The machine was suspended meanwhile: nothing is lost.
            Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted => {
                continue;
            }
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        };
        let event: protocol::Event = match serde_json::from_str(&text) {
            Ok(event) => event,
            // An event this version does not know: said as it is with --json only.
            Err(_) => {
                if json {
                    println!("{text}");
                }
                continue;
            }
        };
        if json {
            println!("{text}");
        } else {
            match &event {
                protocol::Event::Pipeline {
                    pipeline,
                    name,
                    repository,
                    branch,
                    outcome,
                    paused,
                    done,
                    jobs,
                } => {
                    let state = match outcome {
                        None if *paused => paint.wrap("33", &format!("paused {done}/{jobs}")),
                        None => format!("running {done}/{jobs}"),
                        Some(Outcome::Passed) => paint.ok("passed"),
                        Some(Outcome::Hybrid) => paint.wrap("35", "hybrid"),
                        Some(Outcome::Failed) => paint.err("failed"),
                        Some(Outcome::Waiting) => paint.wrap("33", "waiting for an approval"),
                        Some(Outcome::Cancelled) => paint.dim("cancelled"),
                    };
                    println!(
                        "#{pipeline} {name} · {} · {} · {state}",
                        runix_auth::project_of(repository),
                        branch.as_deref().unwrap_or("-")
                    );
                }
                protocol::Event::Job {
                    pipeline,
                    job,
                    state,
                    agent,
                    waiting,
                    ..
                } => {
                    let word = state_word(state);
                    let word = match state {
                        protocol::JobState::Done(s) if s.is_failure() => paint.err(word),
                        protocol::JobState::Done(Status::Passed) => paint.ok(word),
                        _ => word.to_owned(),
                    };
                    let mut line = format!("#{pipeline} {job} {word}");
                    if let (protocol::JobState::Running, Some(agent)) = (state, agent) {
                        line.push_str(&format!(" on {agent}"));
                    }
                    if let (protocol::JobState::Queued, Some(why)) = (state, waiting) {
                        line.push_str(&format!(": {why}"));
                    }
                    println!("{line}");
                }
                protocol::Event::Line {
                    pipeline,
                    job,
                    text,
                    ..
                } => {
                    let job = paint.dim(&format!("#{pipeline} {job:<width$} │"));
                    for line in text.trim_end_matches('\n').split('\n') {
                        println!("{job} {line}");
                    }
                }
                protocol::Event::Runner {
                    name,
                    online,
                    paused,
                    running,
                    capacity,
                    machine,
                    ..
                } => {
                    let mut line = format!(
                        "runner {name} · {}{} · {running}/{capacity} running",
                        if *online { "online" } else { "offline" },
                        if *paused { ", paused" } else { "" }
                    );
                    if let Some(m) = machine {
                        let gib = |b: u64| b as f64 / (1u64 << 30) as f64;
                        line.push_str(&format!(
                            " · memory {:.1}/{:.1} GiB free · disk {:.1}/{:.1} GiB free",
                            gib(m.memory_available),
                            gib(m.memory_total),
                            gib(m.disk_available),
                            gib(m.disk_total)
                        ));
                        if let Some([one, ..]) = m.load {
                            line.push_str(&format!(" · load {one:.2}"));
                        }
                    }
                    println!("{line}");
                }
                protocol::Event::Notification { notice } => {
                    let word = match notice.event.as_str() {
                        "failed" | "security" | "runner" | "quota" => paint.err(&notice.event),
                        "passed" => paint.ok(&notice.event),
                        _ => paint.wrap("33", &notice.event),
                    };
                    println!("{word} · {}", notice.title);
                }
            }
        }
        if let protocol::Event::Pipeline {
            pipeline: id,
            outcome: Some(outcome),
            ..
        } = event
            && pipeline == Some(id)
        {
            let _ = socket.close(None);
            return match outcome {
                Outcome::Passed | Outcome::Hybrid => ExitCode::SUCCESS,
                Outcome::Waiting => ExitCode::from(3),
                Outcome::Failed | Outcome::Cancelled => ExitCode::FAILURE,
            };
        }
    }
}

/// What `runix pipeline list --server` asks the server for.
pub struct Filters {
    pub project: Option<String>,
    pub branch: Option<String>,
    pub name: Option<String>,
    pub state: Option<String>,
    /// The name of an artifact (`runix artifacts list`).
    pub artifact: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
}

/// A value in a query: what is not a letter, a digit or `-._~` percent-encoded.
fn query_value(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// `runix pipeline list --server …`: the pipelines of a server, narrowed by project,
/// branch, name and state, a page at a time; how many there are, and which page.
pub fn pipelines(
    server: &str,
    token: Option<String>,
    filters: Filters,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(Listed { text, total, page }) =
        listed(server, token, (protocol::PIPELINES, !json), &filters, paint)
    else {
        return ExitCode::FAILURE;
    };
    if json {
        return done(print_json(text), paint);
    }
    let list: Vec<PipelineView> = match serde_json::from_str(&text) {
        Ok(list) => list,
        Err(e) => {
            eprintln!(
                "{} the server answered no list of pipelines: {e}",
                paint.err("✗")
            );
            return ExitCode::FAILURE;
        }
    };
    for p in &list {
        let state = match p.outcome {
            None if p.held => paint.wrap("33", "waits for an approval (a fork)"),
            None if p.paused => paint.wrap("33", "paused"),
            None => p.left_ms.map_or("running".to_owned(), |ms| {
                format!(
                    "running, about {} left",
                    runix_runner::efficiency::human(ms)
                )
            }),
            Some(Outcome::Passed) => paint.ok("passed"),
            Some(Outcome::Hybrid) => paint.wrap("35", "hybrid"),
            Some(Outcome::Failed) => paint.err("failed"),
            Some(Outcome::Waiting) => paint.wrap("33", "waiting for an approval"),
            Some(Outcome::Cancelled) => paint.dim("cancelled"),
        };
        let jobs = match p.jobs.len() {
            1 => "1 job".to_owned(),
            n => format!("{n} jobs"),
        };
        println!(
            "#{} {} · {} · {} · {state} · {jobs}",
            p.id,
            p.name,
            runix_auth::project_of(&p.source.repository),
            p.runs_for().unwrap_or_else(|| "-".into())
        );
    }
    counted(
        total.unwrap_or(list.len()),
        page,
        ("pipeline", "pipelines"),
        paint,
    );
    ExitCode::SUCCESS
}

/// `runix artifacts list`: the artifacts the jobs kept, the newest pipeline first,
/// narrowed by project, branch, pipeline and artifact name, a page at a time.
pub fn artifacts(
    server: &str,
    token: Option<String>,
    filters: Filters,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(Listed { text, total, page }) =
        listed(server, token, (protocol::ARTIFACTS, false), &filters, paint)
    else {
        return ExitCode::FAILURE;
    };
    if json {
        return done(print_json(text), paint);
    }
    let list: Vec<protocol::ArtifactEntry> = match serde_json::from_str(&text) {
        Ok(list) => list,
        Err(e) => {
            eprintln!(
                "{} the server answered no list of artifacts: {e}",
                paint.err("✗")
            );
            return ExitCode::FAILURE;
        }
    };
    for e in &list {
        let files = match e.artifact.files.len() {
            1 => "1 file".to_owned(),
            n => format!("{n} files"),
        };
        let mut line = format!(
            "#{} {} · job {} · {} · {files} · {} · {} · {} · {}",
            e.pipeline,
            e.pipeline_name,
            e.job_id,
            paint.wrap("1", &e.artifact.name),
            crate::size(e.artifact.size()),
            runix_auth::project_of(&e.repository),
            e.branch.as_deref().unwrap_or("-"),
            &e.commit[..e.commit.len().min(12)],
        );
        if e.artifact.signature.is_some() {
            line.push_str(" · signed");
        }
        if !e.artifact.leaks.is_empty() {
            line.push_str(&format!(" · {}", paint.err("credentials found")));
        }
        println!("{line}");
    }
    counted(
        total.unwrap_or(list.len()),
        page,
        ("artifact", "artifacts"),
        paint,
    );
    ExitCode::SUCCESS
}

/// How many a list holds, and which page of it this is.
fn counted(total: usize, page: Option<(usize, usize)>, (one, many): (&str, &str), paint: &Paint) {
    let count = match total {
        0 => format!("no {one}"),
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    match page {
        Some((page, per_page)) => {
            let last = total.div_ceil(per_page).max(1);
            println!("{}", paint.dim(&format!("page {page} of {last} · {count}")));
        }
        None => println!("{}", paint.dim(&count)),
    }
}

/// A list as the server answered it.
struct Listed {
    text: String,
    /// How many the filters keep (`X-Total-Count`).
    total: Option<usize>,
    /// The page asked for and its size, if one was.
    page: Option<(usize, usize)>,
}

/// A list asked of the server with the filters.
fn listed(
    server: &str,
    token: Option<String>,
    // And whether it is asked without what the reports of the jobs hold.
    (path, brief): (&str, bool),
    filters: &Filters,
    paint: &Paint,
) -> Option<Listed> {
    let server = server.trim_end_matches('/');
    let token = self::token(token, Some(server), paint)?;
    let mut query = Vec::new();
    for (key, value) in [
        ("project", &filters.project),
        ("branch", &filters.branch),
        ("name", &filters.name),
        ("state", &filters.state),
        ("artifact", &filters.artifact),
    ] {
        if let Some(v) = value {
            query.push(format!("{key}={}", query_value(v)));
        }
    }
    if brief {
        query.push("brief=true".to_owned());
    }
    let paged = filters.page.is_some() || filters.per_page.is_some();
    let per_page = filters.per_page.unwrap_or(30) as usize;
    let page = filters.page.unwrap_or(1) as usize;
    if paged {
        query.push(format!("page={page}"));
        query.push(format!("per_page={per_page}"));
    }
    let url = if query.is_empty() {
        format!("{server}{path}")
    } else {
        format!("{server}{path}?{}", query.join("&"))
    };
    let answer = http()
        .get(&url)
        .header("Authorization", format!("Bearer {token}"))
        .call();
    let mut response = match answer {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{} cannot reach {server}: {e}", paint.err("✗"));
            return None;
        }
    };
    let code = response.status().as_u16();
    let total: Option<usize> = response
        .headers()
        .get("x-total-count")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    let text = match whole(&mut response) {
        Ok(text) => text,
        Err(why) => {
            eprintln!("{} {why}", paint.err("✗"));
            return None;
        }
    };
    if !(200..300).contains(&code) {
        eprintln!("{} refused ({code}): {text}", paint.err("✗"));
        return None;
    }
    Some(Listed {
        text,
        total,
        page: paged.then_some((page, per_page)),
    })
}

/// A time in milliseconds, as a person reads it: `850ms`, `12.3s`, `4m 05s`, `2h 03m`.
fn spent(ms: u64) -> String {
    let s = ms / 1000;
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..60_000 => format!("{:.1}s", ms as f64 / 1000.0),
        60_000..3_600_000 => format!("{}m {:02}s", s / 60, s % 60),
        _ => format!("{}h {:02}m", s / 3600, s / 60 % 60),
    }
}

/// A job state in a word.
fn state_word(state: &protocol::JobState) -> &'static str {
    use protocol::JobState;
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Done(Status::Passed) => "passed",
        JobState::Done(Status::Failed { .. }) => "failed",
        JobState::Done(Status::TimedOut { .. }) => "timed out",
        JobState::Done(Status::Simulated) => "simulated",
        JobState::Done(Status::Skipped(_)) => "skipped",
        JobState::Done(Status::Unavailable(_)) => "no machine",
        JobState::Done(Status::WaitingApproval) => "waiting",
        JobState::Done(Status::Reused(_)) => "reused",
        JobState::Done(Status::Cancelled(_)) => "cancelled",
    }
}

/// `runix job approve PIPELINE JOB --server …`: a manual job approved; it runs, then
/// the jobs that waited for it.
pub fn approve(
    pipeline: u64,
    job: &str,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    queue_again(pipeline, job, server, token, paint, ("approve", "approved"))
}

/// A character a run, the higher the greater, from the lowest of them to the highest.
fn drawn(values: &[f64]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let low = values.iter().copied().fold(f64::MAX, f64::min);
    let high = values.iter().copied().fold(f64::MIN, f64::max);
    // A change of nothing does not look like one.
    let room = (high - low).max(high.abs() * 0.1);
    (values.iter())
        .map(|v| match (v - low) / room {
            share if share.is_finite() => BARS[((share * 7.0).round() as usize).min(7)],
            _ => BARS[0],
        })
        .collect()
}

/// `runix measures`.
pub fn trends(
    server: &str,
    token: Option<String>,
    asked: &[(&str, Option<&str>)],
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_tests::measures::{NOTABLE, Trend};
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let query: Vec<String> = (asked.iter())
        .filter_map(|(name, value)| Some(format!("{name}={}", protocol::encode((*value)?))))
        .collect();
    let answer = calls.get(&format!("{}?{}", protocol::MEASURES, query.join("&")));
    if json {
        return done(answer.and_then(print_json), paint);
    }
    let result = answer.and_then(parse::<Vec<Trend>>).map(|all| {
        if all.is_empty() {
            println!(
                "nothing measured (a `measures: REPORT` step reads the report of a benchmark or of a load test)"
            );
        }
        for t in &all {
            let told = match t.drift() {
                d if d >= NOTABLE => paint.wrap("31", &t.told()),
                d if d <= -NOTABLE => paint.wrap("32", &t.told()),
                _ => t.told(),
            };
            println!("{}  {told}", paint.wrap("1", &t.name));
            let last = &t.points[t.points.len().saturating_sub(40)..];
            let values: Vec<f64> = last.iter().map(|p| p.value).collect();
            println!(
                "    {} {}",
                drawn(&values),
                paint.dim(&format!(
                    "{} run{} · {} · {} · {} · {}",
                    t.points.len(),
                    if t.points.len() == 1 { "" } else { "s" },
                    t.project,
                    t.workflow,
                    t.branch,
                    t.job
                ))
            );
        }
    });
    done(result, paint)
}

/// `runix pipeline measures PIPELINE`.
pub fn measures(
    pipeline: u64,
    json: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let view: protocol::PipelineView =
        match calls.get(&protocol::pipeline(pipeline)).and_then(parse) {
            Ok(view) => view,
            Err(e) => return done(Err(e), paint),
        };
    let jobs: Vec<(String, runix_tests::measures::Measures)> = (view.jobs.into_iter())
        .filter_map(|job| Some((job.id, job.measures?)))
        .collect();
    if json {
        let all: Vec<_> = (jobs.iter())
            .map(|(job, measures)| serde_json::json!({ "job": job, "measures": measures }))
            .collect();
        return done(print_json(serde_json::json!(all).to_string()), paint);
    }
    if jobs.is_empty() {
        println!(
            "pipeline #{pipeline}: nothing was measured (a `measures: REPORT` step reads the report of a benchmark or of a load test)"
        );
        return ExitCode::SUCCESS;
    }
    for (job, measures) in &jobs {
        let tools: Vec<&str> = measures.tools.iter().map(String::as_str).collect();
        println!("{job} · {} · {}", tools.join(", "), measures.summary());
        let new = (measures.list.iter())
            .filter(|m| m.before.is_none())
            .map(|m| (m, 0.0));
        for (measure, worse) in measures.worst().into_iter().chain(new) {
            let told = measure.compared();
            let told = if worse >= runix_tests::measures::NOTABLE {
                paint.wrap("31", &told)
            } else if worse <= -runix_tests::measures::NOTABLE {
                paint.wrap("32", &told)
            } else {
                told
            };
            println!("  {}  {told}", measure.name);
        }
        if measures.left_out > 0 {
            println!("  and {} more, not kept", measures.left_out);
        }
    }
    ExitCode::SUCCESS
}

/// `runix pipeline mutants PIPELINE`.
pub fn mutants(
    pipeline: u64,
    json: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let view: protocol::PipelineView =
        match calls.get(&protocol::pipeline(pipeline)).and_then(parse) {
            Ok(view) => view,
            Err(e) => return done(Err(e), paint),
        };
    let jobs: Vec<(String, runix_tests::mutants::Mutants)> = (view.jobs.into_iter())
        .filter_map(|job| Some((job.id, job.mutants?)))
        .collect();
    if json {
        let all: Vec<_> = (jobs.iter())
            .map(|(job, mutants)| serde_json::json!({ "job": job, "mutants": mutants }))
            .collect();
        return done(print_json(serde_json::json!(all).to_string()), paint);
    }
    if jobs.is_empty() {
        println!(
            "pipeline #{pipeline}: its tests were not tried with mutants (a `mutants: REPORT` step reads the report of a tool)"
        );
        return ExitCode::SUCCESS;
    }
    for (job, mutants) in &jobs {
        let tools: Vec<&str> = mutants.tools.iter().map(String::as_str).collect();
        println!("{job} · {} · {}", tools.join(", "), mutants.summary());
        for survivor in &mutants.list {
            println!(
                "  {}  {}{}",
                paint.wrap("33", &survivor.place()),
                survivor.change,
                if survivor.unseen {
                    paint.dim(" (no test runs it)")
                } else {
                    String::new()
                }
            );
        }
        let left = mutants.survived - mutants.list.len() as u64;
        if left > 0 {
            println!("  and {left} more, not kept");
        }
    }
    ExitCode::SUCCESS
}

/// `runix pipeline coverage PIPELINE`.
pub fn coverage(
    pipeline: u64,
    json: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    const SHOWN: usize = 50;
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let body = match calls.get(&protocol::coverage(pipeline)) {
        Ok(body) => body,
        Err(e) => return done(Err(e), paint),
    };
    if json {
        return done(print_json(body), paint);
    }
    let told: runix_tests::coverage::Told = match parse(body) {
        Ok(told) => told,
        Err(e) => return done(Err(e), paint),
    };
    if told.files.is_empty() {
        println!(
            "pipeline #{pipeline}: no coverage (a `coverage: REPORT` step reads the report of a tool)"
        );
        return ExitCode::SUCCESS;
    }
    println!(
        "{:.1}% of the lines ({} of {}), the jobs of pipeline #{pipeline} together",
        told.percent, told.covered, told.lines
    );
    let missed: Vec<_> = (told.files.iter())
        .filter(|file| file.covered < file.lines)
        .collect();
    for file in missed.iter().take(SHOWN) {
        println!("  {}  {}", paint.wrap("33", &file.path), file.says());
    }
    if missed.len() > SHOWN {
        println!(
            "  and {} more files (--json has them all)",
            missed.len() - SHOWN
        );
    }
    ExitCode::SUCCESS
}

/// `runix pipeline findings PIPELINE`.
pub fn findings(
    pipeline: u64,
    severity: Option<&str>,
    json: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    use runix_tests::sarif::Severity;
    let least = match severity.map(Severity::parse) {
        None => Severity::Low,
        Some(Some(level)) => level,
        Some(None) => {
            eprintln!(
                "{} --severity: critical, high, medium or low",
                paint.err("✗")
            );
            return ExitCode::FAILURE;
        }
    };
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let view: protocol::PipelineView =
        match calls.get(&protocol::pipeline(pipeline)).and_then(parse) {
            Ok(view) => view,
            Err(e) => return done(Err(e), paint),
        };
    let mut jobs: Vec<(String, runix_tests::sarif::Findings)> = Vec::new();
    for job in view.jobs {
        if let Some(mut found) = job.findings {
            found.list.retain(|f| f.severity >= least);
            jobs.push((job.id, found));
        }
    }
    if json {
        let all: Vec<_> = (jobs.iter())
            .map(|(job, found)| serde_json::json!({ "job": job, "findings": found }))
            .collect();
        return done(print_json(serde_json::json!(all).to_string()), paint);
    }
    if jobs.is_empty() {
        println!(
            "pipeline #{pipeline}: no analysis of its code (a `sarif: REPORT` step reads the report of a tool)"
        );
        return ExitCode::SUCCESS;
    }
    for (job, found) in &jobs {
        let tools: Vec<&str> = found.tools.iter().map(String::as_str).collect();
        println!("{job} · {} · {}", tools.join(", "), found.summary());
        for finding in &found.list {
            let level = finding.severity.name();
            println!(
                "  {}  {}{} {}",
                match finding.severity {
                    Severity::Critical | Severity::High => paint.err(level),
                    Severity::Medium => paint.wrap("33", level),
                    Severity::Low => paint.dim(level),
                },
                (finding.place()).map_or(String::new(), |p| format!("{p}  ")),
                finding.message,
                paint.dim(&format!("({})", finding.rule))
            );
        }
        let left = found.at_least(least) - found.list.len() as u64;
        if left > 0 {
            println!("  and {left} more, not kept");
        }
    }
    ExitCode::SUCCESS
}

/// `runix job retry PIPELINE JOB --server …`: a job that did not pass, run again; then
/// the jobs left out because of it.
pub fn retry(
    pipeline: u64,
    job: &str,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    queue_again(pipeline, job, server, token, paint, ("retry", "run again"))
}

/// A job of a pipeline queued again by an action (`approve`, `retry`) and said done
/// (`approved`, `run again`), with the jobs queued again with it.
fn queue_again(
    pipeline: u64,
    job: &str,
    server: &str,
    token: Option<String>,
    paint: &Paint,
    (action, done): (&str, &str),
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<Vec<String>, String> {
        let before: protocol::PipelineView = parse(calls.get(&protocol::brief(pipeline))?)?;
        let index = before
            .jobs
            .iter()
            .position(|j| j.id == job)
            .ok_or_else(|| format!("pipeline #{pipeline} has no job {job}"))?;
        let after: protocol::PipelineView = parse(calls.post(
            &format!("{}/jobs/{index}/{action}", protocol::pipeline(pipeline)),
            &serde_json::json!({}),
        )?)?;
        // Those queued again with it: queued now, not before.
        Ok(after
            .jobs
            .iter()
            .zip(&before.jobs)
            .enumerate()
            .filter(|(i, (a, b))| {
                *i != index && a.state == protocol::JobState::Queued && b.state != a.state
            })
            .map(|(_, (a, _))| a.id.clone())
            .collect())
    })();
    match result {
        Ok(with) => {
            println!(
                "{} {job} of pipeline #{pipeline} {done}: queued{}",
                paint.ok("✓"),
                if with.is_empty() {
                    String::new()
                } else {
                    format!(", with {}", with.join(", "))
                }
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix job debug PIPELINE JOB --server …`: the job run again, alone, to be debugged;
/// what is typed here goes to its shell, line by line, and what it prints comes back.
/// The end of the input (Ctrl-D) ends the shell; so does `exit`, or its time.
pub fn debug(
    pipeline: u64,
    job: &str,
    server: &str,
    token: Option<String>,
    time: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let started = (|| -> Result<(Task, String), String> {
        let view: PipelineView = parse(calls.get(&protocol::brief(pipeline))?)?;
        let index = view
            .jobs
            .iter()
            .position(|j| j.id == job)
            .ok_or_else(|| format!("pipeline #{pipeline} has no job {job}"))?;
        let submitted: protocol::Submitted = parse(calls.post(
            &protocol::debug(Task {
                pipeline,
                job: index,
            }),
            &protocol::DebugRequest { time },
        )?)?;
        Ok((
            Task {
                pipeline: submitted.pipeline,
                job: 0,
            },
            view.jobs[index].id.clone(),
        ))
    })();
    let (task, id) = match started {
        Ok(started) => started,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "{} {id} run again to be debugged: pipeline #{}; its shell opens once a machine takes it (one command a line; Ctrl-D or `exit` ends it)",
        paint.wrap("36", "▶"),
        task.pipeline
    );
    // What is typed, sent as it comes; the end of the input, said.
    {
        let calls = Calls {
            server: calls.server.clone(),
            auth: calls.auth.clone(),
        };
        std::thread::spawn(move || {
            let send = |typed: protocol::Typed| calls.post(&protocol::input(task), &typed);
            for line in std::io::stdin().lines() {
                let Ok(line) = line else { break };
                if send(protocol::Typed {
                    lines: vec![line],
                    end: false,
                })
                .is_err()
                {
                    return;
                }
            }
            let _ = send(protocol::Typed {
                lines: Vec::new(),
                end: true,
            });
        });
    }
    let mut printed = 0;
    loop {
        let log = calls.get(&protocol::log(task)).unwrap_or_default();
        for line in log.lines().skip(printed) {
            printed += 1;
            match line.split_once(" | ") {
                Some(("  out", text)) => println!("{text}"),
                Some(("  err", text)) => eprintln!("{text}"),
                Some((_, text)) => eprintln!("{}", paint.dim(text)),
                None => println!("{line}"),
            }
        }
        let view: Result<PipelineView, String> =
            calls.get(&protocol::brief(task.pipeline)).and_then(parse);
        match view.map(|v| v.jobs.into_iter().next().map(|j| j.state)) {
            Ok(Some(JobState::Done(status))) if printed >= log.lines().count() => {
                // The last lines, then its end.
                let log = calls.get(&protocol::log(task)).unwrap_or_default();
                for line in log.lines().skip(printed) {
                    if let Some((_, text)) = line.split_once(" | ") {
                        eprintln!("{}", paint.dim(text));
                    }
                }
                return if status == Status::Passed {
                    eprintln!("{} the shell of {id} ended", paint.ok("✓"));
                    ExitCode::SUCCESS
                } else {
                    eprintln!(
                        "{} the shell of {id} ended: {}",
                        paint.err("✗"),
                        match &status {
                            Status::Failed {
                                code: Some(code), ..
                            } => format!("exit code {code}"),
                            Status::TimedOut { .. } => "its time is up".to_owned(),
                            Status::Cancelled(why) => format!("cancelled ({why})"),
                            other => format!("{other:?}"),
                        }
                    );
                    ExitCode::FAILURE
                };
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// How long the pipelines, or the logs, are kept: a day or more, for what was just asked
/// not to go before its answer is read; forever for `never`.
fn kept_for(option: &str, value: &str, paint: &Paint) -> Result<Option<Duration>, ExitCode> {
    if value == "never" {
        return Ok(None);
    }
    let why = match runix_workflow::units::parse_duration(value) {
        Ok(seconds) if seconds >= 86_400 => return Ok(Some(Duration::from_secs(seconds))),
        Ok(_) => "a day (1d) or more".to_owned(),
        Err(e) => e.to_string(),
    };
    eprintln!("{} {option}: {why}", paint.err("✗"));
    Err(ExitCode::FAILURE)
}

/// `runix artifacts collect --server …`.
pub fn collect(server: &str, token: Option<String>, paint: &Paint) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let done = calls
        .post(protocol::COLLECT, &serde_json::json!({}))
        .and_then(parse::<protocol::Collection>);
    match done {
        Ok(done) => {
            for artifact in &done.expired {
                println!("{} {artifact} expired", paint.dim("·"));
            }
            println!(
                "{} {} artifact{} expired, {} file{} deleted ({} bytes freed)",
                paint.ok("✓"),
                done.expired.len(),
                if done.expired.len() == 1 { "" } else { "s" },
                done.deleted_files,
                if done.deleted_files == 1 { "" } else { "s" },
                done.freed_bytes
            );
            for (n, what) in [
                (done.pipelines_removed, "old pipeline"),
                (done.logs_removed, "old log"),
            ] {
                if n > 0 {
                    let s = if n == 1 { "" } else { "s" };
                    println!("{} {n} {what}{s} removed", paint.ok("✓"));
                }
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix artifacts provenance`: the signed provenance of what a pipeline built.
pub fn provenance(
    server: &str,
    token: Option<String>,
    pipeline: u64,
    format: &str,
    output: Option<&std::path::Path>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let path = format!("{}?format={format}", protocol::provenance(pipeline));
    let said = calls.get(&path).and_then(|text| match output {
        Some(file) => std::fs::write(file, &text)
            .map(|()| {
                println!(
                    "{} the provenance of pipeline #{pipeline} is in {}",
                    paint.ok("✓"),
                    file.display()
                );
            })
            .map_err(|e| format!("{}: {e}", file.display())),
        None => {
            println!("{}", text.trim_end());
            Ok(())
        }
    });
    match said {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// `runix artifacts check`: the files kept reconciled with the database; with `repair`,
/// their copies missing or damaged put back.
pub fn check_store(
    server: &str,
    token: Option<String>,
    repair: bool,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let answer = match repair {
        true => calls.post_patiently(protocol::ARTIFACTS_REPAIR),
        false => calls.get_patiently(protocol::ARTIFACTS_CHECK),
    };
    let answer = match answer {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let checked: protocol::StoreCheck = match serde_json::from_str(&answer) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if json {
        println!("{answer}");
    } else {
        say_store(&checked, paint);
    }
    let sound = checked.problems.is_empty()
        && checked.silent.is_empty()
        && checked.copies.iter().all(|c| c.repaired);
    if sound {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn say_store(checked: &protocol::StoreCheck, paint: &Paint) {
    let copies = |n: usize| match n {
        1 => "1 copy".to_owned(),
        n => format!("{n} copies"),
    };
    if checked.problems.is_empty() {
        println!(
            "{} {} referenced, every one there and as its SHA-256 says",
            paint.ok("✓"),
            plural(checked.files, "file")
        );
    } else {
        eprintln!(
            "{} {} of the {} files referenced are not as they were received:",
            paint.err("✗"),
            checked.problems.len(),
            checked.files
        );
        for problem in &checked.problems {
            let name: String = problem.sha256.chars().take(12).collect();
            eprintln!("  {} {name}: {}", problem.state, problem.detail);
            for user in &problem.used_by {
                eprintln!("    used by {user}");
            }
        }
    }
    let (repaired, left): (Vec<_>, Vec<_>) = checked.copies.iter().partition(|c| c.repaired);
    if !repaired.is_empty() {
        println!(
            "{} {} put back from a sound one:",
            paint.ok("✓"),
            copies(repaired.len())
        );
        for copy in repaired {
            println!("  {} in the {}: {}", copy.state, copy.place, copy.key);
        }
    }
    if !left.is_empty() {
        eprintln!(
            "{} {} to put back from a sound one (`runix artifacts check --repair`):",
            paint.err("✗"),
            copies(left.len())
        );
        for copy in left {
            eprintln!("  {} in the {}: {}", copy.state, copy.place, copy.key);
        }
    }
    for place in &checked.silent {
        eprintln!("{} not every copy could be read: {place}", paint.err("✗"));
    }
    for archive in &checked.forgotten {
        println!(
            "{} forgotten, as no copy of one of its files is sound: {archive}; the next job makes it again",
            paint.dim("·")
        );
    }
    println!(
        "{} {} nothing references ({} bytes): the next collection deletes them, after their grace period",
        paint.dim("·"),
        plural(checked.unreferenced, "file"),
        checked.unreferenced_bytes
    );
}

/// `runix audit --server …`: the last actions on a server.
/// What `runix audit` asks for.
pub struct AuditQuery {
    pub server: String,
    pub token: Option<String>,
    pub limit: Option<usize>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub actor: Option<String>,
    pub action: Option<String>,
    pub project: Option<String>,
    pub format: String,
}

/// A moment, in seconds since 1970: `2026-12-01`, `2026-12-01T09:00:00Z`, or how long
/// ago (`7d`, `12h`).
pub(crate) fn moment(text: &str, now: u64) -> Result<u64, String> {
    if let Ok(ago) = runix_workflow::units::parse_duration(text) {
        return Ok(now.saturating_sub(ago));
    }
    let (date, time) = text.split_once('T').unwrap_or((text, "00:00:00Z"));
    let number = |s: &str| {
        s.parse::<i64>()
            .map_err(|_| format!("`{text}` is not a moment"))
    };
    let parts: Vec<&str> = date.split('-').collect();
    let [y, m, d] = parts.as_slice() else {
        return Err(format!(
            "`{text}`: a date (2026-12-01), a time (2026-12-01T09:00:00Z) or how long ago (7d)"
        ));
    };
    let (y, m, d) = (number(y)?, number(m)?, number(d)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(format!("`{text}` is not a date"));
    }
    let time = time
        .strip_suffix('Z')
        .ok_or_else(|| format!("`{text}`: a time in UTC ends with Z"))?;
    let hms: Vec<&str> = time.split(':').collect();
    let [h, mi, se] = hms.as_slice() else {
        return Err(format!("`{text}`: hours, minutes and seconds"));
    };
    let (h, mi, se) = (number(h)?, number(mi)?, number(se)?);
    // Days since 1970-01-01 from a civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + se)
        .map_err(|_| format!("`{text}` is before 1970"))
}

/// `runix audit`.
pub fn audit(query: AuditQuery, paint: &Paint) -> ExitCode {
    let Some(calls) = calls(&query.server, query.token.clone(), paint) else {
        return ExitCode::FAILURE;
    };
    if !matches!(query.format.as_str(), "text" | "json" | "jsonl" | "csv") {
        eprintln!("{} --format: text, json, jsonl or csv", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let export = matches!(query.format.as_str(), "csv" | "jsonl");
    let mut url = match (query.limit, export) {
        (Some(n), _) => format!("{}?limit={n}", protocol::AUDIT),
        (None, true) => format!("{}?format={}", protocol::AUDIT, query.format),
        (None, false) => format!("{}?limit=50", protocol::AUDIT),
    };
    for (key, value) in [("since", &query.since), ("until", &query.until)] {
        if let Some(text) = value {
            match moment(text, now) {
                Ok(at) => url.push_str(&format!("&{key}={at}")),
                Err(e) => {
                    eprintln!("{} --{key}: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    for (key, value) in [
        ("actor", &query.actor),
        ("action", &query.action),
        ("project", &query.project),
    ] {
        if let Some(v) = value {
            url.push_str(&format!("&{key}={}", protocol::encode(v)));
        }
    }
    if export {
        if query.limit.is_some() {
            url.push_str(&format!("&format={}", query.format));
        }
        return match calls.get(&url) {
            Ok(body) => {
                print!("{body}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                ExitCode::FAILURE
            }
        };
    }
    let entries = calls.get(&url).and_then(parse::<Vec<protocol::AuditEntry>>);
    let entries = match entries {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if query.format == "json" {
        println!("{}", serde_json::to_string(&entries).unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    if entries.is_empty() {
        println!("{}", paint.dim("no action"));
    }
    for e in &entries {
        let status = if e.status < 400 {
            paint.ok(&e.status.to_string())
        } else {
            paint.err(&e.status.to_string())
        };
        let what = if e.action.is_empty() {
            format!("{} {}", e.method, e.path)
        } else {
            match &e.object {
                Some(o) => format!("{} {o}", e.action),
                None => e.action.clone(),
            }
        };
        let project = e
            .project
            .as_ref()
            .map(|p| format!(" · {p}"))
            .unwrap_or_default();
        let origin = if e.origin.is_empty() {
            String::new()
        } else {
            format!(" · {}", e.origin)
        };
        println!(
            "{} {status} {what} {}",
            paint.dim(&utc(e.at)),
            paint.dim(&format!("· {}{origin} · {}{project}", e.actor, e.ip))
        );
    }
    ExitCode::SUCCESS
}

/// Seconds since 1970, as a UTC date and time.
fn utc(at: u64) -> String {
    let (days, secs) = (at / 86_400, at % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// `runix status --server …`: the health of a server and its alerts.
/// `runix schedules`: the schedules of `trigger: cron:` the server keeps.
pub fn schedules(
    server: &str,
    token: Option<String>,
    repository: Option<&str>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let path = match repository {
        Some(r) => format!("{}?repository={}", protocol::SCHEDULES, query_value(r)),
        None => protocol::SCHEDULES.to_owned(),
    };
    let schedules = match calls
        .get(&path)
        .and_then(parse::<Vec<protocol::ScheduleView>>)
    {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if json {
        println!("{}", serde_json::to_string(&schedules).unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    if schedules.is_empty() {
        println!(
            "{}",
            paint.dim("no schedule: no push brought a `cron:` or a `pipeline:` yet")
        );
    }
    for s in &schedules {
        println!(
            "{} {}  {}",
            paint.ok(&s.repository),
            s.branch,
            s.cron.join(" · ")
        );
        for after in &s.after {
            let named = after.name.as_deref().unwrap_or("any pipeline");
            println!("  after {named} of {}", after.repository);
        }
        if s.cron.is_empty() {
            continue;
        }
        let next = s.next.as_deref().unwrap_or("never");
        let last = match (&s.last, s.pipeline, &s.skipped) {
            (Some(at), Some(id), _) => format!("last {at}: pipeline {id}"),
            (Some(at), None, Some(why)) => format!("last {at}: no pipeline ({why})"),
            (Some(at), None, None) => format!("last {at}"),
            (None, ..) => "never started yet".to_owned(),
        };
        println!("  {}", paint.dim(&format!("next {next} · {last}")));
    }
    ExitCode::SUCCESS
}

/// `runix advise`.
pub fn advise(
    server: &str,
    token: Option<String>,
    project: Option<&str>,
    branch: Option<&str>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_runner::advice::{About, Advice};
    use runix_runner::efficiency::human;
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let query: Vec<String> = [("project", project), ("branch", branch)]
        .into_iter()
        .filter_map(|(name, value)| Some(format!("{name}={}", protocol::encode(value?))))
        .collect();
    let path = if query.is_empty() {
        protocol::ADVICE.to_owned()
    } else {
        format!("{}?{}", protocol::ADVICE, query.join("&"))
    };
    let answer = calls.get(&path);
    if json {
        return done(answer.and_then(print_json), paint);
    }
    let result = answer.and_then(parse::<Vec<Advice>>).map(|all| {
        if all.is_empty() {
            println!(
                "{} nothing to say {}",
                paint.ok("✓"),
                paint.dim("(or too few runs yet to tell)")
            );
        }
        for a in &all {
            let mark = if a.about == About::Slower {
                paint.err("▲")
            } else {
                paint.wrap("33", "→")
            };
            println!(
                "{mark} {} {} {}",
                paint.wrap("1", &a.of),
                a.about.name(),
                paint.dim(&format!(
                    "· saves {}{} · {} · {}",
                    human(a.saves_ms),
                    if a.machine { " of machine time" } else { "" },
                    a.repository,
                    a.workflow
                ))
            );
            println!("    {}", a.seen);
            println!("    {}", paint.dim(&a.then));
        }
    });
    done(result, paint)
}

/// Whether one of the alerts not over is critical.
fn critical(alerts: &[protocol::AlertView]) -> bool {
    alerts
        .iter()
        .any(|a| a.until.is_none() && a.alert.severity == "critical")
}

/// An alert, and what is known of it on the next line.
fn print_alert(a: &protocol::AlertView, paint: &Paint) {
    let mark = match (a.until, a.alert.severity.as_str()) {
        (Some(_), _) => paint.ok("✓"),
        (None, "critical") => paint.err("✗"),
        (None, "warning") => paint.wrap("33", "!"),
        _ => paint.dim("·"),
    };
    println!("{mark} {} {}", a.alert.name, paint.dim(&a.alert.summary));
    let (Some(id), Some(since)) = (a.id, a.since) else {
        return;
    };
    let mut known = format!("#{id} · {} · since {}", a.alert.severity, utc(since / 1000));
    if let Some(until) = a.until {
        known.push_str(&format!(" · over {}", utc(until / 1000)));
    }
    if let Some(on) = &a.acknowledged {
        known.push_str(&format!(" · {} is on it", on.by));
        if let Some(note) = &on.note {
            known.push_str(&format!(": {note}"));
        }
    }
    println!("  {}", paint.dim(&known));
}

/// `runix alerts`.
pub fn alerts(
    server: &str,
    token: Option<String>,
    all: bool,
    acknowledge: Option<(u64, Option<String>)>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    if let Some((id, note)) = acknowledge {
        let answer = calls.post(
            &protocol::acknowledge_alert(id),
            &runix_deploy::IncidentNote { note },
        );
        let result = if json {
            answer.and_then(print_json)
        } else {
            answer
                .and_then(parse::<protocol::AlertView>)
                .map(|a| print_alert(&a, paint))
        };
        return done(result, paint);
    }
    let path = if all {
        format!("{}?all=true", protocol::ALERTS)
    } else {
        protocol::ALERTS.to_owned()
    };
    let answer = calls.get(&path).and_then(|text| {
        let alerts: Vec<protocol::AlertView> = parse(text.clone())?;
        if json {
            print_json(text)?;
        } else if alerts.is_empty() {
            println!("{} no alert", paint.ok("✓"));
        } else {
            for a in &alerts {
                print_alert(a, paint);
            }
        }
        Ok(alerts)
    });
    match answer {
        Ok(alerts) if critical(&alerts) => ExitCode::FAILURE,
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => done(Err(e), paint),
    }
}

pub fn status(server: &str, token: Option<String>, json: bool, paint: &Paint) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    // A degraded server answers 503, with its checks.
    let health = http()
        .get(format!("{}{}", calls.server, protocol::HEALTH))
        .header("Authorization", &calls.auth)
        .call()
        .map_err(|e| format!("cannot reach {}: {e}", calls.server))
        .and_then(|mut r| {
            let code = r.status().as_u16();
            let text = runix_runner::refusal(&mut r);
            if code == 200 || code == 503 {
                parse::<protocol::Health>(text)
            } else {
                Err(format!("refused ({code}): {text}"))
            }
        });
    let health = match health {
        Ok(h) => h,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let alerts = match calls
        .get(protocol::ALERTS)
        .and_then(parse::<Vec<protocol::AlertView>>)
    {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let failing = health.status != "ok" || critical(&alerts);
    if json {
        println!(
            "{}",
            serde_json::json!({ "health": health, "alerts": alerts })
        );
    } else {
        for c in &health.checks {
            let mark = if c.ok {
                paint.ok("✓")
            } else {
                paint.err("✗")
            };
            println!("{mark} {:<15} {}", c.service, paint.dim(&c.detail));
        }
        if alerts.is_empty() {
            println!("{} no alert", paint.ok("✓"));
        }
        for a in &alerts {
            print_alert(a, paint);
        }
    }
    if failing {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// A lineage, link by link.
fn print_lineage(l: &protocol::Lineage, paint: &Paint) {
    use protocol::LinkCheck;
    let mark = |check: &LinkCheck| match check {
        LinkCheck::Holds => (paint.ok("✓"), String::new()),
        LinkCheck::Broken(why) => (paint.err("✗"), format!(" — {}", paint.err(why))),
        LinkCheck::Unchecked(why) => (paint.dim("·"), paint.dim(&format!(" — {why}"))),
    };
    let state = serde_json::to_value(l.state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    println!(
        "{} {}{}",
        paint.wrap("1", &format!("release {}", l.version)),
        state,
        if l.simulated { " · simulated" } else { "" }
    );
    // A commit or a key: its first characters.
    let short = |name: &str| {
        if name.len() == 40 || name.len() == 64 {
            format!("{}…", &name[..12])
        } else if name.is_empty() {
            "(none)".to_owned()
        } else {
            name.to_owned()
        }
    };
    let width = l
        .links
        .iter()
        .map(|k| short(&k.name).chars().count())
        .max()
        .unwrap_or(0);
    for link in &l.links {
        let (m, why) = mark(&link.check);
        let name = short(&link.name);
        let pad = width.saturating_sub(name.chars().count());
        println!(
            "{m} {:<9} {name}{}  {}{why}",
            link.kind,
            " ".repeat(pad),
            paint.dim(&link.detail)
        );
    }
    if l.deployments.is_empty() {
        println!("{} {}", paint.dim("·"), paint.dim("never deployed"));
    }
    for d in &l.deployments {
        let (m, why) = mark(&d.check);
        println!(
            "{m} {:<9} #{} {} · {} {}{}  {}{why}",
            "deployed",
            d.id,
            d.environment,
            d.kind,
            d.state,
            d.pipeline
                .map(|p| format!(" · pipeline #{p}"))
                .unwrap_or_default(),
            paint.dim(&utc(d.at))
        );
    }
    if !l.active_in.is_empty() {
        println!("  runs now in {}", l.active_in.join(", "));
    }
    if l.holds {
        println!("{} the lineage holds", paint.ok("✓"));
    }
}

/// `runix pipeline simulate`: the pipeline played on the server, nothing run.
fn simulate(server: &str, token: &str, request: &Submit, json: bool, paint: &Paint) -> ExitCode {
    use runix_runner::efficiency::human;
    let response = http()
        .post(format!("{server}{}", protocol::SIMULATE))
        .header("Authorization", format!("Bearer {token}"))
        .send_json(request);
    let s: protocol::Simulation = match response {
        Ok(mut r) if r.status() == 200 => match r.body_mut().read_json() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        },
        Ok(mut r) => {
            let status = r.status();
            let text = runix_runner::refusal(&mut r);
            eprintln!("{} refused by the server ({status}):", paint.err("✗"));
            for line in text.lines() {
                eprintln!("  - {line}");
            }
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("{} cannot reach {server}: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if json {
        println!("{}", serde_json::to_string(&s).unwrap_or_default());
    } else {
        println!(
            "{} {} · {} · {} · nothing runs",
            paint.wrap("35", "◇"),
            paint.wrap("1", &format!("simulation of {}", s.name)),
            plural(s.jobs.len(), "job"),
            plural(s.stages, "stage")
        );
        let width = s
            .jobs
            .iter()
            .map(|j| j.id.chars().count())
            .max()
            .unwrap_or(0);
        let mut stage = usize::MAX;
        for j in &s.jobs {
            if j.stage != stage {
                stage = j.stage;
                println!("{}", paint.dim(&format!("stage {}", stage + 1)));
            }
            let pad = " ".repeat(width.saturating_sub(j.id.chars().count()));
            let mut line = format!("  {}{pad}  {}", j.id, paint.dim(&j.runner));
            if j.fate != "runs" {
                line.push_str(&format!(" · {}", j.fate));
            } else {
                match &j.placement {
                    Some(p) if p.starts_with("waits") || p.starts_with("no simulated") => {
                        line.push_str(&format!(" · {p}"))
                    }
                    Some(p) => line.push_str(&format!(" · on {p}")),
                    None => line.push_str(&format!(" · {}", paint.err("no machine"))),
                }
                line.push_str(&match j.estimate_ms {
                    Some(ms) => format!(" · ~{}", human(ms)),
                    None => paint.dim(" · time unknown"),
                });
            }
            if let Some(h) = &j.history {
                line.push_str(&paint.dim(&format!(" · {h}")));
            }
            if j.simulated {
                line.push_str(&paint.wrap("35", " · simulated"));
            }
            println!("{line}");
        }
        match s.duration_ms {
            Some(ms) => println!(
                "{} about {} from start to end, {} of machine time",
                paint.wrap("1", "Estimate"),
                human(ms),
                human(s.machine_ms)
            ),
            None => println!(
                "{} {}",
                paint.wrap("1", "Estimate"),
                paint.dim("none: no job of it ever passed on this server")
            ),
        }
        for n in &s.notes {
            println!("{} {n}", paint.dim("·"));
        }
        for p in &s.problems {
            println!("{} {p}", paint.err("✗"));
        }
        if s.problems.is_empty() {
            println!("{} nothing would stop it", paint.ok("✓"));
        }
    }
    if s.problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn print_release(r: &protocol::Release, paint: &Paint) {
    let state = if r.simulated {
        paint.wrap("35", "simulated")
    } else {
        match r.state {
            protocol::ReleaseState::Draft => paint.dim("draft"),
            protocol::ReleaseState::Published => paint.ok("published"),
            protocol::ReleaseState::Unpublished => paint.wrap("33", "unpublished"),
        }
    };
    println!(
        "{} {state} · pipeline #{} · commit {}",
        r.version,
        r.provenance.pipeline,
        &r.provenance.commit[..r.provenance.commit.len().min(12)]
    );
}

/// What a release depends on, as the server read it, and what is known of it now.
fn print_dependencies(r: &protocol::Release, paint: &Paint) {
    if let Some(d) = &r.dependencies {
        match &d.failed {
            Some(why) => println!(
                "dependencies: {}",
                paint.wrap("33", &format!("not read, {why}"))
            ),
            None if d.read.is_empty() && d.unread.is_empty() => {
                println!("dependencies: no lockfile in its commit");
            }
            None => {
                let mut said = crate::plural(d.packages, "package");
                if !d.read.is_empty() {
                    said += &format!(" in {}", d.read.join(", "));
                }
                if d.unpinned > 0 {
                    said += &format!(" · {} without a checksum", d.unpinned);
                }
                println!("dependencies: {said}");
            }
        }
        if !d.unread.is_empty() {
            println!(
                "{}",
                paint.wrap("33", &format!("not read: {}", d.unread.join(", ")))
            );
        }
        if let Some(n) = d.not_in_sbom.filter(|n| *n > 0) {
            println!(
                "not in its SBOM: {} ({})",
                crate::plural(n, "package"),
                crate::first_of(&d.missing, 5)
            );
        }
    }
    let Some(checked) = &r.checked else {
        return;
    };
    for f in &checked.findings {
        let kind = if f.malicious {
            "MALICIOUS"
        } else {
            &f.severity
        };
        println!(
            "{} {} {}{}",
            if f.malicious || matches!(&*f.severity, "critical" | "high") {
                paint.err(kind)
            } else {
                paint.wrap("33", kind)
            },
            f.package,
            f.ids.join(" "),
            if f.fixed.is_empty() {
                String::new()
            } else {
                paint.dim(&format!(" · fixed in {}", f.fixed.join(", ")))
            }
        );
    }
    let old = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .saturating_sub(checked.at)
        / 3600;
    println!(
        "checked against OSV {}: {}{}",
        match old {
            0 => "less than an hour ago".to_owned(),
            hours if hours < 48 => format!("{} ago", crate::plural(hours as usize, "hour")),
            hours => format!("{} days ago", hours / 24),
        },
        match checked.findings.len() {
            0 => "nothing known".to_owned(),
            1 => "1 finding".to_owned(),
            n => format!("{n} findings"),
        },
        if old >= 48 {
            paint.wrap("33", " · old: more may be known since")
        } else {
            String::new()
        }
    );
}

/// The files of the paths given (folders walked), sorted.
fn walk_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        if path.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                let children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                out.extend(walk_files(&children));
            }
        } else {
            out.push(path.clone());
        }
    }
    out.sort();
    out
}

/// `runix release …`.
pub fn release(command: crate::ReleaseCommand, paint: &Paint) -> ExitCode {
    use crate::ReleaseCommand as C;
    if let C::Summary {
        version,
        sent,
        server,
        token,
    } = command
    {
        let path = format!("{}/summary", protocol::release(&version));
        return summary(&version, &path, sent, &server, token, paint);
    }
    if let C::Simulate { version, files } = &command {
        let commit = git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "(no commit)".into());
        let dirty = git(&["status", "--porcelain"]).is_some();
        println!(
            "{} simulated release {version} · commit {}{} · nothing is published",
            paint.wrap("35", "◇"),
            &commit[..commit.len().min(12)],
            if dirty {
                " (with uncommitted changes)"
            } else {
                ""
            }
        );
        for file in walk_files(files) {
            match runix_artifacts::sha256_of(&file) {
                Ok(sha) => println!("{sha}  {}", file.display()),
                Err(e) => {
                    eprintln!("{} {}: {e}", paint.err("✗"), file.display());
                    return ExitCode::FAILURE;
                }
            }
        }
        return ExitCode::SUCCESS;
    }
    let (server, token) = match &command {
        C::Create { server, token, .. }
        | C::Publish { server, token, .. }
        | C::Unpublish { server, token, .. }
        | C::List { server, token, .. }
        | C::Show { server, token, .. }
        | C::Key { server, token, .. }
        | C::Lineage { server, token, .. }
        | C::Compare { server, token, .. }
        | C::Verify { server, token, .. } => {
            (server.trim_end_matches('/').to_owned(), token.clone())
        }
        C::Simulate { .. } | C::Summary { .. } => unreachable!(),
    };
    let Some(token) = self::token(token, Some(&server), paint) else {
        return ExitCode::FAILURE;
    };
    let auth = format!("Bearer {token}");
    let answer =
        |r: Result<ureq::http::Response<ureq::Body>, ureq::Error>| -> Result<String, String> {
            let mut r = r.map_err(|e| format!("cannot reach {server}: {e}"))?;
            let code = r.status().as_u16();
            let text = whole(&mut r)?;
            if (200..300).contains(&code) {
                Ok(text)
            } else {
                Err(format!("refused ({code}): {text}"))
            }
        };
    let publishing = matches!(command, C::Publish { .. });
    let result = match command {
        C::Create {
            pipeline,
            version,
            notes_file,
            simulated,
            ..
        } => {
            let notes = match notes_file.map(std::fs::read_to_string).transpose() {
                Ok(n) => n,
                Err(e) => {
                    eprintln!("{} {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            answer(
                // It reads the lockfiles of the commit, in its repository.
                http()
                    .post(format!("{server}{}", protocol::RELEASES))
                    .config()
                    .timeout_global(Some(Duration::from_secs(300)))
                    .build()
                    .header("Authorization", &auth)
                    .send_json(protocol::NewRelease {
                        version,
                        pipeline,
                        notes,
                        simulated,
                    }),
            )
            .and_then(|t| serde_json::from_str::<protocol::Release>(&t).map_err(|e| e.to_string()))
            .map(|r| {
                print_release(&r, paint);
                println!("{}", r.notes);
                print_dependencies(&r, paint);
            })
        }
        C::Publish { version, .. } | C::Unpublish { version, .. } => {
            let action = if publishing { "publish" } else { "unpublish" };
            answer(
                http()
                    .post(format!("{server}{}/{action}", protocol::release(&version)))
                    .config()
                    .timeout_global(Some(Duration::from_secs(300)))
                    .build()
                    .header("Authorization", &auth)
                    .send_empty(),
            )
            .and_then(|t| serde_json::from_str::<protocol::Release>(&t).map_err(|e| e.to_string()))
            .map(|r| print_release(&r, paint))
        }
        C::List { json, package, .. } => {
            let get = |path: String| {
                answer(
                    http()
                        .get(format!("{server}{path}"))
                        .config()
                        .timeout_global(Some(Duration::from_secs(300)))
                        .build()
                        .header("Authorization", &auth)
                        .call(),
                )
            };
            let query = package
                .as_deref()
                .map(|p| format!("?package={}", protocol::encode(p)))
                .unwrap_or_default();
            get(format!("{}{query}", protocol::RELEASES)).and_then(|text| {
                if json {
                    return print_json(text);
                }
                let list: Vec<protocol::Release> = parse(text)?;
                match &package {
                    None if list.is_empty() => println!("no release"),
                    None => list.iter().for_each(|r| print_release(r, paint)),
                    Some(package) => {
                        // Where they run: what to act on first.
                        let environments: Vec<runix_deploy::Environment> =
                            parse(get(protocol::ENVIRONMENTS.to_owned())?)?;
                        for r in &list {
                            print_release(r, paint);
                            let runs: Vec<&str> = environments
                                .iter()
                                .filter(|e| e.active.as_deref() == Some(r.version.as_str()))
                                .map(|e| e.name.as_str())
                                .collect();
                            if !runs.is_empty() {
                                println!(
                                    "  {}",
                                    paint.wrap("33", &format!("runs on {}", runs.join(", ")))
                                );
                            }
                        }
                        println!("{} with {package}", crate::plural(list.len(), "release"));
                    }
                }
                Ok(())
            })
        }
        C::Key { pem: true, .. } => answer(
            http()
                .get(format!("{server}{}", protocol::SIGNING_KEY_PEM))
                .call(),
        )
        .map(|pem| print!("{pem}")),
        C::Key {
            all,
            trust_former,
            distrust,
            ..
        } if all || trust_former.is_some() || distrust.is_some() => {
            let trusted = trust_former.is_some();
            match trust_former.or(distrust) {
                None => answer(
                    http()
                        .get(format!("{server}{}", protocol::SIGNING_KEYS))
                        .header("Authorization", &auth)
                        .call(),
                ),
                Some(key) => answer(
                    http()
                        .put(format!("{server}{}", protocol::signing_key(key.trim())))
                        .header("Authorization", &auth)
                        .send_json(protocol::TrustKey { trusted }),
                ),
            }
            .and_then(|t| {
                serde_json::from_str::<Vec<protocol::KnownKey>>(&t).map_err(|e| e.to_string())
            })
            .map(|keys| {
                for key in keys {
                    let state = match key.state {
                        protocol::KeyState::Current => paint.ok("current"),
                        protocol::KeyState::Former => paint.dim("former"),
                        protocol::KeyState::Distrusted => paint.wrap("31", "distrusted"),
                    };
                    println!("{} {state}", key.public_key);
                }
            })
        }
        C::Key { .. } => answer(
            http()
                .get(format!("{server}{}", protocol::SIGNING_KEY))
                .header("Authorization", &auth)
                .call(),
        )
        .and_then(|t| {
            serde_json::from_str::<protocol::SigningKeyView>(&t).map_err(|e| e.to_string())
        })
        .map(|k| println!("{}", k.public_key)),
        C::Verify {
            version,
            key,
            files,
            ..
        } => (|| -> Result<(), String> {
            let release: protocol::Release = answer(
                http()
                    .get(format!("{server}{}", protocol::release(&version)))
                    .header("Authorization", &auth)
                    .call(),
            )
            .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))?;
            // A true release, but another one, would check as well.
            if release.version != version {
                return Err(format!(
                    "the server answered release {} when asked for {version}",
                    release.version
                ));
            }
            let (Some(signature), Some(signed_by)) = (&release.signature, &release.signed_by)
            else {
                return Err(format!(
                    "release {version} is not signed: it was never published"
                ));
            };
            let key = match key {
                Some(key) => {
                    let text = std::fs::read_to_string(&key).unwrap_or(key);
                    text.trim().to_lowercase()
                }
                None => {
                    let keys: Vec<protocol::KnownKey> = answer(
                        http()
                            .get(format!("{server}{}", protocol::SIGNING_KEYS))
                            .header("Authorization", &auth)
                            .call(),
                    )
                    .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))?;
                    eprintln!(
                        "{} the key comes from the server itself: pass --key with a key you trust",
                        paint.wrap("33", "!")
                    );
                    // The one it says, if the server still trusts it: its own, or one before.
                    match keys.iter().find(|k| k.public_key == *signed_by) {
                        Some(k) if k.state == protocol::KeyState::Distrusted => {
                            return Err(format!(
                                "release {version} is signed by a key distrusted since ({}…)",
                                &signed_by[..signed_by.len().min(16)]
                            ));
                        }
                        Some(k) => k.public_key.clone(),
                        None => String::new(),
                    }
                }
            };
            if *signed_by != key {
                return Err(format!(
                    "release {version} is signed by another key ({}…)",
                    &signed_by[..signed_by.len().min(16)]
                ));
            }
            runix_secrets::verify(&key, &release.statement(), signature)
                .map_err(|e| format!("release {version}: {e}"))?;
            if release.state != protocol::ReleaseState::Published {
                return Err(format!(
                    "release {version} is not published any more: it was withdrawn after it was signed"
                ));
            }
            println!(
                "{} release {version} of {} signed by {}… · commit {} · pipeline #{}",
                paint.ok("✓"),
                release.provenance.repository,
                &key[..16],
                &release.provenance.commit[..release.provenance.commit.len().min(12)],
                release.provenance.pipeline
            );
            match &release.sbom {
                Some(sbom) => println!(
                    "{} SBOM {} ({}, {}), signed with it",
                    paint.ok("✓"),
                    sbom.file,
                    sbom.format,
                    plural(sbom.packages, "package")
                ),
                None => println!("{} no SBOM", paint.dim("·")),
            }
            for file in walk_files(&files) {
                let sha = runix_artifacts::sha256_of(&file)
                    .map_err(|e| format!("{}: {e}", file.display()))?;
                match release.assets.iter().find(|a| a.sha256 == sha) {
                    Some(asset) => println!(
                        "{} {} is {}/{}",
                        paint.ok("✓"),
                        file.display(),
                        asset.artifact,
                        asset.path
                    ),
                    None => {
                        return Err(format!(
                            "{} is not a file of release {version} (sha256 {})",
                            file.display(),
                            &sha[..12]
                        ));
                    }
                }
            }
            Ok(())
        })(),
        C::Lineage {
            version,
            file,
            json,
            ..
        } => (|| -> Result<(), String> {
            let get = |path: String| {
                answer(
                    http()
                        .get(format!("{server}{path}"))
                        .header("Authorization", &auth)
                        .call(),
                )
            };
            // The versions to trace: the one given, or those the file is part of.
            let mut versions = Vec::new();
            if let Some(file) = &file {
                let sha = runix_artifacts::sha256_of(file)
                    .map_err(|e| format!("{}: {e}", file.display()))?;
                let releases: Vec<protocol::Release> =
                    get(protocol::RELEASES.to_owned()).and_then(parse)?;
                for r in &releases {
                    if let Some(asset) = r.assets.iter().find(|a| a.sha256 == sha) {
                        if !json {
                            println!(
                                "{} {} is {} of release {}",
                                paint.ok("✓"),
                                file.display(),
                                asset.name(),
                                r.version
                            );
                        }
                        versions.push(r.version.clone());
                    }
                }
                if versions.is_empty() {
                    return Err(format!(
                        "{} is a file of no release of {server} (sha256 {})",
                        file.display(),
                        &sha[..12]
                    ));
                }
            }
            versions.extend(version);
            let lineages = versions
                .iter()
                .map(|v| {
                    get(format!("{}/lineage", protocol::release(v)))
                        .and_then(parse::<protocol::Lineage>)
                })
                .collect::<Result<Vec<_>, String>>()?;
            if json {
                let text = if file.is_some() {
                    serde_json::to_string(&lineages)
                } else {
                    serde_json::to_string(&lineages[0])
                };
                println!("{}", text.map_err(|e| e.to_string())?);
            } else {
                for l in &lineages {
                    print_lineage(l, paint);
                }
            }
            let broken: Vec<&str> = lineages
                .iter()
                .filter(|l| !l.holds)
                .map(|l| l.version.as_str())
                .collect();
            if broken.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "the lineage of {} does not hold",
                    broken.join(", ")
                ))
            }
        })(),
        C::Compare { from, to, json, .. } => answer(
            http()
                .get(format!(
                    "{server}{}",
                    protocol::release_comparison(&from, &to)
                ))
                .header("Authorization", &auth)
                .call(),
        )
        .and_then(|text| {
            if json {
                return print_json(text);
            }
            let c: protocol::ReleaseComparison = parse(text)?;
            print_comparison(&c, paint);
            Ok(())
        }),
        C::Show {
            version,
            json: true,
            ..
        } => answer(
            http()
                .get(format!("{server}{}", protocol::release(&version)))
                .header("Authorization", &auth)
                .call(),
        )
        .and_then(print_json),
        C::Show { version, .. } => answer(
            http()
                .get(format!("{server}{}", protocol::release(&version)))
                .header("Authorization", &auth)
                .call(),
        )
        .and_then(|t| serde_json::from_str::<protocol::Release>(&t).map_err(|e| e.to_string()))
        .map(|r| {
            print_release(&r, paint);
            println!("\n{}\n", r.notes);
            print!("{}", r.sha256sums());
            println!();
            print_dependencies(&r, paint);
        }),
        _ => unreachable!(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

fn deployment_line(d: &runix_deploy::Deployment, paint: &Paint) -> String {
    use runix_deploy::DeploymentState as S;
    let state = match d.state {
        S::Succeeded => paint.ok("succeeded"),
        S::Failed => paint.err("failed"),
        S::Running => paint.wrap("36", "running"),
        S::WaitingApproval => paint.wrap("33", "waiting for approval"),
        S::Cancelled => paint.dim("cancelled"),
    };
    format!(
        "#{} {}{} {} → {} · {} · {state}{}",
        d.id,
        match (d.kind, d.pull_request) {
            (runix_deploy::Kind::Rollback, _) => "rollback ".to_owned(),
            (runix_deploy::Kind::Preview, Some(n)) => format!("preview of #{n} "),
            (runix_deploy::Kind::Teardown, Some(n)) => format!("teardown of #{n} "),
            _ => String::new(),
        },
        d.environment,
        d.from.as_deref().unwrap_or("nothing"),
        d.version,
        d.strategy.name(),
        d.reason
            .as_deref()
            .map(|r| paint.dim(&format!(" · {r}")))
            .unwrap_or_default()
    )
}

pub(crate) struct Calls {
    pub(crate) server: String,
    auth: String,
}

impl Calls {
    fn answer(
        &self,
        r: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<String, String> {
        let mut r = r.map_err(|e| format!("cannot reach {}: {e}", self.server))?;
        let code = r.status().as_u16();
        let text = whole(&mut r)?;
        if (200..300).contains(&code) {
            Ok(text)
        } else {
            Err(format!(
                "refused ({code}): {}",
                runix_runner::told(code, text)
            ))
        }
    }

    pub(crate) fn get(&self, path: &str) -> Result<String, String> {
        self.answer(
            http()
                .get(format!("{}{path}", self.server))
                .header("Authorization", &self.auth)
                .call(),
        )
    }

    /// The pipelines not over before `since` (seconds since 1970): what a report of the
    /// time after it looks at. A server that does not know `since=` gives them all.
    fn pipelines_since(&self, since: u64) -> Result<Vec<PipelineView>, String> {
        let since = since.saturating_mul(1000);
        self.get(&format!("{}?since={since}&brief=true", protocol::PIPELINES))
            .and_then(parse)
    }

    /// [`Calls::get`] of what the server takes as long as it needs to answer: it only has
    /// to be reached in time.
    fn get_patiently(&self, path: &str) -> Result<String, String> {
        self.answer(
            http()
                .get(format!("{}{path}", self.server))
                .config()
                .timeout_global(None)
                .timeout_connect(Some(Duration::from_secs(30)))
                .build()
                .header("Authorization", &self.auth)
                .call(),
        )
    }

    /// [`Calls::get_patiently`], of what changes something.
    fn post_patiently(&self, path: &str) -> Result<String, String> {
        self.answer(
            http()
                .post(format!("{}{path}", self.server))
                .config()
                .timeout_global(None)
                .timeout_connect(Some(Duration::from_secs(30)))
                .build()
                .header("Authorization", &self.auth)
                .send_empty(),
        )
    }

    /// [`Calls::post`] of what the server asks its assistant: a local model may take
    /// minutes to answer, and the server knows when to stop waiting for it.
    fn post_to_a_model<B: serde::Serialize>(&self, path: &str, body: &B) -> Result<String, String> {
        self.answer(
            http()
                .post(format!("{}{path}", self.server))
                .config()
                .timeout_global(None)
                .timeout_connect(Some(Duration::from_secs(30)))
                .build()
                .header("Authorization", &self.auth)
                .send_json(body),
        )
    }

    pub(crate) fn post<B: serde::Serialize>(&self, path: &str, body: &B) -> Result<String, String> {
        self.answer(
            http()
                .post(format!("{}{path}", self.server))
                .header("Authorization", &self.auth)
                .send_json(body),
        )
    }

    fn put<B: serde::Serialize>(&self, path: &str, body: &B) -> Result<String, String> {
        self.answer(
            http()
                .put(format!("{}{path}", self.server))
                .header("Authorization", &self.auth)
                .send_json(body),
        )
    }
}

impl Calls {
    pub(crate) fn delete(&self, path: &str) -> Result<String, String> {
        self.answer(
            http()
                .delete(format!("{}{path}", self.server))
                .header("Authorization", &self.auth)
                .call(),
        )
    }
}

/// `runix token …`.
pub fn tokens(command: crate::TokenCommand, paint: &Paint) -> ExitCode {
    if let crate::TokenCommand::Revoke { name, yes, .. } = &command
        && !crate::ask::confirm(
            &format!("Revoke the token {name}? It is refused from then on."),
            *yes,
        )
    {
        return crate::ask::declined(paint);
    }
    use crate::TokenCommand as C;
    let (server, token) = match &command {
        C::Create { server, token, .. }
        | C::List { server, token, .. }
        | C::Revoke { server, token, .. }
        | C::Whoami { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let when = |at: u64| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if at > now {
            crate::within(at)
        } else {
            crate::ago(at)
        }
    };
    let result = match command {
        C::Create {
            name,
            role,
            team,
            expires,
            projects,
            ..
        } => {
            let role = match role.as_deref().map(runix_auth::Role::parse) {
                Some(None) => {
                    eprintln!(
                        "{} --role: {}",
                        paint.err("✗"),
                        runix_auth::Role::ALL.map(|r| r.name()).join(", ")
                    );
                    return ExitCode::FAILURE;
                }
                Some(Some(role)) => Some(role),
                None => None,
            };
            if let Some(bad) = projects.iter().find(|p| !runix_auth::valid_project(p)) {
                eprintln!(
                    "{} --projects: `{bad}` is not a project: `owner/name`, or `owner/*`",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            }
            let expires_in = match expires
                .as_deref()
                .map(runix_workflow::units::parse_duration)
                .transpose()
            {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("{} --expires: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            api.post(
                protocol::TOKENS,
                &runix_auth::NewToken {
                    name,
                    role,
                    expires_in,
                    projects,
                    team,
                },
            )
            .and_then(parse::<runix_auth::Created>)
            .map(|c| {
                eprintln!(
                    "{} token {} · {}{}{} · shown this once, keep it now:",
                    paint.ok("✓"),
                    c.info.name,
                    c.info.role,
                    scope(&c.info.projects, c.info.team.as_ref()),
                    c.info
                        .expires_at
                        .map(|at| format!(" · expires {}", when(at)))
                        .unwrap_or_default()
                );
                println!("{}", c.token);
            })
        }
        C::List { json: true, .. } => api.get(protocol::TOKENS).and_then(print_json),
        C::List { .. } => api
            .get(protocol::TOKENS)
            .and_then(parse::<Vec<runix_auth::TokenInfo>>)
            .map(|list| {
                if list.is_empty() {
                    println!("no named token");
                }
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                for t in list {
                    let state = match (t.revoked_at, t.expires_at) {
                        (Some(at), _) => paint.err(&format!("revoked {}", when(at))),
                        (None, Some(at)) if at <= now => {
                            paint.err(&format!("expired {}", when(at)))
                        }
                        (None, Some(at)) => paint.ok(&format!("expires {}", when(at))),
                        (None, None) => paint.ok("active"),
                    };
                    println!(
                        "{} · {}{} · made by {} {} · {state}",
                        t.name,
                        t.role,
                        scope(&t.projects, t.team.as_ref()),
                        t.created_by,
                        crate::ago(t.created_at)
                    );
                }
            }),
        C::Revoke { name, .. } => api
            .delete(&format!("{}/{name}", protocol::TOKENS))
            .map(|_| println!("{} {name} revoked", paint.ok("✓"))),
        C::Whoami { json: true, .. } => api.get(protocol::WHOAMI).and_then(print_json),
        C::Whoami { .. } => api
            .get(protocol::WHOAMI)
            .and_then(parse::<runix_auth::WhoAmI>)
            .map(|w| {
                println!(
                    "{} · {}{} · may {}",
                    w.name,
                    w.role,
                    scope(&w.projects, w.team.as_ref()),
                    w.permissions
                        .iter()
                        .map(|p| p.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }),
    };
    done(result, paint)
}

/// `runix invite …`.
pub fn invitations(command: crate::InviteCommand, paint: &Paint) -> ExitCode {
    if let crate::InviteCommand::Revoke { id, yes, .. } = &command
        && !crate::ask::confirm(
            &format!("Revoke the invitation {id}? Its code can no longer be taken."),
            *yes,
        )
    {
        return crate::ask::declined(paint);
    }
    use crate::InviteCommand as C;
    let since = |at: u64| -> (u64, bool) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        (at.abs_diff(now), at > now)
    };
    let when = |at: u64| {
        if since(at).1 {
            crate::within(at)
        } else {
            crate::ago(at)
        }
    };
    if let C::Accept { code, name, server } = command {
        let Some(code) = code.or_else(|| std::env::var("RUNIX_INVITATION").ok()) else {
            eprintln!(
                "{} an invitation code is needed: set RUNIX_INVITATION (or give it)",
                paint.err("✗")
            );
            return ExitCode::FAILURE;
        };
        let server = server.trim_end_matches('/').to_owned();
        let calls = Calls {
            server: server.clone(),
            auth: String::new(),
        };
        let result = calls
            .answer(
                http()
                    .post(format!("{server}{}", protocol::ACCEPT))
                    .send_json(&runix_auth::Accept { code, name }),
            )
            .and_then(parse::<runix_auth::Created>)
            .map(|c| {
                eprintln!(
                    "{} token {} · {}{} · shown this once, keep it now:",
                    paint.ok("✓"),
                    c.info.name,
                    c.info.role,
                    scope(&c.info.projects, c.info.team.as_ref())
                );
                println!("{}", c.token);
            });
        return done(result, paint);
    }
    let (server, token) = match &command {
        C::Create { server, token, .. }
        | C::List { server, token, .. }
        | C::Revoke { server, token, .. } => (server.clone(), token.clone()),
        C::Accept { .. } => unreachable!("taken above"),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = match command {
        C::Create {
            role,
            team,
            projects,
            expires,
            ..
        } => {
            let role = match role.as_deref().map(runix_auth::Role::parse) {
                Some(None) => {
                    eprintln!(
                        "{} --role: {}",
                        paint.err("✗"),
                        runix_auth::Role::ALL.map(|r| r.name()).join(", ")
                    );
                    return ExitCode::FAILURE;
                }
                Some(Some(role)) => Some(role),
                None => None,
            };
            if let Some(bad) = projects.iter().find(|p| !runix_auth::valid_project(p)) {
                eprintln!(
                    "{} --projects: `{bad}` is not a project: `owner/name`, or `owner/*`",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            }
            let expires_in = match expires
                .as_deref()
                .map(runix_workflow::units::parse_duration)
                .transpose()
            {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("{} --expires: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            api.post(
                protocol::INVITATIONS,
                &runix_auth::NewInvitation {
                    role,
                    projects,
                    expires_in,
                    team,
                },
            )
            .and_then(parse::<runix_auth::Invited>)
            .map(|i| {
                eprintln!(
                    "{} invitation {} · {}{} · expires {} · shown this once, hand it over:",
                    paint.ok("✓"),
                    i.info.id,
                    i.info.role,
                    scope(&i.info.projects, i.info.team.as_ref()),
                    when(i.info.expires_at)
                );
                if i.info.role == runix_auth::Role::Runner {
                    eprintln!(
                        "  a Linux machine or a Mac becomes an agent with it: curl -fsSL {server}/install | RUNIX_TOKEN=… sh"
                    );
                    eprintln!(
                        "  a Windows one, in PowerShell opened as administrator: $env:RUNIX_TOKEN = '…'; irm {server}/install.ps1 | iex"
                    );
                }
                println!("{}", i.code);
            })
        }
        C::List { json: true, .. } => api.get(protocol::INVITATIONS).and_then(print_json),
        C::List { .. } => api
            .get(protocol::INVITATIONS)
            .and_then(parse::<Vec<runix_auth::InvitationInfo>>)
            .map(|list| {
                if list.is_empty() {
                    println!("no invitation");
                }
                for i in list {
                    let state = match (&i.accepted_by, i.accepted_at, i.revoked_at) {
                        (Some(name), at, _) => {
                            paint.ok(&format!("taken by {name} {}", when(at.unwrap_or(0))))
                        }
                        (None, _, Some(at)) => paint.err(&format!("revoked {}", when(at))),
                        (None, _, None) if !since(i.expires_at).1 => {
                            paint.err(&format!("expired {}", when(i.expires_at)))
                        }
                        (None, _, None) => {
                            paint.ok(&format!("open, expires {}", when(i.expires_at)))
                        }
                    };
                    println!(
                        "{} · {}{} · made by {} {} · {state}",
                        i.id,
                        i.role,
                        scope(&i.projects, i.team.as_ref()),
                        i.created_by,
                        when(i.created_at)
                    );
                }
            }),
        C::Revoke { id, .. } => api
            .delete(&format!("{}/{id}", protocol::INVITATIONS))
            .map(|_| println!("{} invitation {id} revoked", paint.ok("✓"))),
        C::Accept { .. } => unreachable!("taken above"),
    };
    done(result, paint)
}

/// ` for acme/*` when a token is limited to some projects, ` of the team backend` when
/// it belongs to a team.
fn scope(projects: &[String], team: Option<&String>) -> String {
    match team {
        Some(t) => format!(" of the team {t}"),
        None => only(projects),
    }
}

/// `runix org …`.
pub fn organisations(command: crate::OrgCommand, paint: &Paint) -> ExitCode {
    let json = matches!(
        command,
        crate::OrgCommand::List { json: true, .. } | crate::OrgCommand::Members { json: true, .. }
    );
    let (server, token) = match &command {
        crate::OrgCommand::List { server, token, .. }
        | crate::OrgCommand::Members { server, token, .. }
        | crate::OrgCommand::Quota { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    if let crate::OrgCommand::Members { organisation, .. } = &command {
        let path = format!("{}/{organisation}/members", protocol::ORGANISATIONS);
        if json {
            return done(api.get(&path).and_then(print_json), paint);
        }
        let result = api
            .get(&path)
            .and_then(parse::<Vec<runix_auth::Member>>)
            .map(|list| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                for m in &list {
                    let reach = if m.projects.is_empty() {
                        "every project".to_owned()
                    } else {
                        m.projects.join(", ")
                    };
                    let team = m
                        .team
                        .as_ref()
                        .map(|t| format!(" · team {t}"))
                        .unwrap_or_default();
                    let expires = m
                        .expires_at
                        .filter(|at| *at > now)
                        .map(|at| format!(" · expires {}", crate::within(at)))
                        .unwrap_or_default();
                    println!("{} · {} · {reach}{team}{expires}", m.name, m.role);
                }
                println!(
                    "{} member{} of {organisation}",
                    list.len(),
                    if list.len() == 1 { "" } else { "s" }
                );
            });
        return done(result, paint);
    }
    if let crate::OrgCommand::Quota {
        organisation, jobs, ..
    } = command
    {
        if let Err(e) = runix_api::Quota::parse(&format!("{organisation}={}", jobs.unwrap_or(1))) {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
        let result = api
            .put(
                &format!("{}/{organisation}/quota", protocol::ORGANISATIONS),
                &protocol::SetQuota { jobs },
            )
            .and_then(parse::<protocol::QuotaView>)
            .map(|q| match (jobs, q.jobs) {
                (Some(n), _) => println!(
                    "{} {} · {n} job{} at once",
                    paint.ok("✓"),
                    q.organisation,
                    if n == 1 { "" } else { "s" }
                ),
                (None, Some(n)) => println!(
                    "{} {} · no quota of its own: that of every organisation, {n} at once",
                    paint.ok("✓"),
                    q.organisation
                ),
                (None, None) => println!("{} {} · no quota", paint.ok("✓"), q.organisation),
            });
        return done(result, paint);
    }
    if json {
        return done(api.get(protocol::ORGANISATIONS).and_then(print_json), paint);
    }
    let result = api
        .get(protocol::ORGANISATIONS)
        .and_then(parse::<Vec<protocol::OrganisationView>>)
        .map(|list| {
            if list.is_empty() {
                println!("no organisation");
            }
            for o in list {
                let quota = match o.quota {
                    Some(q) => format!("{} running of {q} at once", o.running),
                    None => format!("{} running, no quota", o.running),
                };
                let held = if o.held > 0 {
                    paint.err(&format!(" · {} held by its quota", o.held))
                } else {
                    String::new()
                };
                let machines = if o.agents.is_empty() {
                    String::new()
                } else {
                    format!(" · its machines: {}", o.agents.join(", "))
                };
                println!(
                    "{} · {} pipeline{} · {quota}{held} · {}{machines}",
                    o.name,
                    o.pipelines,
                    if o.pipelines == 1 { "" } else { "s" },
                    if o.projects.is_empty() {
                        "no project yet".to_owned()
                    } else {
                        o.projects.join(", ")
                    }
                );
            }
        });
    done(result, paint)
}

/// `runix policy list|set|except`.
pub fn policies(command: crate::PolicyCommand, paint: &Paint) -> ExitCode {
    use crate::PolicyCommand as C;
    let (server, token) = match &command {
        C::List { server, token, .. }
        | C::Set { server, token, .. }
        | C::Except { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let show = |p: &protocol::Policies| {
        let on = |b: bool| if b { "on" } else { "off" };
        println!("require-sbom              {}", on(p.require_sbom));
        println!(
            "block-vulnerabilities     {}",
            p.block_vulnerabilities.as_deref().unwrap_or("off")
        );
        println!(
            "block-findings            {}",
            p.block_findings.as_deref().unwrap_or("off")
        );
        println!("block-leaks               {}", on(p.block_leaks));
        println!(
            "require-signed-artifacts  {}",
            on(p.require_signed_artifacts)
        );
        println!("isolate-forks             {}", on(p.isolate_forks));
        println!("approve-forks             {}", on(p.approve_forks));
        println!("public-badges             {}", on(p.public_badges));
        let ids = |l: &[String]| {
            if l.is_empty() {
                "none".to_owned()
            } else {
                l.join(", ")
            }
        };
        println!(
            "allow-licenses            {}",
            if p.allow_licenses.is_empty() {
                "any".to_owned()
            } else {
                ids(&p.allow_licenses)
            }
        );
        println!("deny-licenses             {}", ids(&p.deny_licenses));
        let or_off = |n: Option<String>| n.unwrap_or_else(|| "off".to_owned());
        println!(
            "min-tests                 {}",
            or_off(p.min_tests.map(|n| n.to_string()))
        );
        println!(
            "min-coverage              {}",
            or_off(p.min_coverage.map(|n| format!("{n}%")))
        );
        println!("runner-capabilities       {}", ids(&p.runner_capabilities));
        println!(
            "min-agent-version         {}",
            or_off(p.min_agent_version.clone())
        );
        println!("offline-jobs              {}", ids(&p.offline_jobs));
        for e in &p.exceptions {
            println!(
                "except                    {} until {} ({})",
                e.id, e.until, e.reason
            );
        }
    };
    let result = match command {
        C::List { json: true, .. } => api.get(protocol::POLICIES).and_then(print_json),
        C::List { .. } => api
            .get(protocol::POLICIES)
            .and_then(parse::<protocol::Policies>)
            .map(|p| show(&p)),
        C::Except {
            id,
            until,
            reason,
            remove,
            ..
        } => api
            .get(protocol::POLICIES)
            .and_then(parse::<protocol::Policies>)
            .and_then(|p| {
                let mut exceptions = p.exceptions;
                let before = exceptions.len();
                exceptions.retain(|e| !e.id.eq_ignore_ascii_case(id.trim()));
                if remove && exceptions.len() == before {
                    return Err(format!("{id} has no exception"));
                }
                if let (Some(until), Some(reason)) = (until, reason) {
                    // One that ended already would accept nothing.
                    let one = runix_security::vulns::Exception::new(&id, &until)?;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    if !one.holds(now) {
                        return Err(format!(
                            "{until} is over: the exception would accept nothing"
                        ));
                    }
                    exceptions.push(protocol::Exception {
                        id: one.id,
                        until: until.trim().to_owned(),
                        reason: reason.trim().to_owned(),
                    });
                }
                let set = protocol::SetPolicies {
                    exceptions: Some(exceptions),
                    ..Default::default()
                };
                api.put(protocol::POLICIES, &set)
            })
            .and_then(parse::<protocol::Policies>)
            .map(|p| {
                println!("{} policies changed", paint.ok("✓"));
                show(&p);
            }),
        C::Set {
            require_sbom,
            block_vulnerabilities,
            block_findings,
            block_leaks,
            require_signed_artifacts,
            isolate_forks,
            approve_forks,
            public_badges,
            allow_licenses,
            deny_licenses,
            min_tests,
            min_coverage,
            runner_capabilities,
            min_agent_version,
            offline_jobs,
            ..
        } => {
            let list =
                |option: &str, given: Option<String>| -> Result<Option<Vec<String>>, String> {
                    match given.as_deref().map(str::trim) {
                        None => Ok(None),
                        Some("none") => Ok(Some(Vec::new())),
                        Some(text) => {
                            let given: Vec<String> = text.split(',').map(str::to_owned).collect();
                            license_ids(option, &given).map(Some)
                        }
                    }
                };
            let (allow_licenses, deny_licenses) = match (
                list("--allow-licenses", allow_licenses),
                list("--deny-licenses", deny_licenses),
            ) {
                (Ok(a), Ok(d)) => (a, d),
                (Err(e), _) | (_, Err(e)) => {
                    eprintln!("{} {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            // `a,b`, or `none` for none.
            let names = |given: Option<String>| {
                given.map(|list| match list.trim() {
                    "none" => Vec::new(),
                    list => list
                        .split(',')
                        .map(|c| c.trim().to_owned())
                        .filter(|c| !c.is_empty())
                        .collect(),
                })
            };
            let set = protocol::SetPolicies {
                require_sbom,
                block_vulnerabilities,
                block_findings,
                block_leaks,
                require_signed_artifacts,
                isolate_forks,
                approve_forks,
                public_badges,
                allow_licenses,
                deny_licenses,
                min_tests,
                min_coverage,
                runner_capabilities: names(runner_capabilities),
                min_agent_version,
                offline_jobs: names(offline_jobs),
                exceptions: None,
            };
            if set == protocol::SetPolicies::default() {
                eprintln!(
                    "{} name a policy to change: --require-sbom on, --block-vulnerabilities high…",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            }
            api.put(protocol::POLICIES, &set)
                .and_then(parse::<protocol::Policies>)
                .map(|p| {
                    println!("{} policies changed", paint.ok("✓"));
                    show(&p);
                })
        }
    };
    done(result, paint)
}

/// `runix agent list|pause|resume|revoke`.
/// `runix agent logs AGENT --server …`, `runix server logs --server …`: a log the
/// server keeps (of an agent, its own) at `path`.
pub fn print_log(
    path: &str,
    timestamps: bool,
    level: Option<&str>,
    json: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let mut request = http()
        .get(format!("{server}{path}"))
        .header("Authorization", &calls.auth);
    if timestamps {
        request = request.query("timestamps", "true");
    }
    if let Some(level) = level {
        request = request.query("level", level);
    }
    if json {
        request = request.query("format", "jsonl");
    }
    match calls.answer(request.call()) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

pub fn agents(command: crate::AgentCommand, paint: &Paint) -> ExitCode {
    if let crate::AgentCommand::Revoke { agent, yes, .. } = &command
        && !crate::ask::confirm(
            &format!(
                "Revoke the agent {agent}? It is refused from then on, and its jobs go back to the queue."
            ),
            *yes,
        )
    {
        return crate::ask::declined(paint);
    }
    use crate::AgentCommand as C;
    let json = matches!(
        command,
        C::List { json: true, .. } | C::Show { json: true, .. }
    );
    let mut reason = None;
    let (server, token, agent, action) = match command {
        C::List { server, token, .. } => (server, token, None, ""),
        C::Show {
            agent,
            server,
            token,
            ..
        } => (server, token, Some(agent), "show"),
        C::Pause {
            agent,
            server,
            token,
        } => (server, token, Some(agent), "pause"),
        C::Quarantine {
            agent,
            reason: why,
            server,
            token,
        } => {
            reason = why;
            (server, token, Some(agent), "quarantine")
        }
        C::Resume {
            agent,
            server,
            token,
        } => (server, token, Some(agent), "resume"),
        C::Revoke {
            agent,
            server,
            token,
            ..
        } => (server, token, Some(agent), "revoke"),
        _ => return ExitCode::FAILURE,
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = match (agent, action) {
        (None, _) if json => api.get(protocol::AGENTS).and_then(print_json),
        (None, _) => api
            .get(protocol::AGENTS)
            .and_then(parse::<Vec<protocol::AgentView>>)
            .map(|list| {
                if list.is_empty() {
                    println!("no agent");
                }
                for a in &list {
                    println!("{}", agent_line(a));
                }
            }),
        (Some(agent), "show") if json => api.get(&protocol::agent(&agent)).and_then(print_json),
        (Some(agent), "show") => agent_shown(&api, &agent, paint),
        (Some(agent), "revoke") => api
            .delete(&format!("{}/{agent}", protocol::AGENTS))
            .and_then(parse::<protocol::AgentView>)
            .map(|a| {
                println!(
                    "{} {} revoked: refused from now on{}",
                    paint.ok("✓"),
                    a.name,
                    match a.running {
                        0 => String::new(),
                        n => format!(", its {n} job(s) back in the queue"),
                    }
                );
            }),
        (Some(agent), action) => api
            .post(
                &format!("{}/{agent}/{action}", protocol::AGENTS),
                &protocol::SetQuarantine { reason },
            )
            .and_then(parse::<protocol::AgentView>)
            .map(|a| println!("{} {}", paint.ok("✓"), agent_line(&a))),
    };
    done(result, paint)
}

/// `runix agent show`: an agent, its tools and the jobs it ran.
pub(crate) fn agent_shown(api: &Calls, agent: &str, paint: &Paint) -> Result<(), String> {
    api.get(&protocol::agent(agent))
        .and_then(parse::<protocol::AgentDetail>)
        .map(|d| {
            println!("{}", agent_line(&d.agent));
            let tools: Vec<String> = d
                .agent
                .capabilities
                .iter()
                .filter(|c| c.available)
                .map(|c| format!("{} ({})", c.name, c.detail))
                .collect();
            if !tools.is_empty() {
                println!("tools: {}", tools.join(", "));
            }
            let t = &d.totals;
            println!(
                "{} job(s): {} passed, {} failed, {} other, {} running · ran {}",
                t.jobs,
                t.passed,
                t.failed,
                t.other,
                t.running,
                spent(t.busy)
            );
            if d.jobs.is_empty() {
                println!("no job run");
            }
            for j in &d.jobs {
                let word = state_word(&j.state);
                let state = match &j.state {
                    protocol::JobState::Done(s) if s.is_failure() => paint.err(word),
                    protocol::JobState::Done(Status::Passed) => paint.ok(word),
                    _ => word.to_owned(),
                };
                let ran = match (j.started_at, j.ended_at) {
                    (Some(from), Some(to)) => format!(" · {}", spent(to.saturating_sub(from))),
                    _ => String::new(),
                };
                println!(
                    "  #{} {} · {} · {state}{ran}{}",
                    j.pipeline,
                    j.pipeline_name,
                    j.job_id,
                    if j.attempts > 1 {
                        format!(" · attempt {}", j.attempts)
                    } else {
                        String::new()
                    }
                );
            }
        })
}

/// An agent, on one line.
fn agent_line(a: &protocol::AgentView) -> String {
    let mut state = vec![if a.online {
        "online".to_owned()
    } else {
        format!("offline for {}", protocol::ago(a.last_seen))
    }];
    if let Some(clock) = a.clock {
        state.push(format!(
            "clock {} that of the server",
            protocol::clock_said(clock)
        ));
    }
    if let Some(quarantine) = &a.quarantine {
        state.push(quarantine.said());
    }
    if a.paused {
        state.push("paused".into());
    }
    if let Some(group) = &a.group {
        state.push(format!(
            "group {group}{}",
            if a.group_paused { " (paused)" } else { "" }
        ));
    }
    if let Some(why) = &a.noncompliant {
        state.push(format!("not compliant: {why}"));
    }
    if !a.organisations.is_empty() || !a.projects.is_empty() {
        let reserved: Vec<&str> = a
            .organisations
            .iter()
            .chain(&a.projects)
            .map(String::as_str)
            .collect();
        state.push(format!("reserved to {}", reserved.join(", ")));
    }
    if !a.tags.is_empty() {
        state.push(format!("tags {}", a.tags.join(", ")));
    }
    let r = &a.reserved;
    let reserved = runix_scheduler::Taken {
        cpus: r.cpus,
        memory: r.memory,
        disk: r.disk,
        gpus: r.gpus,
    }
    .of_machine(a.cpus, a.memory, a.gpus)
    .map_or(String::new(), |r| format!(" · {r}"));
    // In the units of what is reserved, on the same line.
    let gb = runix_scheduler::size;
    // One that is gone uses nothing any more.
    let machine = a.machine.as_ref().filter(|_| a.online);
    let machine = machine.map_or(String::new(), |m| {
        format!(
            " · memory {} free of {}{} · disk {} free of {}",
            gb(m.memory_available),
            gb(m.memory_total),
            m.load
                .map_or(String::new(), |l| format!(" · load {:.2}", l[0])),
            gb(m.disk_available),
            gb(m.disk_total)
        )
    });
    format!(
        "{} {} · {} {} · {}/{} running{reserved}{machine} · {}",
        a.id,
        a.name,
        a.platform,
        a.architecture,
        a.running,
        a.capacity,
        state.join(", ")
    )
}

/// `runix agent set`.
pub fn agent_set(command: crate::AgentCommand, paint: &Paint) -> ExitCode {
    use crate::AgentSetting as S;
    let crate::AgentCommand::Set {
        agent,
        tags,
        organisations,
        projects,
        group,
        capacity,
        reset,
        server,
        token,
    } = command
    else {
        return ExitCode::FAILURE;
    };
    let given = [
        ("tags", S::Tags, tags.is_some()),
        ("organisations", S::Organisations, organisations.is_some()),
        ("projects", S::Projects, projects.is_some()),
        ("group", S::Group, group.is_some()),
        ("capacity", S::Capacity, capacity.is_some()),
    ];
    if let Some((name, ..)) = given.iter().find(|(_, s, set)| *set && reset.contains(s)) {
        eprintln!(
            "{} --{name} and --reset {name}: one or the other",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    if reset.is_empty() && !given.iter().any(|(_, _, set)| *set) {
        eprintln!(
            "{} nothing to change: --tags, --organisations, --projects, --group, --capacity, or --reset one of them",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    // `none`: an empty list, which is not what the machine registered.
    let list = |given: Option<Vec<String>>, setting: S| match given {
        Some(only) if only.len() == 1 && only[0] == "none" => Some(Some(Vec::new())),
        Some(all) => Some(Some(all)),
        None => reset.contains(&setting).then_some(None),
    };
    let set = protocol::SetAgent {
        tags: list(tags, S::Tags),
        organisations: list(organisations, S::Organisations),
        projects: list(projects, S::Projects),
        group: group
            .map(Some)
            .or_else(|| reset.contains(&S::Group).then_some(None)),
        capacity: capacity
            .map(Some)
            .or_else(|| reset.contains(&S::Capacity).then_some(None)),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = api
        .put(&protocol::agent(&agent), &set)
        .and_then(parse::<protocol::AgentView>)
        .map(|a| println!("{} {}", paint.ok("✓"), agent_line(&a)));
    done(result, paint)
}

/// A runner group, on one line.
fn group_line(g: &protocol::RunnerGroup) -> String {
    let reserved: Vec<&str> = g
        .organisations
        .iter()
        .chain(&g.projects)
        .map(String::as_str)
        .collect();
    format!(
        "{}{} · {} · {} · {}/{} running",
        g.name,
        if g.paused { " · paused" } else { "" },
        if reserved.is_empty() {
            "reserved to nobody".to_owned()
        } else {
            format!("reserved to {}", reserved.join(", "))
        },
        if g.agents.is_empty() {
            "no machine".to_owned()
        } else {
            format!(
                "{} ({} online of {})",
                g.agents.join(", "),
                g.online,
                g.agents.len()
            )
        },
        g.running,
        g.capacity
    )
}

/// `runix agent group …`.
pub fn groups(command: crate::GroupCommand, paint: &Paint) -> ExitCode {
    use crate::GroupCommand as C;
    let (server, token) = match &command {
        C::Set { server, token, .. }
        | C::List { server, token, .. }
        | C::Pause { server, token, .. }
        | C::Resume { server, token, .. }
        | C::Delete { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let path = |name: &str| format!("{}/{name}", protocol::RUNNER_GROUPS);
    let turn =
        |name: &str, to: &str| api.post(&format!("{}/{to}", path(name)), &serde_json::json!({}));
    let changed = match command {
        C::List { json: true, .. } => {
            return done(api.get(protocol::RUNNER_GROUPS).and_then(print_json), paint);
        }
        C::List { .. } => {
            let result = api
                .get(protocol::RUNNER_GROUPS)
                .and_then(parse::<Vec<protocol::RunnerGroup>>)
                .map(|list| {
                    if list.is_empty() {
                        println!("no runner group");
                    }
                    for g in &list {
                        println!("{}", group_line(g));
                    }
                });
            return done(result, paint);
        }
        C::Delete { name, .. } => {
            let result = api
                .delete(&path(&name))
                .and_then(parse::<protocol::RunnerGroup>)
                .map(|g| println!("{} group {} removed", paint.ok("✓"), g.name));
            return done(result, paint);
        }
        C::Set {
            name,
            organisations,
            projects,
            ..
        } => api.put(
            &path(&name),
            &protocol::SetRunnerGroup {
                organisations,
                projects,
            },
        ),
        C::Pause { name, .. } => turn(&name, "pause"),
        C::Resume { name, .. } => turn(&name, "resume"),
    };
    let result = changed
        .and_then(parse::<protocol::RunnerGroup>)
        .map(|g| println!("{} {}", paint.ok("✓"), group_line(&g)));
    done(result, paint)
}

/// `runix team …`.
pub fn teams(command: crate::TeamCommand, paint: &Paint) -> ExitCode {
    if let crate::TeamCommand::Delete { name, yes, .. } = &command
        && !crate::ask::confirm(
            &format!("Remove the team {name}? The tokens of its members are refused from then on."),
            *yes,
        )
    {
        return crate::ask::declined(paint);
    }
    use crate::TeamCommand as C;
    let (server, token) = match &command {
        C::Set { server, token, .. }
        | C::List { server, token, .. }
        | C::Delete { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let members = |m: &[String]| {
        if m.is_empty() {
            "no member".to_owned()
        } else {
            format!("members {}", m.join(", "))
        }
    };
    let result = match command {
        C::Set {
            name,
            role,
            projects,
            ..
        } => {
            let Some(role) = runix_auth::Role::parse(&role) else {
                eprintln!(
                    "{} --role: {}",
                    paint.err("✗"),
                    runix_auth::Role::ALL.map(|r| r.name()).join(", ")
                );
                return ExitCode::FAILURE;
            };
            if let Some(bad) = projects.iter().find(|p| !runix_auth::valid_project(p)) {
                eprintln!(
                    "{} --projects: `{bad}` is not a project: `owner/name`, or `owner/*`",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            }
            api.put(
                &format!("{}/{name}", protocol::TEAMS),
                &runix_auth::SetTeam { role, projects },
            )
            .and_then(parse::<runix_auth::Team>)
            .map(|t| {
                println!(
                    "{} team {} · {}{} · {}",
                    paint.ok("✓"),
                    t.name,
                    t.role,
                    only(&t.projects),
                    members(&t.members)
                );
            })
        }
        C::List { json: true, .. } => api.get(protocol::TEAMS).and_then(print_json),
        C::List { .. } => api
            .get(protocol::TEAMS)
            .and_then(parse::<Vec<runix_auth::Team>>)
            .map(|list| {
                if list.is_empty() {
                    println!("no team");
                }
                for t in list {
                    println!(
                        "{} · {}{} · {} · made by {} {}",
                        t.name,
                        t.role,
                        only(&t.projects),
                        members(&t.members),
                        t.created_by,
                        crate::ago(t.created_at)
                    );
                }
            }),
        C::Delete { name, .. } => api
            .delete(&format!("{}/{name}", protocol::TEAMS))
            .and_then(parse::<runix_auth::Team>)
            .map(|t| {
                println!(
                    "{} team {} removed{}",
                    paint.ok("✓"),
                    t.name,
                    if t.members.is_empty() {
                        String::new()
                    } else {
                        format!(
                            ": the tokens {} are refused from now on",
                            t.members.join(", ")
                        )
                    }
                );
            }),
    };
    done(result, paint)
}

/// `runix project …`.
pub fn projects(command: crate::ProjectCommand, paint: &Paint) -> ExitCode {
    if let crate::ProjectCommand::Delete { name, yes, .. } = &command
        && !crate::ask::confirm(
            &format!("Remove the project {name}? Its pipelines stay."),
            *yes,
        )
    {
        return crate::ask::declined(paint);
    }
    use crate::ProjectCommand as C;
    let (server, token) = match &command {
        C::Create { server, token, .. }
        | C::List { server, token, .. }
        | C::Delete { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let pipelines = |n: usize| match n {
        0 => "no pipeline".to_owned(),
        1 => "1 pipeline".to_owned(),
        n => format!("{n} pipelines"),
    };
    let result = match command {
        C::Create {
            repository,
            description,
            json: as_json,
            ..
        } => api
            .post(
                protocol::PROJECTS,
                &runix_auth::NewProject {
                    repository,
                    description,
                },
            )
            .and_then(parse::<runix_auth::Project>)
            .map(|p| {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&p).unwrap_or_default());
                } else {
                    println!(
                        "{} project {} · {} · {}",
                        paint.ok("✓"),
                        p.name,
                        p.repository,
                        pipelines(p.pipelines)
                    );
                }
            }),
        C::List { json: as_json, .. } => api
            .get(protocol::PROJECTS)
            .and_then(parse::<Vec<runix_auth::Project>>)
            .map(|list| {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&list).unwrap_or_default()
                    );
                    return;
                }
                if list.is_empty() {
                    println!("no project");
                }
                for p in list {
                    println!(
                        "{} · {} · {}{} · made by {} {}",
                        p.name,
                        p.repository,
                        pipelines(p.pipelines),
                        p.description
                            .as_deref()
                            .map(|d| format!(" · {d}"))
                            .unwrap_or_default(),
                        p.created_by,
                        crate::ago(p.created_at)
                    );
                }
            }),
        C::Delete { name, .. } => api
            .delete(&format!(
                "{}/{}",
                protocol::PROJECTS,
                name.trim_matches('/')
            ))
            .and_then(parse::<runix_auth::Project>)
            .map(|p| {
                println!(
                    "{} project {} removed (its pipelines stay)",
                    paint.ok("✓"),
                    p.name
                );
            }),
    };
    done(result, paint)
}

/// ` for acme/app, acme/*` when a token is limited to some projects.
fn only(projects: &[String]) -> String {
    if projects.is_empty() {
        String::new()
    } else {
        format!(" for {}", projects.join(", "))
    }
}

/// `runix artifacts verify`.
#[allow(clippy::too_many_arguments)]
pub fn verify_artifact(
    server: &str,
    token: Option<String>,
    pipeline: u64,
    job: &str,
    name: &str,
    key: Option<String>,
    files: &[PathBuf],
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<(), String> {
        let view: protocol::PipelineView =
            calls.get(&protocol::pipeline(pipeline)).and_then(parse)?;
        let artifact = view
            .jobs
            .iter()
            .find(|j| j.id == job)
            .ok_or_else(|| format!("pipeline #{pipeline} has no job {job}"))?
            .artifacts
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| format!("job {job} of pipeline #{pipeline} kept no artifact {name}"))?;
        let Some(signature) = &artifact.signature else {
            return Err(format!(
                "artifact {name} of {job} (pipeline #{pipeline}) is not signed"
            ));
        };
        let key = match key {
            Some(key) => std::fs::read_to_string(&key)
                .unwrap_or(key)
                .trim()
                .to_lowercase(),
            None => {
                let view: protocol::SigningKeyView =
                    calls.get(protocol::SIGNING_KEY).and_then(parse)?;
                eprintln!(
                    "{} the key comes from the server itself: pass --key with a key you trust",
                    paint.wrap("33", "!")
                );
                view.public_key
            }
        };
        let statement = artifact.statement(
            &view.source.repository,
            &view.source.revision,
            pipeline,
            job,
        );
        runix_secrets::verify(&key, &statement, signature)
            .map_err(|e| format!("artifact {name} of {job}: {e}"))?;
        println!(
            "{} artifact {name} of {job} signed by {}… · commit {} · pipeline #{pipeline} · {} files",
            paint.ok("✓"),
            &key[..key.len().min(16)],
            &view.source.revision[..view.source.revision.len().min(12)],
            artifact.files.len()
        );
        for file in walk_files(files) {
            let sha = runix_artifacts::sha256_of(&file)
                .map_err(|e| format!("{}: {e}", file.display()))?;
            match artifact.files.iter().find(|f| f.sha256 == sha) {
                Some(f) => println!("{} {} is {name}/{}", paint.ok("✓"), file.display(), f.path),
                None => {
                    return Err(format!(
                        "{} is not a file of artifact {name} (sha256 {})",
                        file.display(),
                        &sha[..12]
                    ));
                }
            }
        }
        Ok(())
    })();
    done(result, paint)
}

pub(crate) fn calls(server: &str, token: Option<String>, paint: &Paint) -> Option<Calls> {
    let token = self::token(token, Some(server), paint)?;
    Some(Calls {
        server: server.trim_end_matches('/').to_owned(),
        auth: format!("Bearer {token}"),
    })
}

/// `--json`: the answer of the server as it is, indented, for `jq` and the commands that
/// read it.
fn print_json(text: String) -> Result<(), String> {
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("the server answered no JSON: {e}"))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&value).expect("a JSON value serializes")
    );
    Ok(())
}

pub(crate) fn done(result: Result<(), String>, paint: &Paint) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// Tests as people read them: `3 passed, 1 failed`.
fn tests_text(t: &runix_tests::Summary) -> String {
    let mut parts = vec![format!("{} passed", t.passed)];
    if t.failed > 0 {
        parts.push(format!("{} failed", t.failed));
    }
    if t.skipped > 0 {
        parts.push(format!("{} skipped", t.skipped));
    }
    parts.join(", ")
}

fn print_comparison(c: &protocol::ReleaseComparison, paint: &Paint) {
    let (a, b) = (&c.from, &c.to);
    println!(
        "{} → {}",
        paint.wrap("1", &a.version),
        paint.wrap("1", &b.version)
    );
    let commit = |s: &protocol::Side| {
        format!(
            "{} ({}pipeline #{})",
            &s.commit[..s.commit.len().min(12)],
            s.branch
                .as_deref()
                .map(|b| format!("{b}, "))
                .unwrap_or_default(),
            s.pipeline
        )
    };
    println!("  commit     {} → {}", commit(a), commit(b));
    if a.repository != b.repository {
        println!("  repository {} → {}", a.repository, b.repository);
    }
    println!(
        "  tests      {} → {}",
        tests_text(&a.tests),
        tests_text(&b.tests)
    );
    let packages = |s: &protocol::Side| {
        s.packages
            .map_or("no SBOM".to_owned(), |n| format!("{n} packages"))
    };
    println!("  SBOM       {} → {}", packages(a), packages(b));
    let runs = |s: &protocol::Side| {
        if s.environments.is_empty() {
            "nowhere".to_owned()
        } else {
            s.environments.join(", ")
        }
    };
    println!("  runs in    {} → {}", runs(a), runs(b));
    let mark = |change: protocol::Change| match change {
        protocol::Change::Added => paint.ok("+"),
        protocol::Change::Removed => paint.err("-"),
        protocol::Change::Changed => paint.wrap("33", "~"),
    };
    let count = |change| c.files.iter().filter(|f| f.change == change).count();
    println!(
        "files: {} changed, {} added, {} removed, {} the same",
        count(protocol::Change::Changed),
        count(protocol::Change::Added),
        count(protocol::Change::Removed),
        c.same_files
    );
    let file = |side: &Option<(String, u64)>| {
        side.as_ref()
            .map(|(sha, size)| format!("{} {size} B", &sha[..sha.len().min(12)]))
            .unwrap_or_default()
    };
    for f in &c.files {
        match f.change {
            protocol::Change::Changed => println!(
                "  {} {}  {} → {}",
                mark(f.change),
                f.name,
                file(&f.before),
                file(&f.after)
            ),
            protocol::Change::Added => {
                println!("  {} {}  {}", mark(f.change), f.name, file(&f.after))
            }
            protocol::Change::Removed => {
                println!("  {} {}  {}", mark(f.change), f.name, file(&f.before))
            }
        }
    }
    if !c.jobs.is_empty() {
        println!("jobs:");
        let job = |side: &Option<(String, runix_tests::Summary)>| {
            side.as_ref()
                .map(|(result, tests)| format!("{result} ({})", tests_text(tests)))
                .unwrap_or_else(|| "absent".to_owned())
        };
        for j in &c.jobs {
            println!(
                "  {} {}  {} → {}",
                mark(j.change),
                j.id,
                job(&j.before),
                job(&j.after)
            );
        }
    }
    if !c.tools.is_empty() {
        println!("tools:");
        for t in &c.tools {
            println!(
                "  {} {}  {} → {}",
                mark(t.change),
                t.name,
                t.before.as_deref().unwrap_or("absent"),
                t.after.as_deref().unwrap_or("absent")
            );
        }
    }
    // The commits between, when this clone has both.
    if a.commit != b.commit {
        let log = std::process::Command::new("git")
            .args([
                "log",
                "--max-count=50",
                "--format=%h %s",
                &format!("{}..{}", a.commit, b.commit),
            ])
            .stderr(std::process::Stdio::null())
            .output();
        if let Some(out) = log.ok().filter(|o| o.status.success()) {
            let lines: Vec<&str> = std::str::from_utf8(&out.stdout)
                .unwrap_or_default()
                .lines()
                .collect();
            println!("commits: {} (from this clone)", lines.len());
            for line in lines {
                println!("  {line}");
            }
        }
    }
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(text: String) -> Result<T, String> {
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// `runix env …`.
pub fn env(command: crate::EnvCommand, paint: &Paint) -> ExitCode {
    use crate::EnvCommand as C;
    let (server, token) = match &command {
        C::Set { server, token, .. }
        | C::List { server, token, .. }
        | C::Previews { server, token, .. }
        | C::Show { server, token, .. }
        | C::Lock { server, token, .. }
        | C::Unlock { server, token, .. }
        | C::Rollback { server, token, .. }
        | C::Approve { server, token, .. }
        | C::Cancel { server, token, .. }
        | C::Incidents { server, token, .. }
        | C::Acknowledge { server, token, .. }
        | C::Resolve { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(api) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let locking = matches!(command, C::Lock { .. });
    let approving = matches!(command, C::Approve { .. });
    let resolving = matches!(command, C::Resolve { .. });
    let result = match command {
        C::Set {
            name,
            deploy,
            plugin,
            inputs,
            secrets,
            files,
            verify,
            docker,
            publish,
            ssh,
            ssh_key,
            ssh_known_hosts,
            kubernetes,
            image,
            namespace,
            container,
            rollout_timeout,
            kubeconfig,
            service,
            user_service,
            check,
            check_timeout,
            strategy,
            instances,
            waves,
            after,
            window,
            runner,
            stop,
            switch,
            approval,
            published_only,
            auto_rollback,
            preview,
            ..
        } => {
            let crate::PreviewArgs {
                preview_url,
                preview_destroy,
                preview_expires,
                preview_services,
                preview_tests,
                preview_report,
            } = *preview;
            let mut services = Vec::new();
            for text in &preview_services {
                match runix_deploy::PreviewService::parse(text) {
                    Ok(s) => services.push(s),
                    Err(e) => {
                        eprintln!("{} --preview-service {text}: {e}", paint.err("✗"));
                        return ExitCode::FAILURE;
                    }
                }
            }
            let expires = match preview_expires
                .as_deref()
                .map(runix_workflow::units::parse_duration)
                .transpose()
            {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("{} --preview-expires: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            let preview = preview_url.map(|url| runix_deploy::Preview {
                url,
                destroy: preview_destroy.unwrap_or_default(),
                expires,
                services,
                tests: preview_tests,
                report: preview_report,
            });
            let mut given = std::collections::BTreeMap::new();
            for input in &inputs {
                let Some((key, value)) = input.split_once('=') else {
                    eprintln!("{} --input {input}: KEY=VALUE", paint.err("✗"));
                    return ExitCode::FAILURE;
                };
                given.insert(key.trim().to_owned(), value.to_owned());
            }
            let Some(strategy) = runix_deploy::Strategy::parse(&strategy) else {
                eprintln!(
                    "{} strategy: rolling, blue-green, canary, recreate or progressive",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            };
            let waves = match waves.as_deref().map(runix_deploy::parse_waves).transpose() {
                Ok(w) => w.unwrap_or_default(),
                Err(e) => {
                    eprintln!("{} --waves: {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            let docker = docker.map(|image| runix_deploy::Docker { image, publish });
            let instances = instances.unwrap_or(if ssh.is_empty() {
                1
            } else {
                u32::try_from(ssh.len()).unwrap_or(u32::MAX)
            });
            let seconds = |option: &str, given: Option<String>| {
                let read = given.as_deref().map(runix_workflow::units::parse_duration);
                read.transpose()
                    .map_err(|e| eprintln!("{} {option}: {e}", paint.err("✗")))
            };
            let (Ok(timeout), Ok(check_timeout)) = (
                seconds("--rollout-timeout", rollout_timeout),
                seconds("--check-timeout", check_timeout),
            ) else {
                return ExitCode::FAILURE;
            };
            let service = service.map(|unit| runix_deploy::Service {
                unit,
                user: user_service,
            });
            let kubernetes = kubernetes.map(|deployment| runix_deploy::Kubernetes {
                deployment,
                namespace,
                container,
                image: image.unwrap_or_default(),
                timeout,
                kubeconfig,
            });
            let ssh = (!ssh.is_empty()).then_some(runix_deploy::Ssh {
                hosts: ssh,
                key: ssh_key,
                known_hosts: ssh_known_hosts,
            });
            let env = runix_deploy::Environment {
                name: name.clone(),
                strategy,
                instances,
                waves,
                deploy: deploy.unwrap_or_default(),
                verify,
                docker,
                ssh,
                kubernetes,
                service,
                check,
                check_timeout,
                stop,
                switch,
                runner,
                approval,
                locked: false,
                published_only,
                auto_rollback,
                active: None,
                slot: None,
                preview,
                plugin,
                inputs: given,
                after,
                window,
                secrets,
                files,
            };
            let waves = if strategy == runix_deploy::Strategy::Progressive {
                format!(
                    " · waves {}",
                    env.waves()
                        .iter()
                        .map(|w| w.len().to_string())
                        .collect::<Vec<_>>()
                        .join(" + ")
                )
            } else {
                String::new()
            };
            api.put(&protocol::environment(&name), &env).map(|_| {
                println!(
                    "{} environment {name} · {} · {instances} instances{waves}",
                    paint.ok("✓"),
                    strategy.name()
                );
            })
        }
        C::List { json: true, .. } => api.get(protocol::ENVIRONMENTS).and_then(print_json),
        C::List { .. } => api
            .get(protocol::ENVIRONMENTS)
            .and_then(parse::<Vec<runix_deploy::Environment>>)
            .map(|list| {
                if list.is_empty() {
                    println!("no environment");
                }
                for e in list {
                    println!(
                        "{} · {} · {} · runs {}{}",
                        e.name,
                        e.strategy.name(),
                        crate::plural(e.instances as usize, "instance"),
                        e.active.as_deref().unwrap_or("nothing"),
                        if e.locked {
                            paint.wrap("33", " · locked")
                        } else {
                            String::new()
                        }
                    );
                }
            }),
        C::Previews { json: true, .. } => api.get(protocol::PREVIEWS).and_then(print_json),
        C::Previews { .. } => api
            .get(protocol::PREVIEWS)
            .and_then(parse::<Vec<runix_deploy::PreviewView>>)
            .map(|list| {
                if list.is_empty() {
                    println!("no preview");
                }
                for p in list {
                    use runix_deploy::DeploymentState as S;
                    let state = match (p.kind, p.state) {
                        (runix_deploy::Kind::Preview, S::Succeeded) => paint.ok("deployed"),
                        (runix_deploy::Kind::Teardown, S::Running) => {
                            paint.wrap("36", "being destroyed")
                        }
                        (runix_deploy::Kind::Teardown, _) => paint.err("not destroyed"),
                        (_, S::Running) => paint.wrap("36", "deploying"),
                        (_, S::WaitingApproval) => paint.wrap("33", "waiting for approval"),
                        _ => paint.err("failed"),
                    };
                    let short: String = p.commit.chars().take(12).collect();
                    let e2e = match &p.e2e {
                        Some(e) if e.passed => format!(" · {}", paint.ok("end-to-end tests passed")),
                        Some(e) if e.failed.is_empty() => {
                            format!(" · {}", paint.err("end-to-end tests failed"))
                        }
                        Some(e) => format!(
                            " · {}",
                            paint.err(&format!(
                                "end-to-end tests failed ({} of {})",
                                e.failed.len(),
                                e.tests
                            ))
                        ),
                        None => String::new(),
                    };
                    println!(
                        "#{} · {} · {} at {short} · {state}{e2e}{}",
                        p.pull_request,
                        p.environment,
                        p.url,
                        p.expires_at
                            .map(|at| paint.dim(&format!(" · expires {}", crate::within(at))))
                            .unwrap_or_default()
                    );
                }
            }),
        C::Show {
            name, json: true, ..
        } => api.get(&protocol::environment(&name)).and_then(print_json),
        C::Show { name, .. } => api
            .get(&protocol::environment(&name))
            .and_then(parse::<runix_deploy::EnvironmentView>)
            .map(|v| {
                println!(
                    "{} · runs {}{}",
                    v.environment.name,
                    v.environment.active.as_deref().unwrap_or("nothing"),
                    if v.environment.locked {
                        " · locked"
                    } else {
                        ""
                    }
                );
                let e = &v.environment;
                if !e.after.is_empty() || e.window.is_some() {
                    let mut conditions = Vec::new();
                    if !e.after.is_empty() {
                        conditions.push(format!("after {}", e.after.join(", ")));
                    }
                    if let Some(w) = &e.window {
                        conditions.push(format!("within {w} (UTC)"));
                    }
                    println!("  deploys {}", conditions.join(" · "));
                }
                if let Some(docker) = &e.docker {
                    let ports = if docker.publish.is_empty() {
                        String::new()
                    } else {
                        format!(" · ports {}", docker.publish.join(", "))
                    };
                    println!(
                        "  Docker containers of {}:VERSION, runix-{}-N{ports}",
                        docker.image, e.name
                    );
                }
                if let Some(service) = &e.service {
                    println!(
                        "  a service of systemd{}: {}, restarted once the version is in place",
                        if service.user { " (of the user)" } else { "" },
                        service.unit
                    );
                }
                if let Some(k) = &e.kubernetes {
                    println!(
                        "  Kubernetes: deployment/{} in {} takes {}:VERSION ({}) · rollout within {} s{}",
                        k.deployment,
                        k.namespace.as_deref().unwrap_or("default"),
                        k.image,
                        k.container
                            .as_deref()
                            .map(|c| format!("container {c}"))
                            .unwrap_or_else(|| "every container".to_owned()),
                        k.timeout.unwrap_or(runix_deploy::Kubernetes::TIMEOUT),
                        k.kubeconfig
                            .as_deref()
                            .map(|c| format!(" · kubeconfig {c}"))
                            .unwrap_or_default()
                    );
                }
                if let Some(ssh) = &e.ssh {
                    let mut trust = Vec::new();
                    if let Some(key) = &ssh.key {
                        trust.push(format!("key {key}"));
                    }
                    trust.push(match &ssh.known_hosts {
                        Some(known) => format!("known hosts {known}"),
                        None => "servers trusted the first time".to_owned(),
                    });
                    println!(
                        "  on servers through ssh: {} · {}",
                        ssh.hosts.join(", "),
                        trust.join(" · ")
                    );
                }
                if let Some(files) = &e.files {
                    println!("  the files of the release, in {files}/");
                }
                if let Some(verify) = &e.verify {
                    println!("  verified first by `{verify}`");
                }
                if let Some(p) = &e.preview {
                    println!("  previews at {}", p.url);
                    for s in &p.services {
                        println!(
                            "  service of each preview: {} ({}{})",
                            s.name,
                            s.image,
                            s.port.map(|p| format!(", port {p}")).unwrap_or_default()
                        );
                    }
                    if let Some(tests) = &p.tests {
                        println!(
                            "  each preview tested end to end by `{tests}`{}",
                            p.report
                                .as_deref()
                                .map(|r| format!(" (report {r})"))
                                .unwrap_or_default()
                        );
                    }
                }
                for d in &v.journal {
                    println!("  {}", deployment_line(d, paint));
                }
            }),
        C::Lock { name, .. } | C::Unlock { name, .. } => {
            let action = if locking { "lock" } else { "unlock" };
            api.post(&format!("{}/{action}", protocol::environment(&name)), &())
                .map(|_| println!("{} {name} {action}ed", paint.ok("✓")))
        }
        C::Rollback { name, .. } => api
            .post(&format!("{}/rollback", protocol::environment(&name)), &())
            .and_then(parse::<runix_deploy::DeploymentView>)
            .map(|v| println!("{}", deployment_line(&v.deployment, paint))),
        C::Incidents { json: true, .. } => api.get(protocol::INCIDENTS).and_then(print_json),
        C::Incidents { all, .. } => api
            .get(protocol::INCIDENTS)
            .and_then(parse::<Vec<runix_deploy::Incident>>)
            .map(|list| {
                let shown: Vec<&runix_deploy::Incident> =
                    list.iter().filter(|i| all || i.is_open()).collect();
                if shown.is_empty() {
                    println!("{} no incident open", paint.ok("✓"));
                }
                for i in shown {
                    print_incident(i, paint);
                }
            }),
        C::Acknowledge { incident, note, .. } | C::Resolve { incident, note, .. } => {
            let action = if resolving { "resolve" } else { "acknowledge" };
            api.post(
                &format!("{}/{action}", protocol::incident(incident)),
                &runix_deploy::IncidentNote { note },
            )
            .and_then(parse::<runix_deploy::Incident>)
            .map(|i| print_incident(&i, paint))
        }
        C::Approve { deployment, .. } | C::Cancel { deployment, .. } => {
            let action = if approving { "approve" } else { "cancel" };
            api.post(
                &format!("{}/{action}", protocol::deployment(deployment)),
                &(),
            )
            .and_then(parse::<runix_deploy::DeploymentView>)
            .map(|v| println!("{}", deployment_line(&v.deployment, paint)))
        }
    };
    done(result, paint)
}

/// An incident and its timeline.
fn print_incident(i: &runix_deploy::Incident, paint: &Paint) {
    let state = match i.state {
        runix_deploy::IncidentState::Open => paint.err("open"),
        runix_deploy::IncidentState::Acknowledged => paint.wrap("33", "acknowledged"),
        runix_deploy::IncidentState::Resolved => paint.ok("resolved"),
    };
    println!(
        "incident #{} · {} · {} · {}{}",
        i.id,
        i.environment,
        i.version,
        state,
        i.from
            .as_deref()
            .map(|f| format!(" · it ran {f} before"))
            .unwrap_or_default()
    );
    for e in &i.timeline {
        println!(
            "  {} {}{}",
            paint.dim(&utc(e.at)),
            e.what,
            e.by.as_deref()
                .map(|b| format!(" · by {b}"))
                .unwrap_or_default()
        );
    }
}

/// `runix deploy VERSION --to ENV`.
pub fn deploy(
    version: &str,
    to: &str,
    server: &str,
    token: Option<String>,
    wait: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(api) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let started = api
        .post(
            &format!("{}/deploy", protocol::environment(to)),
            &runix_deploy::DeployRequest {
                version: version.to_owned(),
            },
        )
        .and_then(parse::<runix_deploy::DeploymentView>);
    let view = match started {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    println!("{}", deployment_line(&view.deployment, paint));
    for change in &view.changes {
        println!("  {}", paint.dim(change));
    }
    if !wait {
        return ExitCode::SUCCESS;
    }
    use runix_deploy::DeploymentState as S;
    let mut last = view.deployment.state;
    let mut waiting = Waiting::on(&api.server, api.auth.clone(), paint);
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let now = match waiting.ask::<runix_deploy::DeploymentView>(
            &protocol::deployment(view.deployment.id),
            &format!("deployment #{}", view.deployment.id),
        ) {
            Ok(Some(v)) => v.deployment,
            Ok(None) => continue,
            Err(code) => return code,
        };
        if now.state != last {
            println!("{}", deployment_line(&now, paint));
            last = now.state;
        }
        match now.state {
            S::Succeeded => return ExitCode::SUCCESS,
            S::Failed | S::Cancelled => {
                // A rollback that followed, if any.
                if let Ok(env) = api
                    .get(&protocol::environment(to))
                    .and_then(parse::<runix_deploy::EnvironmentView>)
                    && let Some(back) = env.journal.iter().find(|d| d.rolls_back == Some(now.id))
                {
                    println!("{}", deployment_line(back, paint));
                }
                return ExitCode::FAILURE;
            }
            S::Running | S::WaitingApproval => {}
        }
    }
}

/// The faults there are, as they are asked for.
const FAULTS_SAID: &str = "  machine offline|unhealthy|quarantine|crash|reboot NAME
  network latency [--ms 500] · network loss [--percent 20] · network partition NAME...
  job fail [--code 1]|timeout|oom|denied|disk-full|offline --job NAME
  storage disk-full|unavailable · cache unavailable · registry unavailable
  database unavailable · api failure [--percent 100] · scheduler stopped · server crash
  clear · list
(--duration 30s: it ends by itself)";

/// A fault in force, on one line.
pub(crate) fn fault_line(f: &protocol::Fault) -> String {
    format!(
        "#{} {:?}{}{}{}{}",
        f.id,
        f.kind,
        f.target
            .as_ref()
            .map(|t| format!(" {t}"))
            .unwrap_or_default(),
        f.ms.map(|m| format!(" {m} ms")).unwrap_or_default(),
        f.code.map(|c| format!(" exit {c}")).unwrap_or_default(),
        f.percent.map(|p| format!(" {p} %")).unwrap_or_default()
    )
}

/// `runix lab fault …`, as RUNIX LAB writes it: `machine offline NAME`, `machine
/// unhealthy NAME`, `network latency`, `job timeout --job NAME`, `job fail --job NAME`,
/// `storage disk-full`, `clear`, `list`.
#[allow(clippy::too_many_arguments)]
pub fn lab_fault(
    words: &[String],
    job: Option<String>,
    ms: Option<u64>,
    code: Option<i32>,
    percent: Option<u8>,
    duration: Option<String>,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    use protocol::FaultKind as K;
    let Some(api) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let request = |kind, target: Option<String>| protocol::FaultRequest {
        kind,
        target,
        ms,
        code,
        percent,
        duration: duration.clone(),
    };
    let request = match words.as_slice() {
        ["clear"] => {
            return done(
                api.answer(
                    http()
                        .delete(format!("{}{}", api.server, protocol::FAULTS))
                        .header("Authorization", &api.auth)
                        .call(),
                )
                .map(|_| println!("{} every fault cleared", paint.ok("✓"))),
                paint,
            );
        }
        ["list"] => {
            return done(
                api.get(protocol::FAULTS)
                    .and_then(parse::<Vec<protocol::Fault>>)
                    .map(|list| {
                        if list.is_empty() {
                            println!("no fault");
                        }
                        for f in list {
                            println!("{}", fault_line(&f));
                        }
                    }),
                paint,
            );
        }
        ["machine", "offline", name] => request(K::MachineOffline, Some(name.to_string())),
        ["machine", "unhealthy", name] => request(K::MachineUnhealthy, Some(name.to_string())),
        ["network", "latency"] => request(K::NetworkLatency, None),
        ["job", "timeout"] => request(K::JobTimeout, job.clone()),
        ["job", "fail"] => request(K::JobFail, job.clone()),
        ["storage", "disk-full"] => request(K::DiskFull, None),
        ["machine", "quarantine", name] => request(K::MachineQuarantine, Some(name.to_string())),
        ["network", "partition", names @ ..] if !names.is_empty() => {
            // Each on its own: what is on the other side is not heard.
            let result = names.iter().try_for_each(|name| {
                api.post(
                    protocol::FAULTS,
                    &request(K::MachineOffline, Some(name.to_string())),
                )
                .and_then(parse::<protocol::Fault>)
                .map(|f| println!("{} {}", paint.wrap("33", "⚡"), fault_line(&f)))
            });
            return done(result, paint);
        }
        ["network", "loss"] => request(K::NetworkLoss, None),
        ["job", "oom"] => request(K::JobOutOfMemory, job.clone()),
        ["job", "denied"] => request(K::JobPermissionDenied, job.clone()),
        ["job", "disk-full"] => request(K::JobDiskFull, job.clone()),
        ["job", "offline"] => request(K::JobOffline, job.clone()),
        ["storage", "unavailable"] => request(K::StorageUnavailable, None),
        ["cache", "unavailable"] => request(K::CacheUnavailable, None),
        ["registry", "unavailable"] => request(K::RegistryUnavailable, None),
        ["database", "unavailable"] => request(K::DatabaseUnavailable, None),
        ["api", "failure"] => request(K::ApiFailure, None),
        ["scheduler", "stopped"] => request(K::SchedulerStopped, None),
        _ => {
            eprintln!("{} a fault is one of:\n{FAULTS_SAID}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    done(
        api.post(protocol::FAULTS, &request)
            .and_then(parse::<protocol::Fault>)
            .map(|f| {
                println!(
                    "{} fault #{} injected: {:?}{}{}",
                    paint.wrap("33", "⚡"),
                    f.id,
                    f.kind,
                    f.target.map(|t| format!(" {t}")).unwrap_or_default(),
                    f.until
                        .map(|_| format!(" for {}", duration.clone().unwrap_or_default()))
                        .unwrap_or_else(|| " until cleared".into())
                );
            }),
        paint,
    )
}

/// An agent for files: no limit on how long a transfer takes, only on connecting and on the
/// silence of the server.
fn transfers() -> ureq::Agent {
    let silent = Some(Duration::from_secs(120));
    ureq::Agent::config_builder()
        .tls_config(runix_runner::tls::config().unwrap_or_default())
        .user_agent(USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_per_read(silent)
        .timeout_per_write(silent)
        .http_status_as_error(false)
        .build()
        .into()
}

/// `runix package push|pull|list`.
pub fn package(command: crate::PackageCommand, paint: &Paint) -> ExitCode {
    use crate::PackageCommand as C;
    let (server, token) = match &command {
        C::Push { server, token, .. }
        | C::Pull { server, token, .. }
        | C::List { server, token, .. } => (server.clone(), token.clone()),
    };
    let Some(calls) = calls(&server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let base = format!("{}/registry/generic", calls.server);
    let result = match command {
        C::Push {
            package,
            version,
            files,
            ..
        } => files.iter().try_for_each(|path| {
            let stored = send_file(&calls, &package, &version, path)?;
            println!(
                "{} {package} {version} {} · {} bytes · sha256 {}",
                paint.ok("✓"),
                stored.file,
                stored.size,
                stored.sha256
            );
            Ok(())
        }),
        C::Pull {
            package,
            version,
            file,
            output,
            ..
        } => (|| {
            named(&package, &version, &file)?;
            let target = output.unwrap_or_else(|| PathBuf::from(&file));
            let got = fetch(
                &calls,
                &format!("{base}/{package}/{version}/{file}"),
                &target,
            )?;
            println!(
                "{} {} · sha256 {got} checked",
                paint.ok("✓"),
                target.display()
            );
            Ok(())
        })(),
        C::List { package, json, .. } => (|| {
            let path = match &package {
                Some(p) => format!("/registry/generic/{p}"),
                None => "/registry/generic/".to_owned(),
            };
            let text = calls.get(&path)?;
            if json {
                println!("{text}");
                return Ok(());
            }
            let packages: Vec<runix_registry::generic::Package> = match package {
                Some(_) => vec![parse(text)?],
                None => parse(text)?,
            };
            if packages.is_empty() {
                println!("no package");
            }
            for p in packages {
                println!("{}", paint.wrap("1", &p.package));
                for v in p.versions {
                    println!("  {}", v.version);
                    for f in v.files {
                        println!(
                            "    {}  {} bytes  sha256 {}  by {} · {}",
                            f.file,
                            f.size,
                            f.sha256,
                            f.by,
                            utc(f.at)
                        );
                    }
                }
            }
            Ok(())
        })(),
    };
    done(result, paint)
}

/// Whether the names are those a generic package may have, before they go in an address.
fn named(package: &str, version: &str, file: &str) -> Result<(), String> {
    use runix_registry::generic::{valid_file, valid_package, valid_version};
    for (kind, name, valid, more) in [
        ("package", package, valid_package(package), ""),
        ("version", version, valid_version(version), " or `+`"),
        ("file", file, valid_file(file), ", `+` or `~`"),
    ] {
        if !valid {
            return Err(format!(
                "`{name}` is not a name of a {kind}: ASCII letters, digits, `.`, `_`, `-`{more}, a letter or a digit first"
            ));
        }
    }
    Ok(())
}

/// Puts the file `path` in a version of a generic package, under its own name.
pub(crate) fn send_file(
    calls: &Calls,
    package: &str,
    version: &str,
    path: &Path,
) -> Result<runix_registry::generic::Stored, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("{}: not a file name", path.display()))?;
    named(package, version, name)?;
    let url = format!(
        "{}/registry/generic/{package}/{version}/{name}",
        calls.server
    );
    let unread = |e: std::io::Error| format!("{}: {e}", path.display());
    let agent = transfers();
    let sha = runix_artifacts::sha256_of(path).map_err(unread)?;
    let mut waits = [1, 3, 10].into_iter();
    let mut cut = false;
    loop {
        // Asked first: a file already there is never sent again (the server refuses it
        // before reading it, and the upload of a large one would be cut).
        let there = agent.head(&url).header("Authorization", &calls.auth);
        let sent = match there.call() {
            // Its answer was cut, not the file.
            Ok(there) if there.status() == 200 && !cut => {
                return Err(format!(
                    "{package} {version} already has {name}: a file is never replaced"
                ));
            }
            Ok(there) if there.status() == 200 => {
                let kept = there.headers().get("x-checksum-sha256");
                if kept.and_then(|v| v.to_str().ok()) != Some(&sha) {
                    return Err(format!(
                        "{package} {version} already has another {name}: a file is never replaced"
                    ));
                }
                let path = format!("/registry/generic/{package}");
                let all: runix_registry::generic::Package = calls.get(&path).and_then(parse)?;
                let stored = all.versions.into_iter().filter(|v| v.version == version);
                return stored
                    .flat_map(|v| v.files)
                    .find(|f| f.file == name)
                    .ok_or_else(|| format!("{name} was sent, and is not there any more"));
            }
            Ok(_) => agent
                .put(&url)
                .header("Authorization", &calls.auth)
                .header("X-Checksum-Sha256", &sha)
                .send(std::fs::File::open(path).map_err(unread)?),
            Err(e) => Err(e),
        };
        match (sent, waits.next()) {
            // Cut on its way: it is sent again.
            (Err(ureq::Error::Io(_) | ureq::Error::Protocol(_)), Some(wait)) => {
                cut = true;
                std::thread::sleep(Duration::from_secs(wait));
            }
            (sent, _) => return parse(calls.answer(sent)?),
        }
    }
}

/// A file of the generic registry written to `target` only once its SHA-256 is the
/// one the server keeps (beside it first); that SHA-256.
pub(crate) fn fetch(calls: &Calls, url: &str, target: &Path) -> Result<String, String> {
    let agent = transfers();
    let mut r = agent
        .get(url)
        .header("Authorization", &calls.auth)
        .call()
        .map_err(|e| format!("cannot reach {}: {e}", calls.server))?;
    if r.status() != 200 {
        return Err(format!(
            "refused ({}): {}",
            r.status().as_u16(),
            runix_runner::refusal(&mut r)
        ));
    }
    let expected = r
        .headers()
        .get("x-checksum-sha256")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .ok_or("the server gave no SHA-256")?;
    // Unknown: whatever comes is all of it.
    let size = r.headers().get("content-length");
    let size = size.and_then(|v| v.to_str().ok()?.parse().ok());
    let mut from = GoingOn::new(&agent, calls, url, r, size.unwrap_or(0));
    let part = target.with_extension("part");
    let written = (|| {
        let mut out = std::fs::File::create(&part)?;
        std::io::copy(&mut from, &mut out)?;
        out.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(format!("{}: {e}", target.display()));
    }
    let got = runix_artifacts::sha256_of(&part).map_err(|e| e.to_string())?;
    if got != expected {
        let _ = std::fs::remove_file(&part);
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        return Err(format!(
            "{name} arrived as {got}, not the {expected} the server keeps: not written"
        ));
    }
    std::fs::rename(&part, target).map_err(|e| format!("{}: {e}", target.display()))?;
    Ok(got)
}

/// A version as numbers (`1.2.3`, `v1.2.3`, `1.2`), to compare; none for another form
/// (`nightly`), which is never taken for newer.
pub(crate) fn version_numbers(version: &str) -> Option<Vec<u64>> {
    let version = version.strip_prefix('v').unwrap_or(version);
    let numbers: Option<Vec<u64>> = version.split('.').map(|n| n.parse().ok()).collect();
    numbers.filter(|n| !n.is_empty() && n.len() <= 4)
}

/// The file of runix for this machine in the generic registry: `runix-OS-ARCH`.
pub(crate) fn update_file() -> String {
    format!(
        "runix-{}-{}{}",
        std::env::consts::OS,
        runix_workflow::normalize_arch(std::env::consts::ARCH),
        std::env::consts::EXE_SUFFIX
    )
}

/// `runix update`: the newest version of runix the server keeps for this machine, put
/// in place of this binary once checked; the old one back if the new one does not run.
pub fn update(server: &str, token: Option<String>, check: bool, paint: &Paint) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<(), String> {
        let current = env!("CARGO_PKG_VERSION");
        let file = update_file();
        let package: runix_registry::generic::Package = match calls.get("/registry/generic/runix") {
            Ok(text) => parse(text)?,
            Err(e) if e.starts_with("refused (404)") => {
                println!(
                    "{} runix {current} · {} keeps no version of runix (the generic package runix)",
                    paint.ok("✓"),
                    calls.server
                );
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let newest = package
            .versions
            .iter()
            .filter(|v| v.files.iter().any(|f| f.file == file))
            .filter_map(|v| Some((version_numbers(&v.version)?, v)))
            .max_by(|(a, _), (b, _)| a.cmp(b));
        let mine = version_numbers(current).unwrap_or_default();
        let Some((_, version)) = newest.filter(|(n, _)| *n > mine) else {
            println!(
                "{} runix {current} is up to date: no newer version for {file} on {}",
                paint.ok("✓"),
                calls.server
            );
            return Ok(());
        };
        if check {
            println!(
                "{} runix {} is on {} (this one: {current}): runix update installs it",
                paint.wrap("33", "↑"),
                version.version,
                calls.server
            );
            return Ok(());
        }
        let binary = std::env::current_exe().map_err(|e| e.to_string())?;
        let new = binary.with_file_name(format!(".{file}.{}", std::process::id()));
        let sha = fetch(
            &calls,
            &format!(
                "{}/registry/generic/runix/{}/{file}",
                calls.server, version.version
            ),
            &new,
        )?;
        let old =
            binary.with_file_name(format!(".runix-{current}{}", std::env::consts::EXE_SUFFIX));
        let swap = (|| -> std::io::Result<()> {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&binary)?.permissions().mode();
                std::fs::set_permissions(&new, std::fs::Permissions::from_mode(mode | 0o111))?;
            }
            // The running binary is moved aside (Windows lets it be renamed, not
            // replaced), then the new one takes its name.
            std::fs::rename(&binary, &old)?;
            if let Err(e) = std::fs::rename(&new, &binary) {
                let _ = std::fs::rename(&old, &binary);
                return Err(e);
            }
            Ok(())
        })();
        if let Err(e) = swap {
            let _ = std::fs::remove_file(&new);
            return Err(format!("{}: {e}", binary.display()));
        }
        // It must run: otherwise the old one comes back.
        let runs = std::process::Command::new(&binary)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !runs {
            let _ = std::fs::remove_file(&binary);
            let _ = std::fs::rename(&old, &binary);
            return Err(format!(
                "runix {} from {} does not run here: runix {current} kept",
                version.version, calls.server
            ));
        }
        let _ = std::fs::remove_file(&old);
        println!(
            "{} runix {current} → {} · {file} · sha256 {sha} checked · {}",
            paint.ok("✓"),
            version.version,
            binary.display()
        );
        Ok(())
    })();
    done(result, paint)
}

/// `runix efficiency`: runner cost and efficiency over a period.
pub fn efficiency(
    server: &str,
    token: Option<String>,
    since: &str,
    until: Option<&str>,
    rates: &[String],
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_runner::efficiency::{human, rate, report};
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<(), String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let since = moment(since, now).map_err(|e| format!("--since: {e}"))?;
        let until = match until {
            Some(u) => moment(u, now).map_err(|e| format!("--until: {e}"))?,
            None => now + 1,
        };
        if until <= since {
            return Err("--until is not after --since".into());
        }
        let rates = rates
            .iter()
            .map(|r| {
                let (name, value) = r
                    .rsplit_once('=')
                    .ok_or_else(|| format!("--rate `{r}`: RUNNER=COST_PER_MINUTE"))?;
                let value: f64 = value
                    .trim()
                    .parse()
                    .ok()
                    .filter(|v: &f64| v.is_finite() && *v >= 0.0)
                    .ok_or_else(|| format!("--rate `{r}`: the cost of a minute is a number"))?;
                Ok((name.trim().to_owned(), value))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let pipelines = calls.pipelines_since(since)?;
        let r = report(&pipelines, since * 1000, until * 1000);
        let cost = |busy_ms: u64, runner: &str| {
            rate(&rates, runner).map(|per_minute| busy_ms as f64 / 60_000.0 * per_minute)
        };
        let costs: Vec<(String, Option<f64>)> = r
            .by_runner
            .iter()
            .map(|u| (u.name.clone(), cost(u.busy_ms, &u.name)))
            .collect();
        let total: f64 = costs.iter().filter_map(|(_, c)| *c).sum();
        let unpriced: Vec<&str> = costs
            .iter()
            .filter(|(_, c)| c.is_none())
            .map(|(n, _)| n.as_str())
            .collect();
        if json {
            let mut value = serde_json::to_value(&r).map_err(|e| e.to_string())?;
            if !rates.is_empty() {
                value["cost"] = serde_json::json!({
                    "total": total,
                    "by_runner": costs.iter().map(|(n, c)| serde_json::json!({"name": n, "cost": c})).collect::<Vec<_>>(),
                    "unpriced": unpriced,
                });
            }
            println!("{value}");
            return Ok(());
        }
        println!(
            "{} {} → {}",
            paint.wrap("1", "Efficiency"),
            paint.dim(&utc(since)),
            paint.dim(&utc(until.min(now)))
        );
        println!(
            "{} · {} · {} of machine time{}",
            crate::plural(r.pipelines, "pipeline"),
            crate::plural(r.jobs, "job"),
            human(r.busy_ms),
            if r.simulated > 0 {
                paint.dim(&format!(
                    " · {} not counted",
                    crate::plural(r.simulated, "simulated job")
                ))
            } else {
                String::new()
            }
        );
        let priced = !rates.is_empty();
        for (title, table) in [("runner", &r.by_runner), ("machine", &r.by_machine)] {
            if table.is_empty() {
                continue;
            }
            println!();
            let width = table
                .iter()
                .map(|u| u.name.chars().count())
                .max()
                .unwrap_or(0)
                .max(10);
            let mut head = format!(
                "{:<width$}  {:>5}  {:>8}  {:>8}",
                format!("by {title}"),
                "jobs",
                "time",
                "lost"
            );
            if priced && title == "runner" {
                head.push_str(&format!("  {:>10}", "cost"));
            }
            println!("{}", paint.dim(&head));
            for u in table {
                let mut line = format!(
                    "{:<width$}  {:>5}  {:>8}  {:>8}",
                    u.name,
                    u.jobs,
                    human(u.busy_ms),
                    human(u.lost_ms)
                );
                if priced && title == "runner" {
                    line.push_str(&match cost(u.busy_ms, &u.name) {
                        Some(c) => format!("  {c:>10.2}"),
                        None => format!("  {:>10}", "—"),
                    });
                }
                println!("{line}");
            }
        }
        println!();
        let q = &r.queue;
        if q.jobs == 0 {
            println!(
                "{} {}",
                paint.wrap("1", "Queue"),
                paint.dim("no job started")
            );
        } else {
            println!(
                "{} {} for a machine once ready: median {}, 90% under {}, the longest {}{}",
                paint.wrap("1", "Queue"),
                crate::plural(q.jobs, "job"),
                human(q.median_ms),
                human(q.p90_ms),
                human(q.max_ms),
                q.longest
                    .as_ref()
                    .map(|j| format!(" ({j})"))
                    .unwrap_or_default()
            );
        }
        if q.waiting_now > 0 {
            let verb = if q.waiting_now == 1 { "waits" } else { "wait" };
            println!(
                "  {} {verb} for a machine now",
                crate::plural(q.waiting_now, "job")
            );
        }
        let l = &r.lost;
        let lost = l.failed_ms + l.timed_out_ms + l.cancelled_ms;
        let share = if r.busy_ms > 0 {
            format!(
                " ({:.0}% of the machine time)",
                lost as f64 * 100.0 / r.busy_ms as f64
            )
        } else {
            String::new()
        };
        println!(
            "{} {}{share}: {} failed, {} out of time, {} cancelled · {} retried",
            paint.wrap("1", "Capacity lost"),
            human(lost),
            human(l.failed_ms),
            human(l.timed_out_ms),
            human(l.cancelled_ms),
            crate::plural(l.retried_jobs, "job")
        );
        if priced {
            let missing = if unpriced.is_empty() {
                String::new()
            } else {
                paint.dim(&format!(" · no rate for {}", unpriced.join(", ")))
            };
            println!("{} {total:.2}{missing}", paint.wrap("1", "Estimated cost"));
        }
        Ok(())
    })();
    done(result, paint)
}

/// `runix analytics`: how the pipelines, the jobs and the deliveries did over a
/// period, for a branch or all of them, compared with another period or branch.
#[allow(clippy::too_many_arguments)]
pub fn analytics(
    server: &str,
    token: Option<String>,
    since: &str,
    until: Option<&str>,
    branch: Option<&str>,
    against: Option<&str>,
    by: Option<&str>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_runner::analytics::{Analytics, By, compare, report};
    use runix_runner::efficiency::human;
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<(), String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let since = moment(since, now).map_err(|e| format!("--since: {e}"))?;
        let until = match until {
            Some(u) => moment(u, now).map_err(|e| format!("--until: {e}"))?,
            None => now + 1,
        };
        if until <= since {
            return Err("--until is not after --since".into());
        }
        let by = by
            .map(By::parse)
            .transpose()
            .map_err(|e| format!("--by {e}"))?;
        // What to compare with: the period before, of the same length, or a branch.
        let against = match against {
            None => None,
            Some("previous") => Some((
                since.saturating_sub(until - since),
                since,
                branch.map(str::to_owned),
                "the period before".to_owned(),
            )),
            Some(other) => match other.strip_prefix("branch:") {
                Some(b) if !b.is_empty() => {
                    Some((since, until, Some(b.to_owned()), format!("branch {b}")))
                }
                _ => {
                    return Err(format!("--against `{other}`: `previous`, or `branch:NAME`"));
                }
            },
        };
        let first = against.as_ref().map_or(since, |(s, ..)| since.min(*s));
        let pipelines = calls.pipelines_since(first)?;
        let releases = calls
            .get(protocol::RELEASES)
            .and_then(parse::<Vec<protocol::Release>>)?;
        let environments = calls
            .get(protocol::ENVIRONMENTS)
            .and_then(parse::<Vec<runix_deploy::Environment>>)?;
        let mut deployments = Vec::new();
        for env in &environments {
            let view: runix_deploy::EnvironmentView = calls
                .get(&protocol::environment(&env.name))
                .and_then(parse)?;
            deployments.extend(view.journal);
        }
        let of = |since: u64, until: u64, branch: Option<&str>| {
            report(
                &pipelines,
                &releases,
                &deployments,
                since * 1000,
                until * 1000,
                branch,
            )
        };
        let r = of(since, until, branch);
        let other = against
            .as_ref()
            .map(|(s, u, b, label)| (of(*s, *u, b.as_deref()), label.clone()));
        let groups = by.map(|by| {
            compare(
                &pipelines,
                &deployments,
                since * 1000,
                until * 1000,
                branch,
                by,
                runix_auth::project_of,
            )
        });
        if json {
            let value = match (&other, by, &groups) {
                (Some((o, _)), _, _) => serde_json::json!({ "current": r, "against": o }),
                (None, Some(by), Some(groups)) => {
                    serde_json::json!({ "report": r, "by": by.name(), "groups": groups })
                }
                _ => serde_json::to_value(&r).map_err(|e| e.to_string())?,
            };
            println!("{value}");
            return Ok(());
        }
        let percent = |a: &Analytics| {
            a.success()
                .map_or("no pipeline over".into(), |s| format!("{s:.0}% passed"))
        };
        println!(
            "{} {} → {}{}",
            paint.wrap("1", "Analytics"),
            paint.dim(&utc(since)),
            paint.dim(&utc(until.min(now))),
            branch.map(|b| format!(" · branch {b}")).unwrap_or_default()
        );
        let line = |a: &Analytics| {
            let mut text = format!(
                "{} · {} · {} passed, {} failed, {} cancelled",
                crate::plural(a.pipelines, "pipeline"),
                percent(a),
                a.passed,
                a.failed,
                a.cancelled
            );
            if a.durations.count > 0 {
                text.push_str(&format!(
                    " · median {}, 90% under {}",
                    human(a.durations.median_ms),
                    human(a.durations.p90_ms)
                ));
            }
            text
        };
        println!("{}", line(&r));
        if let Some((o, label)) = &other {
            let mut change = Vec::new();
            if let (Some(now), Some(then)) = (r.success(), o.success()) {
                change.push(format!("{:+.0} pts of success", now - then));
            }
            if r.durations.count > 0 && o.durations.count > 0 {
                let (a, b) = (r.durations.median_ms, o.durations.median_ms);
                change.push(format!(
                    "median {}{}",
                    if a >= b { "+" } else { "-" },
                    human(a.abs_diff(b))
                ));
            }
            println!(
                "{} {}: {}{}",
                paint.dim("against"),
                label,
                line(o),
                if change.is_empty() {
                    String::new()
                } else {
                    paint.dim(&format!(" ({} here)", change.join(", ")))
                }
            );
        }
        if !r.jobs.is_empty() {
            println!();
            let width = r
                .jobs
                .iter()
                .map(|j| j.job.chars().count())
                .max()
                .unwrap_or(0)
                .max(3);
            println!(
                "{}",
                paint.dim(&format!(
                    "{:<width$}  {:>4}  {:>6}  {:>6}  {:>8}  {:>8}",
                    "job", "runs", "failed", "reused", "median", "90%"
                ))
            );
            for j in &r.jobs {
                println!(
                    "{:<width$}  {:>4}  {:>5.0}%  {:>6}  {:>8}  {:>8}",
                    j.job,
                    j.runs,
                    j.failure().unwrap_or(0.0),
                    j.reused,
                    human(j.durations.median_ms),
                    human(j.durations.p90_ms)
                );
            }
        }
        if let (Some(by), Some(groups)) = (by, &groups) {
            println!();
            print!("{}", groups_text(by, groups, paint));
        }
        let d = &r.delivery;
        println!();
        println!(
            "{} {} ({} published) · {} ({} failed) · {}",
            paint.wrap("1", "Delivery"),
            crate::plural(d.releases, "release"),
            d.published,
            crate::plural(d.deployments, "deployment"),
            d.failed,
            crate::plural(d.rollbacks, "rollback")
        );
        for e in &d.by_environment {
            println!(
                "  {} · {} · {} failed · {}",
                e.name,
                crate::plural(e.deployments, "deployment"),
                e.failed,
                crate::plural(e.rollbacks, "rollback")
            );
        }
        if let Some((o, label)) = &other {
            let od = &o.delivery;
            println!(
                "{} {label}: {} ({} published) · {} ({} failed) · {}",
                paint.dim("against"),
                crate::plural(od.releases, "release"),
                od.published,
                crate::plural(od.deployments, "deployment"),
                od.failed,
                crate::plural(od.rollbacks, "rollback")
            );
        }
        Ok(())
    })();
    done(result, paint)
}

/// The groups of `runix analytics --by`, a row each: its pipelines (none for a group of
/// jobs), then its jobs.
fn groups_text(
    by: runix_runner::analytics::By,
    groups: &[runix_runner::analytics::Group],
    paint: &Paint,
) -> String {
    use runix_runner::efficiency::human;
    let dash = || "–".to_owned();
    let time = |d: &runix_runner::analytics::Durations| {
        if d.count == 0 {
            dash()
        } else {
            human(d.median_ms)
        }
    };
    let mut rows = vec![[
        by.name().to_owned(),
        "pipelines".into(),
        "passed".into(),
        "median".into(),
        "jobs".into(),
        "failed".into(),
        "ran".into(),
        "waited".into(),
    ]];
    for g in groups {
        let p = g.pipelines.as_ref();
        rows.push([
            g.key.clone(),
            p.map_or_else(dash, |p| p.pipelines.to_string()),
            p.and_then(|p| p.success())
                .map_or_else(dash, |s| format!("{s:.0}%")),
            p.map_or_else(dash, |p| time(&p.durations)),
            g.runs.to_string(),
            g.failure().map_or_else(dash, |f| format!("{f:.0}%")),
            time(&g.durations),
            time(&g.waited),
        ]);
    }
    let widths: Vec<usize> = (0..rows[0].len())
        .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        let line: Vec<String> = row
            .iter()
            .zip(&widths)
            .enumerate()
            .map(|(c, (cell, &w))| {
                if c == 0 {
                    format!("{cell:<w$}")
                } else {
                    format!("{cell:>w$}")
                }
            })
            .collect();
        let line = line.join("  ").trim_end().to_owned();
        out.push_str(&if i == 0 { paint.dim(&line) } else { line });
        out.push('\n');
    }
    out
}

/// Which folders kept on a server `runix cache list` and `delete` are about.
pub struct CacheWhich {
    pub repository: Option<String>,
    pub branch: Option<String>,
    pub job: Option<String>,
}

fn kilobytes(size: u64) -> String {
    match size {
        0..1_000 => format!("{size} B"),
        1_000..1_000_000 => format!("{:.1} kB", size as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", size as f64 / 1e6),
        _ => format!("{:.1} GB", size as f64 / 1e9),
    }
}

fn cache_table(caches: &[protocol::CacheView], paint: &Paint) {
    let mut rows = vec![[
        "repository".to_owned(),
        "branch".into(),
        "job".into(),
        "platform".into(),
        "key".into(),
        "size".into(),
        "kept by".into(),
        "used".into(),
    ]];
    for c in caches {
        rows.push([
            c.repository.clone(),
            c.branch.clone().unwrap_or_else(|| "-".into()),
            c.job.clone(),
            c.platform.clone(),
            c.key.clone(),
            kilobytes(c.size),
            c.machine.clone().unwrap_or_else(|| "-".into()),
            crate::ago(c.used_at / 1000),
        ]);
    }
    let widths: Vec<usize> = (0..8)
        .map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0))
        .collect();
    for (n, row) in rows.iter().enumerate() {
        let line = row
            .iter()
            .zip(&widths)
            .map(|(cell, w)| format!("{cell:<w$}"))
            .collect::<Vec<_>>()
            .join("  ");
        let line = line.trim_end();
        println!(
            "{}",
            if n == 0 {
                paint.dim(line)
            } else {
                line.to_owned()
            }
        );
    }
}

/// `runix cache list` and `runix cache delete`: the folders jobs keep that a server
/// holds, listed or forgotten.
pub fn caches(
    server: &str,
    token: Option<String>,
    which: CacheWhich,
    delete: bool,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let mut query = Vec::new();
    for (name, value) in [
        ("repository", &which.repository),
        ("branch", &which.branch),
        ("job", &which.job),
    ] {
        if let Some(value) = value {
            query.push(format!("{name}={}", query_value(value)));
        }
    }
    let path = if query.is_empty() {
        protocol::CACHES.to_owned()
    } else {
        format!("{}?{}", protocol::CACHES, query.join("&"))
    };
    let result = if delete {
        calls
            .delete(&path)
            .and_then(parse::<protocol::CachesForgotten>)
            .map(|f| f.forgotten)
    } else {
        calls.get(&path).and_then(parse::<Vec<protocol::CacheView>>)
    };
    let caches = match result {
        Ok(caches) => caches,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    if json {
        return match serde_json::to_string_pretty(&caches) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                ExitCode::FAILURE
            }
        };
    }
    let total: u64 = caches.iter().map(|c| c.size).sum();
    if delete {
        if caches.is_empty() {
            println!("{}", paint.dim("nothing to forget: no folders kept there"));
            return ExitCode::SUCCESS;
        }
        println!(
            "{} {} forgotten ({}): the next run of their jobs starts without them",
            paint.ok("✓"),
            crate::plural(caches.len(), "archive"),
            kilobytes(total)
        );
    } else if caches.is_empty() {
        println!(
            "{}",
            paint.dim("no folders kept (`cache: cargo`, or `directories`, in a workflow)")
        );
        return ExitCode::SUCCESS;
    } else {
        println!(
            "{} · {}",
            crate::plural(caches.len(), "archive"),
            kilobytes(total)
        );
    }
    cache_table(&caches, paint);
    ExitCode::SUCCESS
}

/// `runix cache explain PIPELINE --server …`: what the cache decided for each of its
/// jobs, and why.
pub fn explain_cache(
    server: &str,
    token: Option<String>,
    pipeline: u64,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_runner::efficiency::human;
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let view = calls
        .get(&protocol::brief(pipeline))
        .and_then(parse::<protocol::PipelineView>);
    let view = match view {
        Ok(view) => view,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let decided = |j: &&protocol::JobView| j.cache.is_some();
    if json {
        let jobs: Vec<serde_json::Value> = view
            .jobs
            .iter()
            .filter(decided)
            .filter_map(|j| {
                let note = j.cache.as_ref()?;
                Some(serde_json::json!({
                    "job": j.id,
                    "agent": j.agent,
                    "reused": note.reused.is_some(),
                    "run": note.reused,
                    "shared": note.shared,
                    "saved_ms": note.saved_ms,
                    "cause": note.miss.as_ref().map(|c| c.kind()),
                    "why": note.miss.as_ref().map(|c| c.explain()),
                }))
            })
            .collect();
        let said = serde_json::json!({ "pipeline": pipeline, "jobs": jobs });
        println!(
            "{}",
            serde_json::to_string_pretty(&said).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    let mut saved = 0;
    for job in view.jobs.iter().filter(decided) {
        let Some(note) = &job.cache else { continue };
        match (&note.reused, &note.miss) {
            (Some(run), _) => {
                saved += note.saved_ms;
                println!(
                    "{} {} · reused: the result of run #{run}{}, saved {}",
                    paint.ok("✓"),
                    job.id,
                    if note.shared {
                        " of another machine"
                    } else {
                        ""
                    },
                    human(note.saved_ms)
                );
            }
            (None, Some(cause)) => println!(
                "{} {} · ran: {}",
                paint.wrap("33", "↻"),
                job.id,
                cause.explain()
            ),
            (None, None) => {}
        }
    }
    let without = view.jobs.iter().filter(|j| j.cache.is_none()).count();
    if without > 0 {
        println!(
            "· {}: no `cache:` in its workflow, or it did not start",
            crate::plural(without, "other job")
        );
    }
    println!("pipeline #{pipeline} · {} saved", human(saved));
    ExitCode::SUCCESS
}

/// `runix cache`: how the caches of the jobs did over a period.
pub fn cache(
    server: &str,
    token: Option<String>,
    since: &str,
    until: Option<&str>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_runner::caching::{percent, report};
    use runix_runner::efficiency::human;
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<(), String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let since = moment(since, now).map_err(|e| format!("--since: {e}"))?;
        let until = match until {
            Some(u) => moment(u, now).map_err(|e| format!("--until: {e}"))?,
            None => now + 1,
        };
        if until <= since {
            return Err("--until is not after --since".into());
        }
        let pipelines = calls.pipelines_since(since)?;
        let r = report(&pipelines, since * 1000, until * 1000);
        if json {
            println!("{}", serde_json::to_string(&r).map_err(|e| e.to_string())?);
            return Ok(());
        }
        println!(
            "{} {} → {}",
            paint.wrap("1", "Cache"),
            paint.dim(&utc(since)),
            paint.dim(&utc(until.min(now)))
        );
        if r.runs == 0 {
            println!(
                "{}",
                paint.dim("no run of a job that keeps a cache (`cache:` in its workflow)")
            );
            return Ok(());
        }
        println!(
            "{} · {}% reused ({} of {}, {} from another machine) · {} saved · {} spent on misses",
            crate::plural(r.jobs.len(), "job"),
            percent(r.hits, r.runs),
            r.hits,
            crate::plural(r.runs, "run"),
            r.shared,
            human(r.saved_ms),
            human(r.ran_ms)
        );
        println!();
        let width = r
            .jobs
            .iter()
            .map(|j| j.job.chars().count())
            .max()
            .unwrap_or(0)
            .max(3);
        println!(
            "{}",
            paint.dim(&format!(
                "{:<width$}  {:>4}  {:>6}  {:>6}  {:>8}  last",
                "job", "runs", "reused", "shared", "saved"
            ))
        );
        for j in &r.jobs {
            println!(
                "{:<width$}  {:>4}  {:>5}%  {:>6}  {:>8}  {}",
                j.job,
                j.runs,
                percent(j.hits, j.runs),
                j.shared,
                human(j.saved_ms),
                paint.dim(&j.last)
            );
        }
        if !r.causes.is_empty() {
            println!();
            let causes: Vec<String> = r
                .causes
                .iter()
                .map(|c| format!("{} {}", c.name, c.count))
                .collect();
            println!(
                "{} {}",
                paint.wrap("1", "Misses by cause"),
                causes.join(" · ")
            );
        }
        if !r.files.is_empty() {
            let files: Vec<String> = r
                .files
                .iter()
                .map(|c| format!("{} ({})", c.name, c.count))
                .collect();
            println!(
                "{} {}",
                paint.wrap("1", "Files that invalidate the most"),
                files.join(", ")
            );
        }
        for note in &r.notes {
            println!("{} {note}", paint.wrap("33", "!"));
        }
        Ok(())
    })();
    done(result, paint)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_time_spent_is_written_as_a_person_reads_it() {
        use super::spent;
        assert_eq!(spent(0), "0ms");
        assert_eq!(spent(850), "850ms");
        assert_eq!(spent(12_340), "12.3s");
        assert_eq!(spent(245_000), "4m 05s");
        assert_eq!(spent(7_380_000), "2h 03m");
    }

    #[test]
    fn moments_are_dates_times_or_how_long_ago() {
        let now = 1_796_341_200; // 2026-12-03T23:40:00Z
        assert_eq!(super::moment("2026-12-03T23:40:00Z", now), Ok(now));
        assert_eq!(
            super::moment("2026-12-03", now),
            Ok(now - (23 * 3600 + 40 * 60))
        );
        assert_eq!(super::moment("1970-01-01", now), Ok(0));
        assert_eq!(super::moment("2000-03-01", now), Ok(951_868_800));
        assert_eq!(super::moment("7d", now), Ok(now - 7 * 86_400));
        assert_eq!(super::moment("90m", now), Ok(now - 5_400));
        for bad in [
            "yesterday",
            "2026-13-01",
            "2026-12-03T23:40:00",
            "1969-12-31",
        ] {
            assert!(super::moment(bad, now).is_err(), "{bad}");
        }
    }

    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00Z");
        assert_eq!(super::utc(951_782_400), "2000-02-29 00:00:00Z");
        assert_eq!(super::utc(1_796_169_599), "2026-12-01 23:59:59Z");
    }
}

/// `--fork-network` and `--fork-hosts`, checked: the network of the jobs of a fork.
pub(crate) fn fork_network_policy(
    network: Option<&str>,
    hosts: Vec<String>,
) -> Result<(Option<runix_workflow::model::Network>, Vec<String>), String> {
    use runix_workflow::model::{Hosts, Network};
    let network = match network {
        None => None,
        Some("none") => Some(Network::None),
        Some("restricted") => Some(Network::Restricted),
        Some(other) => {
            return Err(format!(
                "--fork-network: `{other}`: none or restricted (a fork never gets more)"
            ));
        }
    };
    let hosts: Vec<String> = hosts
        .into_iter()
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .collect();
    if !hosts.is_empty() && network != Some(Network::Restricted) {
        return Err("--fork-hosts: only with --fork-network restricted".into());
    }
    for host in &hosts {
        Hosts::valid(host).map_err(|e| format!("--fork-hosts: {e}"))?;
    }
    Ok((network, hosts))
}

#[cfg(test)]
mod fork_network_tests {
    use super::fork_network_policy;
    use runix_workflow::model::Network;

    #[test]
    fn the_network_of_forks_is_none_or_restricted_to_valid_hosts() {
        assert_eq!(
            fork_network_policy(None, Vec::new()),
            Ok((None, Vec::new()))
        );
        assert_eq!(
            fork_network_policy(Some("none"), Vec::new()),
            Ok((Some(Network::None), Vec::new()))
        );
        assert_eq!(
            fork_network_policy(
                Some("restricted"),
                vec!["github.com".into(), " *.crates.io".into()]
            ),
            Ok((
                Some(Network::Restricted),
                vec!["github.com".into(), "*.crates.io".into()]
            ))
        );
        assert!(
            fork_network_policy(Some("full"), Vec::new())
                .unwrap_err()
                .contains("none or restricted")
        );
        assert!(
            fork_network_policy(Some("none"), vec!["github.com".into()])
                .unwrap_err()
                .contains("only with")
        );
        assert!(
            fork_network_policy(Some("restricted"), vec!["https://x".into()])
                .unwrap_err()
                .contains("not a host")
        );
    }
}

/// `runix login`: the token checked by the server, then kept as a profile.
pub fn login(server: &str, name: &str, paint: &Paint) -> ExitCode {
    let result = (|| {
        let server = server.trim_end_matches('/');
        if !(server.starts_with("http://") || server.starts_with("https://")) {
            return Err(format!("{server} is not an http:// or https:// address"));
        }
        if !runix_auth::valid_name(name) {
            return Err(format!(
                "{name} is not a name of profile: lowercase letters, digits, -, _ and ."
            ));
        }
        // Read first: a file that cannot be read is not written over.
        let mut config = crate::profile::load()?;
        let token = match std::env::var("RUNIX_TOKEN").ok().filter(|t| !t.is_empty()) {
            Some(token) => token,
            None if std::io::IsTerminal::is_terminal(&std::io::stdin()) => {
                rpassword::prompt_password(format!("Token of {server}: "))
                    .map_err(|e| e.to_string())?
            }
            None => {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                    .map_err(|e| e.to_string())?;
                text
            }
        };
        let token = token.trim().to_owned();
        if token.is_empty() {
            return Err(
                "no token: set RUNIX_TOKEN, type it, or give it on the standard input".into(),
            );
        }
        let calls = Calls {
            server: server.to_owned(),
            auth: format!("Bearer {token}"),
        };
        let who = calls
            .get(protocol::WHOAMI)
            .and_then(parse::<runix_auth::WhoAmI>)
            .map_err(|e| format!("{server} does not take this token: {e}"))?;
        config.profiles.insert(
            name.to_owned(),
            crate::profile::Profile {
                server: server.to_owned(),
                token,
                user: who.name.clone(),
                role: who.role.to_string(),
            },
        );
        config.current = Some(name.to_owned());
        crate::profile::save(&config)?;
        println!(
            "{} signed in to {server} as {} ({}) · profile {name}, the current one",
            paint.ok("✓"),
            who.name,
            who.role
        );
        Ok(())
    })();
    done(result, paint)
}

/// `runix logout`: a profile forgotten.
pub fn logout(name: Option<String>, paint: &Paint) -> ExitCode {
    let result = (|| {
        let mut config = crate::profile::load()?;
        let name = name
            .or_else(|| crate::profile::chosen(&config))
            .ok_or("no current profile: runix profile list")?;
        let profile = config
            .profiles
            .remove(&name)
            .ok_or_else(|| format!("no profile {name}: runix profile list"))?;
        if config.current.as_deref() == Some(name.as_str()) {
            config.current = None;
        }
        crate::profile::save(&config)?;
        println!(
            "{} profile {name} forgotten ({} on {}); its token works on the server until it is revoked there",
            paint.ok("✓"),
            profile.user,
            profile.server
        );
        Ok(())
    })();
    done(result, paint)
}

/// `runix profile …`.
pub fn profiles(command: crate::ProfileCommand, paint: &Paint) -> ExitCode {
    let result = (|| {
        let mut config = crate::profile::load()?;
        match command {
            crate::ProfileCommand::List { json } => {
                let choice = crate::profile::choice(&config);
                let chosen = choice.as_ref().map(|(name, _)| name.clone());
                if json {
                    let list: Vec<serde_json::Value> = config
                        .profiles
                        .iter()
                        .map(|(name, p)| {
                            serde_json::json!({
                                "name": name,
                                "server": p.server,
                                "user": p.user,
                                "role": p.role,
                                "current": chosen.as_deref() == Some(name.as_str()),
                                "chosen_by": choice
                                    .as_ref()
                                    .filter(|(n, _)| n == name)
                                    .map(|(_, why)| why.said()),
                            })
                        })
                        .collect();
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?
                    );
                } else if config.profiles.is_empty() {
                    println!("no profile: runix login --server URL");
                } else {
                    for (name, p) in &config.profiles {
                        let mark = if chosen.as_deref() == Some(name.as_str()) {
                            "*"
                        } else {
                            " "
                        };
                        println!("{mark} {name} · {} · {} ({})", p.server, p.user, p.role);
                    }
                    match &choice {
                        Some((name, why)) if *why != crate::profile::Why::Current => {
                            println!("{name}: chosen by {}", why.said());
                        }
                        _ => {}
                    }
                }
                if let Some((name, why)) = &choice
                    && !config.profiles.contains_key(name)
                {
                    eprintln!(
                        "{} {} names profile {name}, which is not one of these",
                        paint.wrap("33", "!"),
                        why.said()
                    );
                }
            }
            crate::ProfileCommand::Use { name, here } => {
                let profile = config
                    .profiles
                    .get(&name)
                    .cloned()
                    .ok_or_else(|| format!("no profile {name}: runix profile list"))?;
                if here {
                    // The project here: its file holds the name only, never a token.
                    let path = Path::new(crate::profile::LOCAL);
                    let text = toml::to_string(&crate::profile::Local {
                        profile: Some(name.clone()),
                    })
                    .map_err(|e| e.to_string())?;
                    if let Some(folder) = path.parent() {
                        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
                    }
                    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
                    println!(
                        "{} profile {name} is that of this project ({}): {} as {}",
                        paint.ok("✓"),
                        path.display(),
                        profile.server,
                        profile.user
                    );
                } else {
                    config.current = Some(name.clone());
                    crate::profile::save(&config)?;
                    println!(
                        "{} profile {name} is the current one: {} as {}",
                        paint.ok("✓"),
                        profile.server,
                        profile.user
                    );
                }
            }
        }
        Ok(())
    })();
    done(result, paint)
}

/// What `runix artifacts download` is asked for.
pub struct Wanted {
    pub pipeline: Option<u64>,
    pub job: Option<String>,
    pub artifact: Option<String>,
    /// The newest version of the artifact, where it is looked for.
    pub latest: Option<Latest>,
    pub to: PathBuf,
    pub json: bool,
}

/// Where the newest version of an artifact is looked for.
pub struct Latest {
    pub branch: Option<String>,
    pub project: Option<String>,
}

/// Where a file of an artifact goes under `to`: its path checked to stay there (plain
/// names only, no `..`, no root), whatever the server says.
fn inside(to: &Path, artifact: &str, path: &str) -> Result<PathBuf, String> {
    use std::path::Component;
    let mut out = to.to_path_buf();
    for part in [artifact, path] {
        let relative = Path::new(part);
        if part.is_empty()
            || !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(format!("{part} is not a path inside the folder"));
        }
        out.push(relative);
    }
    Ok(out)
}

/// The other hashes the server gave a file (`--artifact-hashes`), checked against
/// those of the bytes received.
fn other_hashes(local: &Path, file: &runix_artifacts::StoredFile) -> Result<(), String> {
    let hashes: Vec<runix_artifacts::Hash> = runix_artifacts::Hash::ALL
        .into_iter()
        .filter(|h| file.hashes.contains_key(h.name()))
        .collect();
    if hashes.is_empty() {
        return Ok(());
    }
    let mut opened = std::fs::File::open(local).map_err(|e| e.to_string())?;
    let (_, _, read) = runix_artifacts::digests(&mut opened, &hashes).map_err(|e| e.to_string())?;
    for hash in hashes {
        let (got, kept) = (&read[hash.name()], &file.hashes[hash.name()]);
        if got != kept {
            return Err(format!(
                "its {} is {}, not {} as kept by the server",
                hash.label(),
                &got[..got.len().min(12)],
                &kept[..kept.len().min(12)]
            ));
        }
    }
    Ok(())
}

/// The answer of the server for `url`: asked again when it has had too many requests,
/// once it said to wait, for two minutes at most.
fn asked(
    agent: &ureq::Agent,
    calls: &Calls,
    url: &str,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut waited = Duration::ZERO;
    loop {
        let response = agent
            .get(url)
            .header("Authorization", &calls.auth)
            .call()
            .map_err(|e| format!("cannot reach {}: {e}", calls.server))?;
        if response.status().as_u16() != 429 || waited >= Duration::from_secs(120) {
            return Ok(response);
        }
        let after = response.headers().get("retry-after");
        let seconds = after.and_then(|v| v.to_str().ok()?.parse().ok());
        let wait = Duration::from_secs(seconds.unwrap_or(1).clamp(1, 60));
        std::thread::sleep(wait);
        waited += wait;
    }
}

/// A file on its way from the server: cut, it goes on from what came, for as long as more
/// of it does each time.
struct GoingOn<'a> {
    agent: &'a ureq::Agent,
    calls: &'a Calls,
    url: &'a str,
    size: u64,
    body: Box<dyn std::io::Read>,
    came: u64,
    stuck: u64,
}

impl<'a> GoingOn<'a> {
    /// What `answer`, to `url`, begins to give: a file of `size` bytes.
    fn new(
        agent: &'a ureq::Agent,
        calls: &'a Calls,
        url: &'a str,
        answer: ureq::http::Response<ureq::Body>,
        size: u64,
    ) -> Self {
        GoingOn {
            agent,
            calls,
            url,
            size,
            body: Box::new(answer.into_body().into_reader()),
            came: 0,
            stuck: 0,
        }
    }

    /// Asks for what did not come; whether the server gives it.
    fn again(&mut self) -> bool {
        // Hung up first.
        self.body = Box::new(std::io::empty());
        let rest = self
            .agent
            .get(self.url)
            .header("Authorization", &self.calls.auth)
            .header("Range", format!("bytes={}-", self.came))
            .header("Accept-Encoding", "identity")
            .call();
        match rest {
            Ok(answer) if answer.status().as_u16() == 206 => {
                self.body = Box::new(answer.into_body().into_reader());
                true
            }
            _ => false,
        }
    }
}

impl std::io::Read for GoingOn<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() || self.came >= self.size {
            return self.body.read(buffer);
        }
        loop {
            let cut = match self.body.read(buffer) {
                Ok(0) => std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!("cut after {} bytes of {}", self.came, self.size),
                ),
                Ok(read) => {
                    (self.came, self.stuck) = (self.came + read as u64, 0);
                    return Ok(read);
                }
                Err(e) => e,
            };
            // None of it came: it is not worth another request, or never will be.
            loop {
                if self.came == 0 || self.stuck >= 5 {
                    return Err(cut);
                }
                self.stuck += 1;
                std::thread::sleep(Duration::from_secs(self.stuck));
                if self.again() {
                    break;
                }
            }
        }
    }
}

/// Puts what `from` gives at `target`, once it is the file the server announced.
fn place(
    from: &mut dyn std::io::Read,
    target: &Path,
    artifact: &str,
    file: &runix_artifacts::StoredFile,
) -> Result<(), String> {
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    // Beside it first: a file cut short or changed never takes its place.
    let partial = target.with_file_name(format!(
        ".{}.part",
        target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    let copied = std::fs::File::create(&partial).and_then(|mut out| std::io::copy(from, &mut out));
    let checked = copied
        .map_err(|e| format!("{}: {e}", target.display()))
        .and_then(|_| {
            runix_artifacts::sha256_of(&partial).map_err(|e| format!("{}: {e}", partial.display()))
        })
        .and_then(|sha| {
            if sha == file.sha256 {
                other_hashes(&partial, file).map_err(|e| format!("{artifact}/{}: {e}", file.path))
            } else {
                Err(format!(
                    "{artifact}/{}: its SHA-256 is {}, not {} as kept by the server",
                    file.path,
                    &sha[..12],
                    &file.sha256[..file.sha256.len().min(12)]
                ))
            }
        })
        .and_then(|()| {
            // A program runs as it did where it was built.
            #[cfg(unix)]
            if file.executable == Some(true) {
                use std::os::unix::fs::PermissionsExt;
                let runs = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(&partial, runs)
                    .map_err(|e| format!("{}: {e}", partial.display()))?;
            }
            std::fs::rename(&partial, target).map_err(|e| format!("{}: {e}", target.display()))
        });
    if checked.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    checked
}

/// `runix artifacts download`.
pub fn download_artifacts(
    server: &str,
    token: Option<String>,
    wanted: Wanted,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<(), String> {
        let Wanted {
            pipeline,
            job,
            artifact,
            latest,
            to,
            json,
        } = wanted;
        // The newest version: which pipeline and job kept it, as the server says.
        let (pipeline, job) = match (latest, &artifact) {
            (Some(Latest { branch, project }), Some(name)) => {
                let mut path = protocol::latest_artifact(name);
                let query: Vec<String> = [("branch", branch), ("project", project), ("job", job)]
                    .into_iter()
                    .filter_map(|(key, value)| value.map(|v| format!("{key}={}", query_value(&v))))
                    .collect();
                if !query.is_empty() {
                    path = format!("{path}?{}", query.join("&"));
                }
                let entry: protocol::ArtifactEntry = calls.get(&path).and_then(parse)?;
                if !json {
                    println!(
                        "{name}: newest of pipeline #{} · job {} · commit {}{}",
                        entry.pipeline,
                        entry.job_id,
                        &entry.commit[..entry.commit.len().min(12)],
                        entry
                            .branch
                            .as_deref()
                            .map(|b| format!(" · branch {b}"))
                            .unwrap_or_default()
                    );
                }
                (entry.pipeline, entry.job_id)
            }
            (_, _) => match (pipeline, job) {
                (Some(pipeline), Some(job)) => (pipeline, job),
                _ => return Err("--pipeline and --job, or --latest --artifact".into()),
            },
        };
        let view: protocol::PipelineView =
            calls.get(&protocol::pipeline(pipeline)).and_then(parse)?;
        let (index, kept) = view
            .jobs
            .iter()
            .enumerate()
            .find(|(_, j)| j.id == job)
            .ok_or_else(|| format!("pipeline #{pipeline} has no job {job}"))?;
        let artifacts: Vec<&runix_artifacts::StoredArtifact> = kept
            .artifacts
            .iter()
            .filter(|a| artifact.as_ref().is_none_or(|name| &a.name == name))
            .collect();
        if artifacts.is_empty() {
            return Err(match &artifact {
                Some(name) => format!("job {job} of pipeline #{pipeline} kept no artifact {name}"),
                None => format!("job {job} of pipeline #{pipeline} kept no artifact"),
            });
        }
        // Read the body without a limit of time: an artifact can be large.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(runix_runner::tls::config().unwrap_or_default())
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .build()
            .into();
        let task = protocol::Task {
            pipeline,
            job: index,
        };
        let mut written = Vec::new();
        for artifact in artifacts {
            // Every place is looked at before anything is written.
            let mut targets = Vec::with_capacity(artifact.files.len());
            for file in &artifact.files {
                targets.push(inside(&to, &artifact.name, &file.path)?);
            }
            // Many small files come in one archive; what it could not give comes by itself,
            // and says why it does not when it does not.
            let mut here = std::collections::HashSet::new();
            if runix_artifacts::bundle::worth(&artifact.files) {
                let prefix = format!("{}/{}/", runix_executor::slug(&job), artifact.name);
                let named: std::collections::HashMap<String, usize> = artifact
                    .files
                    .iter()
                    .enumerate()
                    .map(|(at, file)| (format!("{prefix}{}", file.path), at))
                    .collect();
                let url = format!(
                    "{}{}/archive?format=tar.gz&job={}&name={}",
                    calls.server,
                    protocol::pipeline(pipeline),
                    query_value(&job),
                    query_value(&artifact.name)
                );
                if let Ok(mut response) = asked(&agent, &calls, &url)
                    && response.status().as_u16() == 200
                {
                    let from = response.body_mut().as_reader();
                    let _ = runix_artifacts::bundle::each(from, |name, from| {
                        if let Some(at) = named.get(name) {
                            place(from, &targets[*at], &artifact.name, &artifact.files[*at])
                                .map_err(std::io::Error::other)?;
                            here.insert(*at);
                        }
                        Ok(())
                    });
                }
            }
            for (at, (file, target)) in artifact.files.iter().zip(targets).enumerate() {
                if here.contains(&at) {
                    written.push((artifact.name.clone(), file, target));
                    continue;
                }
                let url = format!(
                    "{}{}",
                    calls.server,
                    protocol::artifact_file(task, &artifact.name, &file.path)
                );
                let mut response = asked(&agent, &calls, &url)?;
                let code = response.status().as_u16();
                if code != 200 {
                    let text = runix_runner::refusal(&mut response);
                    return Err(format!(
                        "{}/{}: refused ({code}): {}",
                        artifact.name,
                        file.path,
                        text.trim()
                    ));
                }
                place(
                    &mut GoingOn::new(&agent, &calls, &url, response, file.size),
                    &target,
                    &artifact.name,
                    file,
                )?;
                written.push((artifact.name.clone(), file, target));
            }
            if !json {
                let files = artifact.files.len();
                println!(
                    "{} {} · {files} file{} · {} → {}",
                    paint.ok("✓"),
                    artifact.name,
                    if files == 1 { "" } else { "s" },
                    crate::size(artifact.size()),
                    to.join(&artifact.name).display()
                );
            }
        }
        if json {
            let list: Vec<serde_json::Value> = written
                .iter()
                .map(|(name, file, target)| {
                    serde_json::json!({
                        "artifact": name,
                        "path": file.path,
                        "sha256": file.sha256,
                        "size": file.size,
                        "file": target.display().to_string(),
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?
            );
        }
        Ok(())
    })();
    done(result, paint)
}

/// What `runix artifacts archive` is asked for.
pub struct Bundled {
    pub pipeline: u64,
    pub job: Option<String>,
    pub artifact: Option<String>,
    pub output: Option<PathBuf>,
}

/// The format of an archive, from its name: `zip`, `tar` or `tar.gz`.
fn bundle_format(output: &Path) -> Result<&'static str, String> {
    output
        .file_name()
        .and_then(|n| runix_artifacts::bundle::Format::of_file(&n.to_string_lossy()))
        .map(runix_artifacts::bundle::Format::name)
        .ok_or_else(|| {
            format!(
                "{}: name it .zip, .tar, .tar.gz or .tgz, its format follows",
                output.display()
            )
        })
}

/// `runix artifacts archive`.
pub fn archive_artifacts(
    server: &str,
    token: Option<String>,
    bundled: Bundled,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| -> Result<(), String> {
        let Bundled {
            pipeline,
            job,
            artifact,
            output,
        } = bundled;
        let output =
            output.unwrap_or_else(|| PathBuf::from(format!("pipeline-{pipeline}-artifacts.zip")));
        let format = bundle_format(&output)?;
        let mut url = format!(
            "{}{}/archive?format={format}",
            calls.server,
            protocol::pipeline(pipeline)
        );
        if let Some(job) = &job {
            url.push_str(&format!("&job={}", query_value(job)));
        }
        if let Some(name) = &artifact {
            url.push_str(&format!("&name={}", query_value(name)));
        }
        // Read the body without a limit of time: an archive can be large.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .tls_config(runix_runner::tls::config().unwrap_or_default())
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(300)))
            .http_status_as_error(false)
            .build()
            .into();
        let mut response = agent
            .get(&url)
            .header("Authorization", &calls.auth)
            .call()
            .map_err(|e| format!("cannot reach {}: {e}", calls.server))?;
        let code = response.status().as_u16();
        if code != 200 {
            let text = runix_runner::refusal(&mut response);
            return Err(format!("refused ({code}): {}", text.trim()));
        }
        // Beside it first: an archive cut short or changed never takes its place.
        let partial = output.with_file_name(format!(
            ".{}.part",
            output
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        let made = std::fs::File::create(&partial)
            .and_then(|mut out| {
                std::io::copy(&mut response.body_mut().as_reader(), &mut out)?;
                out.sync_all()
            })
            .map_err(|e| format!("{}: {e}", output.display()))
            .and_then(|()| runix_artifacts::bundle::check(&partial))
            .and_then(|checked| {
                std::fs::rename(&partial, &output)
                    .map_err(|e| format!("{}: {e}", output.display()))?;
                Ok(checked)
            });
        let checked = match made {
            Ok(checked) => checked,
            Err(e) => {
                let _ = std::fs::remove_file(&partial);
                return Err(e);
            }
        };
        let size = std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0);
        let mut labels = vec!["SHA-256"];
        labels.extend(checked.hashes.iter().map(|h| h.label()));
        let labels = match labels.split_last() {
            Some((last, [])) => (*last).to_owned(),
            Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
            None => String::new(),
        };
        println!(
            "{} {} · {} file{} ({}), each checked against its {labels} · {}",
            paint.ok("✓"),
            output.display(),
            checked.files,
            if checked.files == 1 { "" } else { "s" },
            crate::size(checked.bytes),
            crate::size(size)
        );
        Ok(())
    })();
    done(result, paint)
}

#[cfg(test)]
mod download_tests {
    use super::*;

    #[test]
    fn a_file_downloaded_has_the_other_hashes_the_server_gave_it() {
        let local = std::env::temp_dir().join(format!("runix-hashes-{}", std::process::id()));
        std::fs::write(&local, "abc").unwrap();
        let mut file = runix_artifacts::StoredFile {
            path: "abc".into(),
            sha256: runix_artifacts::sha256_of(&local).unwrap(),
            size: 3,
            hashes: Default::default(),
            executable: None,
        };
        assert_eq!(other_hashes(&local, &file), Ok(()));
        file.hashes.insert(
            "blake3".into(),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85".into(),
        );
        assert_eq!(other_hashes(&local, &file), Ok(()));
        file.hashes.insert("sha512".into(), "00".repeat(64));
        assert_eq!(
            other_hashes(&local, &file),
            Err("its SHA-512 is ddaf35a19361, not 000000000000 as kept by the server".into())
        );
        let _ = std::fs::remove_file(local);
    }

    #[test]
    fn the_format_of_an_archive_follows_its_name() {
        assert_eq!(bundle_format(Path::new("a/b.zip")), Ok("zip"));
        assert_eq!(bundle_format(Path::new("B.TAR.GZ")), Ok("tar.gz"));
        assert_eq!(bundle_format(Path::new("b.tgz")), Ok("tar.gz"));
        assert_eq!(bundle_format(Path::new("b.tar")), Ok("tar"));
        assert!(bundle_format(Path::new("b.rar")).is_err());
    }

    #[test]
    fn a_server_without_tls_elsewhere_is_said() {
        for safe in [
            "https://ci.example.org",
            "http://127.0.0.1:7878",
            "http://localhost:7878",
            "http://[::1]:7878",
        ] {
            assert!(in_the_clear(safe).is_empty(), "{safe}");
        }
        assert_eq!(
            in_the_clear("https://a.example.org, http://10.0.0.2:7878,http://b.example.org"),
            ["http://10.0.0.2:7878", "http://b.example.org"]
        );
    }

    #[test]
    fn a_file_of_an_artifact_never_goes_outside_the_folder() {
        let to = Path::new("out");
        assert_eq!(
            inside(to, "dist", "bin/app").unwrap(),
            Path::new("out").join("dist").join("bin").join("app")
        );
        for (artifact, path) in [
            ("dist", "../escape"),
            ("dist", "bin/../../escape"),
            ("dist", "/etc/passwd"),
            ("..", "app"),
            ("dist", ""),
            ("dist", "./app"),
        ] {
            assert!(inside(to, artifact, path).is_err(), "{artifact} {path}");
        }
    }
}

#[cfg(test)]
mod update_tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(version_numbers("0.10.0") > version_numbers("0.9.9"));
        assert!(version_numbers("v1.2") > version_numbers("1.1.9"));
        assert_eq!(version_numbers("1.2.3"), Some(vec![1, 2, 3]));
        assert_eq!(version_numbers("nightly"), None);
        assert_eq!(version_numbers("1.2.3-rc1"), None);
        assert_eq!(version_numbers(""), None);
        assert!(update_file().starts_with("runix-"));
    }
}
