//! Who may do what on a RUNIX server.
//!
//! A **role** is a set of **permissions**; every request that changes something (and
//! every read) needs one permission, and the token that makes it carries a role:
//!
//! | Role | Permissions |
//! |---|---|
//! | `owner` | everything, and the tokens of owners and admins |
//! | `admin` | everything, and the tokens of the roles below |
//! | `maintainer` | read, run, approve, deploy, release, debug |
//! | `developer` | read, run |
//! | `viewer` | read |
//! | `runner-admin` | read, runners |
//! | `security-admin` | read, audit, secrets |
//! | `runner` | none: it registers agents, and nothing else |
//!
//! The tokens given to the server when it starts are owner tokens. The others are
//! **named tokens**, made by an owner or an admin, each with a role and, if it is
//! wanted, an expiry; the server keeps only their SHA-256, and a token revoked or
//! expired is refused from then on.

use std::fmt;

use serde::{Deserialize, Serialize};

/// What a request needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Permission {
    /// See the pipelines, logs, artifacts, tests, releases, environments, agents…
    Read,
    /// Start pipelines, replay, cancel, pause and resume them.
    Run,
    /// Approve (or refuse) what waits for an approval.
    Approve,
    /// Deploy, roll back, change, lock and unlock environments.
    Deploy,
    /// Make, publish and unpublish releases.
    Release,
    /// Set and remove secrets.
    Secrets,
    /// Register the agents (runners) of the server.
    Runners,
    /// Read the audit trail.
    Audit,
    /// The tokens, the faults of the lab, the collection of artifacts.
    Admin,
    /// Run a job again to debug it, and type in its shell: on its machine, with its
    /// secrets (`runix job debug`).
    Debug,
    /// Change the security policies of the server (`runix policy set`).
    Policies,
}

impl Permission {
    pub const ALL: [Permission; 11] = [
        Permission::Read,
        Permission::Run,
        Permission::Approve,
        Permission::Deploy,
        Permission::Release,
        Permission::Secrets,
        Permission::Runners,
        Permission::Audit,
        Permission::Admin,
        Permission::Debug,
        Permission::Policies,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Permission::Read => "read",
            Permission::Run => "run",
            Permission::Approve => "approve",
            Permission::Deploy => "deploy",
            Permission::Release => "release",
            Permission::Secrets => "secrets",
            Permission::Runners => "runners",
            Permission::Audit => "audit",
            Permission::Admin => "admin",
            Permission::Debug => "debug",
            Permission::Policies => "policies",
        }
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The roles of the people and the tools that use a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Owner,
    Admin,
    Maintainer,
    Developer,
    Viewer,
    RunnerAdmin,
    SecurityAdmin,
    /// Of a machine that registers its agent: nothing else, not even reading.
    Runner,
}

