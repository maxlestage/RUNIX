//! `runix doctor`: what is wrong, and what is right, with this machine, a server and a
//! database. It only reads: nothing is changed, nothing is migrated.

use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime};

use runix_runner::protocol;

use crate::Paint;

/// What a check found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

pub struct Check {
    pub area: &'static str,
    pub level: Level,
    pub text: String,
}

fn check(area: &'static str, level: Level, text: impl Into<String>) -> Check {
    Check {
        area,
        level,
        text: text.into(),
    }
}

fn gigabytes(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

/// This machine: what an agent here could run.
pub fn machine(work: &Path, out: &mut Vec<Check>) {
    out.push(check(
        "machine",
        Level::Ok,
        format!("runix {}", env!("CARGO_PKG_VERSION")),
    ));
    if let Some(wrong) = runix_trust::wrong() {
        out.push(check("machine", Level::Warn, wrong));
    }
    let profile = runix_runner_agent::detect(work);
    let m = &profile.machine;
    out.push(check(
        "machine",
        Level::Ok,
        format!(
            "{} {} · {} · {} CPUs · {:.1} GB of memory",
            m.platform,
            m.architecture,
            if m.os_version.is_empty() {
                "unknown system"
            } else {
                &m.os_version
            },
            m.cpus,
            gigabytes(m.memory)
        ),
    ));
    let free = gigabytes(m.disk_free);
    out.push(match free {
        f if f < 1.0 => check(
            "machine",
            Level::Fail,
            format!(
                "{f:.1} GB free where the jobs run ({}): too little",
                work.display()
            ),
        ),
        f if f < 5.0 => check(
            "machine",
            Level::Warn,
            format!(
                "{f:.1} GB free where the jobs run ({}): little",
                work.display()
            ),
        ),
        f => check(
            "machine",
            Level::Ok,
            format!("{f:.1} GB free where the jobs run"),
        ),
    });
    out.push(match Command::new("git").arg("--version").output() {
        Ok(o) if o.status.success() => check(
            "machine",
            Level::Ok,
            String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        ),
        _ => check(
            "machine",
            Level::Fail,
            "git is missing: an agent clones the source of every job with it",
        ),
    });
    out.push(
        match Command::new("docker")
            .args(["info", "--format", "{{.ServerVersion}}"])
            .output()
        {
            Ok(o) if o.status.success() => check(
                "machine",
                Level::Ok,
                format!("Docker {}", String::from_utf8_lossy(&o.stdout).trim()),
            ),
            Ok(_) => check("machine", Level::Warn, "Docker is installed but its daemon does not answer: jobs with `container:` cannot run here"),
            Err(_) => check("machine", Level::Warn, "no Docker: jobs with `container:` cannot run here"),
        },
    );
    let tools: Vec<&str> = profile
        .capabilities
        .iter()
        .filter(|c| c.available)
        .map(|c| c.name.as_str())
        .collect();
    out.push(check(
        "machine",
        Level::Ok,
        format!(
            "tools found: {}",
            if tools.is_empty() {
                "none".into()
            } else {
                tools.join(", ")
            }
        ),
    ));
}

/// The workflow of the project here, when there is one.
pub fn workflow(file: &Path, out: &mut Vec<Check>) {
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    let read = crate::included::whole(file, &text).and_then(|text| runix_workflow::parse(&text));
    out.push(match read {
        Ok(w) => check(
            "project",
            Level::Ok,
            format!(
                "{}: valid, {} jobs",
                file.display(),
                runix_workflow::plan(&w, &Default::default()).jobs.len()
            ),
        ),
        Err(e) => check(
            "project",
            Level::Fail,
            format!("{}: {}", file.display(), e.problems().join("; ")),
        ),
    });
}

/// A server: reachable, the same version, the token, its services, its clock.
pub fn server(url: &str, token: Option<&str>, out: &mut Vec<Check>) {
    let url = url.trim_end_matches('/');
    let http: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(runix_runner::tls::config().unwrap_or_default())
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let started = Instant::now();
    let mut response = match http.get(format!("{url}/health")).call() {
        Ok(r) => r,
        Err(e) => {
            out.push(check(
                "server",
                Level::Fail,
                format!("{url} does not answer: {e}"),
            ));
            return;
        }
    };
    let latency = started.elapsed();
    if response.status() != 200 {
        out.push(check(
            "server",
            Level::Fail,
            format!(
                "{url}/health answers {}: not a RUNIX server?",
                response.status()
            ),
        ));
        return;
    }
    let _ = response.body_mut().read_to_string();
    out.push(check(
        "server",
        if latency > Duration::from_millis(500) {
            Level::Warn
        } else {
            Level::Ok
        },
        format!("{url} answers in {} ms", latency.as_millis()),
    ));
    // Its clock, from the Date of its answer (to the second).
    if let Some(date) = response
        .headers()
        .get("date")
        .and_then(|d| d.to_str().ok())
        .and_then(http_date)
    {
        let now = SystemTime::now();
        let skew = now
            .duration_since(date)
            .or_else(|_| date.duration_since(now))
            .unwrap_or_default();
        out.push(if skew > Duration::from_secs(30) {
            check(
                "server",
                Level::Warn,
                format!(
                    "its clock and this one differ by {} s: expiries and logs will look off",
                    skew.as_secs()
                ),
            )
        } else {
            check("server", Level::Ok, "its clock agrees with this one")
        });
    }
    let Some(token) = token else {
        out.push(check(
            "server",
            Level::Warn,
            "no token (RUNIX_TOKEN): its services are not checked",
        ));
        return;
    };
    let mut health = match http
        .get(format!("{url}{}", protocol::HEALTH))
        .header("Authorization", format!("Bearer {token}"))
        .call()
    {
        Ok(r) => r,
        Err(e) => {
            out.push(check("server", Level::Fail, format!("{e}")));
            return;
        }
    };
    match health.status().as_u16() {
        401 => {
            out.push(check(
                "server",
                Level::Fail,
                "the token is refused: it is not a token of this server",
            ));
            return;
        }
        429 => {
            out.push(check(
                "server",
                Level::Fail,
                "the server refuses this address for now (429): too many requests or failed tokens",
            ));
            return;
        }
        _ => out.push(check("server", Level::Ok, "the token is accepted")),
    }
    let Ok(report) = health.body_mut().read_json::<protocol::Health>() else {
        out.push(check("server", Level::Fail, "its health is not readable"));
        return;
    };
    for c in &report.checks {
        if c.service == "api" {
            let theirs = c.detail.strip_prefix("RUNIX ").unwrap_or(&c.detail);
            out.push(if theirs == env!("CARGO_PKG_VERSION") {
                check("server", Level::Ok, format!("the same version, {theirs}"))
            } else {
                check(
                    "server",
                    Level::Warn,
                    format!(
                        "it runs {theirs}, this command is {}",
                        env!("CARGO_PKG_VERSION")
                    ),
                )
            });
            continue;
        }
        out.push(check(
            "server",
            if c.ok { Level::Ok } else { Level::Fail },
            format!("{}: {}", c.service, c.detail),
        ));
    }
}

/// `Wed, 02 Dec 2026 19:32:37 GMT` as a time.
fn http_date(text: &str) -> Option<SystemTime> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() != 6 {
        return None;
    }
    let day: u64 = parts[1].parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| *m == parts[2])? as u64
        + 1;
    let year: i64 = parts[3].parse().ok()?;
    let hms: Vec<u64> = parts[4].split(':').filter_map(|p| p.parse().ok()).collect();
    if hms.len() != 3 {
        return None;
    }
    // Days from 1970-01-01 (Howard Hinnant's algorithm).
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe as u64 * 365 + yoe as u64 / 4 - yoe as u64 / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    let secs = days as u64 * 86_400 + hms[0] * 3600 + hms[1] * 60 + hms[2];
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

