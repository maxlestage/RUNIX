//! The caches a job asks for by the name of a tool (`cache: cargo`): the variables that
//! put its downloads in a folder of the workspace, what is kept of that folder, its build
//! output where keeping it saves time, and the lockfiles that say what is in it. They
//! are kept as any other folders of the job ([`crate::folders`]).
//!
//! The downloads are in [`FOLDER`], which Git and `cargo package` do not see. A variable
//! the workflow sets itself stays as it is: the folder it names is kept instead, when it
//! is in the workspace.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use runix_workflow::PlannedJob;

use crate::{checkout, docker, inside};

/// Where the downloads of the tools are, in the workspace of a job.
pub const FOLDER: &str = ".runix-cache";

/// Folders whose lockfiles are those of others: what was copied in the project.
const COPIED: [&str; 2] = ["vendor", "node_modules"];

struct Tool {
    name: &'static str,
    /// The files that say what it downloads (globs).
    locks: &'static [&'static str],
    /// Whether they say all there is in what is kept: it is then kept once for them.
    /// Otherwise it is kept again whenever a run changed it.
    pinned: bool,
    downloads: &'static [Downloads],
    output: Option<Output>,
    config: Option<Config>,
    /// A variable and an option to add to it, unless it says that option: what the tool
    /// is asked for its folders to be kept.
    asked: Option<(&'static str, &'static str)>,
}

/// Downloads that variables put elsewhere.
struct Downloads {
    /// All given the same folder; the first one names them.
    variables: &'static [&'static str],
    /// The option that names the folder, when the variable holds options: it is added to
    /// those that are there.
    option: Option<&'static str>,
    /// The folder, in [`FOLDER`].
    folder: &'static str,
    /// What is kept in it; all of it when empty.
    kept: &'static [&'static str],
}

/// What a tool built, next to its lockfile.
struct Output {
    /// The file that says it is a project, when there is no lockfile.
    manifest: &'static str,
    folder: &'static str,
    /// The variable that puts it elsewhere.
    variable: &'static str,
    /// What may be put back in a workspace that is not where it was made; all of it when
    /// none: the tool builds again what moved.
    movable: Option<&'static [&'static str]>,
}

/// The settings of its user a tool reads where its downloads are: they are still read.
#[derive(Debug, PartialEq, Eq)]
struct Config {
    /// Where they are in the home of the user.
    home: &'static str,
    files: &'static [&'static str],
    /// The variable that keeps what the tool installs where it was.
    install: Option<&'static str>,
}

const COREPACK: Downloads = Downloads {
    variables: &["COREPACK_HOME"],
    option: None,
    folder: "corepack",
    kept: &[],
};

