//! Whether a Git event starts the pipeline, from its `trigger:`.
//!
//! - A push to a branch starts it when `push:` is there, its `branches:` (if any) match
//!   the branch and its `paths:` (if any) match at least one changed file.
//! - The push that makes a branch starts it too when `branch_created:` is on or matches it,
//!   whatever its paths, and the end of a branch when `branch_deleted:` is.
//! - A pushed tag starts it when `tag:` is on (or its filter matches), or when the
//!   `tags:` of `push:` match.
//! - A pull request starts it when `pull_request:` (or `merge_request:`) is on, or its
//!   filter matches the target branch.
//! - Somebody starts it when `manual:` is on, or when it has no `trigger:`; another system,
//!   when `webhook:` is on.
//! - The end of a pipeline of another repository starts it when `pipeline:` names it.
//! - A release published at the forge starts it when `release:` is on.
//! - A workflow without `trigger:` runs for every push and every tag.
//!
//! Patterns are globs: `*` stays within a path segment, `**` crosses them
//! (`release/*`, `src/**`, `**/*.rs`).

use globset::{GlobBuilder, GlobMatcher};

use crate::model::{After, Ended, Filter, Switch, Trigger};

/// What happened in the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitEvent {
    Push {
        branch: String,
        /// The files the push added, changed or removed.
        paths: Vec<String>,
        /// It makes that branch.
        created: bool,
    },
    /// A branch that is no more.
    BranchDeleted {
        branch: String,
    },
    Tag {
        tag: String,
    },
    PullRequest {
        /// The branch it would merge into.
        target: String,
        /// The paths it changes; none when they are not known (every path counts then).
        paths: Option<Vec<String>>,
    },
    /// Pull requests of GitHub's merge queue, merged together on a branch of its own: it
    /// merges them once the checks of that commit passed.
    MergeGroup {
        branch: String,
        /// The branch they would merge into.
        target: String,
    },
    /// A release published at the forge.
    Release {
        tag: String,
    },
    /// Somebody who starts it at a branch or a tag.
    Manual,
    /// Another system that starts it, with the secret of the webhooks.
    Webhook,
    /// A pipeline it waits for ended.
    Pipeline {
        /// The branch it runs at.
        branch: String,
    },
    /// A schedule of `cron:` that came due, for the head of a branch.
    Cron {
        branch: String,
    },
}

impl GitEvent {
    /// The name of the event, as conditions (`event == "push"`) see it.
    pub fn name(&self) -> &'static str {
        match self {
            GitEvent::BranchDeleted { .. } => "branch_deleted",
            GitEvent::Push { .. } => "push",
            GitEvent::Tag { .. } => "tag",
            GitEvent::PullRequest { .. } => "pull_request",
            GitEvent::MergeGroup { .. } => "merge_group",
            GitEvent::Release { .. } => "release",
            GitEvent::Manual => "manual",
            GitEvent::Webhook => "webhook",
            GitEvent::Pipeline { .. } => "pipeline",
            GitEvent::Cron { .. } => "cron",
        }
    }
}

/// The name of an event for a workflow: the push that makes a branch is `branch_created` for
/// one whose `branch_created:` takes it, a push for the others.
pub fn name_for(trigger: Option<&Trigger>, event: &GitEvent) -> &'static str {
    match event {
        GitEvent::Push {
            branch,
            created: true,
            ..
        } if trigger.is_some_and(|t| takes(t.branch_created.as_ref(), branch)) => "branch_created",
        event => event.name(),
    }
}

/// A switch is on, or its `branches:` match that one.
fn takes(switch: Option<&Switch>, branch: &str) -> bool {
    match switch {
        Some(Switch::On(on)) => *on,
        Some(Switch::Filter(f)) => any(&f.branches, branch),
        None => false,
    }
}