/// A database: PostgreSQL, and the migrations of RUNIX on it.
pub fn database(url: &str, out: &mut Vec<Check>) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            out.push(check("database", Level::Fail, e.to_string()));
            return;
        }
    };
    let started = Instant::now();
    match runtime.block_on(runix_db::inspect(url)) {
        Err(e) => out.push(check(
            "database",
            Level::Fail,
            format!("cannot connect: {e}"),
        )),
        Ok((version, applied)) => {
            out.push(check(
                "database",
                Level::Ok,
                format!(
                    "PostgreSQL {version}, in {} ms",
                    started.elapsed().as_millis()
                ),
            ));
            let known = runix_db::known_migrations();
            let unknown: Vec<i64> = applied
                .iter()
                .copied()
                .filter(|m| !known.contains(m))
                .collect();
            let missing = known.iter().filter(|m| !applied.contains(m)).count();
            out.push(if !unknown.is_empty() {
                check("database", Level::Fail, format!("migrations {unknown:?} come from a later RUNIX: this one is too old for it"))
            } else if applied.is_empty() {
                check("database", Level::Warn, format!("no migration yet: the server applies the {} of this version when it starts", known.len()))
            } else if missing > 0 {
                check("database", Level::Warn, format!("{} of {} migrations: the server applies the {missing} others when it starts", applied.len(), known.len()))
            } else {
                check("database", Level::Ok, format!("{} of {} migrations: up to date", applied.len(), known.len()))
            });
        }
    }
}

/// Prints the checks; exit code 1 when one failed.
pub fn report(checks: &[Check], json: bool, paint: &Paint) -> ExitCode {
    let failed = checks.iter().any(|c| c.level == Level::Fail);
    if json {
        let list: Vec<serde_json::Value> = checks
            .iter()
            .map(|c| {
                serde_json::json!({
                    "area": c.area,
                    "level": match c.level { Level::Ok => "ok", Level::Warn => "warn", Level::Fail => "fail" },
                    "text": c.text,
                })
            })
            .collect();
        println!("{}", serde_json::Value::Array(list));
    } else {
        let mut area = "";
        for c in checks {
            if c.area != area {
                area = c.area;
                println!("{}", paint.dim(area));
            }
            let mark = match c.level {
                Level::Ok => paint.ok("✓"),
                Level::Warn => paint.wrap("33", "!"),
                Level::Fail => paint.err("✗"),
            };
            println!("  {mark} {}", c.text);
        }
        let (warns, fails) = (
            checks.iter().filter(|c| c.level == Level::Warn).count(),
            checks.iter().filter(|c| c.level == Level::Fail).count(),
        );
        println!(
            "{} {fails} problem{}, {warns} warning{}",
            if failed {
                paint.err("✗")
            } else {
                paint.ok("✓")
            },
            if fails == 1 { "" } else { "s" },
            if warns == 1 { "" } else { "s" }
        );
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn http_dates() {
        let t = super::http_date("Wed, 02 Dec 2026 19:32:37 GMT").unwrap();
        let secs = t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs, 1_796_239_957);
        assert!(super::http_date("yesterday").is_none());
    }
}
