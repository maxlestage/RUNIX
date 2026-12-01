//! Monorepo intelligence: build and test what a change really touches.
//!
//! The packages of the repository and what they depend on are read from the
//! repository itself: a Cargo workspace (its members, their `path` dependencies,
//! `workspace = true` ones included) or an npm/pnpm/yarn workspace (its `workspaces`,
//! the dependencies between them). From the files a change touches come the packages
//! it changes, then, transitively, every package that depends on them.
//!
//! Conservative: when the impact of a change is uncertain (a file outside every
//! package, a workspace manifest, a lockfile, the configuration of the CI, or no way
//! to know what changed), **everything** is affected and the broader checks run.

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
    /// `cargo`, `npm`, or both.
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

/// The packages of the repository at `root`.
pub fn detect(root: &Path) -> Result<Graph, String> {
    let mut graph = Graph::default();
    cargo(root, &mut graph)?;
    npm(root, &mut graph)?;
    Ok(graph)
}

/// Files whose change can touch anything: then everything is affected.
fn uncertain(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let at_root = !path.contains('/');
    (at_root && matches!(name, "Cargo.toml" | "package.json"))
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
        )
        || path.starts_with(".runix/")
        || path.starts_with(".github/")
        || path.starts_with(".cargo/")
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
            return Affected::everything("no workspace (Cargo or npm) was found");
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
    fn no_workspace_means_everything() {
        let root = repo("none", &[("main.go", "package main")]);
        let graph = detect(&root).unwrap();
        assert!(graph.packages.is_empty());
        assert!(graph.affected(Some(&changed(&["main.go"]))).all.is_some());
        let _ = fs::remove_dir_all(root);
    }
}