impl Role {
    pub const ALL: [Role; 8] = [
        Role::Owner,
        Role::Admin,
        Role::Maintainer,
        Role::Developer,
        Role::Viewer,
        Role::RunnerAdmin,
        Role::SecurityAdmin,
        Role::Runner,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Maintainer => "maintainer",
            Role::Developer => "developer",
            Role::Viewer => "viewer",
            Role::RunnerAdmin => "runner-admin",
            Role::SecurityAdmin => "security-admin",
            Role::Runner => "runner",
        }
    }

    pub fn parse(text: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|r| r.name() == text)
    }

    /// What it may do.
    pub fn permissions(self) -> &'static [Permission] {
        use Permission::*;
        match self {
            Role::Owner | Role::Admin => &Permission::ALL,
            Role::Maintainer => &[Read, Run, Approve, Deploy, Release, Debug],
            Role::Developer => &[Read, Run],
            Role::Viewer => &[Read],
            Role::RunnerAdmin => &[Read, Runners],
            Role::SecurityAdmin => &[Read, Audit, Secrets, Policies],
            Role::Runner => &[],
        }
    }

    pub fn can(self, permission: Permission) -> bool {
        self.permissions().contains(&permission)
    }

    /// Whether a token of this role registers agents.
    pub fn registers(self) -> bool {
        self == Role::Runner || self.can(Permission::Runners)
    }

    /// Whether a token of this role may make (or revoke) a token of `other`: an owner
    /// any; an admin any but owners and admins; nobody else.
    pub fn may_grant(self, other: Role) -> bool {
        match self {
            Role::Owner => true,
            Role::Admin => !matches!(other, Role::Owner | Role::Admin),
            _ => false,
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Who made a request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    /// The name of its token (`server` for the tokens the server started with).
    pub name: String,
    pub role: Role,
    /// The projects its role holds for (see [`valid_project`]); every project when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// The team its role and projects come from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
}

impl Identity {
    /// The tokens the server started with.
    pub fn server() -> Identity {
        Identity {
            name: SERVER.to_owned(),
            role: Role::Owner,
            projects: Vec::new(),
            team: None,
        }
    }

    /// Whether it reaches the pipelines of `repository` (as their source names it).
    pub fn covers(&self, repository: &str) -> bool {
        covers(&self.projects, repository)
    }
}

/// A project a token can be limited to: the path of its repositories, `owner/name`
/// (`group/subgroup/name` too), or every repository of an owner, `owner/*`. Letters,
/// digits, `-`, `_` and `.` in each part.
pub fn valid_project(pattern: &str) -> bool {
    let parts: Vec<&str> = pattern.split('/').collect();
    let last = parts.len() - 1;
    parts.len() >= 2
        && parts.iter().enumerate().all(|(i, part)| {
            (i == last && *part == "*")
                || (!part.is_empty()
                    && *part != "."
                    && *part != ".."
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
        })
}

/// The project of a repository as `git clone` takes it: its path, without the scheme,
/// the host, the user, nor `.git` (`https://github.com/acme/app.git` and
/// `git@github.com:acme/app` are `acme/app`); a local path is its path.
pub fn project_of(repository: &str) -> String {
    let mut rest = repository.trim();
    if let Some((_, after)) = rest.split_once("://") {
        // The host (and the user, the port), then the path.
        rest = after.split_once('/').map_or("", |(_, path)| path);
    } else if let Some((before, after)) = rest.split_once(':')
        && !before.contains('/')
        && before.len() > 1
    {
        // `git@host:owner/name`, as scp writes it (not `C:\…`).
        rest = after;
    }
    let rest = rest.trim_matches('/');
    rest.strip_suffix(".git")
        .unwrap_or(rest)
        .to_ascii_lowercase()
}

/// The organisation of a repository: the owner of its project, the first part of its
/// path (`acme` for `https://github.com/acme/app.git`).
pub fn organisation_of(repository: &str) -> String {
    let project = project_of(repository);
    project.split('/').next().unwrap_or_default().to_owned()
}

/// Those of `projects` that reach repositories of `organisation` (`acme/app`, `acme/*`,
/// `acme/group/*`); none when `projects` is empty, as it reaches every one. `None`
/// when none of them does.
pub fn within_organisation(projects: &[String], organisation: &str) -> Option<Vec<String>> {
    if projects.is_empty() {
        return Some(Vec::new());
    }
    let ours: Vec<String> = projects
        .iter()
        .filter(|p| {
            p.split('/')
                .next()
                .is_some_and(|owner| owner.eq_ignore_ascii_case(organisation))
        })
        .cloned()
        .collect();
    (!ours.is_empty()).then_some(ours)
}

/// Whether `projects` reach every repository of `organisation`: all when empty, or
/// `organisation/*` among them.
pub fn covers_organisation(projects: &[String], organisation: &str) -> bool {
    projects.is_empty()
        || projects
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&format!("{organisation}/*")))
}

/// Whether `projects` reach `repository`: all when empty.
pub fn covers(projects: &[String], repository: &str) -> bool {
    if projects.is_empty() {
        return true;
    }
    let project = project_of(repository);
    projects.iter().any(|pattern| {
        let pattern = pattern.to_ascii_lowercase();
        match pattern.strip_suffix("/*") {
            Some(owner) => project
                .strip_prefix(owner)
                .is_some_and(|rest| rest.len() > 1 && rest.starts_with('/')),
            None => project == pattern,
        }
    })
}

/// The name of the tokens the server started with: no named token takes it.
pub const SERVER: &str = "server";

/// What tells a named token from the others.
pub const PREFIX: &str = "rnx_";

/// A named token, as it is listed (never its value).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenInfo {
    pub name: String,
    pub role: Role,
    /// Seconds since 1970.
    pub created_at: u64,
    /// The token that made it.
    pub created_by: String,
    #[serde(default)]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub revoked_at: Option<u64>,
    /// The projects its role holds for; every project when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// The team it belongs to: its role and projects are the team's, whatever they become.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
}

impl TokenInfo {
    /// Neither revoked nor expired at `now`.
    pub fn active(&self, now: u64) -> bool {
        self.revoked_at.is_none() && self.expires_at.is_none_or(|at| now < at)
    }
}

/// A token to make.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewToken {
    pub name: String,
    /// Its role; none when it joins a team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// How long it lasts, in seconds; forever when absent.
    #[serde(default)]
    pub expires_in: Option<u64>,
    /// The projects its role holds for (see [`valid_project`]); every project when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// The team it belongs to, instead of a role and projects of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
}

/// Who reaches the projects of an organisation (`GET /api/v1/organisations/{name}/members`):
/// a token that works, with the role it holds there and how.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// The name of its token (`server` for the tokens the server started with).
    pub name: String,
    pub role: Role,
    /// The team its role and projects come from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// The projects of the organisation it holds its role for (`acme/app`, `acme/*`);
    /// empty: every project of the server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// When its token expires, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// A team: a role and the projects it holds for, which the tokens of its members take,
