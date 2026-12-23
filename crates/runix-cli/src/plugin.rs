//! `runix plugin push|add|available`: plugins shared through a server, each version a
//! generic package of it (`plugin-NAME`), kept with its SHA-256 and never replaced.
//! `add` puts one in the project, to commit: a job then runs the plugin of its commit,
//! and the server is not asked again.

use std::path::Path;
use std::process::ExitCode;

use runix_plugin::{Origin, PROJECT_DIR, Reference, archive};
use runix_registry::generic::Package;

use crate::Paint;
use crate::remote::{Calls, calls, done, fetch, parse, send_file};

/// A folder of the project removed with what it holds.
struct Aside(std::path::PathBuf);

impl Drop for Aside {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn push(dir: &Path, server: &str, token: Option<String>, paint: &Paint) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| {
        // `.` has no name of its own.
        let dir = std::path::absolute(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let plugin = runix_plugin::load(&dir, Origin::Project)?;
        let (name, version) = (&plugin.manifest.name, plugin.manifest.version.to_string());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_nanos());
        let aside = std::env::temp_dir().join(format!("runix-plugin-{}-{now}", std::process::id()));
        // Its own: one that is already there is another's.
        std::fs::create_dir(&aside).map_err(|e| format!("{}: {e}", aside.display()))?;
        let aside = Aside(aside);
        let path = aside.0.join(archive::file(name));
        let file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        archive::pack(&plugin, std::io::BufWriter::new(file))?;
        let stored = send_file(&calls, &archive::package(name), &version, &path)?;
        println!(
            "{} plugin {name} {version} · {} bytes · sha256 {}\n  runix plugin add {name}@{version} --server {}",
            paint.ok("✓"),
            stored.size,
            stored.sha256,
            calls.server
        );
        Ok(())
    })();
    done(result, paint)
}

/// The versions of a package that hold the archive of the plugin `name`, the newest
/// first; a pre-release comes after every release of its own numbers.
fn versions(package: &Package, name: &str) -> Vec<semver::Version> {
    let file = archive::file(name);
    let mut versions: Vec<semver::Version> = package
        .versions
        .iter()
        .filter(|v| v.files.iter().any(|f| f.file == file))
        .filter_map(|v| v.version.parse().ok())
        .collect();
    versions.sort_by(|a, b| b.cmp(a));
    versions
}

pub fn add(
    wanted: &str,
    force: bool,
    server: &str,
    token: Option<String>,
    paint: &Paint,
) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    done(added(wanted, force, &calls, paint), paint)
}

fn added(wanted: &str, force: bool, calls: &Calls, paint: &Paint) -> Result<(), String> {
    let reference = Reference::parse(wanted)?;
    let name = &reference.name;
    let package: Package = match calls.get(&format!("/registry/generic/{}", archive::package(name)))
    {
        Ok(text) => parse(text)?,
        Err(e) if e.starts_with("refused (404)") => {
            return Err(format!(
                "{} has no plugin `{name}` (`runix plugin available` lists those it has)",
                calls.server
            ));
        }
        Err(e) => return Err(e),
    };
    let there = versions(&package, name);
    let version = match &reference.version {
        Some(wanted) => there.iter().find(|v| wanted.matches(v)),
        // Without a version asked, a pre-release only when there is nothing else.
        None => there.iter().find(|v| v.pre.is_empty()).or(there.first()),
    }
    .ok_or_else(|| {
        let there: Vec<String> = there.iter().map(ToString::to_string).collect();
        format!("no version of `{reference}` there: {}", there.join(", "))
    })?;
    // On the disk of the project, to be moved in place in one go.
    let folder = Path::new(PROJECT_DIR);
    let said = |e: std::io::Error| format!("{}: {e}", folder.display());
    let made = folder.exists();
    std::fs::create_dir_all(folder).map_err(said)?;
    let aside = Aside(folder.join(format!(".new-{}", std::process::id())));
    std::fs::create_dir_all(&aside.0).map_err(said)?;
    let result = (|| {
        let file = archive::file(name);
        let path = aside.0.join(&file);
        let url = format!(
            "{}/registry/generic/{}/{version}/{file}",
            calls.server,
            archive::package(name)
        );
        let sha = fetch(calls, &url, &path)?;
        let packed = std::fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let wrong = |why: String| format!("the plugin {name} {version} is refused: {why}");
        let new =
            archive::unpack(std::io::BufReader::new(packed), name, &aside.0).map_err(wrong)?;
        if new.manifest.version != *version {
            return Err(wrong(format!("it says it is {}", new.manifest.version)));
        }
        let to = folder.join(name);
        let before = to.symlink_metadata().is_ok();
        if before && archive::same(&to, &new.dir).unwrap_or(false) {
            println!(
                "{} plugin {name} {version} is already in {}",
                paint.ok("✓"),
                to.display()
            );
            return Ok(());
        }
        if before {
            let has = runix_plugin::load(&to, Origin::Project).map_or_else(
                |_| "something else".to_owned(),
                |p| p.manifest.version.to_string(),
            );
            if !force {
                return Err(format!(
                    "{} holds {has}, not what the server has as {version}: --force replaces it",
                    to.display()
                ));
            }
            std::fs::rename(&to, aside.0.join("old")).map_err(said)?;
        }
        if let Err(e) = std::fs::rename(&new.dir, &to) {
            if before {
                let _ = std::fs::rename(aside.0.join("old"), &to);
            }
            return Err(said(e));
        }
        println!(
            "{} plugin {name} {version} in {} · sha256 {sha} checked\n  to commit; a step names it: `plugin: {name}@{version}`",
            paint.ok("✓"),
            to.display()
        );
        Ok(())
    })();
    drop(aside);
    if result.is_err() && !made {
        // Only when nothing is in it.
        let _ = std::fs::remove_dir(folder);
    }
    result
}

pub fn available(json: bool, server: &str, token: Option<String>, paint: &Paint) -> ExitCode {
    let Some(calls) = calls(server, token, paint) else {
        return ExitCode::FAILURE;
    };
    let result = (|| {
        let packages: Vec<Package> = parse(calls.get("/registry/generic/")?)?;
        let plugins: Vec<(&str, Vec<String>)> = packages
            .iter()
            .filter_map(|p| {
                let name = p.package.strip_prefix(archive::PREFIX)?;
                let versions = versions(p, name);
                (!versions.is_empty())
                    .then(|| (name, versions.iter().map(ToString::to_string).collect()))
            })
            .collect();
        if json {
            let items: Vec<serde_json::Value> = plugins
                .iter()
                .map(|(name, versions)| serde_json::json!({ "name": name, "versions": versions }))
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&items).unwrap_or_default()
            );
        } else if plugins.is_empty() {
            println!(
                "no plugin on {}: `runix plugin push DIR` puts one",
                calls.server
            );
        } else {
            for (name, versions) in plugins {
                println!("{}  {}", paint.wrap("1", name), versions.join(", "));
            }
        }
        Ok(())
    })();
    done(result, paint)
}
