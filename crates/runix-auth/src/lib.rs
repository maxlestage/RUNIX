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
}

impl Permission {
    pub const ALL: [Permission; 10] = [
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
}

impl Role {
    pub const ALL: [Role; 7] = [
        Role::Owner,
        Role::Admin,
        Role::Maintainer,
        Role::Developer,
        Role::Viewer,
        Role::RunnerAdmin,
        Role::SecurityAdmin,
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
            Role::SecurityAdmin => &[Read, Audit, Secrets],
        }
    }

    pub fn can(self, permission: Permission) -> bool {
        self.permissions().contains(&permission)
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
}

impl Identity {
    /// The tokens the server started with.
    pub fn server() -> Identity {
        Identity {
            name: SERVER.to_owned(),
            role: Role::Owner,
        }
    }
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
    pub role: Role,
    /// How long it lasts, in seconds; forever when absent.
    #[serde(default)]
    pub expires_in: Option<u64>,
}

/// A token just made: its value is shown this once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    pub token: String,
    pub info: TokenInfo,
}

/// Who a token is, with what it may do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmI {
    pub name: String,
    pub role: Role,
    pub permissions: Vec<Permission>,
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
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no randomness: {e}"))?;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{PREFIX}{hex}"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(can(Role::SecurityAdmin), ["read", "secrets", "audit"]);
        assert!(Role::Admin.can(Admin) && Role::Owner.can(Admin));
        assert!(!Role::Maintainer.can(Secrets));
        // A shell where a job runs sees its secrets: not for a developer.
        assert!(!Role::Developer.can(Debug));
        assert!(Role::Admin.can(Debug) && Role::Owner.can(Debug));
        for role in Role::ALL {
            assert!(role.can(Read), "{role}");
            assert_eq!(Role::parse(role.name()), Some(role));
            let json = serde_json::to_string(&role).unwrap();
            assert_eq!(json, format!("\"{role}\""));
        }
        assert_eq!(Role::parse("root"), None);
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
        };
        assert!(info.active(99));
        assert!(!info.active(100));
        info.expires_at = None;
        assert!(info.active(u64::MAX));
        info.revoked_at = Some(50);
        assert!(!info.active(20));
    }
}