const TOOLS: [Tool; 17] = [
    Tool {
        name: "cargo",
        locks: &["**/Cargo.lock"],
        pinned: false,
        downloads: &[Downloads {
            variables: &["CARGO_HOME"],
            option: None,
            folder: "cargo",
            kept: &["registry", "git"],
        }],
        output: Some(Output {
            manifest: "Cargo.toml",
            folder: "target",
            variable: "CARGO_TARGET_DIR",
            movable: None,
        }),
        config: Some(Config {
            home: ".cargo",
            files: &["config.toml", "config", "credentials.toml", "credentials"],
            install: Some("CARGO_INSTALL_ROOT"),
        }),
        asked: None,
    },
    Tool {
        name: "npm",
        locks: &["**/package-lock.json", "**/npm-shrinkwrap.json"],
        pinned: true,
        downloads: &[Downloads {
            variables: &["npm_config_cache"],
            option: None,
            folder: "npm",
            kept: &["_cacache"],
        }],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "pnpm",
        locks: &["**/pnpm-lock.yaml"],
        pinned: true,
        downloads: &[
            // pnpm 11 reads the second name of each only, those before it the first only.
            Downloads {
                variables: &["npm_config_store_dir", "pnpm_config_store_dir"],
                option: None,
                folder: "pnpm/store",
                kept: &[],
            },
            // What it checked of a lockfile, which it asks the registry for otherwise.
            Downloads {
                variables: &["npm_config_cache_dir", "pnpm_config_cache_dir"],
                option: None,
                folder: "pnpm/cache",
                kept: &[],
            },
            COREPACK,
        ],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "yarn",
        locks: &["**/yarn.lock"],
        pinned: true,
        downloads: &[
            Downloads {
                variables: &["YARN_CACHE_FOLDER"],
                option: None,
                folder: CLASSIC,
                kept: &[],
            },
            Downloads {
                variables: &["YARN_GLOBAL_FOLDER"],
                option: None,
                folder: BERRY,
                kept: &[],
            },
            COREPACK,
        ],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "python",
        locks: &[
            "**/requirements*.txt",
            "**/requirements/*.txt",
            "**/uv.lock",
            "**/poetry.lock",
            "**/pdm.lock",
            "**/pylock.toml",
            "**/pylock.*.toml",
            "**/Pipfile.lock",
        ],
        pinned: false,
        downloads: &[
            Downloads {
                variables: &["PIP_CACHE_DIR"],
                option: None,
                folder: "python/pip",
                kept: &[],
            },
            Downloads {
                variables: &["UV_CACHE_DIR"],
                option: None,
                folder: "python/uv",
                kept: &[],
            },
            Downloads {
                variables: &["UV_PYTHON_CACHE_DIR"],
                option: None,
                folder: "python/uv-python",
                kept: &[],
            },
            Downloads {
                variables: &["POETRY_CACHE_DIR"],
                option: None,
                folder: "python/poetry",
                // Not the environments it makes there.
                kept: &["cache", "artifacts"],
            },
            Downloads {
                variables: &["PDM_CACHE_DIR"],
                option: None,
                folder: "python/pdm",
                kept: &[],
            },
            Downloads {
                variables: &["PIPENV_CACHE_DIR"],
                option: None,
                folder: "python/pipenv",
                kept: &[],
            },
        ],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "maven",
        locks: &[
            "**/pom.xml",
            "**/.mvn/extensions.xml",
            "**/.mvn/wrapper/maven-wrapper.properties",
        ],
        pinned: false,
        downloads: &[
            Downloads {
                variables: &["MAVEN_OPTS"],
                option: Some("-Dmaven.repo.local="),
                folder: "maven/repository",
                kept: &[],
            },
            // The Maven its wrapper (`mvnw`) downloads.
            Downloads {
                variables: &["MAVEN_USER_HOME"],
                option: None,
                folder: "maven",
                kept: &["wrapper"],
            },
        ],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "gradle",
        locks: &[
            "**/*.gradle",
            "**/*.gradle.kts",
            "**/gradle.lockfile",
            "**/gradle/*.versions.toml",
            "**/gradle-wrapper.properties",
        ],
        pinned: false,
        downloads: &[Downloads {
            variables: &["GRADLE_USER_HOME"],
            option: None,
            folder: "gradle",
            // With the JDKs it downloads for a build that asks for another one, not the
            // logs of its daemons.
            kept: &["caches", "wrapper", "jdks"],
        }],
        output: None,
        config: Some(Config {
            home: ".gradle",
            files: &[
                "gradle.properties",
                "init.gradle",
                "init.gradle.kts",
                "init.d",
            ],
            install: None,
        }),
        // One that a step leaves running writes in the workspace once it is removed, and
        // while it is read.
        asked: Some(("GRADLE_OPTS", "-Dorg.gradle.daemon=false")),
    },
    Tool {
        name: "swift",
        locks: &["**/Package.resolved"],
        pinned: false,
        // SwiftPM clones the dependencies of a package in its `.build`.
        downloads: &[],
        output: Some(Output {
            manifest: "Package.swift",
            folder: ".build",
            variable: "SWIFTPM_BUILD_DIR",
            // Its modules name where they were made, and Swift refuses them elsewhere
            // instead of building them again.
            movable: Some(&[
                "checkouts",
                "repositories",
                "artifacts",
                "workspace-state.json",
            ]),
        }),
        config: None,
        asked: None,
    },
    Tool {
        name: "rythme",
        locks: &["**/rythme.lock"],
        pinned: true,
        downloads: &[Downloads {
            variables: &["RYTHME_HOME"],
            option: None,
            folder: "rythme",
            // Not its copy of a package index, that its lockfile does without.
            kept: &["packages"],
        }],
        output: None,
        // What `rythme login` writes.
        config: Some(Config {
            home: ".rythme",
            files: &["credentials.toml"],
            install: None,
        }),
        asked: None,
    },
    Tool {
        name: "go",
        // What a module needs, when it has no sum (it needs none of others).
        locks: &["**/go.sum", "**/go.work.sum", "**/go.mod"],
        pinned: false,
        downloads: &[
            Downloads {
                variables: &["GOMODCACHE"],
                option: None,
                folder: "go/mod",
                // What it downloaded, not what it unpacked from it, which nobody may write.
                kept: &["cache"],
            },
            // What it built, by its content.
            Downloads {
                variables: &["GOCACHE"],
                option: None,
                folder: "go/build",
                kept: &[],
            },
        ],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "bundler",
        locks: &["**/Gemfile.lock", "**/gems.locked"],
        pinned: true,
        // The gems as they are installed, those that are compiled too, by version of Ruby.
        downloads: &[Downloads {
            variables: &["BUNDLE_PATH"],
            option: None,
            folder: "bundler",
            kept: &[],
        }],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "composer",
        locks: &["**/composer.lock"],
        pinned: true,
        downloads: &[Downloads {
            variables: &["COMPOSER_CACHE_DIR"],
            option: None,
            folder: "composer",
            // Not what its registry said, which its lockfile does without.
            kept: &["files", "vcs"],
        }],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "nuget",
        locks: &[
            "**/packages.lock.json",
            "**/packages.*.lock.json",
            "**/*.csproj",
            "**/*.fsproj",
            "**/*.vbproj",
            "**/Directory.Packages.props",
            "**/global.json",
        ],
        pinned: false,
        downloads: &[Downloads {
            variables: &["NUGET_PACKAGES"],
            option: None,
            folder: "nuget",
            kept: &[],
        }],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "bun",
        locks: &["**/bun.lock", "**/bun.lockb"],
        pinned: true,
        downloads: &[Downloads {
            variables: &["BUN_INSTALL_CACHE_DIR"],
            option: None,
            folder: "bun",
            kept: &[],
        }],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "deno",
        locks: &["**/deno.lock"],
        pinned: true,
        downloads: &[Downloads {
            variables: &["DENO_DIR"],
            option: None,
            folder: "deno",
            // Not what it computed of the project (`gen`, its databases).
            kept: &["npm", "remote", "deps"],
        }],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "dart",
        // A package that is published has no lockfile in its repository.
        locks: &["**/pubspec.lock", "**/pubspec.yaml"],
        pinned: false,
        downloads: &[Downloads {
            variables: &["PUB_CACHE"],
            option: None,
            folder: "dart",
            // Not the programs installed for the user (`global_packages`, `bin`).
            kept: &["hosted", "hosted-hashes", "git"],
        }],
        output: None,
        config: None,
        asked: None,
    },
    Tool {
        name: "mix",
        locks: &["**/mix.lock"],
        // With Hex and Rebar themselves, that `mix local.hex` installs.
        pinned: false,
        downloads: &[Downloads {
            variables: &["HEX_HOME", "MIX_HOME"],
            option: None,
            folder: "mix",
            kept: &[],
        }],
        output: None,
        config: Some(Config {
            home: ".hex",
            files: &["hex.config"],
            install: None,
        }),
        asked: None,
    },
];

