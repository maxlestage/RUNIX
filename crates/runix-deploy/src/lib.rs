//! The deployment engine of RUNIX.
//!
//! An **environment** (staging, production…) says how a version is deployed there: the
//! command that deploys one instance, the health check that follows, how many instances
//! and with which strategy, whether a deployment waits for an approval, whether the
//! environment is locked, and whether a failed deployment rolls back by itself.
//!
//! A **deployment** of a release to an environment becomes a real pipeline at the
//! commit of the release, cut by the strategy, and run by the agents like any other:
//! - `rolling`: the instances one after the other, each deployed then checked;
//! - `recreate`: everything stopped, then every instance deployed and checked;
//! - `blue-green`: the idle colour deployed and checked, then the traffic switched;
//! - `canary`: one instance first, deployed and checked, then all the others.
//!
//! The commands get `RUNIX_WITH_VERSION`, `RUNIX_WITH_ENVIRONMENT`, `RUNIX_WITH_INSTANCE`
//! and, in blue/green, `RUNIX_WITH_SLOT` (`blue` or `green`).
//!
//! Every deployment stays in the journal of its environment: the version before and
//! after, its pipeline, its result, and the rollbacks.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    Rolling,
    BlueGreen,
    Canary,
    Recreate,
}

impl Strategy {
    pub fn parse(text: &str) -> Option<Strategy> {
        Some(match text {
            "rolling" => Strategy::Rolling,
            "blue-green" | "blue/green" | "bluegreen" => Strategy::BlueGreen,
            "canary" => Strategy::Canary,
            "recreate" => Strategy::Recreate,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Strategy::Rolling => "rolling",
            Strategy::BlueGreen => "blue-green",
            Strategy::Canary => "canary",
            Strategy::Recreate => "recreate",
        }
    }
}

/// How a version is deployed to an environment, and its state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Environment {
    pub name: String,
    pub strategy: Strategy,
    /// At least one.
    pub instances: u32,
    /// Deploys one instance (a shell command, run at the commit of the release).
    pub deploy: String,
    /// Checks one instance after it is deployed: its health. A failure fails the
    /// deployment.
    #[serde(default)]
    pub check: Option<String>,
    /// Stops everything (`recreate`).
    #[serde(default)]
    pub stop: Option<String>,
    /// Sends the traffic to the other colour (`blue-green`).
    #[serde(default)]
    pub switch: Option<String>,
    /// Where it runs: `linux`, `macos`…
    pub runner: String,
    /// A deployment waits for an approval before it starts.
    #[serde(default)]
    pub approval: bool,
    /// No deployment while locked.
    #[serde(default)]
    pub locked: bool,
    /// Only published releases.
    #[serde(default)]
    pub published_only: bool,
    /// A failed deployment deploys the version before again, by itself.
    #[serde(default)]
    pub auto_rollback: bool,
    /// The version deployed now.
    #[serde(default)]
    pub active: Option<String>,
    /// The colour that serves now (`blue-green`).
    #[serde(default)]
    pub slot: Option<String>,
}

