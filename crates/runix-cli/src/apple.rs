//! `runix apple`: the Apple projects of a folder, read and checked without a Mac.

use std::path::Path;

use runix_apple::{About, Scan, Severity};

use crate::Paint;

/// The projects, as they are told to a person before what is wrong in them.
pub fn told(scan: &Scan, paint: &Paint) {
    for project in &scan.projects {
        println!(
            "{} {}",
            project.path.display(),
            paint.dim(&format!("({})", project.configurations.join(", ")))
        );
        let widest = project.targets.iter().map(|t| t.name.chars().count());
        let widest = widest.max().unwrap_or(0).min(32);
        for target in &project.targets {
            let about = About::of(target);
            let mut of = vec![target.kind.clone().unwrap_or_else(|| "aggregate".into())];
            of.extend(about.minimum);
            of.extend(about.identifier);
            of.extend(about.swift.map(|v| format!("Swift {v}")));
            of.extend(about.architectures);
            if target.is_app() || target.is_extension() {
                let signed = match about.signing.as_deref() {
                    Some("Automatic") => "signed automatically",
                    Some("Manual") => "signed by hand",
                    _ => "signing not said",
                };
                of.push(match about.team {
                    Some(team) => format!("{signed}, team {team}"),
                    None => signed.into(),
                });
            }
            println!("  {:widest$}  {}", target.name, paint.dim(&of.join(" · ")));
        }
        for package in &project.packages {
            let rule = match package.rule.as_deref() {
                None => "a folder of the project",
                Some("upToNextMajorVersion") => "up to its next major version",
                Some("upToNextMinorVersion") => "up to its next minor version",
                Some("exactVersion") => "one version",
                Some("versionRange") => "a range of versions",
                Some("revision") => "one commit",
                Some("branch") => "a branch",
                Some(other) => other,
            };
            println!(
                "  package {} {}",
                package.from,
                paint.dim(&format!("({rule})"))
            );
        }
    }
    for one in &scan.described {
        println!(
            "{} {}",
            one.file,
            paint.dim(&format!(
                "(for XcodeGen: {}; {})",
                one.name,
                one.configurations.join(", ")
            ))
        );
        for (name, kind) in &one.targets {
            println!("  {name}  {}", paint.dim(kind));
        }
    }
    for held in &scan.schemes {
        let tests: Vec<&str> = held.scheme.tests.iter().map(|t| t.name.as_str()).collect();
        let tests = match tests.is_empty() {
            true => String::new(),
            false => format!(", tests {}", tests.join(", ")),
        };
        let shared = if held.shared { "" } else { ", not shared" };
        println!(
            "scheme {} {}",
            held.scheme.name,
            paint.dim(&format!("({}{tests}{shared})", held.holder.display()))
        );
    }
    for package in &scan.packages {
        let tools = package.tools.as_deref().unwrap_or("?");
        println!(
            "{} {}",
            package.file,
            paint.dim(&format!(
                "({}, Swift {tools}, {})",
                package.name,
                count(package.targets.len(), "target")
            ))
        );
    }
}

fn count(n: usize, one: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        n => format!("{n} {one}s"),
    }
}

/// What was looked at, in a line.
pub fn looked(scan: &Scan) -> String {
    let targets = scan.projects.iter().map(|p| p.targets.len()).sum();
    let mut of = vec![
        count(scan.projects.len(), "Xcode project"),
        count(targets, "target"),
        count(scan.schemes.len(), "scheme"),
    ];
    for (n, one) in [
        (scan.described.len(), "XcodeGen project"),
        (scan.packages.len(), "Swift package"),
        (scan.catalogs, "catalog of images"),
        (scan.translations, "file of translations"),
    ] {
        match (n, one) {
            (0, _) => {}
            (1, _) => of.push(format!("1 {one}")),
            (n, "catalog of images") => of.push(format!("{n} catalogs of images")),
            (n, "file of translations") => of.push(format!("{n} files of translations")),
            (n, _) => of.push(count(n, one)),
        }
    }
    of.join(", ")
}

/// Reads and checks the projects of a folder.
pub fn scan(project: &Path, allow: &[String]) -> Result<Scan, String> {
    if !project.is_dir() {
        return Err(format!("{}: not a folder", project.display()));
    }
    let mut scan = runix_apple::scan(project);
    let unread = scan
        .findings
        .iter()
        .any(|f| f.severity == Severity::Critical);
    if scan.is_empty() && !unread {
        return Err(format!(
            "{}: no Xcode project, XcodeGen project nor Swift package in it",
            project.display()
        ));
    }
    scan.allow(allow);
    Ok(scan)
}
