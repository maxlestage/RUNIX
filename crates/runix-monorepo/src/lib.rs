//! Monorepo intelligence: build and test what a change really touches.
//!
//! The packages of the repository and what they depend on are read from the
//! repository itself: a Cargo workspace (its members, their `path` dependencies,
//! `workspace = true` ones included), an npm/pnpm/yarn workspace (its `workspaces`,
//! the dependencies between them), a Go workspace (the modules `go.work` uses, named
//! by their module path, and the `require`s between them) or a Maven reactor (the
//! `<modules>` of its `pom.xml`, at every level, named by their `artifactId`, with the
//! modules of the reactor they depend on or inherit from) or a Python workspace of uv
//! (the `[tool.uv.workspace]` members, named by their normalized project name, and the
//! members among their dependencies, extras and dependency groups), the projects of a Gradle
//! build or of a solution of .NET, or a workspace of Dart (see `builds`). From the files a
//! change touches come the packages it changes, then, transitively, every package that
//! depends on them.
//!
//! Conservative: when the impact of a change is uncertain (a file outside every
//! package, a workspace manifest, a lockfile, the configuration of the CI, or no way
//! to know what changed), **everything** is affected and the broader checks run.

mod builds;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};

/// A package of the workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub name: String,
    /// Its folder, relative to the root of the repository, with `/` (empty for the root).
    pub dir: String,
    /// The packages of the workspace it depends on.
    pub deps: Vec<String>,
}

/// The packages of a repository and their dependencies.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Graph {
    /// `cargo`, `npm`, `go`, `maven`, `uv`, `gradle`, `dotnet`, `dart`, or several.
    pub kinds: Vec<String>,
    pub packages: Vec<Package>,
}

/// What a change touches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Affected {
    /// Everything, and why (the doubt that made it so).
    pub all: Option<String>,
    /// The packages a changed file is in.
    pub direct: BTreeSet<String>,
    /// The packages that depend on them, transitively.
    pub dependents: BTreeSet<String>,
}

impl Affected {
    pub fn everything(reason: impl Into<String>) -> Affected {
        Affected {
            all: Some(reason.into()),
            direct: BTreeSet::new(),
            dependents: BTreeSet::new(),
        }
    }

    /// Whether a package must be built and tested again.
    pub fn touches(&self, package: &str) -> bool {
        self.all.is_some() || self.direct.contains(package) || self.dependents.contains(package)
    }
}

fn glob(pattern: &str) -> Option<GlobMatcher> {
    GlobBuilder::new(pattern.trim_end_matches('/'))
        .literal_separator(true)
        .build()
        .ok()
        .map(|g| g.compile_matcher())
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// The folders of `root` (to a small depth) matching the workspace patterns.
fn members(root: &Path, patterns: &[String], excludes: &[String]) -> Vec<PathBuf> {
    let includes: Vec<GlobMatcher> = patterns.iter().filter_map(|p| glob(p)).collect();
    let excludes: Vec<GlobMatcher> = excludes.iter().filter_map(|p| glob(p)).collect();
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if !path.is_dir()
                || name.to_string_lossy().starts_with('.')
                || name == "node_modules"
                || name == "target"
            {
                continue;
            }
            let rel = relative(root, &path);
            if includes.iter().any(|g| g.is_match(&rel))
                && !excludes.iter().any(|g| g.is_match(&rel))
            {
                found.push(path.clone());
            }
            if depth < 4 {
                stack.push((path, depth + 1));
            }
        }
    }
    found.sort();
    found
}