/// whatever they become.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Team {
    pub name: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// Seconds since 1970.
    pub created_at: u64,
    /// The token that made it.
    pub created_by: String,
    /// The names of the tokens of its members that still work (when listed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
}

/// A project of a server, made before any pipeline of its: its name is the path of its
/// repository (`acme/app` for `https://github.com/acme/app.git`), the one that tokens,
/// teams and secrets are restricted to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    /// Its repository, as `git clone` takes it.
    pub repository: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Seconds since 1970.
    pub created_at: u64,
    /// The token that made it.
    pub created_by: String,
    /// Its pipelines on the server (when listed).
    #[serde(default)]
    pub pipelines: usize,
}

/// A project to make: its repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewProject {
    pub repository: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A team to make, or to change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetTeam {
    pub role: Role,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
}

/// A token just made: its value is shown this once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    pub token: String,
    pub info: TokenInfo,
}

/// What tells an invitation code from a token.
pub const INVITATION_PREFIX: &str = "rnxi_";

/// How long an invitation lasts when its maker does not say: 7 days.
pub const INVITATION_LIFETIME: u64 = 7 * 24 * 3600;

/// An invitation, as it is listed (never its code): taken once, for a named token of its
/// role and projects or by a machine that registers its agent, before it expires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationInfo {
    /// The start of the SHA-256 of its code, in hexadecimal: what names it.
    pub id: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// The team the token it gives joins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Seconds since 1970.
    pub created_at: u64,
    /// The token that made it.
    pub created_by: String,
    pub expires_at: u64,
    /// The token it gave, or the agent it registered (`agent-3`), once taken.
    #[serde(default)]
    pub accepted_by: Option<String>,
    #[serde(default)]
    pub accepted_at: Option<u64>,
    #[serde(default)]
    pub revoked_at: Option<u64>,
}

impl InvitationInfo {
    /// Neither taken, revoked nor expired at `now`.
    pub fn open(&self, now: u64) -> bool {
        self.accepted_by.is_none() && self.revoked_at.is_none() && now < self.expires_at
    }
}

/// An invitation to make.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewInvitation {
    /// The role of the token it gives; none when that token joins a team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    /// The team the token it gives joins, instead of a role and projects of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// How long it lasts, in seconds; [`INVITATION_LIFETIME`] when absent.
    #[serde(default)]
    pub expires_in: Option<u64>,
}

/// An invitation just made: its code is shown this once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invited {
    pub code: String,
    pub info: InvitationInfo,
}

/// An invitation taken: its code, and the name of the token it gives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accept {
    pub code: String,
    pub name: String,
}

/// Who a token is, with what it may do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmI {
    pub name: String,
    pub role: Role,
    pub permissions: Vec<Permission>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
}

/// A name a token can have: lowercase letters, digits, `-`, `_` and `.`, 64 at most.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != SERVER
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

/// A new token: `rnx_` and 32 random bytes in hexadecimal.
pub fn generate() -> Result<String, String> {
    random(PREFIX)
}

/// A new invitation code: `rnxi_` and 32 random bytes in hexadecimal.
pub fn generate_invitation() -> Result<String, String> {
    random(INVITATION_PREFIX)
}