/// The branch a merge queue of GitHub merges into, from the name of one of its own:
/// `gh-readonly-queue/main/pr-104-79a1…`.
pub fn queued_for(branch: &str) -> Option<&str> {
    let (target, _) = branch
        .strip_prefix("gh-readonly-queue/")?
        .rsplit_once("/pr-")?;
    (!target.is_empty()).then_some(target)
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
    for (name, switch) in [
        ("branch_created", &trigger.branch_created),
        ("branch_deleted", &trigger.branch_deleted),
    ] {
        if let Some(Switch::Filter(f)) = switch {
            filters.push(f);
            if !f.tags.is_empty() || !f.paths.is_empty() {
                problems.push(format!("trigger: {name}: only `branches:` can narrow it"));
            }
        }
    }
    for name in &trigger.languages {
        if let Err(e) = crate::languages::check(name) {
            problems.push(format!("trigger: languages: {e}"));
        }
    }
    for schedule in &trigger.cron {
        if let Err(e) = crate::cron::Schedule::parse(schedule) {
            problems.push(format!("trigger: cron: {e}"));
        }
    }
    for after in &trigger.pipeline {
        if after.repository.trim().is_empty() || after.repository.starts_with('-') {
            problems.push("trigger: pipeline: `repository` is the address of a repository".into());
        }
        for pattern in &after.branches {
            if let Err(e) = glob(pattern) {
                problems.push(format!("trigger: pipeline: {e}"));
            }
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

impl After {
    /// Whether it is that pipeline, of that name, for that branch, which ended so (`passed`,
    /// `failed`, `cancelled`).
    pub fn accepts(&self, name: &str, branch: Option<&str>, result: &str) -> bool {
        let ended = match self.when {
            Ended::Passed => result == "passed",
            Ended::Failed => result == "failed",
            Ended::Ended => true,
        };
        ended
            && self.name.as_deref().is_none_or(|n| n == name)
            && (self.branches.is_empty() || branch.is_some_and(|b| any(&self.branches, b)))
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

/// The words of a commit message that start no pipeline for its push, as in Travis CI
/// and the forges (any case): `[skip ci]`, `[ci skip]`, `[no ci]`, `[skip runix]`,
/// `[runix skip]`, and the trailer `skip-checks: true`.
pub const SKIP_WORDS: [&str; 5] = [
    "[skip ci]",
    "[ci skip]",
    "[no ci]",
    "[skip runix]",
    "[runix skip]",
];

/// Why the push of a commit with this message starts no pipeline, if it says so.
pub fn skipped_by(message: &str) -> Option<String> {
    let lower = message.to_lowercase();
    if let Some(word) = SKIP_WORDS.iter().find(|w| lower.contains(*w)) {
        return Some(format!("{word} in the commit message"));
    }
    lower
        .lines()
        .map(str::trim)
        .any(|line| {
            line.strip_prefix("skip-checks:")
                .is_some_and(|value| value.trim() == "true")
        })
        .then(|| "skip-checks: true in the commit message".to_owned())
}

#[cfg(test)]
mod skip {
    use super::skipped_by;

    #[test]
    fn the_words_that_skip_a_push() {
        assert_eq!(
            skipped_by("Fix the docs [skip ci]").as_deref(),
            Some("[skip ci] in the commit message")
        );
        assert_eq!(
            skipped_by("Typo\n\n[CI SKIP]").as_deref(),
            Some("[ci skip] in the commit message")
        );
        assert!(skipped_by("[no ci] draft").is_some());
        assert!(skipped_by("[Skip RUNIX] only the readme").is_some());
        assert_eq!(
            skipped_by("Docs\n\nskip-checks: true").as_deref(),
            Some("skip-checks: true in the commit message")
        );
        assert_eq!(skipped_by("skip ci without brackets"), None);
        assert_eq!(skipped_by("Docs\n\nskip-checks: false"), None);
        assert_eq!(skipped_by(""), None);
    }
}

/// Whether the project is one of the `languages:` of the trigger, or why the event does not
/// start its pipeline.
pub fn speaks(
    trigger: Option<&Trigger>,
    event: &GitEvent,
    languages: Option<&[String]>,
) -> Result<(), String> {
    match (trigger, event) {
        (None, _) | (_, GitEvent::Manual) => Ok(()),
        (Some(trigger), _) => crate::languages::among(&trigger.languages, languages),
    }
}

/// `Ok` when the event starts the pipeline, or why it does not.
pub fn starts(trigger: Option<&Trigger>, event: &GitEvent) -> Result<(), String> {
    let Some(trigger) = trigger else {
        return match event {
            GitEvent::Push { .. } | GitEvent::Tag { .. } | GitEvent::MergeGroup { .. } => Ok(()),
            GitEvent::PullRequest { .. } => {
                Err("the workflow has no trigger: pull requests do not start it".into())
            }
            GitEvent::BranchDeleted { .. } => {
                Err("the workflow has no trigger: the end of a branch does not start it".into())
            }
            GitEvent::Release { .. } => {
                Err("the workflow has no trigger: releases do not start it".into())
            }
            GitEvent::Manual => Ok(()),
            GitEvent::Webhook => {
                Err("the workflow has no trigger: no other system starts it".into())
            }
            GitEvent::Pipeline { .. } => {
                Err("the workflow has no trigger: no other pipeline starts it".into())
            }
            GitEvent::Cron { .. } => Err("the workflow has no trigger: no `cron:`".into()),
        };
    };
    match event {
        GitEvent::Push {
            branch,
            created: true,
            ..
        } if takes(trigger.branch_created.as_ref(), branch) => Ok(()),
        GitEvent::BranchDeleted { branch } => (takes(trigger.branch_deleted.as_ref(), branch))
            .then_some(())
            .ok_or_else(|| {
                format!(
                    "no `branch_deleted:` takes `{branch}`: its end does not start this pipeline"
                )
            }),
        GitEvent::Push { branch, paths, .. } => {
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
        GitEvent::Manual => (trigger.manual == Some(true))
            .then_some(())
            .ok_or_else(|| "the trigger has no `manual: true`: nobody starts it by hand".into()),
        GitEvent::Webhook => (trigger.webhook == Some(true))
            .then_some(())
            .ok_or_else(|| "the trigger has no `webhook: true`: no other system starts it".into()),
        GitEvent::Release { tag } => {
            (trigger.release == Some(true))
                .then_some(())
                .ok_or_else(|| {
                    format!("the trigger has no `release: true`: that of `{tag}` does not start it")
                })
        }
        GitEvent::PullRequest { target, paths } => {
            let switch = trigger
                .pull_request
                .as_ref()
                .or(trigger.merge_request.as_ref());
            match switch {
                Some(Switch::On(true)) => Ok(()),
                Some(Switch::Filter(f))
                    if any(&f.branches, target)
                        && paths.as_ref().is_none_or(|paths| touches(&f.paths, paths)) =>
                {
                    Ok(())
                }
                Some(Switch::Filter(_)) => Err(format!(
                    "a pull request into `{target}` does not start this pipeline"
                )),
                _ => Err("the trigger has no `pull_request:`".into()),
            }
        }
        // Whatever its paths: nothing is merged that was not tested whole.
        GitEvent::MergeGroup { branch, target } => {
            let request = GitEvent::PullRequest {
                target: target.clone(),
                paths: None,
            };
            starts(Some(trigger), &request).or_else(|why| match &trigger.push {
                Some(push) if any(&push.branches, branch) => Ok(()),
                _ => Err(why),
            })
        }
        GitEvent::Pipeline { .. } if trigger.pipeline.is_empty() => {
            Err("the trigger has no `pipeline:`".into())
        }
        GitEvent::Pipeline { .. } => Ok(()),
        GitEvent::Cron { .. } if trigger.cron.is_empty() => {
            Err("the trigger has no `cron:`".into())
        }
        GitEvent::Cron { .. } => Ok(()),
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
            created: false,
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
    fn the_end_of_another_pipeline() {
        let t = trigger(
            "    pipeline:\n      - { repository: https://git.example.org/acme/lib.git, name: main, branches: [main, 'v*'] }\n      - { repository: https://git.example.org/acme/tool.git, when: ended }",
        );
        let event = GitEvent::Pipeline {
            branch: "main".into(),
        };
        assert!(starts(Some(&t), &event).is_ok());
        assert!(starts(Some(&trigger("    push: true")), &event).is_err());
        assert!(starts(Some(&t), &push("main", &["a"])).is_err());
        let (lib, tool) = (&t.pipeline[0], &t.pipeline[1]);
        assert!(lib.accepts("main", Some("v2"), "passed"));
        assert!(!lib.accepts("main", Some("dev"), "passed"));
        assert!(!lib.accepts("main", None, "passed"));
        assert!(!lib.accepts("nightly", Some("main"), "passed"));
        assert!(!lib.accepts("main", Some("main"), "failed"));
        assert!(tool.accepts("anything", None, "cancelled"));

        let wrong = |yaml: &str| {
            crate::parse(&format!(
                "pipeline:\n  trigger: {{ pipeline: {yaml} }}\n  jobs:\n    a:\n      runner: linux\n      steps: [{{ run: 'true' }}]\n"
            ))
            .unwrap_err()
            .to_string()
        };
        let why = wrong("{ repository: a/b, when: sometimes }");
        assert!(why.contains("when: passed | failed | ended"), "{why}");
        let why = wrong("{ repository: '' }");
        assert!(why.contains("the address of a repository"), "{why}");
        let why = wrong("{ repository: a/b, branches: ['['] }");
        assert!(why.contains("pattern `[`"), "{why}");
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
    fn branches_made_and_removed() {
        let made = |branch: &str, created: bool| GitEvent::Push {
            branch: branch.into(),
            paths: vec!["README.md".into()],
            created,
        };
        let gone = |branch: &str| GitEvent::BranchDeleted {
            branch: branch.into(),
        };
        let name = |t: &Trigger, e: &GitEvent| {
            starts(Some(t), e)
                .is_ok()
                .then(|| name_for(Some(t), e).to_owned())
        };
        let t = trigger(
            "    push: { branches: [main, 'feature/*'], paths: ['src/**'] }\n    branch_created: { branches: ['feature/*'] }\n    branch_deleted: true",
        );
        // Made: whatever it holds. Then a push as any other.
        assert_eq!(
            name(&t, &made("feature/a", true)).as_deref(),
            Some("branch_created")
        );
        assert_eq!(name(&t, &made("feature/a", false)), None);
        assert_eq!(name(&t, &made("main", true)), None);
        assert_eq!(
            name(&t, &gone("any/one")).as_deref(),
            Some("branch_deleted")
        );
        let t = trigger("    push: true\n    branch_deleted: { branches: ['feature/*'] }");
        assert_eq!(name(&t, &made("x", true)).as_deref(), Some("push"));
        assert_eq!(
            name(&t, &gone("feature/a")).as_deref(),
            Some("branch_deleted")
        );
        assert_eq!(name(&t, &gone("main")), None);
        // Without a trigger, every push and no end.
        assert!(starts(None, &made("x", true)).is_ok());
        assert_eq!(name_for(None, &made("x", true)), "push");
        assert!(starts(None, &gone("x")).is_err());
        for (yaml, why) in [
            (
                "branch_deleted: { paths: [src] }",
                "branch_deleted: only `branches:`",
            ),
            (
                "branch_created: { tags: [v1] }",
                "branch_created: only `branches:`",
            ),
            ("branch_created: { branches: ['a['] }", "pattern `a[`"),
        ] {
            let text = format!(
                "pipeline:\n  trigger: {{ {yaml} }}\n  jobs:\n    a: {{ runner: linux, steps: [{{ run: 'true' }}] }}\n"
            );
            let e = crate::parse(&text).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn pull_requests() {
        let pr = |target: &str| GitEvent::PullRequest {
            target: target.into(),
            paths: Some(vec!["src/lib.rs".into()]),
        };
        let t = trigger("    pull_request: true");
        assert!(starts(Some(&t), &pr("main")).is_ok());
        let t = trigger("    pull_request:\n      branches: [main]");
        assert!(starts(Some(&t), &pr("main")).is_ok());
        assert!(starts(Some(&t), &pr("dev")).is_err());
        let t = trigger("    push:\n      branches: [main]");
        assert!(starts(Some(&t), &pr("main")).is_err());
        // Its paths: those it changes, or every path when they are not known.
        let t = trigger("    pull_request:\n      paths: ['src/**']");
        assert!(starts(Some(&t), &pr("main")).is_ok());
        let docs = GitEvent::PullRequest {
            target: "main".into(),
            paths: Some(vec!["README.md".into()]),
        };
        assert!(starts(Some(&t), &docs).is_err());
        let unknown = GitEvent::PullRequest {
            target: "main".into(),
            paths: None,
        };
        assert!(starts(Some(&t), &unknown).is_ok());
    }

    #[test]
    fn a_merge_queue_runs_what_a_pull_request_does() {
        let of = |branch: &str| queued_for(branch).map(str::to_owned);
        let name = "gh-readonly-queue/release/2.1/pr-104-79a1c0";
        assert_eq!(of(name).as_deref(), Some("release/2.1"));
        for other in [
            "main",
            "gh-readonly-queue/main",
            "gh-readonly-queue//pr-1",
            "x/pr-1",
        ] {
            assert_eq!(of(other), None);
        }
        let group = |target: &str| GitEvent::MergeGroup {
            branch: format!("gh-readonly-queue/{target}/pr-1-79a1c0"),
            target: target.into(),
        };
        let t = trigger("    pull_request:\n      branches: [main]\n      paths: ['src/**']");
        assert!(starts(Some(&t), &group("main")).is_ok());
        assert!(starts(Some(&t), &group("dev")).is_err());
        // Its pushes, when the trigger takes those of every branch.
        let t = trigger("    push:\n      branches: [main]");
        assert!(starts(Some(&t), &group("main")).is_err());
        let t = trigger("    push:\n      branches: ['**']\n      paths: ['src/**']");
        assert!(starts(Some(&t), &group("main")).is_ok());
        assert!(starts(None, &group("main")).is_ok());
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