/// A name an environment can have.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Environment {
    /// What is wrong in it, if anything.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !valid_name(&self.name) {
            out.push("the name is in lowercase letters, digits and `-`".into());
        }
        if self.instances == 0 || self.instances > 100 {
            out.push("instances: from 1 to 100".into());
        }
        if self.deploy.trim().is_empty() {
            out.push("deploy: the command that deploys an instance is needed".into());
        }
        if self.strategy == Strategy::BlueGreen && self.switch.is_none() {
            out.push("blue-green: the command that switches the traffic is needed".into());
        }
        if self.strategy == Strategy::Recreate && self.stop.is_none() {
            out.push("recreate: the command that stops everything is needed".into());
        }
        if !matches!(self.runner.as_str(), "linux" | "macos" | "windows") {
            out.push("runner: linux, macos or windows".into());
        }
        out
    }

    /// The colour a blue/green deployment goes to: the one that does not serve now.
    pub fn idle_slot(&self) -> &'static str {
        if self.slot.as_deref() == Some("green") {
            "blue"
        } else {
            "green"
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentState {
    WaitingApproval,
    Running,
    Succeeded,
    Failed,
    /// Refused or cancelled before it started.
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Deploy,
    /// Back to the version before, by hand or after a failure.
    Rollback,
}

/// A deployment, as the journal keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deployment {
    pub id: u64,
    pub environment: String,
    pub version: String,
    /// The version that was there before.
    pub from: Option<String>,
    pub kind: Kind,
    pub strategy: Strategy,
    pub state: DeploymentState,
    /// Its pipeline, once it started.
    pub pipeline: Option<u64>,
    /// The deployment this one rolls back.
    #[serde(default)]
    pub rolls_back: Option<u64>,
    /// In blue/green, the colour it went to.
    #[serde(default)]
    pub slot: Option<String>,
    pub created_at: u64,
    #[serde(default)]
    pub finished_at: Option<u64>,
    /// Why it failed or was cancelled.
    #[serde(default)]
    pub reason: Option<String>,
}

/// An environment with its journal, the latest deployment first.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnvironmentView {
    pub environment: Environment,
    pub journal: Vec<Deployment>,
}

/// A deployment to ask for.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeployRequest {
    pub version: String,
}

/// A deployment, and what changes from the version before (its files, by SHA-256).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeploymentView {
    pub deployment: Deployment,
    pub changes: Vec<String>,
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn step(
    command: &str,
    version: &str,
    environment: &str,
    instance: Option<u32>,
    slot: Option<&str>,
) -> String {
    let mut with = format!(
        "version: {}, environment: {}",
        quote(version),
        quote(environment)
    );
    if let Some(i) = instance {
        with.push_str(&format!(", instance: '{i}'"));
    }
    if let Some(s) = slot {
        with.push_str(&format!(", slot: {}", quote(s)));
    }
    format!(
        "        - run: {}\n          with: {{ {with} }}\n",
        quote(command)
    )
}