/// The cache of Yarn 1, and that of the later ones: a project of theirs may keep its
/// cache in its repository, where `YARN_CACHE_FOLDER` would have it not found.
const CLASSIC: &str = "yarn/classic";
const BERRY: &str = "yarn/berry";

/// What the tools of a job keep, in its project as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kit {
    /// The folders kept, those the workflow names first.
    pub directories: Vec<String>,
    /// The files its key is made of, those the workflow names first.
    pub key: Vec<String>,
    /// They say all there is in the folders: kept once for them, or again when a job
    /// downloaded more.
    pub pinned: bool,
    /// What each tool keeps, and what it does not: lines for the log.
    pub notes: Vec<String>,
    /// How the log names what is kept: the tools, then the folders of the workflow.
    pub(crate) names: String,
    /// The folders the workflow names: said when they are not there.
    pub(crate) named: Vec<String>,
    /// The folders of downloads to look in once the job passed: for more than was put
    /// back, and for what the job made there itself ([`made`]).
    pub(crate) downloads: Vec<String>,
    /// Where its tools build.
    pub(crate) outputs: Vec<String>,
    /// The folders of which only some is put back in a workspace that is elsewhere.
    pub(crate) movable: Vec<(String, &'static [&'static str])>,
    variables: Vec<Variable>,
    settings: Vec<Settings>,
}

/// A variable to give the steps, and the folder of the workspace it names; none for an
/// option that stands alone.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Variable {
    name: &'static str,
    option: Option<&'static str>,
    folder: Option<String>,
    /// What the workflow put in it, options the folder is added to.
    given: Option<String>,
}

/// The settings of the user to put where a variable moves a tool.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Settings {
    variable: &'static str,
    /// The folder of the tool, in [`FOLDER`].
    folder: &'static str,
    config: &'static Config,
    /// [`Config::install`], unless the workflow says it.
    install: Option<&'static str>,
}

/// Whether `path`, in a workspace, is where the settings of a user were put, or in them:
/// they may hold credentials, and are never kept, even when all of [`FOLDER`] is.
pub(crate) fn is_setting(path: &Path) -> bool {
    let Ok(path) = path.strip_prefix(FOLDER) else {
        return false;
    };
    TOOLS.iter().any(|tool| {
        let files = tool.config.iter().flat_map(|c| c.files);
        let mut places = tool
            .downloads
            .iter()
            .flat_map(|d| files.clone().map(|f| Path::new(d.folder).join(f)));
        places.any(|place| path.starts_with(place))
    })
}

/// The folder of what a job made itself, not downloaded, when `file` (a path of the
/// workspace) says so. It is never kept: a later commit would find it instead of its own.
///
/// - What `mvn install` puts in the local repository has a `maven-metadata-local.xml`: a
///   module that another commit installed would be taken for that of this one.
/// - Yarn 1 copies a package of the project (`file:`) in its cache at each run, under a
///   name of its own that no other run reads: it would only grow.
pub(crate) fn made(file: &Path) -> Option<PathBuf> {
    if file.file_name()? == "maven-metadata-local.xml" {
        return Some(file.parent()?.to_path_buf());
    }
    let copy = |folder: &&Path| {
        let name = folder.file_name().and_then(|n| n.to_str());
        name.is_some_and(|n| n.starts_with("npm-") && is_a_copy(n))
    };
    file.ancestors().skip(1).find(copy).map(Path::to_path_buf)
}

/// `npm-core-1.0.0-0b1e6d0a-6b5b-4c8e-9d3f-0a1b2c3d4e5f-1797969019321`: a random number,
/// then the time in milliseconds, where a package of a registry has its sum.
fn is_a_copy(name: &str) -> bool {
    let name = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let Some(name) = name.strip_suffix('-') else {
        return false;
    };
    let end = name.len().checked_sub(36).and_then(|at| name.get(at..));
    end.is_some_and(|end| {
        end.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
    })
}

