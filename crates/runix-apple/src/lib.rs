//! The analyzer of Apple projects of RUNIX: Xcode projects, workspaces, schemes, build
//! settings, `Info.plist`, entitlements, signing, catalogs of images, translations, Swift
//! packages and pods, read and checked on any machine, without Xcode. They are checks of
//! RUNIX, on what the files say: only Xcode compiles, signs and runs the application.
//!
//! A file ignores a rule with a comment that names it: `runix:allow usage-description`.
//! In a `project.pbxproj`, that Xcode writes itself, a rule is ignored by name.

use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub use runix_security::iac::Finding;
pub use runix_security::vulns::Severity;

mod assets;
mod checks;
mod code;
pub mod disk;
pub mod packages;
pub mod plist;
pub mod project;
pub mod scheme;
pub mod settings;
mod texts;
pub mod xcodegen;
pub mod xml;

use disk::{Disk, Found, shown};
use packages::Manifest;
use project::Project;
use scheme::Scheme;
use xcodegen::Described;

/// What was looked at, and what is wrong in it.
#[derive(Default)]
pub struct Scan {
    pub projects: Vec<Project>,
    pub workspaces: Vec<Workspace>,
    pub schemes: Vec<Held>,
    /// Those described for XcodeGen.
    pub described: Vec<Described>,
    pub packages: Vec<Manifest>,
    /// The catalogs of images, and the files of translations.
    pub catalogs: usize,
    pub translations: usize,
    /// The most serious first.
    pub findings: Vec<Finding>,
}

/// What a target is, in the configuration that is published.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct About {
    /// `iOS`, `macOS`…
    pub platforms: Vec<&'static str>,
    /// `iOS 17.0`.
    pub minimum: Vec<String>,
    pub identifier: Option<String>,
    pub swift: Option<String>,
    /// Those said; those of Xcode otherwise.
    pub architectures: Option<String>,
    /// `Automatic` or `Manual`.
    pub signing: Option<String>,
    pub team: Option<String>,
}

impl About {
    pub fn of(target: &project::Target) -> About {
        let Some(configuration) = checks::main(target) else {
            return About::default();
        };
        let of = &configuration.settings;
        let known = |key: &str| {
            let value = of.get(key).filter(|v| settings::known(v));
            value.filter(|v| !v.trim().is_empty())
        };
        let systems = checks::platforms(of);
        let mut about = About {
            identifier: known("PRODUCT_BUNDLE_IDENTIFIER"),
            swift: known("SWIFT_VERSION"),
            architectures: known("ARCHS"),
            signing: known("CODE_SIGN_STYLE"),
            team: known("DEVELOPMENT_TEAM"),
            ..About::default()
        };
        for (key, sdk, system, _) in checks::MINIMUMS {
            if systems.contains(sdk) {
                about.platforms.push(system);
                about
                    .minimum
                    .extend(known(key).map(|v| format!("{system} {v}")));
            }
        }
        about
    }
}

/// A scheme, and the project or the workspace that holds it.
#[derive(Clone, Debug)]
pub struct Held {
    pub holder: PathBuf,
    /// For everyone, not for the person who made it only.
    pub shared: bool,
    pub scheme: Scheme,
}

#[derive(Clone, Debug)]
pub struct Workspace {
    pub path: PathBuf,
    pub projects: Vec<PathBuf>,
}

impl Scan {
    /// Whether there is anything of Apple in the folder.
    pub fn is_empty(&self) -> bool {
        self.projects.is_empty()
            && self.workspaces.is_empty()
            && self.described.is_empty()
            && self.packages.is_empty()
    }