/// The workflow of a deployment of `version` to `env`: its jobs follow the strategy.
pub fn workflow(env: &Environment, version: &str, kind: Kind) -> String {
    let name = format!(
        "{} {version} to {}",
        if kind == Kind::Rollback {
            "rollback"
        } else {
            "deploy"
        },
        env.name
    );
    let mut out = format!("pipeline:\n  name: {}\n  jobs:\n", quote(&name));
    let job = |out: &mut String, id: &str, needs: &[String], steps: &[String]| {
        out.push_str(&format!("    {id}:\n      runner: {}\n", env.runner));
        if !needs.is_empty() {
            out.push_str(&format!("      needs: [{}]\n", needs.join(", ")));
        }
        out.push_str("      steps:\n        - checkout\n");
        for s in steps {
            out.push_str(s);
        }
    };
    let deploy_and_check = |i: u32, slot: Option<&str>| {
        let mut steps = vec![step(&env.deploy, version, &env.name, Some(i), slot)];
        if let Some(check) = &env.check {
            steps.push(step(check, version, &env.name, Some(i), slot));
        }
        steps
    };
    let n = env.instances.max(1);
    match env.strategy {
        Strategy::Rolling => {
            for i in 1..=n {
                let needs = if i > 1 {
                    vec![format!("instance-{}", i - 1)]
                } else {
                    vec![]
                };
                job(
                    &mut out,
                    &format!("instance-{i}"),
                    &needs,
                    &deploy_and_check(i, None),
                );
            }
        }
        Strategy::Recreate => {
            let stop = env.stop.as_deref().unwrap_or("true");
            job(
                &mut out,
                "stop",
                &[],
                &[step(stop, version, &env.name, None, None)],
            );
            for i in 1..=n {
                job(
                    &mut out,
                    &format!("instance-{i}"),
                    &["stop".into()],
                    &deploy_and_check(i, None),
                );
            }
        }
        Strategy::BlueGreen => {
            let slot = env.idle_slot();
            let mut all = Vec::new();
            for i in 1..=n {
                let id = format!("{slot}-{i}");
                job(&mut out, &id, &[], &deploy_and_check(i, Some(slot)));
                all.push(id);
            }
            let switch = env.switch.as_deref().unwrap_or("true");
            job(
                &mut out,
                "switch",
                &all,
                &[step(switch, version, &env.name, None, Some(slot))],
            );
        }
        Strategy::Canary => {
            job(&mut out, "canary", &[], &deploy_and_check(1, None));
            for i in 2..=n {
                job(
                    &mut out,
                    &format!("instance-{i}"),
                    &["canary".into()],
                    &deploy_and_check(i, None),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(strategy: Strategy) -> Environment {
        Environment {
            name: "production".into(),
            strategy,
            instances: 3,
            deploy: "./deploy.sh \"$RUNIX_WITH_INSTANCE\"".into(),
            check: Some("curl -f http://localhost/health".into()),
            stop: Some("./stop.sh".into()),
            switch: Some("./switch.sh $RUNIX_WITH_SLOT".into()),
            runner: "linux".into(),
            approval: false,
            locked: false,
            published_only: true,
            auto_rollback: true,
            active: None,
            slot: None,
        }
    }

    fn jobs(strategy: Strategy) -> Vec<(String, Vec<String>)> {
        let text = workflow(&env(strategy), "1.2.0", Kind::Deploy);
        let wf = runix_workflow::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        wf.jobs
            .iter()
            .map(|(id, job)| (id.clone(), job.depends_on.clone()))
            .collect()
    }

    #[test]
    fn every_strategy_is_a_valid_workflow_in_the_right_order() {
        assert_eq!(
            jobs(Strategy::Rolling),
            [
                ("instance-1".into(), vec![]),
                ("instance-2".into(), vec!["instance-1".to_string()]),
                ("instance-3".into(), vec!["instance-2".to_string()]),
            ]
        );
        let recreate = jobs(Strategy::Recreate);
        assert_eq!(recreate[0], ("stop".into(), vec![]));
        assert!(recreate[1..].iter().all(|(_, needs)| needs == &["stop"]));
        let bg = jobs(Strategy::BlueGreen);
        assert_eq!(bg[0].0, "green-1");
        assert_eq!(
            bg.last().unwrap(),
            &(
                "switch".to_string(),
                vec![
                    "green-1".to_string(),
                    "green-2".to_string(),
                    "green-3".to_string()
                ]
            )
        );
        let canary = jobs(Strategy::Canary);
        assert_eq!(canary[0], ("canary".into(), vec![]));
        assert!(canary[1..].iter().all(|(_, needs)| needs == &["canary"]));
    }

    #[test]
    fn commands_and_values_are_quoted() {
        let mut e = env(Strategy::Rolling);
        e.instances = 1;
        e.deploy = "echo 'it''s fine' && ./deploy.sh".into();
        let text = workflow(&e, "1.0.0-beta.1", Kind::Rollback);
        let wf = runix_workflow::parse(&text).unwrap();
        assert_eq!(wf.name, "rollback 1.0.0-beta.1 to production");
        let plan = runix_workflow::plan(&wf, &Default::default());
        let runix_workflow::Action::Run { command, with } = &plan.jobs[0].actions[1] else {
            panic!()
        };
        // The command comes back exactly as it was written.
        assert_eq!(command, &e.deploy);
        assert_eq!(with["version"], "1.0.0-beta.1");
        assert_eq!(with["instance"], "1");
    }

    #[test]
    fn environments_are_checked_and_blue_green_alternates() {
        let mut e = env(Strategy::BlueGreen);
        assert!(e.problems().is_empty());
        assert_eq!(e.idle_slot(), "green");
        e.slot = Some("green".into());
        assert_eq!(e.idle_slot(), "blue");
        e.switch = None;
        e.name = "Prod!".into();
        e.instances = 0;
        assert_eq!(e.problems().len(), 3);
    }
}
