//! RUNIX plugins.
//!
//! A plugin is a step a workflow names, `plugin: NAME` (or `NAME@1.2`, a version
//! requirement as Cargo writes them), with its inputs under `with:`. It is a folder,
//! named after it, holding its manifest, `plugin.yml`:
//!
//! ```yaml
//! name: greet
//! version: 1.2.0
//! description: Says hello
//! run: sh "$RUNIX_PLUGIN_DIR/greet.sh"
//! inputs:
//!   who:
//!     description: Whom to greet
//!     required: true
//!   punctuation:
//!     default: "!"
//! ```
//!
//! and whatever its command needs (scripts, programs, in any language). A plugin is
//! looked for in the project, under `.runix/plugins/NAME`, then on the machine, in the
//! folders of `RUNIX_PLUGIN_PATH`. Its command is run by the shell in the working
//! directory of the job, as a `run` step is, with the environment of the job, its
//! inputs as `RUNIX_INPUT_NAME` and its own folder as `RUNIX_PLUGIN_DIR`. An input it
//! does not declare, or a required one not given, fails the step before it runs.

pub mod archive;

use std::fmt;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use semver::{Version, VersionReq};
use serde::Deserialize;

/// The file that describes a plugin, in its folder.
pub const MANIFEST: &str = "plugin.yml";
/// The plugins of a project, relative to its root.
pub const PROJECT_DIR: &str = ".runix/plugins";
/// The folders of the plugins of the machine, separated as `PATH` is.
pub const PATH_VARIABLE: &str = "RUNIX_PLUGIN_PATH";

/// What a step names: a plugin, and the versions of it the step takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub name: String,
    /// Any version when there is none.
    pub version: Option<VersionReq>,
}

impl Reference {
    /// `greet`, `greet@1.2`, `greet@=1.2.0`, `greet@>=1, <3`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (name, version) = match text.split_once('@') {
            Some((name, requirement)) => {
                let requirement = VersionReq::parse(requirement.trim()).map_err(|e| {
                    format!("`{requirement}` is not a version requirement such as `1.2` or `=1.2.0`: {e}")
                })?;
                (name, Some(requirement))
            }
            None => (text, None),
        };
        check_name(name)?;
        Ok(Self {
            name: name.to_owned(),
            version,
        })
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.version {
            Some(v) => write!(f, "{}@{v}", self.name),
            None => f.write_str(&self.name),
        }
    }
}

/// A name of a plugin: lowercase letters, digits, `-` and `_`, at most 64.
pub fn check_name(name: &str) -> Result<(), String> {
    let well_formed = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && name.starts_with(|c: char| c.is_ascii_alphanumeric());
    if well_formed {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a name of a plugin (lowercase letters, digits, `-` and `_`, at most 64)"
        ))
    }
}

/// The manifest of a plugin, `plugin.yml`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    pub version: Version,
    #[serde(default)]
    pub description: Option<String>,
    /// Its command, run by the shell.
    pub run: String,
    #[serde(default)]
    pub inputs: IndexMap<String, Input>,
}

/// An input of a plugin.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Input {
    #[serde(default)]
    pub description: Option<String>,
    /// The step must give it.
    #[serde(default)]
    pub required: bool,
    /// Its value when the step does not give it.
    #[serde(default)]
    pub default: Option<Value>,
}

/// A value in a manifest: text, a number or a boolean.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(n) => write!(f, "{n}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Text(s) => f.write_str(s),
        }
    }
}

/// Where a plugin was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// In the project, under `.runix/plugins`.
    Project,
    /// On the machine, in `RUNIX_PLUGIN_PATH`.
    Machine,
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Origin::Project => "project",
            Origin::Machine => "machine",
        })
    }
}

/// A plugin found: its folder and its manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Plugin {
    pub dir: PathBuf,
    pub origin: Origin,
    pub manifest: Manifest,
}

/// A manifest, `plugin.yml`, read and checked.
pub fn manifest(text: &str) -> Result<Manifest, String> {
    // A yes between quotes is a yes.
    let options = serde_saphyr::options! { coerce_quoted_scalars: true };
    let manifest: Manifest =
        serde_saphyr::from_str_with_options(text, options).map_err(|e| e.to_string())?;
    check_name(&manifest.name)?;
    if manifest.run.trim().is_empty() {
        return Err("`run` is empty".into());
    }
    for (name, input) in &manifest.inputs {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "`{name}` is not a name of an input (letters, digits, `-` and `_`)"
            ));
        }
        if input.required && input.default.is_some() {
            return Err(format!(
                "the input `{name}` is required and has a default: it is one or the other"
            ));
        }
    }
    Ok(manifest)
}