/// A folder of the workspace, as a variable of the workflow names it: relative to it, or
/// in that of a container. None when it is elsewhere.
fn within(value: &str, container: bool) -> Option<String> {
    let value = value.trim();
    let value = match value.strip_prefix(docker::WORKSPACE) {
        Some(rest) if container && rest.starts_with('/') => rest.trim_start_matches('/'),
        _ => value,
    };
    if value.starts_with('~') || value.contains('$') {
        return None;
    }
    let mut parts = Vec::new();
    for part in Path::new(value).components() {
        match part {
            Component::Normal(part) => parts.push(part.to_str()?),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

fn globs(patterns: &[&str]) -> GlobSet {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        set.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .expect("a pattern written here"),
        );
    }
    set.build().expect("patterns written here")
}

/// The files of the project, by their path in it, but those copied from others.
fn listed(project: &Path) -> Vec<String> {
    let mut files: Vec<String> = checkout::files(project)
        .iter()
        .filter_map(|f| f.strip_prefix(project).ok()?.to_str())
        .map(|f| f.replace('\\', "/"))
        .filter(|f| !f.split('/').any(|part| COPIED.contains(&part)))
        .collect();
    files.sort();
    files
}

fn folder_of(file: &str) -> &str {
    file.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The folders where a tool builds: those of its lockfiles beside a manifest (Xcode keeps
/// that of SwiftPM in its own project), and those of the manifests that are under no
/// other.
fn roots(files: &[String], locks: &[String], manifest: &str) -> BTreeSet<String> {
    let mut roots: BTreeSet<String> = locks
        .iter()
        .map(|l| folder_of(l).to_owned())
        .filter(|folder| files.contains(&join(folder, manifest)))
        .collect();
    let mut manifests: Vec<&str> = files
        .iter()
        .filter(|f| f.rsplit('/').next() == Some(manifest))
        .map(|f| folder_of(f))
        .collect();
    manifests.sort_by_key(|folder| folder.len());
    for folder in manifests {
        let under = |root: &String| root.is_empty() || Path::new(folder).starts_with(root);
        if !roots.iter().any(under) {
            roots.insert(folder.to_owned());
        }
    }
    roots
}

/// Whether the project is one of Yarn 2 or later.
fn berry(project: &Path, files: &[String], locks: &[String]) -> bool {
    files
        .iter()
        .any(|f| f.rsplit('/').next() == Some(".yarnrc.yml"))
        || locks.iter().any(|lock| {
            std::fs::read_to_string(project.join(lock))
                .is_ok_and(|text| text.lines().any(|l| l == "__metadata:"))
        })
}

/// The caches Yarn 2 and 3 have in the project, unless told otherwise: next to each
/// lockfile, but where the repository holds them itself.
fn beside(files: &[String], locks: &[String]) -> Vec<String> {
    let folders = locks.iter().map(|l| join(folder_of(l), ".yarn/cache"));
    let held = |folder: &String| {
        let mut within = files.iter().filter(|f| Path::new(f).starts_with(folder));
        within.any(|f| f.ends_with(".zip"))
    };
    folders.filter(|folder| !held(folder)).collect()
}

/// What `job` keeps of `project`, its tools included. None when it keeps no folder.
pub fn kit(job: &PlannedJob, project: &Path) -> Option<Kit> {
    let folders = job.folders.as_ref()?;
    let named: Vec<String> = folders
        .directories
        .iter()
        .map(|d| d.trim().trim_end_matches('/').to_owned())
        .collect();
    let mut kit = Kit {
        directories: folders.directories.clone(),
        key: folders.key.clone(),
        // The folders the workflow names are described by the files it names.
        pinned: folders.directories.is_empty() || !folders.key.is_empty(),
        names: folders
            .tools
            .iter()
            .cloned()
            .chain(folders.directories.iter().map(|d| d.trim().to_owned()))
            .collect::<Vec<_>>()
            .join(", "),
        named,
        ..Kit::default()
    };
    if folders.tools.is_empty() {
        return Some(kit);
    }
    let files = listed(project);
    for name in &folders.tools {
        match TOOLS.iter().find(|t| t.name == name) {
            Some(tool) => kit.add(tool, job, project, &files),
            // Of a server that knows more of them.
            None => kit
                .notes
                .push(format!("cache {name}: this agent does not know this tool")),
        }
    }
    Some(kit)
}

impl Kit {
    /// Keeps `folder`, unless one that has it is kept.
    fn keep(&mut self, folder: String) {
        let has = |kept: &String| {
            within(kept, false).is_some_and(|kept| Path::new(&folder).starts_with(kept))
        };
        if !self.directories.iter().any(has) {
            self.directories.push(folder);
        }
    }

    fn add(&mut self, tool: &'static Tool, job: &PlannedJob, project: &Path, files: &[String]) {
        let container = job.container.is_some();
        let set = |name: &str| {
            let given = job.env.iter().find(|(k, _)| k.eq_ignore_ascii_case(name));
            given.map(|(_, value)| value.clone())
        };
        let secret = |name: &str| job.secrets.iter().any(|s| s.eq_ignore_ascii_case(name));
        let globs = globs(tool.locks);
        let locks: Vec<String> = files
            .iter()
            .filter(|f| globs.is_match(f))
            .cloned()
            .collect();
        let mut kept: Vec<String> = Vec::new();
        let mut said: Vec<String> = Vec::new();
        let mut not: Vec<String> = Vec::new();
        let later = tool.name == "yarn" && berry(project, files, &locks);
        for downloads in tool.downloads {
            if downloads.folder == if later { CLASSIC } else { BERRY } {
                continue;
            }
            let name = downloads.variables[0];
            if let Some(name) = downloads.variables.iter().find(|n| secret(n)) {
                not.push(format!(
                    "{name} is a secret of the job: its folder is not kept"
                ));
                continue;
            }
            // What the workflow gives itself, under any of its names.
            let given = downloads.variables.iter().find_map(|n| set(n));
            let own = match (downloads.option, &given) {
                (Some(option), Some(value)) => value
                    .split_whitespace()
                    .rev()
                    .find_map(|word| word.strip_prefix(option))
                    .map(str::to_owned),
                (None, given) => given.clone(),
                (Some(_), None) => None,
            };
            let folder = match own {
                None => {
                    let folder = join(FOLDER, downloads.folder);
                    for name in downloads.variables {
                        self.variables.push(Variable {
                            name,
                            option: downloads.option,
                            folder: Some(folder.clone()),
                            given: given.clone(),
                        });
                    }
                    if let Some(config) = &tool.config {
                        self.settings.push(Settings {
                            variable: name,
                            folder: downloads.folder,
                            config,
                            install: config
                                .install
                                .filter(|name| set(name).is_none() && !secret(name)),
                        });
                    }
                    folder
                }
                Some(own) => match within(&own, container) {
                    Some(folder) => folder,
                    None => {
                        not.push(format!(
                            "{name} is `{own}`, not a folder of the workspace: not kept"
                        ));
                        continue;
                    }
                },
            };
            said.push(format!("{name} in {folder}"));
            if downloads.kept.is_empty() {
                kept.push(folder);
            } else {
                kept.extend(downloads.kept.iter().map(|k| join(&folder, k)));
            }
        }
        if later {
            let cache = "YARN_CACHE_FOLDER";
            let given = set(cache).filter(|_| !secret(cache));
            match given.as_deref().map(|own| (own, within(own, container))) {
                None => {
                    let folders = beside(files, &locks);
                    said.extend(folders.iter().cloned());
                    kept.extend(folders);
                }
                Some((_, Some(folder))) => {
                    said.push(format!("{cache} in {folder}"));
                    kept.push(folder);
                }
                Some((own, None)) => not.push(format!(
                    "{cache} is `{own}`, not a folder of the workspace: not kept"
                )),
            }
        }
        if tool.pinned || tool.name == "maven" {
            self.downloads.extend(kept.iter().cloned());
        }
        // Nothing is asked of a tool whose folders are elsewhere.
        if let Some((name, option)) = tool.asked
            && !kept.is_empty()
            && !secret(name)
        {
            self.variables.push(Variable {
                name,
                option: Some(option),
                folder: None,
                given: set(name),
            });
        }
        if let Some(output) = &tool.output {
            let roots = roots(files, &locks, output.manifest);
            let folders: BTreeSet<String> = match set(output.variable) {
                None => roots.iter().map(|r| join(r, output.folder)).collect(),
                // A path is from the folder its command runs in.
                Some(value) => match within(&value, container) {
                    Some(folder) if value.trim().starts_with('/') => [folder].into(),
                    Some(folder) => roots
                        .iter()
                        .map(|r| join(r, &folder))
                        .chain([folder.clone()])
                        .collect(),
                    None => {
                        not.push(format!(
                            "{} is `{value}`, not a folder of the workspace: not kept",
                            output.variable
                        ));
                        BTreeSet::new()
                    }
                },
            };
            if let Some(movable) = output.movable {
                self.movable
                    .extend(folders.iter().map(|f| (f.clone(), movable)));
            }
            if folders.is_empty() && said.is_empty() && not.is_empty() {
                not.push(format!(
                    "no {} in the project: nothing is kept",
                    output.manifest
                ));
            }
            said.extend(folders.iter().cloned());
            self.outputs.extend(folders.iter().cloned());
            kept.extend(folders);
        }
        for folder in kept {
            self.keep(folder);
        }
        self.pinned &= tool.pinned && !locks.is_empty();
        if !said.is_empty() {
            self.notes.push(format!(
                "cache {}: {}; key: {}",
                tool.name,
                some(&said),
                if locks.is_empty() {
                    "no lockfile in the project".to_owned()
                } else {
                    some(&locks)
                }
            ));
        }
        for why in not {
            self.notes.push(format!("cache {}: {why}", tool.name));
        }
        for lock in locks {
            if !self
                .key
                .iter()
                .any(|k| within(k, false).as_ref() == Some(&lock))
            {
                self.key.push(lock);
            }
        }
    }

    /// What the job keeps, before it runs: a line for each tool, and one for the folders
    /// its workflow names.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = self.notes.clone();
        if !self.named.is_empty() {
            lines.push(format!("cache directories: {}", self.named.join(", ")));
        }
        lines
    }

    /// Whether what it keeps depends on where the workspace is.
    pub(crate) fn stays(&self) -> bool {
        !self.movable.is_empty()
    }

    /// Makes the folders of its tools in the workspace of a job run on the machine, where
    /// neither Git nor who lists its files sees them, the settings of their user in them;
    /// the variables of its steps, and lines for the log. With `apart`, the job does not
    /// see the home of the user: nothing of it is named.
    pub(crate) fn on_machine(
        &self,
        workdir: &Path,
        apart: bool,
    ) -> (Vec<(String, String)>, Vec<String>) {
        let mut notes = Vec::new();
        if let Err(e) = self.make(workdir) {
            notes.push(format!("cache: {FOLDER} not made: {e}"));
            return (Vec::new(), notes);
        }
        let mut env = Vec::new();
        for settings in self.settings.iter().filter(|_| !apart) {
            let home = std::env::var_os(settings.variable)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| Some(std::env::home_dir()?.join(settings.config.home)));
            let Some(home) = home else { continue };
            for file in settings.config.files {
                let from = home.join(file);
                let to = Path::new(FOLDER).join(settings.folder).join(file);
                if from.exists()
                    && let Err(e) = same(&from, workdir, &to)
                {
                    notes.push(format!("cache: {} not read: {e}", from.display()));
                }
            }
            // An image, or this machine, may say it too.
            if let Some(name) = settings.install
                && std::env::var_os(name).is_none()
            {
                env.push((name.to_owned(), home.display().to_string()));
            }
        }
        let at = |folder: &str| {
            let path = folder
                .split('/')
                .fold(workdir.to_path_buf(), |p, f| p.join(f));
            path.display().to_string()
        };
        let own = |name: &str| std::env::var(name).ok().filter(|_| !apart);
        env.extend(self.values(&at, &own, &mut notes));
        (env, notes)
    }

    fn make(&self, workdir: &Path) -> std::io::Result<()> {
        let folders: Vec<&String> = self.variables.iter().flat_map(|v| &v.folder).collect();
        if folders.is_empty() {
            return Ok(());
        }
        for folder in folders {
            inside::folder(workdir, Path::new(folder))?;
        }
        std::fs::write(
            inside::place(workdir, &Path::new(FOLDER).join(".gitignore"))?,
            "*\n",
        )
    }

    /// The same in the container of a job, as the user of its image.
    pub(crate) fn in_container(
        &self,
        container: &docker::Container,
    ) -> (Vec<(String, String)>, Vec<String>) {
        let mut notes = Vec::new();
        let folders: BTreeSet<&String> = self.variables.iter().flat_map(|v| &v.folder).collect();
        let mut script = String::new();
        if !folders.is_empty() {
            script = format!(
                "mkdir -p {} && printf '*\\n' > {FOLDER}/.gitignore || exit 1\n",
                folders.into_iter().cloned().collect::<Vec<_>>().join(" ")
            );
        }
        for Settings {
            variable,
            folder,
            config: Config { home, files, .. },
            ..
        } in &self.settings
        {
            let files = files.join(" ");
            script.push_str(&format!(
                "for f in {files}; do o=\"${{{variable}:-$HOME/{home}}}/$f\"; if [ -e \"$o\" ]; then ln -sfn \"$o\" \"{FOLDER}/{folder}/$f\"; fi; done\n"
            ));
        }
        if !script.is_empty()
            && let Err(e) = container.ask(&script)
        {
            notes.push(format!("cache: {FOLDER} not made: {e}"));
            return (Vec::new(), notes);
        }
        let mut env = Vec::new();
        for settings in &self.settings {
            if let Some(name) = settings.install
                && let Ok(home) = container.ask(&format!(
                    "printf %s \"${{{name}:-${{{}:-$HOME/{}}}}}\"",
                    settings.variable, settings.config.home
                ))
            {
                env.push((name.to_owned(), home));
            }
        }
        let at = |folder: &str| format!("{}/{folder}", docker::WORKSPACE);
        let own = |name: &str| container.ask(&format!("printf %s \"${name}\"")).ok();
        env.extend(self.values(&at, &own, &mut notes));
        (env, notes)
    }

    /// The variables of its tools: the folders are where `at` says, and options are added
    /// to those of the workflow, else to its `own`: those of the machine or of the image.
    fn values(
        &self,
        at: &dyn Fn(&str) -> String,
        own: &dyn Fn(&str) -> Option<String>,
        notes: &mut Vec<String>,
    ) -> Vec<(String, String)> {
        let mut env = Vec::new();
        for variable in &self.variables {
            let mut value = variable.folder.as_deref().map_or(String::new(), at);
            if let Some(option) = variable.option {
                let before = variable.given.clone().or_else(|| own(variable.name));
                let before = before.unwrap_or_default();
                // The scripts that read these options split them at each space, and only
                // those of Windows mind quotes.
                if value.contains(char::is_whitespace) {
                    if !cfg!(windows) {
                        notes.push(format!(
                            "cache: {} not set: the workspace has a space in its path",
                            variable.name
                        ));
                        continue;
                    }
                    value = format!("\"{option}{value}\"");
                } else {
                    value = format!("{option}{value}");
                }
                // Said otherwise by who runs it.
                let said = option.split_inclusive('=').next().unwrap_or(option);
                if variable.folder.is_none() && before.contains(said) {
                    value.clear();
                }
                value = format!("{} {value}", before.trim()).trim().to_owned();
            }
            env.push((variable.name.to_owned(), value));
        }
        env
    }
}

/// A few of them, and how many others.
pub(crate) fn some(items: &[String]) -> String {
    const SAID: usize = 5;
    let mut text = items[..items.len().min(SAID)].join(", ");
    if items.len() > SAID {
        text.push_str(&format!(" and {} more", items.len() - SAID));
    }
    text
}

/// Puts `from`, a file or a folder of the user, at `to` in the workspace, as a link: a
/// workspace that is kept holds no copy of its credentials.
#[cfg(unix)]
fn same(from: &Path, workdir: &Path, to: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(from, inside::place(workdir, to)?)
}

/// Where making a link takes a privilege: a copy.
#[cfg(not(unix))]
fn same(from: &Path, workdir: &Path, to: &Path) -> std::io::Result<()> {
    if !from.is_dir() {
        return inside::copy(from, &inside::place(workdir, to)?);
    }
    for entry in std::fs::read_dir(from)?.flatten() {
        if entry.path().is_file() {
            let to = inside::place(workdir, &to.join(entry.file_name()))?;
            inside::copy(&entry.path(), &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use runix_workflow::model::CACHED_TOOLS;

    /// What a job with `cache` (and `more` of it) keeps of a project of these files.
    fn kit_of(name: &str, files: &[(&str, &str)], job: &str) -> Kit {
        let dir = std::env::temp_dir().join(format!("runix-kit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (file, text) in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let workflow =
            format!("jobs:\n  a:\n    runner: linux\n{job}    steps:\n      - run: 'true'\n");
        let workflow = runix_workflow::parse(&workflow).unwrap();
        let plan = runix_workflow::plan(&workflow, &runix_workflow::Context::default());
        let kit = kit(&plan.jobs[0], &dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        kit
    }

    #[test]
    fn each_tool_a_workflow_may_name_is_known() {
        assert_eq!(TOOLS.map(|t| t.name), CACHED_TOOLS);
        for tool in &TOOLS {
            globs(tool.locks);
        }
    }

    #[test]
    fn every_project_of_a_repository_counts_but_what_it_copied() {
        let kit = kit_of(
            "monorepo",
            &[
                ("api/Cargo.lock", ""),
                ("api/Cargo.toml", ""),
                ("api/crates/core/Cargo.toml", ""),
                ("tool/Cargo.toml", ""),
                ("vendor/serde/Cargo.lock", ""),
                ("web/package-lock.json", ""),
                ("web/node_modules/x/package-lock.json", ""),
            ],
            "    cache: { tools: [cargo, npm, cargo], directories: [dist], key: [web/package-lock.json] }\n",
        );
        assert_eq!(
            kit.directories,
            [
                "dist",
                ".runix-cache/cargo/registry",
                ".runix-cache/cargo/git",
                "api/target",
                "tool/target",
                ".runix-cache/npm/_cacache",
            ]
        );
        assert_eq!(kit.key, ["web/package-lock.json", "api/Cargo.lock"]);
        // The lockfile of Cargo does not say what is in `target`.
        assert!(!kit.pinned);
        assert_eq!(kit.names, "cargo, npm, dist");
        assert_eq!(
            kit.notes[0],
            "cache cargo: CARGO_HOME in .runix-cache/cargo, api/target, tool/target; key: api/Cargo.lock"
        );
    }

    #[test]
    fn rythme_keeps_its_packages_and_never_its_credentials() {
        let files = [("api/rythme.toml", ""), ("api/rythme.lock", "")];
        let kit = kit_of("rythme", &files, "    cache: rythme\n");
        assert_eq!(kit.directories, [".runix-cache/rythme/packages"]);
        assert_eq!(kit.key, ["api/rythme.lock"]);
        assert!(kit.pinned);
        assert_eq!(
            kit.notes,
            ["cache rythme: RYTHME_HOME in .runix-cache/rythme; key: api/rythme.lock"]
        );
    }

    #[test]
    fn a_lockfile_that_says_all_is_kept_once() {
        let lock = [("package-lock.json", "")];
        assert!(kit_of("npm", &lock, "    cache: npm\n").pinned);
        assert!(!kit_of("npm-none", &[("package.json", "")], "    cache: npm\n").pinned);
        // It says nothing of the folders of the workflow.
        let with = "    cache: { tools: [npm], directories: [dist] }\n";
        assert!(!kit_of("npm-dist", &lock, with).pinned);
    }

    #[test]
    fn a_folder_the_workflow_names_is_kept_when_it_is_in_the_workspace() {
        let files = [("Cargo.lock", ""), ("Cargo.toml", "")];
        let env = |home: &str, target: &str| {
            format!(
                "    container: rust:1\n    cache: cargo\n    env: {{ CARGO_HOME: '{home}', CARGO_TARGET_DIR: '{target}' }}\n"
            )
        };
        let own = kit_of("own", &files, &env("/workspace/.cargo", "./out"));
        assert_eq!(own.directories, [".cargo/registry", ".cargo/git", "out"]);
        assert!(own.variables.is_empty() && own.settings.is_empty());
        for outside in [
            "/root/.cargo",
            "../up",
            "~/.cargo",
            "$HOME/x",
            "/workspaces/x",
        ] {
            let kit = kit_of("outside", &files, &env(outside, outside));
            assert!(kit.directories.is_empty(), "{outside}: {kit:?}");
            assert!(
                kit.notes.contains(&format!(
                    "cache cargo: CARGO_HOME is `{outside}`, not a folder of the workspace: not kept"
                )),
                "{kit:?}"
            );
        }
        // A folder the workflow keeps whole has those of the tool in it.
        let whole = "    cache: { tools: [cargo], directories: [.runix-cache, target/] }\n";
        let whole = kit_of("whole", &files, whole);
        assert_eq!(whole.directories, [".runix-cache", "target/"]);
        // But not the settings of the user, that may hold credentials.
        for setting in [
            "cargo/credentials.toml",
            "gradle/init.d/one.gradle",
            "rythme/credentials.toml",
        ] {
            assert!(is_setting(&Path::new(FOLDER).join(setting)), "{setting}");
        }
        for other in [".runix-cache/cargo/registry", "cargo/config.toml"] {
            assert!(!is_setting(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn what_a_job_made_itself_is_told_from_what_it_downloaded() {
        let folder = |file: &str| made(Path::new(file)).map(|m| m.display().to_string());
        let installed = "c/maven/repository/t/a";
        assert_eq!(
            folder(&format!("{installed}/maven-metadata-local.xml")).unwrap(),
            installed
        );
        let copy = "c/v6/npm-@me-core-1.0.0-550d52a4-a70c-4e70-a40b-ed5aa092b2f5-1797968960408";
        assert_eq!(folder(&format!("{copy}/index.js")).unwrap(), copy);
        for downloaded in [
            "c/maven/repository/junit/junit/4.13/junit-4.13.pom",
            "c/maven/repository/junit/junit/maven-metadata-central.xml",
            "c/v6/npm-is-odd-3.0.1-65101baf3727d728b66fa62f50cda7f2d3989601-integrity/index.js",
            "c/v6/npm-x-1.0.0-6510/index.js",
        ] {
            assert_eq!(folder(downloaded), None, "{downloaded}");
        }
    }

    #[test]
    fn swift_builds_next_to_its_manifest_only() {
        let xcode = "App.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved";
        let kit = kit_of("xcode", &[(xcode, "")], "    cache: swift\n");
        assert!(kit.directories.is_empty(), "{kit:?}");
        let why = "cache swift: no Package.swift in the project: nothing is kept";
        assert_eq!(kit.notes, [why]);
        let files = [(xcode, ""), ("Kit/Package.swift", "")];
        let kit = kit_of("xcode-kit", &files, "    cache: swift\n");
        assert_eq!(kit.directories, ["Kit/.build"]);
    }

    #[test]
    fn the_cache_yarn_has_in_a_project_is_kept_unless_its_repository_holds_it() {
        const LOCK: (&str, &str) = ("web/yarn.lock", "__metadata:\n  version: 6\n");
        let kept = |name: &str, more: &[(&str, &str)], env: &str| {
            let files = [&[LOCK], more].concat();
            kit_of(name, &files, &format!("    cache: yarn\n{env}")).directories
        };
        let cache = "web/.yarn/cache".to_owned();
        assert!(kept("yarn3", &[], "").contains(&cache));
        let held = [("web/.yarn/cache/is-odd-npm-3.0.1.zip", "")];
        assert!(!kept("yarn3-held", &held, "").contains(&cache));
        let own = kept("yarn3-own", &[], "    env: { YARN_CACHE_FOLDER: ./mine }\n");
        assert!(own.contains(&"mine".into()) && !own.contains(&cache));
    }

    #[test]
    fn gradle_leaves_nothing_running_unless_told_to() {
        let files = [("build.gradle", "")];
        let options = |env: &str, own: Option<&str>| -> Option<String> {
            let kit = kit_of("gradle", &files, &format!("    cache: gradle\n{env}"));
            let at = |folder: &str| format!("/w/{folder}");
            let own = |_: &str| own.map(str::to_owned);
            let env = kit.values(&at, &own, &mut Vec::new());
            env.into_iter().find(|v| v.0 == "GRADLE_OPTS").map(|v| v.1)
        };
        let off = "-Dorg.gradle.daemon=false";
        assert_eq!(options("", None).unwrap(), off);
        assert_eq!(
            options("", Some("-Xmx1g")).unwrap(),
            format!("-Xmx1g {off}")
        );
        let given = "    env: { GRADLE_OPTS: '-Dorg.gradle.daemon=true -Xmx1g' }\n";
        let given = options(given, Some(off)).unwrap();
        assert_eq!(given, "-Dorg.gradle.daemon=true -Xmx1g");
        let elsewhere = "    env: { GRADLE_USER_HOME: /var/gradle }\n";
        assert_eq!(options(elsewhere, None), None);
    }

    #[test]
    fn yarn_is_given_the_folder_of_its_version() {
        let variables = |files: &[(&str, &str)]| -> Vec<&str> {
            let kit = kit_of("yarn", files, "    cache: yarn\n");
            kit.variables.iter().map(|v| v.name).collect()
        };
        let one = variables(&[("yarn.lock", "# yarn lockfile v1\n")]);
        assert_eq!(one, ["YARN_CACHE_FOLDER", "COREPACK_HOME"]);
        let four = variables(&[("yarn.lock", "# made\n\n__metadata:\n  version: 8\n")]);
        assert_eq!(four, ["YARN_GLOBAL_FOLDER", "COREPACK_HOME"]);
    }
}