fn strings(value: Option<&toml::Value>) -> Vec<String> {
    value
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The `path` dependencies of a Cargo manifest, as folders.
fn cargo_paths(
    manifest: &toml::Table,
    dir: &Path,
    workspace_paths: &BTreeMap<String, PathBuf>,
) -> Vec<PathBuf> {
    let mut tables: Vec<&toml::Table> = Vec::new();
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = manifest.get(key).and_then(|v| v.as_table()) {
            tables.push(t);
        }
    }
    if let Some(targets) = manifest.get("target").and_then(|v| v.as_table()) {
        for target in targets.values().filter_map(|v| v.as_table()) {
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = target.get(key).and_then(|v| v.as_table()) {
                    tables.push(t);
                }
            }
        }
    }
    let mut out = Vec::new();
    for table in tables {
        for (name, spec) in table {
            let Some(spec) = spec.as_table() else {
                continue;
            };
            if let Some(path) = spec.get("path").and_then(|v| v.as_str()) {
                out.push(dir.join(path));
            } else if spec.get("workspace").and_then(|v| v.as_bool()) == Some(true)
                && let Some(path) = workspace_paths.get(name)
            {
                out.push(path.clone());
            }
        }
    }
    out
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn cargo(root: &Path, graph: &mut Graph) -> Result<(), String> {
    let Ok(text) = fs::read_to_string(root.join("Cargo.toml")) else {
        return Ok(());
    };
    let top: toml::Table = text.parse().map_err(|e| format!("Cargo.toml: {e}"))?;
    let Some(workspace) = top.get("workspace").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    let workspace_paths: BTreeMap<String, PathBuf> = workspace
        .get("dependencies")
        .and_then(|v| v.as_table())
        .map(|deps| {
            deps.iter()
                .filter_map(|(name, spec)| {
                    let path = spec.as_table()?.get("path")?.as_str()?;
                    Some((name.clone(), root.join(path)))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut dirs = members(
        root,
        &strings(workspace.get("members")),
        &strings(workspace.get("exclude")),
    );
    if top.contains_key("package") {
        dirs.insert(0, root.to_path_buf());
    }
    // Name and dependencies of each member, by its folder.
    let mut found: Vec<(PathBuf, String, Vec<PathBuf>)> = Vec::new();
    for dir in dirs {
        let manifest: toml::Table = if dir == root {
            top.clone()
        } else {
            let Ok(text) = fs::read_to_string(dir.join("Cargo.toml")) else {
                continue;
            };
            text.parse()
                .map_err(|e| format!("{}/Cargo.toml: {e}", relative(root, &dir)))?
        };
        let Some(name) = manifest
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
        else {
            continue;
        };
        let deps = cargo_paths(&manifest, &dir, &workspace_paths);
        found.push((
            canonical(&dir),
            name.to_owned(),
            deps.iter().map(|d| canonical(d)).collect(),
        ));
    }
    let by_dir: BTreeMap<PathBuf, String> = found
        .iter()
        .map(|(d, n, _)| (d.clone(), n.clone()))
        .collect();
    let croot = canonical(root);
    for (dir, name, deps) in &found {
        let mut deps: Vec<String> = deps.iter().filter_map(|d| by_dir.get(d).cloned()).collect();
        deps.sort();
        deps.dedup();
        graph.packages.push(Package {
            name: name.clone(),
            dir: relative(&croot, dir),
            deps,
        });
    }
    graph.kinds.push("cargo".into());
    Ok(())
}

fn npm(root: &Path, graph: &mut Graph) -> Result<(), String> {
    let Ok(text) = fs::read_to_string(root.join("package.json")) else {
        return Ok(());
    };
    let top: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("package.json: {e}"))?;
    let patterns: Vec<String> = match top.get("workspaces") {
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::Object(o)) => o
            .get("packages")
            .and_then(|p| p.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        _ => return Ok(()),
    };
    let mut found: Vec<(String, String, Vec<String>)> = Vec::new();
    for dir in members(root, &patterns, &[]) {
        let Ok(text) = fs::read_to_string(dir.join("package.json")) else {
            continue;
        };
        let manifest: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("{}/package.json: {e}", relative(root, &dir)))?;
        let Some(name) = manifest.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        let mut deps = Vec::new();
        for key in [
            "dependencies",
            "devDependencies",
            "peerDependencies",
            "optionalDependencies",
        ] {
            if let Some(o) = manifest.get(key).and_then(|d| d.as_object()) {
                deps.extend(o.keys().cloned());
            }
        }
        found.push((relative(root, &dir), name.to_owned(), deps));
    }
    let names: BTreeSet<String> = found.iter().map(|(_, n, _)| n.clone()).collect();
    for (dir, name, deps) in found {
        let mut deps: Vec<String> = deps.into_iter().filter(|d| names.contains(d)).collect();
        deps.sort();
        deps.dedup();
        graph.packages.push(Package { name, dir, deps });
    }
    graph.kinds.push("npm".into());
    Ok(())
}

/// The directives of a `go.work` or `go.mod` file: each name with its arguments, one
/// entry per line of a block (`require ( … )`), comments left out.
fn go_directives(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut block: Option<String> = None;
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<String> = line
            .split_whitespace()
            .map(|w| w.trim_matches(|c| c == '"' || c == '`').to_owned())
            .collect();
        if let Some(name) = &block {
            if line == ")" {
                block = None;
            } else {
                out.push((name.clone(), words));
            }
            continue;
        }
        let (name, rest) = words.split_first().expect("a line that is not empty");
        if rest == ["("] {
            block = Some(name.clone());
        } else {
            out.push((name.clone(), rest.to_vec()));
        }
    }
    out
}

fn go(root: &Path, graph: &mut Graph) -> Result<(), String> {
    let Ok(text) = fs::read_to_string(root.join("go.work")) else {
        return Ok(());
    };
    let croot = canonical(root);
    let mut found: Vec<(String, String, Vec<String>)> = Vec::new();
    for (directive, args) in go_directives(&text) {
        let Some(dir) = args.first().filter(|_| directive == "use") else {
            continue;
        };
        let dir = root.join(dir);
        let path = dir.join("go.mod");
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("go.work uses {}: {e}", relative(root, &dir)))?;
        let directives = go_directives(&text);
        let Some(name) = directives
            .iter()
            .find(|(d, a)| d == "module" && !a.is_empty())
            .map(|(_, a)| a[0].clone())
        else {
            return Err(format!("{}: no module", relative(root, &path)));
        };
        let requires = directives
            .into_iter()
            .filter(|(d, a)| d == "require" && !a.is_empty())
            .map(|(_, a)| a[0].clone())
            .collect();
        let dir = relative(&croot, &canonical(&dir));
        // A module outside the repository is not one of its packages.
        if dir.starts_with('/') || dir.starts_with("..") || Path::new(&dir).is_absolute() {
            continue;
        }
        found.push((dir, name, requires));
    }
    let names: BTreeSet<String> = found.iter().map(|(_, n, _)| n.clone()).collect();
    for (dir, name, deps) in found {
        let mut deps: Vec<String> = deps.into_iter().filter(|d| names.contains(d)).collect();
        deps.sort();
        deps.dedup();
        graph.packages.push(Package { name, dir, deps });
    }
    graph.kinds.push("go".into());
    Ok(())
}

/// A Maven artifact: its group and its artifact id.
type Coordinates = (String, String);

/// What RUNIX reads of a `pom.xml`.
#[derive(Default)]
struct Pom {
    group: Option<String>,
    artifact: Option<String>,
    parent: Option<(String, String)>,
    modules: Vec<String>,
    /// Its dependencies (those it uses, not those it manages): group and artifact.
    dependencies: Vec<(String, String)>,
}