fn random(prefix: &str) -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no randomness: {e}"))?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{prefix}{hex}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_organisation_is_covered_by_its_pattern_only() {
        assert!(covers_organisation(&[], "acme"));
        assert!(covers_organisation(&["ACME/*".into()], "acme"));
        assert!(!covers_organisation(&["acme/app".into()], "acme"));
        assert!(!covers_organisation(&["acme/group/*".into()], "acme"));
        assert!(!covers_organisation(&["other/*".into()], "acme"));
    }

    #[test]
    fn the_projects_of_an_organisation() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(within_organisation(&[], "acme"), Some(vec![]));
        assert_eq!(
            within_organisation(&p(&["acme/app", "other/*", "ACME/*"]), "acme"),
            Some(p(&["acme/app", "ACME/*"]))
        );
        assert_eq!(
            within_organisation(&p(&["acme/group/*"]), "acme"),
            Some(p(&["acme/group/*"]))
        );
        assert_eq!(
            within_organisation(&p(&["acmeco/*", "other/app"]), "acme"),
            None
        );
    }

    #[test]
    fn each_role_does_what_it_says() {
        use Permission::*;
        let can = |r: Role| -> Vec<&str> {
            Permission::ALL
                .into_iter()
                .filter(|p| r.can(*p))
                .map(Permission::name)
                .collect()
        };
        assert_eq!(can(Role::Viewer), ["read"]);
        assert_eq!(can(Role::Developer), ["read", "run"]);
        assert_eq!(
            can(Role::Maintainer),
            ["read", "run", "approve", "deploy", "release", "debug"]
        );
        assert_eq!(can(Role::RunnerAdmin), ["read", "runners"]);
        assert_eq!(
            can(Role::SecurityAdmin),
            ["read", "secrets", "audit", "policies"]
        );
        assert!(!Role::Maintainer.can(Policies));
        assert!(Role::Admin.can(Admin) && Role::Owner.can(Admin));
        assert!(!Role::Maintainer.can(Secrets));
        // A shell where a job runs sees its secrets: not for a developer.
        assert!(!Role::Developer.can(Debug));
        assert!(Role::Admin.can(Debug) && Role::Owner.can(Debug));
        for role in Role::ALL {
            assert_eq!(role.can(Read), role != Role::Runner, "{role}");
            assert_eq!(Role::parse(role.name()), Some(role));
            let json = serde_json::to_string(&role).unwrap();
            assert_eq!(json, format!("\"{role}\""));
        }
        assert_eq!(Role::parse("root"), None);
        // A machine that joins registers its agent, and does nothing else.
        assert!(can(Role::Runner).is_empty());
        let registers = Role::ALL.into_iter().filter(|r| r.registers());
        assert_eq!(
            registers.collect::<Vec<_>>(),
            [Role::Owner, Role::Admin, Role::RunnerAdmin, Role::Runner]
        );
    }

    #[test]
    fn only_owners_and_admins_make_tokens_and_admins_not_their_own_kind() {
        assert!(Role::Owner.may_grant(Role::Owner));
        assert!(Role::Owner.may_grant(Role::Admin));
        assert!(!Role::Admin.may_grant(Role::Owner));
        assert!(!Role::Admin.may_grant(Role::Admin));
        assert!(Role::Admin.may_grant(Role::Maintainer));
        assert!(Role::Admin.may_grant(Role::SecurityAdmin));
        for role in [Role::Maintainer, Role::Developer, Role::Viewer] {
            assert!(!role.may_grant(Role::Viewer));
        }
    }

    #[test]
    fn names_tokens_and_expiry() {
        assert!(valid_name("ci-bot"));
        assert!(valid_name("alice.dupont_2"));
        for bad in ["", "server", "Alice", "-x", "a b", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad}");
        }
        let a = generate().unwrap();
        let b = generate().unwrap();
        assert!(a.starts_with(PREFIX) && a.len() == PREFIX.len() + 64);
        assert_ne!(a, b);
        let mut info = TokenInfo {
            name: "ci".into(),
            role: Role::Developer,
            created_at: 10,
            created_by: "server".into(),
            expires_at: Some(100),
            revoked_at: None,
            projects: Vec::new(),
            team: None,
        };
        assert!(info.active(99));
        assert!(!info.active(100));
        info.expires_at = None;
        assert!(info.active(u64::MAX));
        info.revoked_at = Some(50);
        assert!(!info.active(20));
    }

    #[test]
    fn a_project_is_the_path_of_its_repositories() {
        for (repository, project) in [
            ("https://github.com/Acme/App.git", "acme/app"),
            (
                "https://user:secret@git.example.org:8443/acme/app/",
                "acme/app",
            ),
            ("ssh://git@gitlab.com/group/sub/app.git", "group/sub/app"),
            ("git@github.com:acme/app.git", "acme/app"),
            ("/srv/git/app", "srv/git/app"),
            ("file:///srv/git/app.git", "srv/git/app"),
        ] {
            assert_eq!(project_of(repository), project, "{repository}");
        }
        for good in [
            "acme/app",
            "acme/*",
            "group/sub/app",
            "group/sub/*",
            "a.b/c_d-e",
        ] {
            assert!(valid_project(good), "{good}");
        }
        for bad in [
            "acme",
            "*",
            "*/app",
            "acme/a*",
            "acme//app",
            "acme/../x",
            "acme/app/",
            "/acme/app",
            "ac me/app",
        ] {
            assert!(!valid_project(bad), "{bad}");
        }
    }

    #[test]
    fn a_token_reaches_only_its_projects() {
        let only = |p: &[&str]| p.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(covers(&[], "https://anywhere.example/x/y.git"));
        let acme = only(&["acme/*", "other/lib"]);
        assert!(covers(&acme, "https://github.com/acme/app.git"));
        assert!(covers(&acme, "https://github.com/ACME/deep/app.git"));
        assert!(covers(&acme, "git@github.com:other/lib.git"));
        assert!(!covers(&acme, "https://github.com/other/app.git"));
        assert!(!covers(&acme, "https://github.com/acme-evil/app.git"));
        assert!(!covers(&acme, "https://github.com/acme"));
        assert!(!covers(&acme, "https://github.com/other/lib-fork.git"));
    }
}