    /// What is known of the projects, for a program.
    pub fn json(&self) -> serde_json::Value {
        use serde_json::json;
        let projects: Vec<_> = (self.projects.iter())
            .map(|p| {
                let targets: Vec<_> = (p.targets.iter())
                    .map(|t| {
                        let about = About::of(t);
                        json!({
                            "name": t.name, "type": t.kind, "platforms": about.platforms,
                            "minimum": about.minimum, "identifier": about.identifier,
                            "swift": about.swift, "architectures": about.architectures,
                            "signing": about.signing, "team": about.team,
                            "sources": t.sources.len(), "resources": t.resources.len(),
                            "needs": t.needs, "carries": t.carries, "products": t.products,
                        })
                    })
                    .collect();
                let packages: Vec<_> = (p.packages.iter())
                    .map(|k| json!({"from": k.from, "rule": k.rule}))
                    .collect();
                json!({
                    "path": shown(&p.path), "configurations": p.configurations,
                    "targets": targets, "packages": packages,
                })
            })
            .collect();
        let schemes: Vec<_> = (self.schemes.iter())
            .map(|h| {
                let names = |of: &[scheme::Buildable]| -> Vec<String> {
                    of.iter().map(|b| b.name.clone()).collect()
                };
                json!({
                    "name": h.scheme.name, "of": shown(&h.holder), "shared": h.shared,
                    "builds": names(&h.scheme.builds), "tests": names(&h.scheme.tests),
                })
            })
            .collect();
        let workspaces: Vec<_> = (self.workspaces.iter())
            .map(|w| {
                let projects: Vec<_> = w.projects.iter().map(|p| shown(p)).collect();
                json!({"path": shown(&w.path), "projects": projects})
            })
            .collect();
        let packages: Vec<_> = (self.packages.iter())
            .map(|p| {
                let targets: Vec<_> = (p.targets.iter())
                    .map(|t| json!({"name": t.name, "type": t.kind}))
                    .collect();
                json!({"file": p.file, "name": p.name, "tools": p.tools, "targets": targets})
            })
            .collect();
        let described: Vec<_> = (self.described.iter())
            .map(|d| {
                let targets: Vec<_> = (d.targets.iter())
                    .map(|(name, kind)| json!({"name": name, "type": kind}))
                    .collect();
                json!({
                    "file": d.file, "name": d.name, "configurations": d.configurations,
                    "targets": targets, "schemes": d.schemes,
                })
            })
            .collect();
        json!({
            "projects": projects, "workspaces": workspaces, "schemes": schemes,
            "xcodegen": described, "packages": packages,
            "catalogs": self.catalogs, "translations": self.translations,
        })
    }

    /// Leaves out the rules named.
    pub fn allow(&mut self, rules: &[String]) {
        self.findings.retain(|f| !rules.iter().any(|r| r == f.rule));
    }
}

pub(crate) fn finding(
    rule: &'static str,
    severity: Severity,
    file: &str,
    line: usize,
    place: &str,
    message: String,
) -> Finding {
    Finding {
        rule,
        severity,
        file: file.to_owned(),
        line,
        place: place.to_owned(),
        message,
    }
}

/// The folders that hold the work of others, or what a tool makes again.
const OTHERS: [&str; 8] = [
    "Pods",
    "Carthage",
    "node_modules",
    "DerivedData",
    ".build",
    "SourcePackages",
    "vendor",
    ".git",
];

fn of_others(path: &Path) -> bool {
    (path.components()).any(|c| OTHERS.contains(&&*c.as_os_str().to_string_lossy()))
}

/// What Flutter makes before each build, ignored by Git in every project of its own.
fn of_flutter(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let name = name.unwrap_or_default();
    let mut folders = path.components().map(|c| c.as_os_str());
    name.starts_with("GeneratedPluginRegistrant.")
        || name == "Generated.xcconfig"
        || folders.any(|f| f == "Flutter")
            && path.components().any(|c| c.as_os_str() == "ephemeral")
}