fn pom(text: &str) -> Result<Pom, String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(text);
    reader.config_mut().trim_text(true);
    let mut path: Vec<String> = Vec::new();
    let mut out = Pom::default();
    let mut parent = (String::new(), String::new());
    let mut dependency = (String::new(), String::new());
    loop {
        match reader
            .read_event()
            .map_err(|e| format!("{e} (at byte {})", reader.error_position()))?
        {
            Event::Start(tag) => path.push(tag.local_name().as_ref().to_owned()),
            Event::End(_) => {
                let at = path.join("/");
                if at == "project/dependencies/dependency" {
                    out.dependencies.push(std::mem::take(&mut dependency));
                } else if at == "project/parent" {
                    out.parent = Some(std::mem::take(&mut parent));
                }
                path.pop();
            }
            Event::Text(text) => {
                let raw = text.xml10_content();
                let value = quick_xml::escape::unescape(&raw)
                    .map(|t| t.trim().to_owned())
                    .unwrap_or_else(|_| raw.trim().to_owned());
                match path.join("/").as_str() {
                    "project/groupId" => out.group = Some(value),
                    "project/artifactId" => out.artifact = Some(value),
                    "project/parent/groupId" => parent.0 = value,
                    "project/parent/artifactId" => parent.1 = value,
                    "project/modules/module" => out.modules.push(value),
                    "project/dependencies/dependency/groupId" => dependency.0 = value,
                    "project/dependencies/dependency/artifactId" => dependency.1 = value,
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

fn maven(root: &Path, graph: &mut Graph) -> Result<(), String> {
    let Ok(text) = fs::read_to_string(root.join("pom.xml")) else {
        return Ok(());
    };
    let top = pom(&text).map_err(|e| format!("pom.xml: {e}"))?;
    if top.modules.is_empty() {
        return Ok(());
    }
    let croot = canonical(root);
    // Every module of the reactor, at every level: its folder, group, artifact, and the
    // modules it names (group, artifact) as dependencies or as its parent.
    let mut found: Vec<(String, String, String, Vec<Coordinates>)> = Vec::new();
    let mut stack: Vec<(PathBuf, Pom)> = vec![(root.to_path_buf(), top)];
    let mut seen = BTreeSet::new();
    while let Some((dir, p)) = stack.pop() {
        let rel = relative(&croot, &canonical(&dir));
        if !seen.insert(rel.clone()) {
            continue;
        }
        for module in &p.modules {
            let child = dir.join(module);
            // A module may name its pom file rather than its folder.
            let file = if child.extension().is_some_and(|e| e == "xml") {
                child.clone()
            } else {
                child.join("pom.xml")
            };
            let text = fs::read_to_string(&file).map_err(|e| {
                format!(
                    "{}: module {module}: {e}",
                    relative(&croot, &dir.join("pom.xml"))
                )
            })?;
            let parsed = pom(&text).map_err(|e| format!("{}: {e}", relative(&croot, &file)))?;
            let folder = file.parent().unwrap_or(&dir).to_path_buf();
            stack.push((folder, parsed));
        }
        let Some(artifact) = p.artifact.clone() else {
            return Err(format!(
                "{}: no artifactId",
                if rel.is_empty() {
                    "pom.xml".to_owned()
                } else {
                    format!("{rel}/pom.xml")
                }
            ));
        };
        let group = p
            .group
            .clone()
            .or_else(|| p.parent.as_ref().map(|(g, _)| g.clone()))
            .unwrap_or_default();
        let mut deps = p.dependencies.clone();
        deps.extend(p.parent.clone());
        found.push((rel, group, artifact, deps));
    }
    let known: BTreeSet<(String, String)> = found
        .iter()
        .map(|(_, g, a, _)| (g.clone(), a.clone()))
        .collect();
    let mut names = BTreeSet::new();
    for (_, _, artifact, _) in &found {
        if !names.insert(artifact.clone()) {
            return Err(format!(
                "two modules of the reactor are named {artifact}: not told apart by their artifactId"
            ));
        }
    }
    let mut modules = Vec::new();
    for (dir, _, artifact, deps) in found {
        // A group given as a property (`${project.groupId}`) is that of the reactor.
        let mut deps: Vec<String> = deps
            .into_iter()
            .filter(|(g, a)| {
                known.contains(&(g.clone(), a.clone()))
                    || (g.starts_with("${") && names.contains(a))
            })
            .map(|(_, a)| a)
            .filter(|a| *a != artifact)
            .collect();
        deps.sort();
        deps.dedup();
        modules.push(Package {
            name: artifact,
            dir,
            deps,
        });
    }
    modules.sort_by(|a, b| a.dir.cmp(&b.dir));
    graph.packages.extend(modules);
    graph.kinds.push("maven".into());
    Ok(())
}

/// A Python project name as Python packaging compares them (PEP 503): lowercase, every
/// run of `-`, `_` and `.` one `-`.
fn python_name(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.trim().chars() {
        if matches!(c, '-' | '_' | '.') {
            dash = true;
        } else {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// The name a requirement (PEP 508: `acme-core>=1 ; python_version >= '3.10'`) is of.
fn requirement_name(requirement: &str) -> String {
    let end = requirement
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(requirement.len());
    python_name(&requirement[..end])
}

fn uv(root: &Path, graph: &mut Graph) -> Result<(), String> {
    let Ok(text) = fs::read_to_string(root.join("pyproject.toml")) else {
        return Ok(());
    };
    let top: toml::Table = text.parse().map_err(|e| format!("pyproject.toml: {e}"))?;
    let Some(workspace) = top
        .get("tool")
        .and_then(|t| t.get("uv"))
        .and_then(|t| t.get("workspace"))
        .and_then(|v| v.as_table())
    else {
        return Ok(());
    };
    let mut dirs: Vec<PathBuf> = members(
        root,
        &strings(workspace.get("members")),
        &strings(workspace.get("exclude")),
    )
    .into_iter()
    .filter(|d| d.join("pyproject.toml").is_file())
    .collect();
    if top.contains_key("project") {
        dirs.insert(0, root.to_path_buf());
    }
    let croot = canonical(root);
    let mut found: Vec<(String, String, Vec<String>)> = Vec::new();
    for dir in dirs {
        let rel = relative(&croot, &canonical(&dir));
        let file = if rel.is_empty() {
            "pyproject.toml".to_owned()
        } else {
            format!("{rel}/pyproject.toml")
        };
        let text =
            fs::read_to_string(dir.join("pyproject.toml")).map_err(|e| format!("{file}: {e}"))?;
        let manifest: toml::Table = text.parse().map_err(|e| format!("{file}: {e}"))?;
        let Some(project) = manifest.get("project") else {
            return Err(format!("{file}: no [project]"));
        };
        let Some(name) = project.get("name").and_then(|n| n.as_str()) else {
            return Err(format!("{file}: no project name"));
        };
        // What it requires: its dependencies, its extras and its dependency groups.
        let mut requires = strings(project.get("dependencies"));
        for table in [
            project.get("optional-dependencies"),
            manifest.get("dependency-groups"),
        ]
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_table())
        {
            for list in table.values() {
                requires.extend(strings(Some(list)));
            }
        }
        found.push((
            rel,
            python_name(name),
            requires.iter().map(|r| requirement_name(r)).collect(),
        ));
    }
    let names: BTreeSet<String> = found.iter().map(|(_, n, _)| n.clone()).collect();
    for (dir, name, deps) in found {
        let mut deps: Vec<String> = deps
            .into_iter()
            .filter(|d| names.contains(d) && *d != name)
            .collect();
        deps.sort();
        deps.dedup();
        graph.packages.push(Package { name, dir, deps });
    }
    graph.kinds.push("uv".into());
    Ok(())
}

/// The packages of the repository at `root`.
pub fn detect(root: &Path) -> Result<Graph, String> {
    let mut graph = Graph::default();
    cargo(root, &mut graph)?;
    npm(root, &mut graph)?;
    go(root, &mut graph)?;
    maven(root, &mut graph)?;
    uv(root, &mut graph)?;
    builds::gradle(root, &mut graph)?;
    builds::dotnet(root, &mut graph)?;
    builds::dart(root, &mut graph)?;
    Ok(graph)
}

/// Files whose change can touch anything: then everything is affected.
fn uncertain(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let at_root = !path.contains('/');
    (at_root
        && matches!(
            name,
            "Cargo.toml"
                | "package.json"
                | "go.work"
                | "go.work.sum"
                | "pom.xml"
                | "pyproject.toml"
                | "pubspec.yaml"
                | "gradlew"
                | "gradlew.bat"
        ))
        || matches!(
            name,
            "Cargo.lock"
                | "package-lock.json"
                | "pnpm-lock.yaml"
                | "pnpm-workspace.yaml"
                | "yarn.lock"
                | "rust-toolchain"
                | "rust-toolchain.toml"
                | ".npmrc"
                | "uv.lock"
                | ".python-version"
                | "settings.gradle"
                | "settings.gradle.kts"
                | "gradle.properties"
                | "global.json"
                | "pubspec.lock"
        )
        // Of Gradle: the scripts that are of no project.
        || (at_root && (name.ends_with(".gradle") || name.ends_with(".gradle.kts")))
        || ["gradle/", "buildSrc/", "build-logic/"].iter().any(|d| path.starts_with(d))
        // Of .NET: what it reads in every folder above a project.
        || (name.starts_with("Directory.") && [".props", ".targets"].iter().any(|e| name.ends_with(e)))
        || name.eq_ignore_ascii_case("nuget.config")
        || name.ends_with(".sln")
        || name.ends_with(".slnx")
        || path.starts_with(".runix/")
        || path.starts_with(".github/")
        || path.starts_with(".cargo/")
        || path.starts_with(".mvn/")
}

impl Graph {
    /// The package a file is in: the one with the deepest folder containing it.
    pub fn package_of(&self, path: &str) -> Option<&Package> {
        self.packages
            .iter()
            .filter(|p| {
                p.dir.is_empty() || path == p.dir || path.starts_with(&format!("{}/", p.dir))
            })
            .max_by_key(|p| p.dir.len())
    }

    /// What `changed` touches. `None` (no way to know what changed) touches everything.
    pub fn affected(&self, changed: Option<&[String]>) -> Affected {
        let Some(changed) = changed else {
            return Affected::everything("what changed is not known");
        };
        if self.packages.is_empty() {
            return Affected::everything(
                "no workspace (Cargo, npm, Go, Maven, uv, Gradle, .NET or Dart) was found",
            );
        }
        let mut direct = BTreeSet::new();
        for path in changed {
            if uncertain(path) {
                return Affected::everything(format!("{path} can touch every package"));
            }
            match self.package_of(path) {
                Some(p) => {
                    direct.insert(p.name.clone());
                }
                None => return Affected::everything(format!("{path} is in no package")),
            }
        }
        // Everything that depends on them, transitively.
        let mut dependents = BTreeSet::new();
        let mut frontier: Vec<String> = direct.iter().cloned().collect();
        while let Some(name) = frontier.pop() {
            for p in &self.packages {
                if p.deps.contains(&name)
                    && !direct.contains(&p.name)
                    && dependents.insert(p.name.clone())
                {
                    frontier.push(p.name.clone());
                }
            }
        }
        Affected {
            all: None,
            direct,
            dependents,
        }
    }
}

/// Marks the jobs of the plan that no change touches: those whose `packages` are all
/// untouched. A job without `packages`, or naming a package the graph does not know,
/// runs (when in doubt, run more).
pub fn apply(plan: &mut runix_workflow::Plan, graph: &Graph, affected: &Affected) {
    if affected.all.is_some() {
        return;
    }
    for job in &mut plan.jobs {
        if job.packages.is_empty() || job.skip.is_some() {
            continue;
        }
        let known = job
            .packages
            .iter()
            .all(|p| graph.packages.iter().any(|g| &g.name == p));
        if known && !job.packages.iter().any(|p| affected.touches(p)) {
            job.skip = Some(runix_workflow::Skip::Unaffected(format!(
                "no change touches {}",
                job.packages.join(", ")
            )));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("runix-mono-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (path, text) in files {
            let p = dir.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        dir
    }

    fn changed(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn a_cargo_workspace_and_what_a_change_touches() {
        let root = repo(
            "cargo",
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"site\"\nversion = \"0.1.0\"\n[dependencies]\nweb = { path = \"crates/web\" }\n[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/old\"]\n[workspace.dependencies]\ncore = { path = \"crates/core\" }\n",
                ),
                (
                    "crates/core/Cargo.toml",
                    "[package]\nname = \"core\"\nversion = \"0.1.0\"\n",
                ),
                ("crates/core/src/lib.rs", ""),
                (
                    "crates/api/Cargo.toml",
                    "[package]\nname = \"api\"\nversion = \"0.1.0\"\n[dependencies]\ncore = { workspace = true }\nserde = \"1\"\n",
                ),
                (
                    "crates/web/Cargo.toml",
                    "[package]\nname = \"web\"\nversion = \"0.1.0\"\n[target.'cfg(unix)'.dev-dependencies]\napi = { path = \"../api\" }\n",
                ),
                (
                    "crates/cli/Cargo.toml",
                    "[package]\nname = \"cli\"\nversion = \"0.1.0\"\n",
                ),
                (
                    "crates/old/Cargo.toml",
                    "[package]\nname = \"old\"\nversion = \"0.1.0\"\n",
                ),
            ],
        );
        let graph = detect(&root).unwrap();
        assert_eq!(graph.kinds, ["cargo"]);
        let names: Vec<(&str, &str, Vec<String>)> = graph
            .packages
            .iter()
            .map(|p| (p.name.as_str(), p.dir.as_str(), p.deps.clone()))
            .collect();
        assert_eq!(
            names,
            [
                ("site", "", vec!["web".to_string()]),
                ("api", "crates/api", vec!["core".to_string()]),
                ("cli", "crates/cli", vec![]),
                ("core", "crates/core", vec![]),
                ("web", "crates/web", vec!["api".to_string()]),
            ]
        );
        // core changed: api, then web, then site depend on it; cli does not.
        let a = graph.affected(Some(&changed(&["crates/core/src/lib.rs"])));
        assert_eq!(a.all, None);
        assert_eq!(a.direct, BTreeSet::from(["core".to_string()]));
        assert_eq!(
            a.dependents,
            BTreeSet::from(["api".into(), "site".into(), "web".into()])
        );
        assert!(!a.touches("cli"));
        // A file at the root is in the root package.
        let a = graph.affected(Some(&changed(&["README.md"])));
        assert_eq!(a.direct, BTreeSet::from(["site".to_string()]));
        assert!(!a.touches("core"));
        // Doubt: everything.
        for path in [
            "Cargo.lock",
            "Cargo.toml",
            ".runix/pipeline.yml",
            ".github/workflows/ci.yml",
        ] {
            let a = graph.affected(Some(&changed(&[path])));
            assert!(a.all.is_some() && a.touches("cli"), "{path}");
        }
        assert!(graph.affected(None).touches("cli"));
        // A member's own manifest is its own: only it and its dependents.
        let a = graph.affected(Some(&changed(&["crates/cli/Cargo.toml"])));
        assert_eq!(a.direct, BTreeSet::from(["cli".to_string()]));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_npm_workspace_and_a_file_in_no_package() {
        let root = repo(
            "npm",
            &[
                (
                    "package.json",
                    r#"{"private": true, "workspaces": ["packages/*", "apps/web"]}"#,
                ),
                (
                    "packages/ui/package.json",
                    r#"{"name": "@acme/ui", "dependencies": {"react": "19"}}"#,
                ),
                ("packages/utils/package.json", r#"{"name": "@acme/utils"}"#),
                (
                    "apps/web/package.json",
                    r#"{"name": "web", "dependencies": {"@acme/ui": "workspace:*"}, "devDependencies": {"@acme/utils": "*"}}"#,
                ),
                ("apps/admin/package.json", r#"{"name": "admin"}"#),
            ],
        );
        let graph = detect(&root).unwrap();
        assert_eq!(graph.kinds, ["npm"]);
        assert_eq!(graph.packages.len(), 3, "{:?}", graph.packages);
        let a = graph.affected(Some(&changed(&["packages/ui/src/Button.tsx"])));
        assert_eq!(a.dependents, BTreeSet::from(["web".to_string()]));
        // apps/admin is not in the workspaces: a change there is a doubt.
        let a = graph.affected(Some(&changed(&["apps/admin/index.js"])));
        assert!(a.all.as_deref().unwrap().contains("in no package"));
        assert!(
            graph
                .affected(Some(&changed(&["pnpm-lock.yaml"])))
                .all
                .is_some()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn jobs_nobody_touches_are_dropped_and_doubt_runs_them() {
        let graph = Graph {
            kinds: vec!["cargo".into()],
            packages: vec![
                Package {
                    name: "core".into(),
                    dir: "crates/core".into(),
                    deps: vec![],
                },
                Package {
                    name: "api".into(),
                    dir: "crates/api".into(),
                    deps: vec!["core".into()],
                },
                Package {
                    name: "cli".into(),
                    dir: "crates/cli".into(),
                    deps: vec![],
                },
            ],
        };
        let workflow = runix_workflow::parse(
            "jobs:\n  api:\n    runner: linux\n    packages: [api]\n    steps:\n      - run: cargo test -p api\n  cli:\n    runner: linux\n    packages: [cli]\n    steps:\n      - run: cargo test -p cli\n  all:\n    runner: linux\n    steps:\n      - run: cargo fmt --check\n  ghost:\n    runner: linux\n    packages: [ghost]\n    steps:\n      - run: 'true'\n",
        )
        .unwrap();
        let mut plan = runix_workflow::plan(&workflow, &Default::default());
        apply(
            &mut plan,
            &graph,
            &graph.affected(Some(&changed(&["crates/core/src/lib.rs"]))),
        );
        let skipped: Vec<(&str, bool)> = plan
            .jobs
            .iter()
            .map(|j| (j.id.as_str(), j.skip.is_some()))
            .collect();
        assert_eq!(
            skipped,
            [
                ("api", false),
                ("cli", true),
                ("all", false),
                ("ghost", false)
            ]
        );
        let mut plan = runix_workflow::plan(&workflow, &Default::default());
        apply(&mut plan, &graph, &graph.affected(None));
        assert!(plan.jobs.iter().all(|j| j.skip.is_none()));
    }

    #[test]
    fn a_go_workspace_as_go_itself_reads_it() {
        let root = repo(
            "go",
            &[
                (
                    "go.work",
                    "go 1.22\n\n// The modules of the repository.\nuse (\n\t./core\n\t./api // the service\n\t\"./tools/gen\"\n)\nuse ./web\n",
                ),
                ("core/go.mod", "module example.com/acme/core\n\ngo 1.22\n"),
                (
                    "core/core.go",
                    "package core\n\nfunc Name() string { return \"core\" }\n",
                ),
                (
                    "api/go.mod",
                    "module example.com/acme/api\n\ngo 1.22\n\nrequire example.com/acme/core v0.0.0\n",
                ),
                (
                    "api/api.go",
                    "package api\n\nimport \"example.com/acme/core\"\n\nfunc Name() string { return \"api of \" + core.Name() }\n",
                ),
                (
                    "web/go.mod",
                    "module example.com/acme/web\n\ngo 1.22\n\nrequire (\n\texample.com/acme/api v0.0.0\n\texample.com/acme/core v0.0.0 // indirect\n)\n",
                ),
                (
                    "web/main.go",
                    "package main\n\nimport \"example.com/acme/api\"\n\nfunc main() { println(api.Name()) }\n",
                ),
                (
                    "tools/gen/go.mod",
                    "module example.com/acme/gen\n\ngo 1.22\n",
                ),
                ("tools/gen/main.go", "package main\n\nfunc main() {}\n"),
                // Not used by the workspace.
                ("old/go.mod", "module example.com/acme/old\n\ngo 1.22\n"),
            ],
        );
        let graph = detect(&root).unwrap();
        assert_eq!(graph.kinds, ["go"]);
        let names: Vec<(&str, &str, Vec<String>)> = graph
            .packages
            .iter()
            .map(|p| (p.name.as_str(), p.dir.as_str(), p.deps.clone()))
            .collect();
        assert_eq!(
            names,
            [
                ("example.com/acme/core", "core", vec![]),
                (
                    "example.com/acme/api",
                    "api",
                    vec!["example.com/acme/core".to_string()]
                ),
                ("example.com/acme/gen", "tools/gen", vec![]),
                (
                    "example.com/acme/web",
                    "web",
                    vec![
                        "example.com/acme/api".to_string(),
                        "example.com/acme/core".to_string()
                    ]
                ),
            ]
        );
        let a = graph.affected(Some(&changed(&["core/core.go"])));
        assert_eq!(
            a.dependents,
            BTreeSet::from(["example.com/acme/api".into(), "example.com/acme/web".into()])
        );
        assert!(!a.touches("example.com/acme/gen"));
        let a = graph.affected(Some(&changed(&["api/go.sum"])));
        assert_eq!(
            a.direct,
            BTreeSet::from(["example.com/acme/api".to_string()])
        );
        for path in ["go.work", "go.work.sum", "old/go.mod"] {
            assert!(
                graph.affected(Some(&changed(&[path]))).all.is_some(),
                "{path}"
            );
        }
        // The same modules as Go's own, which builds the workspace from them.
        let go = |args: &[&str]| {
            std::process::Command::new("go")
                .args(args)
                .current_dir(&root)
                .env("GOPROXY", "off")
                .env("GOTOOLCHAIN", "local")
                .output()
        };
        match go(&["list", "-m"]) {
            Ok(out) => {
                assert!(out.status.success(), "{out:?}");
                let mut listed: Vec<String> = String::from_utf8(out.stdout)
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect();
                listed.sort();
                let mut ours: Vec<String> = graph.packages.iter().map(|p| p.name.clone()).collect();
                ours.sort();
                assert_eq!(listed, ours);
                // web runs with api and core of the workspace, not of anywhere else.
                let out = go(&["run", "./web"]).unwrap();
                assert!(out.status.success(), "{out:?}");
                assert_eq!(String::from_utf8_lossy(&out.stderr), "api of core\n");
            }
            Err(e) => eprintln!("skipped: no go here ({e})"),
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_maven_reactor_as_maven_itself_orders_it() {
        let parent = |of: &str| {
            format!(
                "<parent><groupId>org.acme</groupId><artifactId>{of}</artifactId><version>1.0</version></parent>"
            )
        };
        let root = repo(
            "maven",
            &[
                (
                    "pom.xml",
                    "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion>\n<groupId>org.acme</groupId><artifactId>parent</artifactId><version>1.0</version><packaging>pom</packaging>\n<!-- The modules. -->\n<modules><module>core</module><module>libs</module><module>web</module><module>tool</module></modules></project>\n",
                ),
                (
                    "libs/pom.xml",
                    &format!(
                        "<project><modelVersion>4.0.0</modelVersion>{}<artifactId>libs</artifactId><packaging>pom</packaging><modules><module>api</module></modules></project>\n",
                        parent("parent")
                    ),
                ),
                (
                    "core/pom.xml",
                    &format!(
                        "<project><modelVersion>4.0.0</modelVersion>{}<artifactId>core</artifactId></project>\n",
                        parent("parent")
                    ),
                ),
                (
                    "tool/pom.xml",
                    &format!(
                        "<project><modelVersion>4.0.0</modelVersion>{}<artifactId>tool</artifactId></project>\n",
                        parent("parent")
                    ),
                ),
                (
                    "libs/api/pom.xml",
                    &format!(
                        "<project><modelVersion>4.0.0</modelVersion>{}<artifactId>api</artifactId>\n<dependencies><dependency><groupId>${{project.groupId}}</groupId><artifactId>core</artifactId><version>${{project.version}}</version></dependency></dependencies></project>\n",
                        parent("libs")
                    ),
                ),
                (
                    "web/pom.xml",
                    &format!(
                        "<project><modelVersion>4.0.0</modelVersion>{}<artifactId>web</artifactId>\n<dependencies><dependency><groupId>org.acme</groupId><artifactId>api</artifactId><version>1.0</version></dependency><dependency><groupId>junit</groupId><artifactId>junit</artifactId><version>4.13.2</version><scope>test</scope></dependency></dependencies>\n<dependencyManagement><dependencies><dependency><groupId>org.acme</groupId><artifactId>tool</artifactId><version>1.0</version></dependency></dependencies></dependencyManagement></project>\n",
                        parent("parent")
                    ),
                ),
                ("web/src/main/java/App.java", "class App {}\n"),
                // Not a module of the reactor.
                (
                    "old/pom.xml",
                    "<project><modelVersion>4.0.0</modelVersion><groupId>org.acme</groupId><artifactId>old</artifactId><version>1.0</version></project>\n",
                ),
            ],
        );
        let graph = detect(&root).unwrap();
        assert_eq!(graph.kinds, ["maven"]);
        let names: Vec<(&str, &str, Vec<String>)> = graph
            .packages
            .iter()
            .map(|p| (p.name.as_str(), p.dir.as_str(), p.deps.clone()))
            .collect();
        let deps = |d: &[&str]| d.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                ("parent", "", deps(&[])),
                ("core", "core", deps(&["parent"])),
                ("libs", "libs", deps(&["parent"])),
                ("api", "libs/api", deps(&["core", "libs"])),
                ("tool", "tool", deps(&["parent"])),
                ("web", "web", deps(&["api", "parent"])),
            ]
        );
        let a = graph.affected(Some(&changed(&["web/src/main/java/App.java"])));
        assert_eq!(a.direct, BTreeSet::from(["web".to_string()]));
        assert!(a.dependents.is_empty());
        for path in ["pom.xml", ".mvn/maven.config"] {
            assert!(
                graph.affected(Some(&changed(&[path]))).all.is_some(),
                "{path}"
            );
        }
        // Outside the modules: in the folder of the parent, which every module inherits.
        let a = graph.affected(Some(&changed(&["old/pom.xml"])));
        assert_eq!(a.direct, BTreeSet::from(["parent".to_string()]));
        assert_eq!(a.dependents.len(), 5);
        // What Maven itself builds again when a module changes (`-pl :M -amd`): the
        // module and every module of the reactor that depends on it, or inherits from it.
        for module in ["core", "libs", "tool", "api"] {
            let dir = &graph
                .packages
                .iter()
                .find(|p| p.name == module)
                .unwrap()
                .dir;
            let a = graph.affected(Some(&changed(&[&format!("{dir}/pom.xml")])));
            let mut ours: Vec<String> = a.direct.iter().chain(&a.dependents).cloned().collect();
            ours.sort();
            let out = match std::process::Command::new("mvn")
                .args(["-B", "-o", "-pl", &format!(":{module}"), "-amd", "validate"])
                .current_dir(&root)
                .output()
            {
                Ok(out) => out,
                Err(e) => {
                    eprintln!("skipped: no mvn here ({e})");
                    break;
                }
            };
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{text}");
            let mut theirs: Vec<String> = text
                .lines()
                .filter_map(|l| l.strip_prefix("[INFO] Building "))
                .filter_map(|l| l.split_whitespace().next().map(str::to_owned))
                .collect();
            theirs.sort();
            assert_eq!(ours, theirs, "{module}: {text}");
        }
        let _ = fs::remove_dir_all(root);
    }

    /// Its packages: their name, their folder, what they depend on.
    fn listed(graph: &Graph) -> Vec<(&str, &str, Vec<&str>)> {
        (graph.packages.iter())
            .map(|p| {
                let deps = p.deps.iter().map(String::as_str).collect();
                (p.name.as_str(), p.dir.as_str(), deps)
            })
            .collect()
    }

    #[test]
    fn a_gradle_build_as_gradle_itself_builds_it() {
        let java = "plugins { `java-library` }\n";
        let root = repo(
            "gradle",
            &[
                (
                    "settings.gradle.kts",
                    "rootProject.name = \"acme\"\ninclude(\":core\", \"libs:api\")\ninclude(\n    \":tool\", // for all\n    \":web\",\n)\n",
                ),
                (
                    "build.gradle.kts",
                    "// project(\":web\") is no dependency\n",
                ),
                ("core/build.gradle.kts", java),
                (
                    "libs/api/build.gradle.kts",
                    "plugins { `java-library` }\ndependencies { api(project(\":core\")) }\n",
                ),
                ("tool/build.gradle", "plugins { id 'java-library' }\n"),
                (
                    "web/build.gradle",
                    "plugins { id 'java-library' }\ndependencies {\n  implementation project(path: ':libs:api')\n}\n",
                ),
            ],
        );
        let graph = detect(&root).unwrap();
        assert_eq!(graph.kinds, ["gradle"]);
        assert_eq!(
            listed(&graph),
            [
                ("core", "core", vec![]),
                ("libs", "libs", vec![]),
                ("libs:api", "libs/api", vec!["core"]),
                ("tool", "tool", vec![]),
                ("web", "web", vec!["libs:api"]),
            ]
        );
        for path in ["build.gradle.kts", "gradle/libs.versions.toml", "README.md"] {
            let a = graph.affected(Some(&changed(&[path])));
            assert!(a.all.is_some(), "{path}");
        }
        for name in ["core", "libs:api"] {
            let file = format!("{}/src/main/java/A.java", name.replace(':', "/"));
            let a = graph.affected(Some(&changed(&[&file])));
            let ours: BTreeSet<String> = a.direct.union(&a.dependents).cloned().collect();
            let task = format!(":{name}:buildDependents");
            let out = std::process::Command::new("gradle")
                .args(["--offline", "--no-daemon", "--dry-run", &task])
                .current_dir(&root)
                .output();
            let Ok(out) = out else {
                eprintln!("skipped: no gradle here");
                break;
            };
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "{text}{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let theirs: BTreeSet<String> = (text.lines())
                .filter_map(|l| {
                    l.strip_prefix(':')?
                        .strip_suffix(":buildDependents SKIPPED")
                })
                .map(str::to_owned)
                .collect();
            assert_eq!(ours, theirs, "{name}: {text}");
        }

        // What every project is built with, and what is only known to Gradle.
        fs::create_dir_all(root.join("buildSrc/src/main/kotlin")).unwrap();
        let plugin = "dependencies { add(\"implementation\", project(\":tool\")) }\n";
        fs::write(root.join("buildSrc/src/main/kotlin/a.gradle.kts"), plugin).unwrap();
        let graph = detect(&root).unwrap();
        let a = graph.affected(Some(&changed(&["tool/a.txt"])));
        assert_eq!(a.dependents.len(), 4);
        let settings = "listOf(\"core\").forEach { include(it) }\n";
        fs::write(root.join("settings.gradle.kts"), settings).unwrap();
        assert!(detect(&root).unwrap_err().contains("computed"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_solution_of_dotnet() {
        let project = |body: &str| {
            format!(
                "\u{feff}<Project Sdk=\"Microsoft.NET.Sdk\">\n  <ItemGroup>\n    {body}\n  </ItemGroup>\n</Project>\n"
            )
        };
        let root = repo(
            "dotnet",
            &[
                ("Acme.slnx", "<Solution />"),
                ("src/Core/Acme.Core.csproj", &project("")),
                (
                    "src/Api/Acme.Api.csproj",
                    &project("<ProjectReference Include=\"..\\core\\Acme.Core.csproj\" />"),
                ),
                (
                    "src/Cli/Acme.Cli.fsproj",
                    &project("<Compile Include=\"..\\Api\\Shared\\*.fs\" />"),
                ),
                (
                    "src/Other/Other.csproj",
                    &project("<None Include=\"a.txt\" />"),
                ),
                (
                    "tests/Api/Acme.Api.Tests.csproj",
                    &project(
                        "<ProjectReference Include=\"$(MSBuildThisFileDirectory)..\\..\\src\\Api\\Acme.Api.csproj;..\\..\\src\\Other\\Other.csproj\" />",
                    ),
                ),
            ],
        );
        let graph = detect(&root).unwrap();
        assert_eq!(graph.kinds, ["dotnet"]);
        assert_eq!(
            listed(&graph),
            [
                ("Acme.Api", "src/Api", vec!["Acme.Core"]),
                ("Acme.Cli", "src/Cli", vec!["Acme.Api"]),
                ("Acme.Core", "src/Core", vec![]),
                ("Other", "src/Other", vec![]),
                ("Acme.Api.Tests", "tests/Api", vec!["Acme.Api", "Other"]),
            ]
        );
        let a = graph.affected(Some(&changed(&["src/Other/a.txt"])));
        assert_eq!(a.dependents, BTreeSet::from(["Acme.Api.Tests".to_owned()]));
        for path in ["src/Directory.Build.props", "Acme.slnx", "NuGet.Config"] {
            let a = graph.affected(Some(&changed(&[path])));
            assert!(a.all.is_some(), "{path}");
        }
        let odd = project("<ProjectReference Include=\"$(Root)Core.csproj\" />");
        fs::write(root.join("src/Other/Other.csproj"), odd).unwrap();
        assert!(detect(&root).unwrap_err().contains("only known to MSBuild"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_workspace_of_dart() {
        let member = |name: &str, more: &str| {
            format!("name: {name}\nenvironment:\n  sdk: ^3.6.0\nresolution: workspace\n{more}")
        };
        let root = repo(
            "dart",
            &[
                (
                    "pubspec.yaml",
                    "name: _\nenvironment:\n  sdk: ^3.6.0\nworkspace:\n  - packages/core\n  - packages/app\n  - tool\n",
                ),
                ("packages/core/pubspec.yaml", &member("core", "")),
                (
                    "packages/app/pubspec.yaml",
                    &member("app", "dependencies:\n  core: any\n  path: any\n"),
                ),
                (
                    "tool/pubspec.yaml",
                    &member("tool", "dev_dependencies:\n  app: any\n"),
                ),
            ],
        );
        let graph = detect(&root).unwrap();
        assert_eq!(graph.kinds, ["dart"]);
        let wanted = [
            ("app", "packages/app", vec!["core"]),
            ("core", "packages/core", vec![]),
            ("tool", "tool", vec!["app"]),
        ];
        assert_eq!(listed(&graph), wanted);
        let a = graph.affected(Some(&changed(&["packages/core/lib/a.dart"])));
        assert_eq!(a.dependents.len(), 2);
        assert!(
            (graph.affected(Some(&changed(&["pubspec.lock"]))).all).is_some()
                && (graph
                    .affected(Some(&changed(&["analysis_options.yaml"])))
                    .all)
                    .is_some()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_uv_workspace_as_uv_itself_resolves_it() {
        let root = repo(
            "uv",
            &[
                (
                    "pyproject.toml",
                    "[project]\nname = \"acme\"\nversion = \"0.1.0\"\nrequires-python = \">=3.10\"\ndependencies = []\n\n[tool.uv.workspace]\nmembers = [\"packages/*\", \"apps/web\"]\nexclude = [\"packages/gen\"]\n",
                ),
                (
                    "packages/core/pyproject.toml",
                    "[project]\nname = \"acme-core\"\nversion = \"0.1.0\"\nrequires-python = \">=3.10\"\n",
                ),
                (
                    "packages/api/pyproject.toml",
                    "[project]\nname = \"acme_api\"\nversion = \"0.1.0\"\nrequires-python = \">=3.10\"\ndependencies = [\"Acme.Core>=0.1 ; python_version >= '3.10'\"]\n[tool.uv.sources]\nacme-core = { workspace = true }\n",
                ),
                (
                    "apps/web/pyproject.toml",
                    "[project]\nname = \"web\"\nversion = \"0.1.0\"\nrequires-python = \">=3.10\"\n[project.optional-dependencies]\napi = [\"acme-api\"]\n[dependency-groups]\ndev = [\"acme-core\"]\n[tool.uv.sources]\nacme-api = { workspace = true }\nacme-core = { workspace = true }\n",
                ),
                ("apps/web/src/web/__init__.py", ""),
                // Left out of the workspace.
                (
                    "packages/gen/pyproject.toml",
                    "[project]\nname = \"gen\"\nversion = \"0.1.0\"\n",
                ),
            ],
        );
        let graph = detect(&root).unwrap();
        assert_eq!(graph.kinds, ["uv"]);
        let names: Vec<(&str, &str, Vec<String>)> = graph
            .packages
            .iter()
            .map(|p| (p.name.as_str(), p.dir.as_str(), p.deps.clone()))
            .collect();
        let deps = |d: &[&str]| d.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                ("acme", "", deps(&[])),
                ("web", "apps/web", deps(&["acme-api", "acme-core"])),
                ("acme-api", "packages/api", deps(&["acme-core"])),
                ("acme-core", "packages/core", deps(&[])),
            ]
        );
        let a = graph.affected(Some(&changed(&["apps/web/src/web/__init__.py"])));
        assert_eq!(a.direct, BTreeSet::from(["web".to_string()]));
        for path in ["pyproject.toml", "uv.lock"] {
            assert!(
                graph.affected(Some(&changed(&[path]))).all.is_some(),
                "{path}"
            );
        }
        // What uv itself says depends on each member (`uv tree --invert --package`).
        let uv = |args: &[&str]| {
            std::process::Command::new("uv")
                .args(args)
                .current_dir(&root)
                .env("UV_OFFLINE", "1")
                .env("UV_PYTHON_DOWNLOADS", "never")
                .output()
        };
        match uv(&["lock"]) {
            Ok(out) => {
                assert!(out.status.success(), "{out:?}");
                for member in ["acme-core", "acme-api", "web"] {
                    let dir = &graph
                        .packages
                        .iter()
                        .find(|p| p.name == member)
                        .unwrap()
                        .dir;
                    let a = graph.affected(Some(&changed(&[&format!("{dir}/pyproject.toml")])));
                    let mut ours: Vec<String> =
                        a.direct.iter().chain(&a.dependents).cloned().collect();
                    ours.sort();
                    let out = uv(&["tree", "--frozen", "--invert", "--package", member]).unwrap();
                    assert!(out.status.success(), "{out:?}");
                    let text = String::from_utf8_lossy(&out.stdout);
                    let mut theirs: Vec<String> = text
                        .lines()
                        .filter_map(|l| {
                            l.trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
                                .split_whitespace()
                                .next()
                                .map(str::to_owned)
                        })
                        .collect();
                    theirs.sort();
                    theirs.dedup();
                    assert_eq!(ours, theirs, "{member}: {text}");
                }
            }
            Err(e) => eprintln!("skipped: no uv here ({e})"),
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn no_workspace_means_everything() {
        let root = repo("none", &[("main.go", "package main")]);
        let graph = detect(&root).unwrap();
        assert!(graph.packages.is_empty());
        assert!(graph.affected(Some(&changed(&["main.go"]))).all.is_some());
        let _ = fs::remove_dir_all(root);
    }
}
