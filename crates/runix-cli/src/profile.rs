//! The profiles of `runix login`: a server, its token and who that token is, by name,
//! in a file of this user that only they can read. The commands that talk to a server
//! take theirs when not given `--server`, and its token when not given one, only for
//! that server. `RUNIX_PROFILE` picks one for a command; otherwise the one the project
//! names in its `.runix/config.toml` (`runix profile use NAME --here`); otherwise the
//! current one.
//!
//! The file is `RUNIX_CONFIG`, else `config.toml` in the `runix` folder of the
//! configuration of this user (`$XDG_CONFIG_HOME`, `~/.config`, `%APPDATA%` on Windows).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// The profile used when `RUNIX_PROFILE` names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// The address of the server, without a `/` at the end.
    pub server: String,
    pub token: String,
    /// Who the token is, and its role, as the server said at `runix login`.
    pub user: String,
    pub role: String,
}

/// Where the profiles are kept.
pub fn path() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(file) = set("RUNIX_CONFIG") {
        return Some(file.into());
    }
    let base = set("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| {
        if cfg!(windows) {
            set("APPDATA").map(PathBuf::from)
        } else {
            set("HOME").map(|home| Path::new(&home).join(".config"))
        }
    })?;
    Some(base.join("runix").join("config.toml"))
}

/// The profiles; none when the file does not exist.
pub fn load() -> Result<Config, String> {
    let Some(path) = path() else {
        return Ok(Config::default());
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        // No folder either: the home of a user that has none may be a file (`/dev/null`).
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(Config::default())
        }
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Keeps the profiles: written whole beside the file, readable by its owner only, then
/// put in its place, so the file is never half written.
pub fn save(config: &Config) -> Result<(), String> {
    let path = path().ok_or("no folder for the configuration: set RUNIX_CONFIG or HOME")?;
    let error = |e: std::io::Error| format!("{}: {e}", path.display());
    let folder = path.parent().unwrap_or(Path::new("."));
    if !folder.as_os_str().is_empty() && !folder.exists() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(folder).map_err(error)?;
    }
    let text = toml::to_string(config).map_err(|e| e.to_string())?;
    let temporary = path.with_extension(format!("toml.{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&temporary)
        .and_then(|mut file| std::io::Write::write_all(&mut file, text.as_bytes()))
        .and_then(|()| std::fs::rename(&temporary, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written.map_err(error)
}

/// The configuration of a project: `.runix/config.toml`, which can be committed (it
/// holds no token): the profile its commands use.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Local {
    pub profile: Option<String>,
}

/// Where the configuration of a project is.
pub const LOCAL: &str = ".runix/config.toml";

/// The configuration of the project of `dir`: the first `.runix/config.toml` found from
/// it up through its parents, with its path.
pub fn local(dir: &Path) -> Option<Result<(PathBuf, Local), String>> {
    let path = dir
        .ancestors()
        .map(|d| d.join(LOCAL))
        .find(|p| p.is_file())?;
    Some(
        std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| toml::from_str(&text).map_err(|e| e.to_string()))
            .map(|local| (path.clone(), local))
            .map_err(|e| format!("{}: {e}", path.display())),
    )
}

/// Why a profile is the one of this command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// `RUNIX_PROFILE`.
    Variable,
    /// The configuration of the project, at this path.
    Project(PathBuf),
    /// The current one (`runix login`, `runix profile use`).
    Current,
}

impl Why {
    pub fn said(&self) -> String {
        match self {
            Why::Variable => "RUNIX_PROFILE".into(),
            Why::Project(path) => path.display().to_string(),
            Why::Current => "current".into(),
        }
    }
}

/// The profile of this command and why: `RUNIX_PROFILE`, else that of the project (its
/// `.runix/config.toml`), else the current one.
pub fn choice(config: &Config) -> Option<(String, Why)> {
    if let Some(name) = std::env::var("RUNIX_PROFILE")
        .ok()
        .filter(|p| !p.is_empty())
    {
        return Some((name, Why::Variable));
    }
    let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match local(&here) {
        Some(Ok((
            path,
            Local {
                profile: Some(name),
            },
        ))) => return Some((name, Why::Project(path))),
        Some(Err(e)) => eprintln!("runix: {e}"),
        _ => {}
    }
    config.current.clone().map(|name| (name, Why::Current))
}

/// The name of the profile of this command.
pub fn chosen(config: &Config) -> Option<String> {
    choice(config).map(|(name, _)| name)
}

/// The profile of this command, if there is one: read once.
fn active() -> Option<&'static Profile> {
    static ACTIVE: OnceLock<Option<Profile>> = OnceLock::new();
    ACTIVE
        .get_or_init(|| {
            let config = load()
                .map_err(|e| eprintln!("runix: the profiles are not read: {e}"))
                .ok()?;
            let name = chosen(&config)?;
            let profile = config.profiles.get(&name).cloned();
            if profile.is_none() {
                eprintln!("runix: no profile {name} (runix profile list)");
            }
            profile
        })
        .as_ref()
}

/// The server of the profile of this command: what `--server` is when not given.
pub fn server() -> Option<&'static str> {
    active().map(|p| p.server.as_str())
}

/// Whether `--server` must be given: when no profile gives one.
pub fn required() -> bool {
    server().is_none()
}

/// The token of the profile of this command, if that profile is of this server: never
/// sent to another one.
pub fn token_for(server: &str) -> Option<String> {
    let profile = active()?;
    (profile.server == server.trim_end_matches('/')).then(|| profile.token.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profiles_are_read_back_as_written() {
        let mut config = Config {
            current: Some("work".into()),
            ..Config::default()
        };
        config.profiles.insert(
            "work".into(),
            Profile {
                server: "https://ci.example.org".into(),
                token: "a-token-of-sixteen-chars".into(),
                user: "alice".into(),
                role: "admin".into(),
            },
        );
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("[profiles.work]"), "{text}");
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
        // An empty file: no profile.
        assert_eq!(toml::from_str::<Config>("").unwrap(), Config::default());
    }

    #[test]
    fn the_configuration_of_a_project_is_found_from_its_folders() {
        let root = std::env::temp_dir().join(format!("runix-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let deep = root.join("app").join("src");
        std::fs::create_dir_all(&deep).unwrap();
        assert!(local(&deep).is_none_or(|found| found.is_ok_and(|(p, _)| !p.starts_with(&root))));
        std::fs::create_dir_all(root.join(".runix")).unwrap();
        std::fs::write(root.join(LOCAL), "profile = \"work\"\n").unwrap();
        let (path, found) = local(&deep).unwrap().unwrap();
        assert_eq!(path, root.join(LOCAL));
        assert_eq!(found.profile.as_deref(), Some("work"));
        // The nearest one wins; a key it does not know is an error, not ignored.
        std::fs::create_dir_all(root.join("app/.runix")).unwrap();
        std::fs::write(root.join("app").join(LOCAL), "profil = \"typo\"\n").unwrap();
        let error = local(&deep).unwrap().unwrap_err();
        assert!(error.contains("profil"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