/// Those of the paths that Git ignores: a tool makes them before the build.
fn ignored(root: &Path, paths: &[PathBuf]) -> HashSet<PathBuf> {
    let asked = || -> std::io::Result<Vec<u8>> {
        let mut git = Command::new("git")
            .args(["check-ignore", "--stdin", "-z"])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut all = Vec::new();
        for path in paths {
            all.extend(shown(path).as_bytes());
            all.push(0);
        }
        // Written from elsewhere: it may answer before having read everything.
        let mut to = git.stdin.take();
        let written = std::thread::spawn(move || {
            if let Some(to) = to.as_mut() {
                let _ = to.write_all(&all);
            }
        });
        let out = git.wait_with_output()?;
        let _ = written.join();
        Ok(out.stdout)
    };
    let out = if paths.is_empty() {
        Vec::new()
    } else {
        asked().unwrap_or_default()
    };
    (out.split(|b| *b == 0))
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(String::from_utf8_lossy(p).into_owned()))
        .collect()
}

/// Reads the Apple projects of a folder, and checks them.
pub fn scan(root: &Path) -> Scan {
    let mut disk = Disk::of(root);
    let mut out = Scan::default();
    let files: Vec<PathBuf> = (runix_security::leaks::files(root).into_iter())
        .filter(|f| !of_others(f))
        .collect();
    let ending = |file: &Path, of: &str| file.extension().is_some_and(|e| e == of);
    let named = |file: &Path, of: &str| file.file_name().is_some_and(|n| n == of);
    let folder = |file: &Path| file.parent().unwrap_or(Path::new("")).to_owned();
    let mut found = Vec::new();

    for file in files.iter().filter(|f| named(f, "project.pbxproj")) {
        let path = folder(file);
        match project::read(&mut disk, &path) {
            Ok(project) => out.projects.push(project),
            Err((line, why)) => found.push(finding(
                "project-unreadable",
                Severity::Critical,
                &shown(file),
                line,
                "",
                format!("the project cannot be opened: {why}"),
            )),
        }
    }
    // The workspace every project has inside of itself is none.
    let mut lost = Vec::new();
    for file in files
        .iter()
        .filter(|f| named(f, "contents.xcworkspacedata"))
    {
        let path = folder(file);
        if path.parent().is_some_and(|p| ending(p, "xcodeproj")) {
            continue;
        }
        match scheme::workspace(&mut disk, &path) {
            Ok(held) => {
                let projects = (held.iter())
                    .map(|h| h.path.clone())
                    .filter(|p| ending(p, "xcodeproj"));
                out.workspaces.push(Workspace {
                    path: path.clone(),
                    projects: projects.collect(),
                });
                for one in held {
                    if !disk.is_there(&one.path) && !of_others(&one.path) {
                        lost.push((path.clone(), one));
                    }
                }
            }
            Err((line, why)) => found.push(finding(
                "project-unreadable",
                Severity::Critical,
                &shown(file),
                line,
                "",
                format!("the workspace cannot be opened: {why}"),
            )),
        }
    }
    for file in files.iter().filter(|f| ending(f, "xcscheme")) {
        // `App.xcodeproj/xcshareddata/xcschemes/App.xcscheme`, or that of a person.
        let holder =
            (file.ancestors().skip(1)).find(|a| ending(a, "xcodeproj") || ending(a, "xcworkspace"));
        let Some(holder) = holder.map(Path::to_owned) else {
            continue;
        };
        let shared = file.components().any(|c| c.as_os_str() == "xcshareddata");
        match scheme::read(&mut disk, file, &folder(&holder)) {
            Ok(scheme) => out.schemes.push(Held {
                holder,
                shared,
                scheme,
            }),
            Err((line, why)) => found.push(finding(
                "scheme-unreadable",
                Severity::High,
                &shown(file),
                line,
                "",
                format!("the scheme cannot be read: {why}"),
            )),
        }
    }
    for file in files
        .iter()
        .filter(|f| named(f, "project.yml") || named(f, "project.yaml"))
    {
        out.described
            .extend(xcodegen::read(&mut disk, file, &mut found));
    }
    for file in files.iter().filter(|f| named(f, "Package.swift")) {
        out.packages
            .extend(packages::package(&mut disk, file, &mut found));
    }

    // What is not there, and that no tool makes.
    let mut absent: Vec<PathBuf> = lost.iter().map(|(_, l)| l.path.clone()).collect();
    for project in &out.projects {
        absent.extend(checks::absent(&mut disk, project));
    }
    absent.sort();
    absent.dedup();
    let made = ignored(root, &absent);
    let made = |path: &Path| made.contains(path) || of_others(path) || of_flutter(path);
    for (workspace, one) in lost {
        if !made(&one.path) {
            found.push(finding(
                "missing-file",
                Severity::High,
                &shown(&workspace.join("contents.xcworkspacedata")),
                one.line,
                "",
                format!(
                    "the workspace holds {}, which is not there",
                    shown(&one.path)
                ),
            ));
        }
    }
    for project in &out.projects {
        checks::project(&mut disk, project, &made, &mut found);
        let of: Vec<PathBuf> = (out.workspaces.iter())
            .filter(|w| w.projects.contains(&project.path))
            .map(|w| w.path.clone())
            .collect();
        packages::of_project(&mut disk, project, &of, &made, &mut found);
    }
    checks::schemes(&mut disk, &out, &mut found);
    for file in files.iter().filter(|f| named(f, "Podfile")) {
        packages::pods(&mut disk, file, &mut found);
    }

    // The files that are looked at one by one: only where there is an application.
    if !out.is_empty() {
        let icons = checks::icons(&mut disk, &out.projects);
        let mut catalogs = BTreeSet::new();
        for file in files.iter().filter(|f| named(f, "Contents.json")) {
            if let Some(catalog) = file.ancestors().find(|a| ending(a, "xcassets")) {
                catalogs.insert(catalog.to_owned());
                let store = out.projects.is_empty() || icons.contains(&folder(file));
                assets::set(&mut disk, file, store, &mut found);
            }
        }
        out.catalogs = catalogs.len();
        let of = |ends: &[&str]| -> Vec<PathBuf> {
            (files.iter())
                .filter(|f| ends.iter().any(|e| ending(f, e)))
                .cloned()
                .collect()
        };
        let tables = of(&["strings", "stringsdict"]);
        let source = out.projects.iter().find_map(|p| p.language.as_deref());
        texts::tables(&mut disk, &tables, source, &mut found);
        let whole = of(&["xcstrings"]);
        for file in &whole {
            texts::catalog(&mut disk, file, &mut found);
        }
        out.translations = tables.len() + whole.len();
        for file in of(&["plist", "entitlements", "xcprivacy"]) {
            checks::readable(&mut disk, &file, &mut found);
        }
    }

    // One file read for several targets or configurations says the same once.
    let mut seen = HashSet::new();
    found.retain(|f| seen.insert((f.rule, f.file.clone(), f.line, f.message.clone())));
    let mut allowed = std::collections::HashMap::new();
    found.retain(|f| {
        let rules = allowed.entry(f.file.clone()).or_insert_with(|| {
            let text = disk.text(Path::new(&f.file)).unwrap_or_default();
            allows(&text)
        });
        !rules.iter().any(|r: &String| r == f.rule)
    });
    found.sort_by(|a, b| {
        (b.severity.cmp(&a.severity))
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });
    out.findings = found;
    out
}

/// The rules a file ignores.
fn allows(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("runix:allow") else {
            continue;
        };
        let rules = rest.split(|c: char| c.is_whitespace() || c == ',');
        out.extend(
            rules
                .filter(|r| {
                    r.contains('-') && r.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                })
                .map(|r| r.trim_matches('-').to_owned()),
        );
    }
    out
}

/// Whether a file is there under a name of other capitals, said as a finding.
pub(crate) fn other_case(
    disk: &mut Disk,
    path: &Path,
    file: &str,
    line: usize,
    place: &str,
    out: &mut Vec<Finding>,
) -> bool {
    match disk.look(path) {
        Found::OtherCase(real) => {
            out.push(finding(
                "letter-case",
                Severity::Medium,
                file,
                line,
                place,
                format!(
                    "`{}` is `{real}` on the disk: it is not found where capitals count",
                    shown(path)
                ),
            ));
            true
        }
        Found::There | Found::Outside => true,
        Found::No => false,
    }
}
