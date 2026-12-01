//! Whether a Git event starts the pipeline, from its `trigger:`.
//!
//! - A push to a branch starts it when `push:` is there, its `branches:` (if any) match
//!   the branch and its `paths:` (if any) match at least one changed file.
//! - A pushed tag starts it when `tag:` is on (or its filter matches), or when the
//!   `tags:` of `push:` match.
//! - A pull request starts it when `pull_request:` (or `merge_request:`) is on, or its
//!   filter matches the target branch.
//! - A workflow without `trigger:` runs for every push and every tag.
//!
//! Patterns are globs: `*` stays within a path segment, `**` crosses them
//! (`release/*`, `src/**`, `**/*.rs`).

use globset::{GlobBuilder, GlobMatcher};

use crate::model::{Filter, Switch, Trigger};

/// What happened in the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitEvent {
    Push {
        branch: String,
        /// The files the push added, changed or removed.
        paths: Vec<String>,
    },
    Tag {
        tag: String,
    },
    PullRequest {
        /// The branch it would merge into.
        target: String,
        paths: Vec<String>,
    },
}

impl GitEvent {
    /// The name of the event, as conditions (`event == "push"`) see it.
    pub fn name(&self) -> &'static str {
        match self {
            GitEvent::Push { .. } => "push",
            GitEvent::Tag { .. } => "tag",
            GitEvent::PullRequest { .. } => "pull_request",
        }
    }
}

pub(crate) fn glob(pattern: &str) -> Result<GlobMatcher, String> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| format!("pattern `{pattern}`: {e}"))
}

/// The patterns of the trigger that are not valid globs.
pub(crate) fn check(trigger: &Trigger, problems: &mut Vec<String>) {
    let mut filters: Vec<&Filter> = Vec::new();
    filters.extend(trigger.push.as_ref());
    for switch in [&trigger.pull_request, &trigger.merge_request, &trigger.tag] {
        if let Some(Switch::Filter(f)) = switch {
            filters.push(f);
        }
    }
    for filter in filters {
        for pattern in filter
            .branches
            .iter()
            .chain(&filter.tags)
            .chain(&filter.paths)
        {
            if let Err(e) = glob(pattern) {
                problems.push(format!("trigger: {e}"));
            }
        }
    }
}

/// `value` matches one of the patterns, or there are none.
fn any(patterns: &[String], value: &str) -> bool {
    patterns.is_empty()
        || patterns
            .iter()
            .any(|p| glob(p).is_ok_and(|g| g.is_match(value)))
}

/// One of the changed files matches one of the patterns, or there are none.
fn touches(patterns: &[String], paths: &[String]) -> bool {
    patterns.is_empty() || paths.iter().any(|path| any(patterns, path))
}