/// Reads the plugin of a folder and checks its manifest.
pub fn load(dir: &Path, origin: Origin) -> Result<Plugin, String> {
    let path = dir.join(MANIFEST);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: cannot be read: {e}", path.display()))?;
    let wrong = |why: String| format!("{}: {why}", path.display());
    let manifest = manifest(&text).map_err(wrong)?;
    let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if folder != manifest.name {
        return Err(wrong(format!(
            "the plugin is named `{}`, its folder `{folder}`: they must be the same",
            manifest.name
        )));
    }
    Ok(Plugin {
        dir: dir.to_path_buf(),
        origin,
        manifest,
    })
}

/// The folders of the plugins of the machine, from `RUNIX_PLUGIN_PATH`.
pub fn machine_folders() -> Vec<PathBuf> {
    std::env::var_os(PATH_VARIABLE)
        .map(|paths| {
            std::env::split_paths(&paths)
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Where plugins are looked for, in order: the project, then the machine.
pub fn folders(project: Option<&Path>) -> Vec<(PathBuf, Origin)> {
    let mut folders: Vec<(PathBuf, Origin)> = project
        .map(|p| (p.join(PROJECT_DIR), Origin::Project))
        .into_iter()
        .collect();
    folders.extend(machine_folders().into_iter().map(|f| (f, Origin::Machine)));
    folders
}

/// The plugin a step names: the first of that name, in the order of `folders`, whose
/// version the step takes.
pub fn find(reference: &Reference, folders: &[(PathBuf, Origin)]) -> Result<Plugin, String> {
    let mut other_versions = Vec::new();
    for (folder, origin) in folders {
        let dir = folder.join(&reference.name);
        if !dir.join(MANIFEST).is_file() {
            continue;
        }
        let plugin = load(&dir, *origin)?;
        match &reference.version {
            Some(wanted) if !wanted.matches(&plugin.manifest.version) => {
                other_versions.push(format!(
                    "{} in {}",
                    plugin.manifest.version,
                    folder.display()
                ));
            }
            _ => return Ok(plugin),
        }
    }
    if other_versions.is_empty() {
        Err(format!(
            "no plugin `{}`: it is neither in {PROJECT_DIR} of the project nor in the folders of {PATH_VARIABLE} on this machine",
            reference.name
        ))
    } else {
        Err(format!(
            "no version of the plugin `{}` matches `{}`: there is {}",
            reference.name,
            reference
                .version
                .as_ref()
                .map(|v| v.to_string())
                .unwrap_or_default(),
            other_versions.join(", ")
        ))
    }
}

/// Every plugin of these folders, or why a folder holds none that works.
pub fn list(folders: &[(PathBuf, Origin)]) -> Vec<Result<Plugin, String>> {
    let mut found = Vec::new();
    for (folder, origin) in folders {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join(MANIFEST).is_file())
            .collect();
        dirs.sort();
        found.extend(dirs.iter().map(|d| load(d, *origin)));
    }
    found
}

/// The inputs of a step for a plugin, as the environment of its command
/// (`RUNIX_INPUT_NAME`): those given, then the defaults. An input the plugin does not
/// declare, or a required one not given, is refused.
pub fn inputs(
    manifest: &Manifest,
    with: &IndexMap<String, String>,
) -> Result<Vec<(String, String)>, String> {
    let declared: Vec<&str> = manifest.inputs.keys().map(String::as_str).collect();
    for key in with.keys() {
        if !manifest.inputs.contains_key(key) {
            return Err(format!(
                "the plugin `{}` has no input `{key}` (its inputs: {})",
                manifest.name,
                if declared.is_empty() {
                    "none".to_owned()
                } else {
                    declared.join(", ")
                }
            ));
        }
    }
    let mut env = Vec::new();
    for (name, input) in &manifest.inputs {
        let value = match (with.get(name), &input.default) {
            (Some(given), _) => given.clone(),
            (None, Some(default)) => default.to_string(),
            (None, None) if input.required => {
                return Err(format!(
                    "the plugin `{}` needs the input `{name}`{}",
                    manifest.name,
                    input
                        .description
                        .as_deref()
                        .map(|d| format!(" ({d})"))
                        .unwrap_or_default()
                ));
            }
            (None, None) => continue,
        };
        env.push((format!("RUNIX_INPUT_{}", variable(name)), value));
    }
    Ok(env)
}

/// The name of an environment variable: uppercase, `_` for anything else.
pub fn variable(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, manifest: &str) -> PathBuf {
        let plugin = dir.join(name);
        std::fs::create_dir_all(&plugin).unwrap();
        std::fs::write(plugin.join(MANIFEST), manifest).unwrap();
        plugin
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("runix-plugin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const GREET: &str = "name: greet\nversion: 1.2.0\ndescription: Says hello\nrun: sh \"$RUNIX_PLUGIN_DIR/greet.sh\"\ninputs:\n  who:\n    description: Whom to greet\n    required: true\n  punctuation:\n    default: \"!\"\n  times:\n    default: 2\n";

    #[test]
    fn references_name_a_plugin_and_a_version() {
        assert_eq!(
            Reference::parse("greet").unwrap(),
            Reference {
                name: "greet".into(),
                version: None
            }
        );
        let r = Reference::parse("greet@1.2").unwrap();
        assert!(r.version.as_ref().unwrap().matches(&Version::new(1, 4, 0)));
        assert!(!r.version.as_ref().unwrap().matches(&Version::new(2, 0, 0)));
        assert_eq!(r.to_string(), "greet@^1.2");
        assert!(Reference::parse("Greet").is_err());
        assert!(Reference::parse("../x").is_err());
        assert!(Reference::parse("greet@one").is_err());
        assert!(Reference::parse("").is_err());
    }

    #[test]
    fn a_plugin_is_found_in_the_project_before_the_machine() {
        let root = scratch("find");
        let project = root.join("project").join(PROJECT_DIR);
        let machine = root.join("machine");
        write(&project, "greet", GREET);
        write(&machine, "greet", &GREET.replace("1.2.0", "2.0.0"));
        let folders = vec![(project, Origin::Project), (machine, Origin::Machine)];

        let found = find(&Reference::parse("greet").unwrap(), &folders).unwrap();
        assert_eq!(found.origin, Origin::Project);
        assert_eq!(found.manifest.version, Version::new(1, 2, 0));
        // A version only the machine has.
        let found = find(&Reference::parse("greet@2").unwrap(), &folders).unwrap();
        assert_eq!(found.origin, Origin::Machine);
        let e = find(&Reference::parse("greet@3").unwrap(), &folders).unwrap_err();
        assert!(
            e.contains("no version of the plugin `greet` matches `^3`"),
            "{e}"
        );
        assert!(e.contains("1.2.0") && e.contains("2.0.0"), "{e}");
        let e = find(&Reference::parse("deploy").unwrap(), &folders).unwrap_err();
        assert!(e.contains("no plugin `deploy`"), "{e}");
        assert_eq!(list(&folders).len(), 2);
    }

    #[test]
    fn inputs_are_checked_and_given_with_their_defaults() {
        let root = scratch("inputs");
        let plugin = load(&write(&root, "greet", GREET), Origin::Project).unwrap();
        let with: IndexMap<String, String> = [("who".to_owned(), "Ada".to_owned())].into();
        assert_eq!(
            inputs(&plugin.manifest, &with).unwrap(),
            vec![
                ("RUNIX_INPUT_WHO".to_owned(), "Ada".to_owned()),
                ("RUNIX_INPUT_PUNCTUATION".to_owned(), "!".to_owned()),
                ("RUNIX_INPUT_TIMES".to_owned(), "2".to_owned()),
            ]
        );
        let e = inputs(&plugin.manifest, &IndexMap::new()).unwrap_err();
        assert!(e.contains("needs the input `who` (Whom to greet)"), "{e}");
        let with: IndexMap<String, String> = [
            ("who".to_owned(), "Ada".to_owned()),
            ("colour".to_owned(), "red".to_owned()),
        ]
        .into();
        let e = inputs(&plugin.manifest, &with).unwrap_err();
        assert!(
            e.contains("no input `colour` (its inputs: who, punctuation, times)"),
            "{e}"
        );
    }

    #[test]
    fn a_wrong_manifest_is_refused() {
        let root = scratch("wrong");
        for (folder, manifest, why) in [
            (
                "greet",
                "name: hello\nversion: 1.0.0\nrun: x\n",
                "its folder `greet`",
            ),
            ("greet", "name: greet\nversion: one\nrun: x\n", "version"),
            (
                "greet",
                "name: greet\nversion: 1.0.0\nrun: \" \"\n",
                "`run` is empty",
            ),
            (
                "greet",
                "name: greet\nversion: 1.0.0\nrun: x\ninputs:\n  a:\n    required: true\n    default: 1\n",
                "one or the other",
            ),
            (
                "greet",
                "name: greet\nversion: 1.0.0\nrun: x\nshell: zsh\n",
                "shell",
            ),
        ] {
            let dir = write(&root, folder, manifest);
            let e = load(&dir, Origin::Project).unwrap_err();
            assert!(e.contains(why), "{manifest}: {e}");
        }
    }
}