/// `Ok` when the event starts the pipeline, or why it does not.
pub fn starts(trigger: Option<&Trigger>, event: &GitEvent) -> Result<(), String> {
    let Some(trigger) = trigger else {
        return match event {
            GitEvent::Push { .. } | GitEvent::Tag { .. } => Ok(()),
            GitEvent::PullRequest { .. } => {
                Err("the workflow has no trigger: pull requests do not start it".into())
            }
        };
    };
    match event {
        GitEvent::Push { branch, paths } => {
            let Some(push) = &trigger.push else {
                return Err("the trigger has no `push:`".into());
            };
            if !any(&push.branches, branch) {
                return Err(format!(
                    "branch `{branch}` is not in [{}]",
                    push.branches.join(", ")
                ));
            }
            if !touches(&push.paths, paths) {
                return Err(format!(
                    "no changed file matches [{}]",
                    push.paths.join(", ")
                ));
            }
            Ok(())
        }
        GitEvent::Tag { tag } => {
            let by_tag = match &trigger.tag {
                Some(Switch::On(on)) => *on,
                Some(Switch::Filter(f)) => any(&f.tags, tag),
                None => false,
            };
            let by_push = trigger
                .push
                .as_ref()
                .is_some_and(|p| !p.tags.is_empty() && any(&p.tags, tag));
            if by_tag || by_push {
                Ok(())
            } else {
                Err(format!("tag `{tag}` does not start this pipeline"))
            }
        }
        GitEvent::PullRequest { target, paths } => {
            let switch = trigger
                .pull_request
                .as_ref()
                .or(trigger.merge_request.as_ref());
            match switch {
                Some(Switch::On(true)) => Ok(()),
                Some(Switch::Filter(f)) if any(&f.branches, target) && touches(&f.paths, paths) => {
                    Ok(())
                }
                Some(Switch::Filter(_)) => Err(format!(
                    "a pull request into `{target}` does not start this pipeline"
                )),
                _ => Err("the trigger has no `pull_request:`".into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(yaml: &str) -> Trigger {
        let workflow = crate::parse(&format!(
            "pipeline:\n  trigger:\n{yaml}\n  jobs:\n    a:\n      runner: linux\n      steps:\n        - run: 'true'\n"
        ))
        .unwrap();
        workflow.trigger.unwrap()
    }

    fn push(branch: &str, paths: &[&str]) -> GitEvent {
        GitEvent::Push {
            branch: branch.into(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
        }
    }

    #[test]
    fn branches_and_paths_of_a_push() {
        let t = trigger(
            "    push:\n      branches: [main, 'release/*']\n      paths: ['src/**', Cargo.toml]",
        );
        assert!(starts(Some(&t), &push("main", &["src/lib.rs"])).is_ok());
        assert!(starts(Some(&t), &push("release/2.1", &["src/a/b.rs"])).is_ok());
        assert!(starts(Some(&t), &push("main", &["Cargo.toml"])).is_ok());
        // `*` does not cross a slash.
        assert!(starts(Some(&t), &push("release/2/1", &["src/lib.rs"])).is_err());
        let why = starts(Some(&t), &push("feature", &["src/lib.rs"])).unwrap_err();
        assert!(why.contains("feature"), "{why}");
        let why = starts(Some(&t), &push("main", &["README.md", "docs/a.md"])).unwrap_err();
        assert!(why.contains("no changed file"), "{why}");
    }

    #[test]
    fn tags() {
        let t = trigger("    push:\n      branches: [main]\n    tag: true");
        assert!(
            starts(
                Some(&t),
                &GitEvent::Tag {
                    tag: "v1.2.0".into()
                }
            )
            .is_ok()
        );
        let t = trigger("    push:\n      tags: ['v*']");
        assert!(
            starts(
                Some(&t),
                &GitEvent::Tag {
                    tag: "v1.2.0".into()
                }
            )
            .is_ok()
        );
        assert!(
            starts(
                Some(&t),
                &GitEvent::Tag {
                    tag: "nightly".into()
                }
            )
            .is_err()
        );
        let t = trigger("    push:\n      branches: [main]");
        assert!(starts(Some(&t), &GitEvent::Tag { tag: "v1".into() }).is_err());
    }

    #[test]
    fn pull_requests() {
        let pr = |target: &str| GitEvent::PullRequest {
            target: target.into(),
            paths: vec!["src/lib.rs".into()],
        };
        let t = trigger("    pull_request: true");
        assert!(starts(Some(&t), &pr("main")).is_ok());
        let t = trigger("    pull_request:\n      branches: [main]");
        assert!(starts(Some(&t), &pr("main")).is_ok());
        assert!(starts(Some(&t), &pr("dev")).is_err());
        let t = trigger("    push:\n      branches: [main]");
        assert!(starts(Some(&t), &pr("main")).is_err());
    }

    #[test]
    fn without_a_trigger_every_push_and_tag_starts_it() {
        assert!(starts(None, &push("anything", &[])).is_ok());
        assert!(starts(None, &GitEvent::Tag { tag: "v1".into() }).is_ok());
    }

    #[test]
    fn a_wrong_pattern_is_reported() {
        let error = crate::parse(
            "pipeline:\n  trigger:\n    push:\n      branches: ['release/[2']\n  jobs:\n    a:\n      runner: linux\n      steps:\n        - run: 'true'\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("release/[2"), "{error}");
    }
}
