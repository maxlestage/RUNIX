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
//! - `canary`: one instance first, deployed and checked, then all the others;
//! - `progressive`: waves that grow (`waves: [10, 50, 100]`, the share of the instances
//!   deployed once each wave is done, 25 %, 50 % then 100 % by default), the instances
//!   of a wave side by side, each wave only once every instance of the one before is
//!   deployed and checked.
//!
//! The commands get `RUNIX_WITH_VERSION`, `RUNIX_WITH_ENVIRONMENT`, `RUNIX_WITH_INSTANCE`
//! and, in blue/green, `RUNIX_WITH_SLOT` (`blue` or `green`).
//!
//! An environment can name a **plugin** instead of its commands (`plugin: deployer@1`,
//! with inputs of its own): every step of the strategy is then that plugin, given the
//! input `action` (`deploy`, `check`, `stop`, `switch`, `destroy`) and the values the
//! commands get as inputs (`version`, `environment`, `instance`, `slot`,
//! `pull_request`, `url`). It declares those it is sent.
//!
//! A deployment can be **conditional**: `after: [staging]`, a version goes there only
//! once it was deployed to each of those environments and that succeeded (the way to
//! production goes through staging); `window: "mon-fri 09:00-17:00"`, it starts only
//! within those hours (UTC), checked when it is asked for and again when it is
//! approved. A rollback is never held back by them: it goes back to a version that ran
//! here.
//!
//! A deployment that fails opens an **incident** on its environment (or adds to the
//! one open there): its timeline says what failed, the rollback that followed and how
//! it ended, a deployment that brought the environment back; someone acknowledges it
//! (they are on it), then resolves it, with a note. It is never closed by itself.
//!
//! Every deployment stays in the journal of its environment: the version before and
//! after, its pipeline, its result, and the rollbacks.
//!
//! An environment with `preview:` is a **template of preview environments**: each pull
//! request whose pipeline passes gets its own, deployed at its head commit, with its
//! own address (`{number}` in the URL is the number of the pull request); it is
//! destroyed when the pull request is closed, or when it expires. Its commands get
//! `RUNIX_WITH_VERSION` (the commit), `RUNIX_WITH_ENVIRONMENT` (`{name}-pr-{number}`),
//! `RUNIX_WITH_PULL_REQUEST` and `RUNIX_WITH_URL`. Its services (a database, a cache…)
//! are containers of its own, started before it is deployed and kept from one
//! deployment to the next (its data with them), removed when it is destroyed; its
//! commands reach each one at `RUNIX_PREVIEW_{NAME}_HOST` and `_PORT`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The inputs a deployment gives a plugin itself.
pub const PLUGIN_INPUTS: [&str; 7] = [
    "action",
    "version",
    "environment",
    "instance",
    "slot",
    "pull_request",
    "url",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    Rolling,
    BlueGreen,
    Canary,
    Recreate,
    Progressive,
}

impl Strategy {
    pub fn parse(text: &str) -> Option<Strategy> {
        Some(match text {
            "rolling" => Strategy::Rolling,
            "blue-green" | "blue/green" | "bluegreen" => Strategy::BlueGreen,
            "canary" => Strategy::Canary,
            "recreate" => Strategy::Recreate,
            "progressive" => Strategy::Progressive,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Strategy::Rolling => "rolling",
            Strategy::BlueGreen => "blue-green",
            Strategy::Canary => "canary",
            Strategy::Recreate => "recreate",
            Strategy::Progressive => "progressive",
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
    /// `progressive`: the share of the instances (in percent) deployed once each wave
    /// is done, growing up to 100; [`DEFAULT_WAVES`] when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waves: Vec<u8>,
    /// Deploys one instance (a shell command, run at the commit of the release); empty
    /// when a plugin deploys.
    #[serde(default)]
    pub deploy: String,
    /// Verifies, before anything is deployed, that a version may be (a command, run
    /// once at the commit of the release, as the job `verify`, before every instance):
    /// a failure fails the deployment with nothing deployed. Not for a rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    /// Checks one instance after it is deployed: its health. A failure fails the
    /// deployment.
    #[serde(default)]
    pub check: Option<String>,
    /// How long an instance has to pass its check, in seconds: what was just started is
    /// not ready yet, and the check is tried again until then. When none,
    /// [`CHECK_TIMEOUT`] for the containers of Docker and the services of systemd, and
    /// once for the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_timeout: Option<u64>,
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
    /// A template of preview environments, one per pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<Preview>,
    /// The plugin that deploys, checks, stops, switches and destroys, instead of the
    /// commands: `deployer`, `deployer@1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// The inputs of its own given to the plugin.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// A version is deployed here only once it was deployed to each of these
    /// environments, and that succeeded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// When a deployment may start, in UTC: `mon-fri 09:00-17:00`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// Deployed as Docker containers, by RUNIX itself, instead of a deploy command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<Docker>,
    /// The commands that deploy, check and stop run on servers, through ssh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<Ssh>,
    /// A Deployment of Kubernetes takes the image at the version, instead of a deploy
    /// command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubernetes: Option<Kubernetes>,
    /// A service of systemd, restarted once the deploy command put the version in
    /// place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<Service>,
    /// The secrets its deployments are given, by name, as environment variables (the
    /// secret of this environment, or else the one of the repository); never to a
    /// preview.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    /// The folder of the workspace the files of the release are brought into, each checked,
    /// before it is verified and before each instance is deployed: what was built and
    /// published is what is deployed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<String>,
}

/// How long what was just started has to pass its check when nothing says it, in seconds.
pub const CHECK_TIMEOUT: u64 = 60;

/// How long a container has to be healthy by its own `HEALTHCHECK` when nothing says it, in
/// seconds: Docker says it is not, long before.
const HEALTHY_WITHIN: u64 = 600;

/// `check`, tried again until it passes, for `seconds`: what it says the last time is
/// printed, then `told`, why it may be. In a shell of its own that stops at the first
/// command that fails, as a step does. One line: a step is.
fn patient(check: &str, seconds: u64, told: &str) -> String {
    let check = shell(check);
    format!(
        "runix_end=$(($(date +%s) + {seconds})); while :; do runix_code=0; runix_said=$(sh -ec {check} 2>&1) || runix_code=$?; if [ $runix_code -eq 0 ] || [ $(date +%s) -ge $runix_end ]; then break; fi; sleep 2; done; [ -z \"$runix_said\" ] || printf '%s\\n' \"$runix_said\"; if [ $runix_code -ne 0 ]; then echo \"the check still fails after {seconds} s\" >&2; {told}exit $runix_code; fi"
    )
}

/// What is wrong in an image named without its tag, if anything.
fn image_problems(image: &str) -> Vec<String> {
    if image.is_empty()
        || !image
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "./-_:".contains(c))
        || image.starts_with(['-', '.', '/'])
    {
        vec![format!("`{image}` is not an image")]
    } else if image
        .rsplit('/')
        .next()
        .is_some_and(|last| last.contains(':'))
    {
        vec![format!(
            "`{image}` has a tag, and the version of the release is its tag"
        )]
    } else {
        Vec::new()
    }
}

/// The Docker method: each instance is a container of the image at the version of the
/// release (its tag), `runix-ENV-INSTANCE` (`runix-ENV-SLOT-INSTANCE` in blue/green),
/// labelled with its environment and version, run on the machine of the deployment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Docker {
    /// The image, without its tag: `ghcr.io/acme/app`.
    pub image: String,
    /// Its ports, `HOST:CONTAINER`: the first instance on HOST, the next on HOST + 1…
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub publish: Vec<String>,
}

impl Docker {
    /// The name of a container, in the shell, from the values of its step.
    const NAME: &'static str =
        "runix-$RUNIX_WITH_ENVIRONMENT${RUNIX_WITH_SLOT:+-$RUNIX_WITH_SLOT}-$RUNIX_WITH_INSTANCE";

    /// What is wrong in it, if anything.
    fn problems(&self, instances: u32) -> Vec<String> {
        let mut out: Vec<String> = image_problems(&self.image)
            .into_iter()
            .map(|p| format!("docker: {p}"))
            .collect();
        for p in &self.publish {
            let ports = p
                .split_once(':')
                .and_then(|(h, c)| Some((h.parse::<u32>().ok()?, c.parse::<u32>().ok()?)));
            match ports {
                Some((host, container))
                    if host >= 1
                        && (1..=65_535).contains(&container)
                        && host + instances.max(1) - 1 <= 65_535 => {}
                _ => out.push(format!(
                    "docker: publish `{p}` is HOST:CONTAINER, ports from 1 to 65535 (one host port each instance from HOST)"
                )),
            }
        }
        out
    }

    /// Has the image of the version on this machine, before what runs is touched: a version
    /// that has none, or a registry that does not answer, stops nothing.
    fn image(&self) -> String {
        let image = format!("\"{}:$RUNIX_WITH_VERSION\"", self.image);
        format!(
            "docker image inspect {image} >/dev/null 2>&1 || docker pull -q {image} || {{ echo {image} \"cannot be had: what runs is left as it is\" >&2; exit 1; }}; "
        )
    }

    /// The command that deploys an instance: its container, replaced.
    pub fn deploy(&self, environment: &str, instances: u32) -> String {
        let name = Self::NAME;
        let mut run = self.image();
        run += &format!(
            "docker rm -f \"{name}\" >/dev/null 2>&1 || true; docker run -d --name \"{name}\" --label runix.environment={environment} --label \"runix.version=$RUNIX_WITH_VERSION\" --restart unless-stopped"
        );
        // In blue/green both colours run at once: blue is after green.
        let after =
            format!("${{RUNIX_WITH_SLOT:+$([ $RUNIX_WITH_SLOT = green ] || echo + {instances})}}");
        for p in &self.publish {
            if let Some((host, container)) = p.split_once(':') {
                run.push_str(&format!(
                    " -p \"$(({host} + RUNIX_WITH_INSTANCE - 1 {after})):{container}\""
                ));
            }
        }
        run.push_str(&format!(" \"{}:$RUNIX_WITH_VERSION\"", self.image));
        run
    }

    /// The health check of an instance when none is given: its container still runs a
    /// second after it started, and never restarted (`--restart` brings a container that
    /// stops back, so running alone could be its next try); healthy too when its image has
    /// a `HEALTHCHECK`, waited for within `timeout` seconds.
    pub fn check(&self, timeout: Option<u64>) -> String {
        let name = Self::NAME;
        format!(
            "sleep 1; runix_end=$(($(date +%s) + {})); while :; do runix_state=$(docker inspect -f '{{{{.State.Status}}}} {{{{.RestartCount}}}} {{{{if .State.Health}}}}{{{{.State.Health.Status}}}}{{{{end}}}}' \"{name}\" 2>/dev/null) || true; case \"$runix_state\" in 'running 0 '|'running 0 healthy') exit 0 ;; 'running 0 starting') if [ $(date +%s) -ge $runix_end ]; then break; fi; sleep 1 ;; *) break ;; esac; done; {}exit 1",
            timeout.unwrap_or(HEALTHY_WITHIN),
            self.told()
        )
    }

    /// Says what became of the container of an instance: its state, the exit code it last
    /// stopped with (one that Docker has just started again has none), and the end of its log.
    fn told(&self) -> String {
        let name = Self::NAME;
        format!(
            "docker inspect -f 'the container {{{{.Name}}}}: {{{{.State.Status}}}}{{{{if not .State.Running}}}}, exit code {{{{.State.ExitCode}}}}{{{{end}}}}, restarted {{{{.RestartCount}}}} times{{{{if .State.Health}}}}, health: {{{{.State.Health.Status}}}}{{{{range .State.Health.Log}}}}{{{{\"\\n\"}}}}{{{{.Output}}}}{{{{end}}}}{{{{end}}}}' \"{name}\" >&2 || true; runix_end=$(($(date +%s) + 1)); runix_id=$(docker inspect -f '{{{{.Id}}}}' \"{name}\" 2>/dev/null) || true; runix_code=$(docker events --since $((runix_end - 900)) --until $runix_end --filter \"container=${{runix_id:-{name}}}\" --filter event=die --format '{{{{.Actor.Attributes.exitCode}}}}' 2>/dev/null | tail -n 1) || true; [ -z \"$runix_code\" ] || echo \"it last stopped with exit code $runix_code\" >&2; echo \"the end of its log:\" >&2; docker logs --tail 50 \"{name}\" >&2 || true; "
        )
    }

    /// The command that stops everything (`recreate`): every container of the
    /// environment, once the image of the version is there.
    pub fn stop(&self, environment: &str) -> String {
        format!(
            "{}docker ps -aq --filter label=runix.environment={environment} | xargs -r docker rm -f",
            self.image()
        )
    }

    /// Removes the instances beyond the last one: those of an environment that had more.
    fn beyond(&self, environment: &str, instances: u32) -> String {
        format!(
            "runix_of=\"runix-$RUNIX_WITH_ENVIRONMENT${{RUNIX_WITH_SLOT:+-$RUNIX_WITH_SLOT}}-\"; for runix_c in $(docker ps -a --filter label=runix.environment={environment} --format '{{{{.Names}}}}'); do runix_n=${{runix_c#\"$runix_of\"}}; case \"$runix_n\" in ''|*[!0-9]*) ;; *) if [ \"$runix_n\" -gt {instances} ]; then docker rm -f \"$runix_c\" >/dev/null; echo \"$runix_c removed: {environment} has {instances} instance(s)\"; fi ;; esac; done"
        )
    }
}

/// The Kubernetes method: a Deployment of a cluster takes the image at the version of the
/// release (its tag), and RUNIX waits for its rollout; Kubernetes replaces the pods,
/// rolling. Through `kubectl`, on the machine of the deployment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kubernetes {
    /// The name of the Deployment.
    pub deployment: String,
    /// Its namespace; `default` when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The container whose image changes; every container when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// The image, without its tag: `ghcr.io/acme/web`.
    pub image: String,
    /// How long the rollout may take, in seconds; [`Kubernetes::TIMEOUT`] when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// The secret that holds the kubeconfig; else the one of the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kubeconfig: Option<String>,
}

impl Kubernetes {
    /// How long a rollout may take when nothing says it: five minutes.
    pub const TIMEOUT: u64 = 300;

    fn namespace(&self) -> &str {
        self.namespace.as_deref().unwrap_or("default")
    }

    /// What is wrong in it, if anything.
    fn problems(&self) -> Vec<String> {
        // A name of Kubernetes (RFC 1123): lowercase letters, digits and `-`.
        let name = |text: &str, most: usize| {
            !text.is_empty()
                && text.len() <= most
                && !text.starts_with('-')
                && !text.ends_with('-')
                && text
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        let mut out = Vec::new();
        if !name(&self.deployment, 253) {
            out.push(format!(
                "kubernetes: `{}` is not the name of a Deployment (lowercase letters, digits and `-`)",
                self.deployment
            ));
        }
        if let Some(ns) = &self.namespace
            && !name(ns, 63)
        {
            out.push(format!("kubernetes: `{ns}` is not the name of a namespace"));
        }
        if let Some(c) = &self.container
            && !name(c, 63)
        {
            out.push(format!("kubernetes: `{c}` is not the name of a container"));
        }
        out.extend(
            image_problems(&self.image)
                .into_iter()
                .map(|p| format!("kubernetes: {p}")),
        );
        if self.timeout == Some(0) {
            out.push("kubernetes: a rollout takes at least a second".into());
        }
        if let Some(k) = &self.kubeconfig
            && !secret_name(k)
        {
            out.push(format!(
                "kubernetes: kubeconfig: {k} is not a secret name (capitals, digits and `_`)"
            ));
        }
        out
    }

    /// `command`, with the kubeconfig of the secret when one is named: written for the
    /// time of the command only, readable by its owner alone. One line: a step is.
    pub fn with_config(&self, command: &str) -> String {
        match &self.kubeconfig {
            Some(secret) => format!(
                "set -e; runix_dir=$(mktemp -d); trap 'rm -rf \"$runix_dir\"' EXIT; printf '%s\\n' \"${secret}\" > \"$runix_dir/kubeconfig\"; chmod 600 \"$runix_dir/kubeconfig\"; export KUBECONFIG=\"$runix_dir/kubeconfig\"; {command}"
            ),
            None => command.to_owned(),
        }
    }

    /// The command that deploys: the image at the version, noted on the Deployment,
    /// then its rollout waited for.
    pub fn deploy(&self) -> String {
        let ns = self.namespace();
        let d = &self.deployment;
        let container = self.container.as_deref().unwrap_or("*");
        let timeout = self.timeout.unwrap_or(Self::TIMEOUT);
        self.with_config(&format!(
            "set -e; kubectl --namespace {ns} set image deployment/{d} \"{container}={}:$RUNIX_WITH_VERSION\"; kubectl --namespace {ns} annotate deployment/{d} --overwrite \"runix/version=$RUNIX_WITH_VERSION\" \"kubernetes.io/change-cause=runix: $RUNIX_WITH_VERSION to $RUNIX_WITH_ENVIRONMENT\"; kubectl --namespace {ns} rollout status deployment/{d} --timeout={timeout}s || {{ runix_code=$?; {}exit $runix_code; }}",
            self.image,
            self.told()
        ))
    }
}

impl Kubernetes {
    /// Says why a rollout did not end: its pods, the state of the containers of the newest
    /// one (an image that cannot be pulled, a container that stops), and the end of its log.
    fn told(&self) -> String {
        let (ns, d) = (self.namespace(), &self.deployment);
        format!(
            "( runix_l=$(kubectl --namespace {ns} get deployment/{d} -o go-template='{{{{range $k, $v := .spec.selector.matchLabels}}}}{{{{$k}}}}={{{{$v}}}},{{{{end}}}}'); runix_l=${{runix_l%,}}; kubectl --namespace {ns} get pods -l \"$runix_l\"; runix_p=$(kubectl --namespace {ns} get pods -l \"$runix_l\" --sort-by=.metadata.creationTimestamp -o name | tail -n 1); echo \"the newest, $runix_p:\"; kubectl --namespace {ns} get \"$runix_p\" -o jsonpath='{{range .status.containerStatuses[*]}}{{.name}}: {{.state}}{{\"\\n\"}}{{end}}'; kubectl --namespace {ns} logs \"$runix_p\" --all-containers --tail=50 ) >&2 || true; "
        )
    }
}

/// The Linux service method: the deploy command puts the version in place, then RUNIX
/// restarts its unit of systemd; it is healthy while the unit is active. A template
/// (`web@.service`) is one unit per instance (`web@1.service`, `web@2.service`…).
/// With ssh, on the servers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    /// The unit: `web.service`, or a template `web@.service`.
    pub unit: String,
    /// A unit of the user (`systemctl --user`) instead of one of the system.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user: bool,
}

impl Service {
    fn systemctl(&self) -> &'static str {
        if self.user {
            "systemctl --user"
        } else {
            "systemctl"
        }
    }

    fn template(&self) -> Option<&str> {
        self.unit.strip_suffix("@.service")
    }

    /// The unit of an instance, in the shell.
    fn instance(&self) -> String {
        match self.template() {
            Some(name) => format!("{name}@$RUNIX_WITH_INSTANCE.service"),
            None => self.unit.clone(),
        }
    }

    /// What is wrong in it, if anything.
    fn problems(&self, instances: u32, servers: bool) -> Vec<String> {
        let mut out = Vec::new();
        let name = self.unit.strip_suffix(".service").unwrap_or_default();
        if name.is_empty()
            || name.starts_with(['-', '.', '@'])
            || name.matches('@').count() > 1
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ":_.@-".contains(c))
            || (name.contains('@') && !name.ends_with('@'))
        {
            out.push(format!(
                "service: `{}` is not a unit of a service (`web.service`, or a template `web@.service`)",
                self.unit
            ));
        } else if instances > 1 && !servers && self.template().is_none() {
            out.push(
                "service: several instances on one machine take a template, `web@.service`".into(),
            );
        }
        out
    }

    /// The command that deploys: `deploy`, then the unit reloaded and restarted.
    pub fn deploy(&self, deploy: &str) -> String {
        let systemctl = self.systemctl();
        // Restarted only when the deploy command succeeded.
        format!(
            "{{ {}; }} && {systemctl} daemon-reload && {systemctl} restart \"{}\"",
            deploy.trim().trim_end_matches(';'),
            self.instance()
        )
    }

    /// The health check when none is given: the unit still active a second after, and not
    /// since systemd started it again (`Restart=`).
    pub fn check(&self) -> String {
        let (systemctl, unit) = (self.systemctl(), self.instance());
        format!(
            "sleep 1; runix_code=0; {systemctl} is-active --quiet \"{unit}\" || runix_code=$?; if [ $runix_code -eq 0 ]; then case $({systemctl} show --property NRestarts --value \"{unit}\") in ''|0) exit 0 ;; esac; runix_code=1; fi; {}exit $runix_code",
            self.told()
        )
    }

    /// Says what became of the unit of an instance: its state, and the end of its log.
    fn told(&self) -> String {
        format!(
            "{} status --no-pager --lines 50 \"{}\" >&2 || true; ",
            self.systemctl(),
            self.instance()
        )
    }

    /// Stops the instances beyond the last one: those of an environment that had more.
    fn beyond(&self, instances: u32) -> Option<String> {
        let (systemctl, name) = (self.systemctl(), self.template()?);
        Some(format!(
            "for runix_u in $({systemctl} list-units --plain --no-legend '{name}@*.service' | cut -d ' ' -f 1); do runix_n=${{runix_u#'{name}@'}}; runix_n=${{runix_n%.service}}; case \"$runix_n\" in ''|*[!0-9]*) ;; *) if [ \"$runix_n\" -gt {instances} ]; then {systemctl} stop \"$runix_u\"; echo \"$runix_u stopped: there are {instances} instance(s)\"; fi ;; esac; done"
        ))
    }

    /// The command that stops everything (`recreate`): every unit of the service.
    pub fn stop(&self) -> String {
        let units = match self.template() {
            Some(name) => format!("{name}@*.service"),
            None => self.unit.clone(),
        };
        format!("{} stop '{units}'", self.systemctl())
    }
}

/// The SSH method: the commands that deploy, check and stop run on servers, through
/// `ssh` from the machine of the deployment; instance N on the Nth server. They are
/// given the values `RUNIX_WITH_*` there; the secrets stay on the machine of the
/// deployment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ssh {
    /// The servers, `user@host` or `user@host:port`: one per instance.
    pub hosts: Vec<String>,
    /// The secret that holds the private key; else the keys of the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The secret that holds the `known_hosts` lines of the servers: only those keys
    /// are trusted. Else a server is trusted the first time it is met, then held to
    /// its key (`StrictHostKeyChecking=accept-new`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_hosts: Option<String>,
}

impl Ssh {
    /// A server: where ssh goes, and its port when one is given.
    fn split(host: &str) -> Option<(&str, Option<u16>)> {
        let (dest, port) = match host.rsplit_once(':') {
            Some((dest, port)) => (dest, Some(port.parse::<u16>().ok().filter(|p| *p > 0)?)),
            None => (host, None),
        };
        let (user, name) = match dest.split_once('@') {
            Some((user, name)) => (Some(user), name),
            None => (None, dest),
        };
        let fine = |part: &str, extra: &str| {
            !part.is_empty()
                && !part.starts_with(['-', '.'])
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        };
        (user.is_none_or(|u| fine(u, "._-")) && fine(name, ".-")).then_some((dest, port))
    }

    /// What is wrong in it, if anything.
    fn problems(&self, instances: u32) -> Vec<String> {
        let mut out = Vec::new();
        if self.hosts.is_empty() {
            out.push("ssh: the servers are needed, `user@host` or `user@host:port`".into());
        }
        for host in &self.hosts {
            if Self::split(host).is_none() {
                out.push(format!(
                    "ssh: `{host}` is not a server, `user@host` or `user@host:port`"
                ));
            }
        }
        if !self.hosts.is_empty() && self.hosts.len() != instances as usize {
            out.push(format!(
                "ssh: one server per instance: {instances} instance{}, {} server{}",
                if instances == 1 { "" } else { "s" },
                self.hosts.len(),
                if self.hosts.len() == 1 { "" } else { "s" }
            ));
        }
        for (what, name) in [("key", &self.key), ("known-hosts", &self.known_hosts)] {
            if let Some(name) = name
                && !secret_name(name)
            {
                out.push(format!(
                    "ssh: {what}: {name} is not a secret name (capitals, digits and `_`)"
                ));
            }
        }
        out
    }

    /// Its secrets, given to the jobs.
    fn secrets(&self) -> impl Iterator<Item = &String> {
        self.key.iter().chain(&self.known_hosts)
    }

    /// The command that runs `command` on the server of instance `instance` (from 1):
    /// it gets the values `RUNIX_WITH_*` of its step there. With `files`, that folder is
    /// sent first, to a folder of its own that `RUNIX_WITH_FILES` names there, removed once
    /// the command ended. One line: a step is.
    pub fn remote(&self, instance: u32, command: &str, files: Option<&str>) -> String {
        let host = self
            .hosts
            .get(instance.saturating_sub(1) as usize)
            .map(String::as_str)
            .unwrap_or_default();
        let (dest, port) = Self::split(host).unwrap_or((host, None));
        let shell = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
        let mut lines = vec![
            "set -e".to_owned(),
            r#"runix_q() { printf "'%s'" "$(printf '%s' "$1" | sed "s/'/'\\\\''/g")"; }"#
                .to_owned(),
            "runix_dir=$(mktemp -d)".to_owned(),
            r#"trap 'rm -rf "$runix_dir"' EXIT"#.to_owned(),
            "set -- -o BatchMode=yes -o ConnectTimeout=30".to_owned(),
        ];
        if let Some(port) = port {
            lines.push(format!("set -- \"$@\" -p {port}"));
        }
        if let Some(key) = &self.key {
            lines.push(format!("printf '%s\\n' \"${key}\" > \"$runix_dir/key\""));
            lines.push("chmod 600 \"$runix_dir/key\"".to_owned());
            lines.push("set -- \"$@\" -i \"$runix_dir/key\" -o IdentitiesOnly=yes".to_owned());
        }
        match &self.known_hosts {
            Some(known) => {
                lines.push(format!(
                    "printf '%s\\n' \"${known}\" > \"$runix_dir/known_hosts\""
                ));
                lines.push(
                    "set -- \"$@\" -o UserKnownHostsFile=\"$runix_dir/known_hosts\" -o StrictHostKeyChecking=yes"
                        .to_owned(),
                );
            }
            None => lines.push("set -- \"$@\" -o StrictHostKeyChecking=accept-new".to_owned()),
        }
        if let Some(files) = files {
            lines.push(format!(
                r#"runix_at=$(COPYFILE_DISABLE=1 tar -C {} -cf - . | ssh "$@" {dest} 'at=$(mktemp -d) && mkdir "$at/files" && tar -C "$at/files" -xf - && printf %s "$at"')"#,
                shell(files)
            ));
            lines.push(
                r#"case "$runix_at" in /*) ;; *) echo "the files of the release were not sent" >&2; exit 1 ;; esac"#
                    .to_owned(),
            );
            lines.push(format!(
                r#"trap 'runix_code=$?; ssh "$@" {dest} "rm -rf $(runix_q "$runix_at")" || true; rm -rf "$runix_dir"; exit $runix_code' EXIT"#
            ));
            lines.push("RUNIX_WITH_FILES=$runix_at/files".to_owned());
        }
        lines.push("runix_env=".to_owned());
        lines.push(format!(
            r#"for runix_v in VERSION ENVIRONMENT INSTANCE SLOT{}; do eval "runix_x=\${{RUNIX_WITH_$runix_v-}}"; [ -z "$runix_x" ] || runix_env="$runix_env RUNIX_WITH_$runix_v=$(runix_q "$runix_x")"; done"#,
            if files.is_some() { " FILES" } else { "" }
        ));
        lines.push(format!("runix_script={}", shell(command)));
        lines.push(format!("echo \"on {dest}\""));
        lines.push(format!(
            r#"ssh "$@" {dest} "${{runix_env:+env$runix_env }}sh -c $(runix_q "$runix_script")""#
        ));
        lines.join("; ")
    }
}

/// How the preview environment of a pull request is made and destroyed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    /// Its address: `{number}` is replaced by the number of the pull request.
    pub url: String,
    /// Destroys it (a shell command, run at the commit it was deployed from); empty
    /// when a plugin destroys.
    #[serde(default)]
    pub destroy: String,
    /// It is destroyed by itself this many seconds after it was deployed.
    #[serde(default)]
    pub expires: Option<u64>,
    /// The services of each preview: containers of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<PreviewService>,
    /// Its end-to-end tests: a shell command run against it once it is deployed and
    /// checked, with its address (`RUNIX_WITH_URL`) and its services.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<String>,
    /// The JUnit XML report (or folder of them) its tests write, read even when they
    /// fail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
}

/// What the end-to-end tests of a preview said.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct E2e {
    pub passed: bool,
    /// The exit code of their command, when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i32>,
    /// The tests of their report: how many, and those that failed (`suite::name`).
    #[serde(default)]
    pub tests: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<String>,
}

/// The `with:` value that marks the step of the end-to-end tests of a preview.
pub const E2E_PHASE: &str = "e2e";

impl Preview {
    /// The address of the preview of a pull request.
    pub fn url_for(&self, number: u64) -> String {
        self.url.replace("{number}", &number.to_string())
    }
}

/// A service of each preview (a database, a cache…): a container of its own, of an
/// image, started before the preview is deployed, kept from one deployment to the next
/// with its data, removed when the preview is destroyed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewService {
    /// `RUNIX_PREVIEW_{NAME}_HOST` and `_PORT` say where it is.
    pub name: String,
    pub image: String,
    /// The port it listens on in its container: published on 127.0.0.1, at a port of
    /// the machine chosen by Docker.
    #[serde(default)]
    pub port: Option<u16>,
    /// Its variables (`POSTGRES_PASSWORD=…`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// A command run in it until it succeeds (`pg_isready`), for two minutes at most,
    /// before the preview is deployed.
    #[serde(default)]
    pub ready: Option<String>,
}

/// Quoted for the shell.
fn shell(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

impl PreviewService {
    /// `NAME=IMAGE[,port=N][,env=KEY=VALUE]…[,ready=COMMAND]`, as `--preview-service`
    /// takes it.
    pub fn parse(text: &str) -> Result<PreviewService, String> {
        let mut parts = text.split(',');
        let (name, image) = parts
            .next()
            .and_then(|p| p.split_once('='))
            .ok_or("NAME=IMAGE[,port=N][,env=KEY=VALUE][,ready=COMMAND]")?;
        let mut service = PreviewService {
            name: name.trim().to_owned(),
            image: image.trim().to_owned(),
            port: None,
            env: BTreeMap::new(),
            ready: None,
        };
        for part in parts {
            match part.split_once('=') {
                Some(("port", port)) => {
                    service.port = Some(
                        port.trim()
                            .parse()
                            .map_err(|_| format!("port `{port}` is not a port"))?,
                    );
                }
                Some(("env", pair)) => {
                    let (key, value) = pair
                        .split_once('=')
                        .ok_or_else(|| format!("env `{pair}`: KEY=VALUE"))?;
                    service.env.insert(key.to_owned(), value.to_owned());
                }
                Some(("ready", command)) => service.ready = Some(command.to_owned()),
                _ => {
                    return Err(format!("`{part}`: port=N, env=KEY=VALUE or ready=COMMAND"));
                }
            }
        }
        Ok(service)
    }

    /// The name of its variables: `RUNIX_PREVIEW_{NAME}_…`.
    fn variable(&self) -> String {
        self.name.to_ascii_uppercase().replace('-', "_")
    }

    /// Its container, for the preview a step deploys.
    fn container(&self) -> String {
        format!("\"runix-$RUNIX_WITH_ENVIRONMENT-{}\"", self.name)
    }

    /// What is wrong in it, if anything.
    fn problems(&self) -> Vec<String> {
        let at = format!("preview service `{}`", self.name);
        let mut out = Vec::new();
        // An image with its tag or its digest (`postgres:16`, `redis@sha256:…`).
        if self.image.is_empty()
            || !self
                .image
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "./-_:@".contains(c))
            || self.image.starts_with(['-', '.', '/', ':', '@'])
        {
            out.push(format!("{at}: `{}` is not an image", self.image));
        }
        if self.name.is_empty()
            || self.name.len() > 32
            || !self
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            || self.name.starts_with('-')
        {
            out.push(format!(
                "{at}: a name of lowercase letters, digits and `-`, 32 at most"
            ));
        }
        if self.port == Some(0) {
            out.push(format!("{at}: a port from 1 to 65535"));
        }
        for key in self.env.keys() {
            if key.is_empty()
                || key.starts_with(|c: char| c.is_ascii_digit())
                || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                out.push(format!("{at}: `{key}` is not the name of a variable"));
            }
        }
        if self.ready.as_deref().is_some_and(|r| r.trim().is_empty()) {
            out.push(format!("{at}: `ready` is a command"));
        }
        out
    }

    /// Its container, started unless it already runs (a preview deployed again keeps
    /// its data), then waited for until it is ready.
    fn up(&self) -> String {
        let c = self.container();
        let mut run =
            format!("docker run -d --name {c} --label \"runix.preview=$RUNIX_WITH_ENVIRONMENT\"");
        for (key, value) in &self.env {
            run.push_str(&format!(" -e {}", shell(&format!("{key}={value}"))));
        }
        if let Some(port) = self.port {
            run.push_str(&format!(" -p 127.0.0.1::{port}"));
        }
        run.push_str(&format!(" {}", shell(&self.image)));
        let mut out = format!(
            "echo \"service {name}: {image}\"; docker inspect {c} >/dev/null 2>&1 || {run} >/dev/null || exit 1; docker start {c} >/dev/null || exit 1; ",
            name = self.name,
            image = self.image.replace('"', "")
        );
        if let Some(ready) = &self.ready {
            out.push_str(&format!(
                "runix_t=0; until docker exec {c} sh -c {} >/dev/null 2>&1; do runix_t=$((runix_t + 1)); if [ \"$runix_t\" -ge 120 ]; then echo \"service {name} is not ready after 120s\" >&2; docker logs --tail 20 {c} >&2; exit 1; fi; sleep 1; done; ",
                shell(ready),
                name = self.name
            ));
        }
        out
    }

    /// Where it is, in the variables of the commands after.
    fn lookup(&self) -> String {
        let v = self.variable();
        let mut out = format!("export RUNIX_PREVIEW_{v}_HOST=127.0.0.1; ");
        if let Some(port) = self.port {
            out.push_str(&format!(
                "RUNIX_PREVIEW_{v}_PORT=\"$(docker port {} {port}/tcp | head -n 1 | sed 's/.*://')\"; export RUNIX_PREVIEW_{v}_PORT; ",
                self.container()
            ));
        }
        out
    }
}

/// When deployments may start: days of the week and hours, in UTC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// Monday first.
    pub days: [bool; 7],
    /// Minutes since midnight: from, included, to, excluded (`24:00` is the end of the
    /// day).
    pub from: u32,
    pub to: u32,
}

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

impl Window {
    /// Reads `mon-fri 09:00-17:00`, `sat,sun 10:00-12:00`, `daily 08:00-20:00`.
    pub fn parse(text: &str) -> Result<Window, String> {
        let usage = || format!("{text:?}: days and hours, as `mon-fri 09:00-17:00` (UTC)");
        let (days_text, hours) = text.trim().split_once(' ').ok_or_else(usage)?;
        let day = |d: &str| DAYS.iter().position(|x| *x == d.trim().to_lowercase());
        let mut days = [false; 7];
        if days_text == "daily" || days_text == "*" {
            days = [true; 7];
        } else {
            for part in days_text.split(',') {
                match part.split_once('-') {
                    Some((a, b)) => {
                        let (a, b) = (day(a).ok_or_else(usage)?, day(b).ok_or_else(usage)?);
                        let mut d = a;
                        loop {
                            days[d] = true;
                            if d == b {
                                break;
                            }
                            d = (d + 1) % 7;
                        }
                    }
                    None => days[day(part).ok_or_else(usage)?] = true,
                }
            }
        }
        let minutes = |t: &str| -> Option<u32> {
            let (h, m) = t.trim().split_once(':')?;
            let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
            (m < 60 && (h < 24 || (h == 24 && m == 0))).then_some(h * 60 + m)
        };
        let (from, to) = hours.trim().split_once('-').ok_or_else(usage)?;
        let (from, to) = (
            minutes(from).ok_or_else(usage)?,
            minutes(to).ok_or_else(usage)?,
        );
        if from >= to {
            return Err(format!("{text:?}: the hours end after they start"));
        }
        Ok(Window { days, from, to })
    }

    /// Whether `at` (seconds since the epoch, UTC) falls in it.
    pub fn contains(&self, at: u64) -> bool {
        let days = at / 86_400;
        // 1970-01-01 was a Thursday.
        let weekday = ((days + 3) % 7) as usize;
        let minute = ((at % 86_400) / 60) as u32;
        self.days[weekday] && (self.from..self.to).contains(&minute)
    }
}

/// A name a secret can have, as an environment variable (checked again when the job
/// asks for it).
fn secret_name(name: &str) -> bool {
    name.bytes().next().is_some_and(|b| !b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// A name an environment can have.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The waves of a progressive deployment that gives none: a quarter, half, then all.
pub const DEFAULT_WAVES: [u8; 3] = [25, 50, 100];

/// Reads waves written `10,50,100` or `10%, 50%, 100%`.
pub fn parse_waves(text: &str) -> Result<Vec<u8>, String> {
    text.split(',')
        .map(|w| {
            let w = w.trim().trim_end_matches('%').trim();
            w.parse::<u8>()
                .ok()
                .filter(|w| (1..=100).contains(w))
                .ok_or_else(|| format!("{w:?} is not a share from 1 to 100"))
        })
        .collect()
}

impl Environment {
    /// The instances (numbered from 1) of each wave of a progressive deployment, in
    /// order: up to the share of the instances each wave says (rounded up); a wave
    /// that would add none is left out.
    pub fn waves(&self) -> Vec<Vec<u32>> {
        let n = self.instances.max(1);
        let shares: &[u8] = if self.waves.is_empty() {
            &DEFAULT_WAVES
        } else {
            &self.waves
        };
        let mut out: Vec<Vec<u32>> = Vec::new();
        let mut done = 0;
        for share in shares {
            let upto = (n * u32::from(*share)).div_ceil(100).min(n);
            if upto > done {
                out.push((done + 1..=upto).collect());
                done = upto;
            }
        }
        if done < n {
            out.push((done + 1..=n).collect());
        }
        out
    }

    /// What is wrong in it, if anything.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for other in &self.after {
            if !valid_name(other) || *other == self.name {
                out.push(format!("after: {other} is not another environment"));
            }
        }
        if let Some(window) = &self.window
            && let Err(e) = Window::parse(window)
        {
            out.push(format!("window: {e}"));
        }
        if !self.waves.is_empty() {
            if self.strategy != Strategy::Progressive {
                out.push("waves: only a progressive deployment has waves".into());
            } else if self.waves.iter().any(|w| *w == 0 || *w > 100)
                || self.waves.windows(2).any(|p| p[0] >= p[1])
                || self.waves.last() != Some(&100)
            {
                out.push(
                    "waves: shares from 1 to 100 that grow, the last 100 (`10,50,100`)".into(),
                );
            }
        }
        if let Some(seconds) = self.check_timeout {
            let checked = self.check.is_some() || self.docker.is_some();
            if self.plugin.is_some() || !checked {
                out.push("check-timeout: there is no check of a container or a command".into());
            } else if self.runner == "windows" {
                out.push("check-timeout: from a linux or macos runner".into());
            } else if seconds > 3600 {
                out.push("check-timeout: an hour at most".into());
            }
        }
        if !valid_name(&self.name) {
            out.push("the name is in lowercase letters, digits and `-`".into());
        }
        if self.instances == 0 || self.instances > 100 {
            out.push("instances: from 1 to 100".into());
        }
        for name in &self.secrets {
            if !secret_name(name) {
                out.push(format!(
                    "secrets: {name} is not a secret name (capitals, digits and `_`)"
                ));
            }
        }
        if let Some(files) = &self.files {
            let inside = !files.is_empty()
                && files.split('/').all(|part| {
                    !part.is_empty()
                        && !part.starts_with(['.', '-'])
                        && part
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                });
            if !inside {
                out.push(format!(
                    "files: `{files}` is not a folder of the workspace (`dist`, `out/release`)"
                ));
            }
            if self.docker.is_some() || self.kubernetes.is_some() {
                out.push(
                    "files: with docker or kubernetes, what is deployed is the image at the version, not the files of the release"
                        .into(),
                );
            }
            if self.preview.is_some() {
                out.push("files: a preview is of a commit, not of a release: it has none".into());
            }
        }
        if let Some(ssh) = &self.ssh {
            out.extend(ssh.problems(self.instances));
            if self.plugin.is_some() {
                out.push("ssh: a plugin deploys by itself: not with ssh beside it".into());
            }
            if self.preview.is_some() {
                out.push("ssh: not for previews".into());
            }
            if self.runner == "windows" {
                out.push("ssh: from a linux or macos runner".into());
            }
        }
        if let Some(service) = &self.service {
            out.extend(service.problems(self.instances, self.ssh.is_some()));
            if self.docker.is_some() || self.kubernetes.is_some() || self.plugin.is_some() {
                out.push(
                    "service: docker, kubernetes and plugins deploy by themselves: not with a service beside them"
                        .into(),
                );
            }
            if self.preview.is_some() {
                out.push("service: not for previews".into());
            }
            if self.runner == "windows" {
                out.push("service: systemd, from a linux runner or through ssh".into());
            }
        }
        if let Some(k) = &self.kubernetes {
            out.extend(k.problems());
            let mut beside = Vec::new();
            if !self.deploy.trim().is_empty() {
                beside.push("a deploy command");
            }
            if self.docker.is_some() {
                beside.push("docker");
            }
            if self.ssh.is_some() {
                beside.push("ssh");
            }
            if self.plugin.is_some() {
                beside.push("a plugin");
            }
            if !beside.is_empty() {
                out.push(format!(
                    "kubernetes: it deploys: not with {} beside it",
                    beside.join(", ")
                ));
            }
            if self.strategy != Strategy::Rolling || self.instances != 1 {
                out.push(
                    "kubernetes: rolling, one instance: Kubernetes rolls the pods of the Deployment itself"
                        .into(),
                );
            }
            if self.preview.is_some() {
                out.push("kubernetes: not for previews".into());
            }
            if self.runner == "windows" {
                out.push("kubernetes: from a linux or macos runner".into());
            }
        }
        match &self.plugin {
            None => {
                match &self.docker {
                    Some(docker) => {
                        // In blue/green, those of both colours.
                        let colours = 1 + u32::from(self.strategy == Strategy::BlueGreen);
                        out.extend(docker.problems(self.instances.saturating_mul(colours)));
                        if !self.deploy.trim().is_empty() {
                            out.push(
                                "docker: RUNIX deploys the containers: no deploy command beside it"
                                    .into(),
                            );
                        }
                    }
                    None if self.deploy.trim().is_empty() && self.kubernetes.is_none() => {
                        out.push("deploy: the command that deploys an instance is needed".into());
                    }
                    None => {}
                }
                if self.strategy == Strategy::BlueGreen && self.switch.is_none() {
                    out.push("blue-green: the command that switches the traffic is needed".into());
                }
                if self.strategy == Strategy::Recreate
                    && self.stop.is_none()
                    && self.docker.is_none()
                    && self.service.is_none()
                {
                    out.push("recreate: the command that stops everything is needed".into());
                }
                if !self.inputs.is_empty() {
                    out.push("inputs: they are given to a plugin, and there is none".into());
                }
            }
            Some(plugin) => {
                if let Err(e) = runix_plugin::Reference::parse(plugin) {
                    out.push(format!("plugin: {e}"));
                }
                if self.docker.is_some() {
                    out.push("plugin: it deploys: not with docker beside it".into());
                }
                let destroy = self
                    .preview
                    .as_ref()
                    .is_some_and(|p| !p.destroy.trim().is_empty());
                if !self.deploy.trim().is_empty()
                    || self.check.is_some()
                    || self.stop.is_some()
                    || self.switch.is_some()
                    || destroy
                {
                    out.push(
                        "plugin: it deploys, checks, stops, switches and destroys: no command for them"
                            .into(),
                    );
                }
                for name in self.inputs.keys() {
                    if PLUGIN_INPUTS.contains(&name.as_str()) {
                        out.push(format!(
                            "inputs: `{name}` is given by the deployment itself"
                        ));
                    } else if name.is_empty()
                        || !name
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    {
                        out.push(format!(
                            "inputs: `{name}` is not a name of an input (letters, digits, `-` and `_`)"
                        ));
                    }
                }
            }
        }
        if !matches!(self.runner.as_str(), "linux" | "macos" | "windows") {
            out.push("runner: linux, macos or windows".into());
        }
        if let Some(p) = &self.preview {
            if !(p.url.starts_with("http://") || p.url.starts_with("https://")) {
                out.push("preview: the URL starts with http:// or https://".into());
            }
            if p.destroy.trim().is_empty() && self.plugin.is_none() {
                out.push("preview: the command that destroys a preview is needed".into());
            }
            if p.expires == Some(0) {
                out.push("preview: it expires after at least one second".into());
            }
            if self.instances != 1 {
                out.push("preview: one instance per pull request".into());
            }
            if !p.services.is_empty() {
                if self.plugin.is_some() {
                    out.push("preview services: not with a plugin".into());
                }
                if self.runner == "windows" {
                    out.push("preview services: not on a windows runner".into());
                }
            }
            match &p.tests {
                Some(t) if t.trim().is_empty() || t.contains(['\n', '\r']) => {
                    out.push("preview tests: one command, on one line".into());
                }
                Some(_) if self.plugin.is_some() => {
                    out.push("preview tests: not with a plugin".into());
                }
                None if p.report.is_some() => {
                    out.push("preview report: written by its tests, which are needed".into());
                }
                _ => {}
            }
            if let Some(r) = &p.report
                && (r.trim().is_empty() || r.contains(['\n', '\r']))
            {
                out.push("preview report: a path, on one line".into());
            }
            for (i, s) in p.services.iter().enumerate() {
                out.extend(s.problems());
                if p.services[..i].iter().any(|o| o.variable() == s.variable()) {
                    out.push(format!("preview service `{}`: named twice", s.name));
                }
            }
        }
        out
    }

    /// The check `command` of an instance, given the time it has to pass; as it is when it
    /// is made once.
    fn patiently(&self, command: &str) -> String {
        let told = match (&self.docker, &self.service) {
            (Some(docker), _) => docker.told(),
            (None, Some(service)) => service.told(),
            (None, None) => String::new(),
        };
        match self.check_timeout {
            Some(seconds) => patient(command, seconds, &told),
            None if !told.is_empty() => patient(command, CHECK_TIMEOUT, &told),
            None => command.to_owned(),
        }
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
    /// The preview environment of a pull request, deployed at its head commit.
    Preview,
    /// The preview environment of a pull request, destroyed.
    Teardown,
}

/// Where an incident is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IncidentState {
    Open,
    Acknowledged,
    Resolved,
}

impl IncidentState {
    pub fn name(self) -> &'static str {
        match self {
            IncidentState::Open => "open",
            IncidentState::Acknowledged => "acknowledged",
            IncidentState::Resolved => "resolved",
        }
    }
}

/// A moment of an incident.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentEvent {
    /// Seconds since the epoch.
    pub at: u64,
    pub what: String,
    /// The token that did it, when someone did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// A deployment that failed, and what followed, until someone resolves it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Incident {
    pub id: u64,
    pub environment: String,
    /// The deployment that opened it, its version, and the version that ran before.
    pub deployment: u64,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub state: IncidentState,
    pub opened_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<u64>,
    /// The oldest first.
    pub timeline: Vec<IncidentEvent>,
}

impl Incident {
    /// Not resolved yet.
    pub fn is_open(&self) -> bool {
        self.state != IncidentState::Resolved
    }
}

/// What resolves an incident: a note on what happened, or none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentNote {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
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
    /// Why it failed or was cancelled; for a teardown, why it was asked.
    #[serde(default)]
    pub reason: Option<String>,
    /// A preview: the pull request it is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<u64>,
    /// A preview: its address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// A preview: the repository its commit (the version) is fetched from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// A preview: where the comment of its pull request goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments_url: Option<String>,
    /// A preview: what its end-to-end tests said, once they ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2e: Option<E2e>,
}

/// The preview environment of a pull request, as it is now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewView {
    /// The environment it is made from.
    pub environment: String,
    pub pull_request: u64,
    pub url: String,
    /// The commit deployed, or being deployed.
    pub commit: String,
    /// Its latest deployment, or its teardown.
    pub deployment: u64,
    pub kind: Kind,
    pub state: DeploymentState,
    /// When it is destroyed by itself (seconds since 1970), once deployed.
    #[serde(default)]
    pub expires_at: Option<u64>,
    /// What its end-to-end tests said, once they ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2e: Option<E2e>,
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

/// The values of a step: version, environment, and the instance and the slot.
fn values(
    version: &str,
    environment: &str,
    instance: Option<u32>,
    slot: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut values = vec![
        ("version", version.to_owned()),
        ("environment", environment.to_owned()),
    ];
    if let Some(i) = instance {
        values.push(("instance", i.to_string()));
    }
    if let Some(s) = slot {
        values.push(("slot", s.to_owned()));
    }
    values
}

/// A step of a deployment: its command, given the values as `RUNIX_WITH_*`; or, when
/// the environment names a plugin, the plugin, given `action` and the values as inputs.
fn step(env: &Environment, action: &str, command: &str, values: &[(&str, String)]) -> String {
    let mut with: Vec<String> = values
        .iter()
        .map(|(k, v)| format!("{k}: {}", quote(v)))
        .collect();
    match &env.plugin {
        Some(plugin) => {
            with.insert(0, format!("action: {action}"));
            with.extend(env.inputs.iter().map(|(k, v)| format!("{k}: {}", quote(v))));
            format!(
                "        - plugin: {}\n          with: {{ {} }}\n",
                quote(plugin),
                with.join(", ")
            )
        }
        None => format!(
            "        - run: {}\n          with: {{ {} }}\n",
            quote(command),
            with.join(", ")
        ),
    }
}

/// Whether a job of the workflow of a deployment takes the files of the release: the one
/// that verifies, and those that deploy an instance.
pub fn takes_files(job: &str) -> bool {
    !matches!(job, "stop" | "switch")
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
    // One cancelled is over once its jobs have stopped: the next one does not cross it.
    let mut out = format!(
        "pipeline:\n  name: {}\n  concurrency: {{ group: {}, limit: 1 }}\n  jobs:\n",
        quote(&name),
        quote(&format!("deployments to {}", env.name))
    );
    // Verified first, when it says how: every job that would start first waits for it.
    let verify = env
        .verify
        .as_deref()
        .filter(|v| kind == Kind::Deploy && !v.trim().is_empty());
    let job = |out: &mut String, id: &str, needs: &[String], steps: &[String]| {
        let gate = ["verify".to_owned()];
        let needs = if needs.is_empty() && id != "verify" && verify.is_some() {
            &gate[..]
        } else {
            needs
        };
        out.push_str(&format!("    {id}:\n      runner: {}\n", env.runner));
        let mut secrets: Vec<&String> = env.secrets.iter().collect();
        for name in env
            .ssh
            .iter()
            .flat_map(Ssh::secrets)
            .chain(env.kubernetes.iter().flat_map(|k| &k.kubeconfig))
        {
            if !secrets.contains(&name) {
                secrets.push(name);
            }
        }
        if !secrets.is_empty() {
            let names: Vec<&str> = secrets.iter().map(|s| s.as_str()).collect();
            out.push_str(&format!("      secrets: [{}]\n", names.join(", ")));
        }
        if !needs.is_empty() {
            out.push_str(&format!("      needs: [{}]\n", needs.join(", ")));
        }
        out.push_str("      steps:\n        - checkout\n");
        for s in steps {
            out.push_str(s);
        }
    };
    let with_files = |mut values: Vec<(&'static str, String)>| {
        values.extend(env.files.iter().map(|files| ("files", files.clone())));
        values
    };
    let deploy_and_check = |i: u32, slot: Option<&str>| {
        let values = with_files(values(version, &env.name, Some(i), slot));
        let deploy = match (&env.docker, &env.kubernetes, &env.service) {
            (Some(docker), _, _) => docker.deploy(&env.name, env.instances.max(1)),
            (None, Some(k), _) => k.deploy(),
            (None, None, Some(service)) => service.deploy(&env.deploy),
            (None, None, None) => env.deploy.clone(),
        };
        // On the server of the instance, with ssh; with the kubeconfig of the cluster.
        let there = |command: &str, files: Option<&str>| match (&env.ssh, &env.kubernetes) {
            (Some(ssh), _) => ssh.remote(i, command, files),
            (None, Some(k)) => k.with_config(command),
            (None, None) => command.to_owned(),
        };
        // The command of Kubernetes has its kubeconfig already.
        let deploy = match (&env.ssh, &env.kubernetes) {
            (None, Some(_)) => deploy,
            _ => there(&deploy, env.files.as_deref()),
        };
        let mut steps = vec![step(env, "deploy", &deploy, &values)];
        // A plugin is always asked to check what it deployed; a container, unless told
        // how, that it still runs.
        if env.plugin.is_some() {
            steps.push(step(env, "check", "", &values));
        } else if let Some(check) = &env.check {
            let check = env.patiently(check);
            steps.push(step(env, "check", &there(&check, None), &values));
        } else if let Some(docker) = &env.docker {
            let check = docker.check(env.check_timeout);
            steps.push(step(env, "check", &there(&check, None), &values));
        } else if let Some(service) = &env.service {
            steps.push(step(env, "check", &there(&service.check(), None), &values));
        }
        // Once the last one is deployed, those the environment had beyond it go: they
        // would serve the version before for ever. A server has the one of its own.
        if i == env.instances.max(1) && env.ssh.is_none() {
            let beyond = match (&env.docker, &env.service) {
                (Some(docker), _) => Some(docker.beyond(&env.name, i)),
                (None, Some(service)) => service.beyond(i),
                (None, None) => None,
            };
            steps.extend(beyond.map(|command| step(env, "tidy", &command, &values)));
        }
        steps
    };
    if let Some(command) = verify {
        let values = with_files(values(version, &env.name, None, None));
        let with: Vec<String> = values
            .iter()
            .map(|(k, v)| format!("{k}: {}", quote(v)))
            .collect();
        job(
            &mut out,
            "verify",
            &[],
            &[format!(
                "        - run: {}\n          with: {{ {} }}\n",
                quote(command),
                with.join(", ")
            )],
        );
    }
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
            let stop = match (&env.stop, &env.docker, &env.service) {
                (Some(stop), _, _) => stop.clone(),
                (None, Some(docker), _) => docker.stop(&env.name),
                (None, None, Some(service)) => service.stop(),
                (None, None, None) => "true".to_owned(),
            };
            let values = values(version, &env.name, None, None);
            // With ssh, on every server.
            let stops: Vec<String> = match &env.ssh {
                Some(ssh) => (1..=ssh.hosts.len() as u32)
                    .map(|i| step(env, "stop", &ssh.remote(i, &stop, None), &values))
                    .collect(),
                None => vec![step(env, "stop", &stop, &values)],
            };
            job(&mut out, "stop", &[], &stops);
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
                &[step(
                    env,
                    "switch",
                    switch,
                    &values(version, &env.name, None, Some(slot)),
                )],
            );
        }
        Strategy::Progressive => {
            let mut before: Vec<String> = Vec::new();
            for (w, wave) in env.waves().iter().enumerate() {
                let mut ids = Vec::new();
                for i in wave {
                    let id = format!("wave-{}-instance-{i}", w + 1);
                    job(&mut out, &id, &before, &deploy_and_check(*i, None));
                    ids.push(id);
                }
                before = ids;
            }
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

/// The workflow that deploys (or, `teardown`, destroys) the preview of pull request
/// `number` at `commit`: one job, its command, and the health check after a deploy.
pub fn preview_workflow(env: &Environment, number: u64, commit: &str, teardown: bool) -> String {
    let Some(preview) = &env.preview else {
        return String::new();
    };
    let short: String = commit.chars().take(12).collect();
    let name = format!(
        "{} {}-pr-{number} at {short}",
        if teardown { "destroy" } else { "preview" },
        env.name
    );
    let url = preview.url_for(number);
    let values = [
        ("version", commit.to_owned()),
        ("environment", format!("{}-pr-{number}", env.name)),
        ("pull_request", number.to_string()),
        ("url", url),
    ];
    let one = |action: &str, command: &str| step(env, action, command, &values);
    // Those of a pull request one after the other, in their order: its last commit wins, and
    // its preview is destroyed once it is there.
    let mut out = format!(
        "pipeline:\n  name: {}\n  concurrency: {{ group: {}, limit: 1 }}\n  jobs:\n    {}:\n      runner: {}\n      steps:\n        - checkout\n",
        quote(&name),
        quote(&format!("preview {}-pr-{number}", env.name)),
        if teardown { "destroy" } else { "preview" },
        env.runner
    );
    let services = &preview.services;
    if teardown {
        if services.is_empty() {
            out.push_str(&one("destroy", &preview.destroy));
        } else {
            // Destroyed, then its services removed, whatever the command said.
            let lookup: String = services.iter().map(PreviewService::lookup).collect();
            out.push_str(&one(
                "destroy",
                &format!(
                    "{lookup}( {} ); runix_rc=$?; for runix_c in $(docker ps -aq --filter \"label=runix.preview=$RUNIX_WITH_ENVIRONMENT\"); do docker rm -f \"$runix_c\" >/dev/null; done; echo \"services removed\"; exit $runix_rc",
                    preview.destroy
                ),
            ));
        }
    } else {
        let up: String = services
            .iter()
            .map(|s| format!("{}{}", s.up(), s.lookup()))
            .collect();
        out.push_str(&one("deploy", &format!("{up}{}", env.deploy)));
        let lookup: String = services.iter().map(PreviewService::lookup).collect();
        if env.plugin.is_some() {
            out.push_str(&one("check", ""));
        } else if let Some(check) = &env.check {
            out.push_str(&one("check", &env.patiently(&format!("{lookup}{check}"))));
        }
        // Tested once deployed and checked; their report read even when they fail.
        if let Some(tests) = &preview.tests {
            let mut values = values.to_vec();
            values.push(("phase", E2E_PHASE.to_owned()));
            out.push_str(&step(env, "e2e", &format!("{lookup}{tests}"), &values));
            if let Some(report) = &preview.report {
                out.push_str(&format!("        - tests: {}\n", quote(report)));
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
            waves: Vec::new(),
            deploy: "./deploy.sh \"$RUNIX_WITH_INSTANCE\"".into(),
            verify: None,
            docker: None,
            ssh: None,
            kubernetes: None,
            service: None,
            check: Some("curl -f http://localhost/health".into()),
            stop: Some("./stop.sh".into()),
            switch: Some("./switch.sh $RUNIX_WITH_SLOT".into()),
            runner: "linux".into(),
            approval: false,
            locked: false,
            published_only: true,
            check_timeout: None,
            auto_rollback: true,
            active: None,
            slot: None,
            preview: None,
            plugin: None,
            inputs: BTreeMap::new(),
            after: Vec::new(),
            window: None,
            secrets: Vec::new(),
            files: None,
        }
    }

    #[test]
    fn a_preview_is_one_job_with_its_address() {
        let mut e = env(Strategy::Rolling);
        e.name = "preview".into();
        e.instances = 1;
        e.preview = Some(Preview {
            url: "https://pr-{number}.preview.example.org".into(),
            destroy: "./down.sh".into(),
            expires: Some(3600),
            services: Vec::new(),
            tests: None,
            report: None,
        });
        assert!(e.problems().is_empty(), "{:?}", e.problems());
        let text = preview_workflow(&e, 42, "0123456789abcdef", false);
        let wf = runix_workflow::parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
        assert_eq!(wf.name, "preview preview-pr-42 at 0123456789ab");
        let plan = runix_workflow::plan(&wf, &Default::default());
        assert_eq!(plan.jobs.len(), 1);
        // checkout, deploy, check.
        assert_eq!(plan.jobs[0].actions.len(), 3);
        let runix_workflow::Action::Run { command, with, .. } = &plan.jobs[0].actions[1] else {
            panic!()
        };
        assert_eq!(command, &e.deploy);
        assert_eq!(with["url"], "https://pr-42.preview.example.org");
        assert_eq!(with["environment"], "preview-pr-42");
        assert_eq!(with["pull_request"], "42");
        assert_eq!(with["version"], "0123456789abcdef");
        let text = preview_workflow(&e, 42, "0123456789abcdef", true);
        let plan =
            runix_workflow::plan(&runix_workflow::parse(&text).unwrap(), &Default::default());
        let runix_workflow::Action::Run { command, .. } = &plan.jobs[0].actions[1] else {
            panic!()
        };
        assert_eq!(command, "./down.sh");
        e.instances = 2;
        e.preview.as_mut().unwrap().url = "pr.example.org".into();
        assert_eq!(e.problems().len(), 2);
    }

    #[test]
    fn the_services_of_a_preview_are_its_own_containers() {
        let db = PreviewService::parse(
            "db=postgres:16-alpine,port=5432,env=POSTGRES_PASSWORD=it's,ready=pg_isready -U postgres",
        )
        .unwrap();
        assert_eq!(db.name, "db");
        assert_eq!(db.image, "postgres:16-alpine");
        assert_eq!(db.port, Some(5432));
        assert_eq!(db.env["POSTGRES_PASSWORD"], "it's");
        assert_eq!(db.ready.as_deref(), Some("pg_isready -U postgres"));
        for (bad, why) in [
            ("db", "NAME=IMAGE"),
            ("db=postgres,port=x", "not a port"),
            ("db=postgres,env=X", "KEY=VALUE"),
            ("db=postgres,volume=/x", "port=N"),
        ] {
            let e = PreviewService::parse(bad).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }

        let mut e = env(Strategy::Rolling);
        e.name = "preview".into();
        e.instances = 1;
        e.check = Some("curl -fs \"localhost:$RUNIX_PREVIEW_DB_PORT\"".into());
        e.preview = Some(Preview {
            url: "https://pr-{number}.preview.example.org".into(),
            destroy: "./down.sh".into(),
            expires: None,
            services: vec![
                db.clone(),
                PreviewService::parse("search-index=getmeili/meilisearch:v1.10").unwrap(),
            ],
            tests: Some("npx playwright test --reporter=junit".into()),
            report: Some("results.xml".into()),
        });
        assert_eq!(e.problems(), Vec::<String>::new());
        let command = |teardown: bool, step: usize| {
            let text = preview_workflow(&e, 42, "0123456789abcdef", teardown);
            let wf = runix_workflow::parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
            let plan = runix_workflow::plan(&wf, &Default::default());
            let runix_workflow::Action::Run { command, .. } = &plan.jobs[0].actions[step] else {
                panic!()
            };
            assert!(!command.contains('\n'), "{command}");
            command.clone()
        };
        let deploy = command(false, 1);
        assert!(
            deploy.contains("docker inspect \"runix-$RUNIX_WITH_ENVIRONMENT-db\" >/dev/null 2>&1 || docker run -d --name \"runix-$RUNIX_WITH_ENVIRONMENT-db\" --label \"runix.preview=$RUNIX_WITH_ENVIRONMENT\" -e 'POSTGRES_PASSWORD=it'\\''s' -p 127.0.0.1::5432 'postgres:16-alpine'"),
            "{deploy}"
        );
        assert!(
            deploy.contains("sh -c 'pg_isready -U postgres'"),
            "{deploy}"
        );
        assert!(
            deploy.contains("export RUNIX_PREVIEW_SEARCH_INDEX_HOST=127.0.0.1"),
            "{deploy}"
        );
        assert!(deploy.ends_with(&e.deploy), "{deploy}");
        let check = command(false, 2);
        assert!(
            check.contains("RUNIX_PREVIEW_DB_PORT=\"$(docker port"),
            "{check}"
        );
        assert!(!check.contains("docker run"), "{check}");
        // The end-to-end tests: against the preview and its services, then their report.
        let e2e = command(false, 3);
        assert!(
            e2e.contains("RUNIX_PREVIEW_DB_PORT=\"$(docker port")
                && e2e.ends_with("npx playwright test --reporter=junit"),
            "{e2e}"
        );
        let text = preview_workflow(&e, 42, "0123456789abcdef", false);
        let plan =
            runix_workflow::plan(&runix_workflow::parse(&text).unwrap(), &Default::default());
        let runix_workflow::Action::Run { with, .. } = &plan.jobs[0].actions[3] else {
            panic!()
        };
        assert_eq!(with["phase"], E2E_PHASE);
        assert_eq!(with["url"], "https://pr-42.preview.example.org");
        assert!(
            matches!(&plan.jobs[0].actions[4], runix_workflow::Action::Tests { report, .. } if report == "results.xml"),
            "{:?}",
            plan.jobs[0].actions[4]
        );
        let destroy = command(true, 1);
        assert!(destroy.contains("( ./down.sh ); runix_rc=$?;"), "{destroy}");
        assert!(
            destroy.contains("label=runix.preview=$RUNIX_WITH_ENVIRONMENT"),
            "{destroy}"
        );

        let wrong = |change: &dyn Fn(&mut Environment), why: &str| {
            let mut w = e.clone();
            change(&mut w);
            let problems = w.problems();
            assert!(
                problems.iter().any(|p| p.contains(why)),
                "{why}: {problems:?}"
            );
        };
        fn services(w: &mut Environment) -> &mut Vec<PreviewService> {
            &mut w.preview.as_mut().unwrap().services
        }
        wrong(&|w| services(w)[0].name = "DB".into(), "lowercase letters");
        wrong(&|w| services(w)[1].name = "db".into(), "named twice");
        wrong(
            &|w| services(w)[0].image = "a b".into(),
            "preview service `db`",
        );
        wrong(&|w| services(w)[0].port = Some(0), "a port from 1 to 65535");
        wrong(
            &|w| {
                services(w)[0].env.insert("1X".into(), "y".into());
            },
            "not the name of a variable",
        );
        wrong(&|w| w.runner = "windows".into(), "not on a windows runner");
        wrong(
            &|w| w.preview.as_mut().unwrap().tests = Some("a\nb".into()),
            "preview tests: one command",
        );
        wrong(
            &|w| w.preview.as_mut().unwrap().tests = None,
            "preview report: written by its tests",
        );
        wrong(
            &|w| w.plugin = Some("acme/deploy".into()),
            "not with a plugin",
        );
    }

    fn jobs(strategy: Strategy) -> Vec<(String, Vec<String>)> {
        let text = workflow(&env(strategy), "1.2.0", Kind::Deploy);
        let wf = runix_workflow::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        wf.jobs
            .iter()
            .map(|(id, job)| (id.clone(), job.depends_on.clone()))
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_check_is_tried_again_until_what_was_started_is_ready() {
        let dir = std::env::temp_dir().join(format!("runix-patient-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |command: &str| {
            let out = std::process::Command::new("sh")
                .args(["-ec", command])
                .current_dir(&dir)
                .env("RUNIX_WITH_INSTANCE", "1")
                .output()
                .unwrap();
            (
                out.status.code().unwrap(),
                String::from_utf8(out.stdout).unwrap(),
                String::from_utf8(out.stderr).unwrap(),
            )
        };
        // Ready the second time; what it said the last time only.
        let check = r#"echo "it's try $(echo . >> tries; wc -l < tries | tr -d ' ')"; [ "$(wc -l < tries)" -ge 2 ]"#;
        let (code, said, _) = run(&patient(check, 30, "echo why >&2; "));
        assert_eq!((code, said.as_str()), (0, "it's try 2\n"));
        // Never: its own exit code, what it said, and why. Stopped at the first command
        // that fails, as a step is.
        let (code, said, wrong) = run(&patient("echo no; (exit 7); echo yes", 1, "echo why >&2; "));
        assert_eq!((code, said.as_str()), (7, "no\n"));
        assert_eq!(wrong, "the check still fails after 1 s\nwhy\n");
        let _ = std::fs::remove_dir_all(&dir);

        // Of a command, made once unless told how long.
        let mut e = env(Strategy::Rolling);
        assert!(
            workflow(&e, "1.2.0", Kind::Deploy).contains(&quote("curl -f http://localhost/health"))
        );
        e.check_timeout = Some(90);
        assert_eq!(e.problems(), Vec::<String>::new());
        assert!(workflow(&e, "1.2.0", Kind::Deploy).contains("+ 90))"));
        e.check = None;
        assert!(
            e.problems()[0].starts_with("check-timeout: "),
            "{:?}",
            e.problems()
        );
    }

    #[test]
    fn docker_deploys_one_container_per_instance() {
        let mut e = env(Strategy::Recreate);
        e.deploy = String::new();
        e.stop = None;
        e.check = None;
        e.docker = Some(Docker {
            image: "registry.local:5000/acme/app".into(),
            publish: vec!["8080:80".into()],
        });
        assert_eq!(e.problems(), Vec::<String>::new());
        let text = workflow(&e, "1.2.0", Kind::Deploy);
        let wf = runix_workflow::parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
        let plan = runix_workflow::plan(&wf, &Default::default());
        let commands = |job: usize| -> Vec<String> {
            plan.jobs[job]
                .actions
                .iter()
                .filter_map(|a| match a {
                    runix_workflow::Action::Run { command, .. } => Some(command.clone()),
                    _ => None,
                })
                .collect()
        };
        // Stopped: every container of the environment, once the image is there.
        let had = "docker image inspect \"registry.local:5000/acme/app:$RUNIX_WITH_VERSION\" >/dev/null 2>&1 || docker pull -q ";
        let stop = &commands(0)[0];
        assert!(
            stop.starts_with(had)
                && stop.ends_with("; docker ps -aq --filter label=runix.environment=production | xargs -r docker rm -f"),
            "{stop}"
        );
        let instance = commands(1);
        assert!(
            instance[0].starts_with(had)
                && instance[0].contains("docker run -d --name \"runix-$RUNIX_WITH_ENVIRONMENT${RUNIX_WITH_SLOT:+-$RUNIX_WITH_SLOT}-$RUNIX_WITH_INSTANCE\"")
                && instance[0].contains("-p \"$((8080 + RUNIX_WITH_INSTANCE - 1 ")
                && instance[0].ends_with(" \"registry.local:5000/acme/app:$RUNIX_WITH_VERSION\""),
            "{}",
            instance[0]
        );
        // Checked, unless told how: it still runs.
        assert!(instance[1].contains("{{.RestartCount}}"), "{}", instance[1]);
        e.check = Some("curl -fs localhost:8080".into());
        let text = workflow(&e, "1.2.0", Kind::Deploy);
        assert!(
            text.contains("sh -ec ''curl -fs localhost:8080''") && !text.contains("running 0"),
            "{text}"
        );
        assert!(text.contains("+ 60))"), "{text}");

        let wrong = |change: &dyn Fn(&mut Environment), why: &str| {
            let mut w = e.clone();
            change(&mut w);
            let problems = w.problems();
            assert!(
                problems.iter().any(|p| p.contains(why)),
                "{why}: {problems:?}"
            );
        };
        wrong(
            &|w| w.docker.as_mut().unwrap().image = "acme/app:1.0".into(),
            "the version of the release is its tag",
        );
        wrong(
            &|w| w.docker.as_mut().unwrap().image = "acme/app; rm -rf /".into(),
            "is not an image",
        );
        wrong(
            &|w| w.docker.as_mut().unwrap().publish = vec!["80".into()],
            "HOST:CONTAINER",
        );
        wrong(
            &|w| w.docker.as_mut().unwrap().publish = vec!["65535:80".into()],
            "HOST:CONTAINER",
        );
        wrong(
            &|w| w.deploy = "./deploy.sh".into(),
            "no deploy command beside it",
        );
        wrong(
            &|w| w.plugin = Some("deployer".into()),
            "not with docker beside it",
        );
    }

    #[test]
    fn a_service_of_systemd_is_restarted_once_the_version_is_in_place() {
        let mut e = env(Strategy::Recreate);
        e.instances = 2;
        e.deploy = "./install.sh \"$RUNIX_WITH_VERSION\"".into();
        e.check = None;
        e.stop = None;
        e.service = Some(Service {
            unit: "web@.service".into(),
            user: true,
        });
        assert_eq!(e.problems(), Vec::<String>::new());
        let text = workflow(&e, "1.4.0", Kind::Deploy);
        let wf = runix_workflow::parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
        let plan = runix_workflow::plan(&wf, &Default::default());
        let commands = |job: usize| -> Vec<String> {
            plan.jobs[job]
                .actions
                .iter()
                .filter_map(|a| match a {
                    runix_workflow::Action::Run { command, .. } => Some(command.clone()),
                    _ => None,
                })
                .collect()
        };
        // Stopped: every unit of the template.
        assert_eq!(commands(0), ["systemctl --user stop 'web@*.service'"]);
        let second = commands(2);
        assert_eq!(
            second,
            [
                "{ ./install.sh \"$RUNIX_WITH_VERSION\"; } && systemctl --user daemon-reload && systemctl --user restart \"web@$RUNIX_WITH_INSTANCE.service\"",
                "sleep 1; runix_code=0; systemctl --user is-active --quiet \"web@$RUNIX_WITH_INSTANCE.service\" || runix_code=$?; if [ $runix_code -eq 0 ]; then case $(systemctl --user show --property NRestarts --value \"web@$RUNIX_WITH_INSTANCE.service\") in ''|0) exit 0 ;; esac; runix_code=1; fi; systemctl --user status --no-pager --lines 50 \"web@$RUNIX_WITH_INSTANCE.service\" >&2 || true; exit $runix_code",
                // The last instance: those beyond it, which the environment had, go.
                "for runix_u in $(systemctl --user list-units --plain --no-legend 'web@*.service' | cut -d ' ' -f 1); do runix_n=${runix_u#'web@'}; runix_n=${runix_n%.service}; case \"$runix_n\" in ''|*[!0-9]*) ;; *) if [ \"$runix_n\" -gt 2 ]; then systemctl --user stop \"$runix_u\"; echo \"$runix_u stopped: there are 2 instance(s)\"; fi ;; esac; done",
            ]
        );
        assert_eq!(commands(1).len(), 2);

        // Run as a job runs it: restarted only when the version is in place.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("runix-unit-{}", std::process::id()));
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            for (name, body) in [
                ("systemctl", "#!/bin/sh\necho \"$*\" >> \"$OUT/calls\"\n"),
                (
                    "install.sh",
                    "#!/bin/sh\necho \"$1\" > \"$OUT/installed\"\ncase $1 in *bad*) exit 1;; esac\n",
                ),
            ] {
                let path = bin.join(name);
                std::fs::write(&path, body).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let run = |version: &str| {
                std::process::Command::new("sh")
                    .args(["-c", &second[0].replace("./install.sh", "install.sh")])
                    .env(
                        "PATH",
                        format!(
                            "{}:{}",
                            bin.display(),
                            std::env::var("PATH").unwrap_or_default()
                        ),
                    )
                    .env("OUT", &dir)
                    .env("RUNIX_WITH_VERSION", version)
                    .env("RUNIX_WITH_INSTANCE", "2")
                    .status()
                    .unwrap()
                    .success()
            };
            assert!(run("1.4.0"));
            assert_eq!(
                std::fs::read_to_string(dir.join("calls")).unwrap(),
                "--user daemon-reload\n--user restart web@2.service\n"
            );
            assert!(!run("1.5.0-bad"));
            assert_eq!(
                std::fs::read_to_string(dir.join("installed")).unwrap(),
                "1.5.0-bad\n"
            );
            // Nothing restarted.
            assert_eq!(
                std::fs::read_to_string(dir.join("calls"))
                    .unwrap()
                    .lines()
                    .count(),
                2
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        // A unit of the system, one instance.
        let one = Service {
            unit: "api.service".into(),
            user: false,
        };
        assert_eq!(one.stop(), "systemctl stop 'api.service'");
        assert_eq!(
            one.check(),
            "sleep 1; runix_code=0; systemctl is-active --quiet \"api.service\" || runix_code=$?; if [ $runix_code -eq 0 ]; then case $(systemctl show --property NRestarts --value \"api.service\") in ''|0) exit 0 ;; esac; runix_code=1; fi; systemctl status --no-pager --lines 50 \"api.service\" >&2 || true; exit $runix_code"
        );

        let wrong = |change: &dyn Fn(&mut Environment), why: &str| {
            let mut w = e.clone();
            change(&mut w);
            let problems = w.problems();
            assert!(
                problems.iter().any(|p| p.contains(why)),
                "{why}: {problems:?}"
            );
        };
        wrong(
            &|w| w.service.as_mut().unwrap().unit = "web".into(),
            "is not a unit of a service",
        );
        wrong(
            &|w| w.service.as_mut().unwrap().unit = "web@1.service".into(),
            "is not a unit of a service",
        );
        wrong(
            &|w| w.service.as_mut().unwrap().unit = "web;reboot.service".into(),
            "is not a unit of a service",
        );
        wrong(
            &|w| w.service.as_mut().unwrap().unit = "web.service".into(),
            "several instances on one machine take a template",
        );
        wrong(
            &|w| w.deploy = String::new(),
            "the command that deploys an instance is needed",
        );
        wrong(
            &|w| w.runner = "windows".into(),
            "systemd, from a linux runner",
        );
        // On servers, one unit each: no template needed.
        let mut servers = e.clone();
        servers.service.as_mut().unwrap().unit = "web.service".into();
        servers.ssh = Some(Ssh {
            hosts: vec!["a@one".into(), "a@two".into()],
            key: None,
            known_hosts: None,
        });
        assert_eq!(servers.problems(), Vec::<String>::new());
        let text = workflow(&servers, "1.4.0", Kind::Deploy);
        assert!(
            text.contains("restart \\\"web.service\\\"")
                || text.contains("restart \"web.service\""),
            "{text}"
        );
    }

    #[test]
    fn kubernetes_sets_the_image_of_a_deployment_and_waits_for_its_rollout() {
        let mut e = env(Strategy::Rolling);
        e.instances = 1;
        e.deploy = String::new();
        e.check = Some("kubectl --namespace shop get deployment/web".into());
        e.kubernetes = Some(Kubernetes {
            deployment: "web".into(),
            namespace: Some("shop".into()),
            container: Some("app".into()),
            image: "ghcr.io/acme/web".into(),
            timeout: Some(90),
            kubeconfig: Some("KUBECONFIG_PROD".into()),
        });
        assert_eq!(e.problems(), Vec::<String>::new());
        let text = workflow(&e, "1.4.0", Kind::Deploy);
        let wf = runix_workflow::parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
        let plan = runix_workflow::plan(&wf, &Default::default());
        assert_eq!(plan.jobs.len(), 1);
        assert_eq!(plan.jobs[0].secrets, ["KUBECONFIG_PROD"]);
        let commands: Vec<String> = plan.jobs[0]
            .actions
            .iter()
            .filter_map(|a| match a {
                runix_workflow::Action::Run { command, .. } => Some(command.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(commands.len(), 2);

        // Run as a job runs them, with a kubectl that says what it was asked and with
        // which kubeconfig.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("runix-kube-{}", std::process::id()));
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let fake = bin.join("kubectl");
            std::fs::write(
                &fake,
                "#!/bin/sh\nprintf '%s|' \"$@\" >> \"$OUT/calls\"\necho >> \"$OUT/calls\"\ncat \"$KUBECONFIG\" > \"$OUT/config\"\nls -l \"$KUBECONFIG\" | cut -c1-10 > \"$OUT/mode\"\necho \"$KUBECONFIG\" > \"$OUT/path\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let path = format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            for command in &commands {
                let output = std::process::Command::new("sh")
                    .args(["-c", command])
                    .env("PATH", &path)
                    .env("OUT", &dir)
                    .env("RUNIX_WITH_VERSION", "1.4.0")
                    .env("RUNIX_WITH_ENVIRONMENT", "production")
                    .env("RUNIX_WITH_INSTANCE", "1")
                    .env("KUBECONFIG_PROD", "apiVersion: v1\nkind: Config")
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
            }
            assert_eq!(
                std::fs::read_to_string(dir.join("calls")).unwrap(),
                "--namespace|shop|set|image|deployment/web|app=ghcr.io/acme/web:1.4.0|\n\
                 --namespace|shop|annotate|deployment/web|--overwrite|runix/version=1.4.0|kubernetes.io/change-cause=runix: 1.4.0 to production|\n\
                 --namespace|shop|rollout|status|deployment/web|--timeout=90s|\n\
                 --namespace|shop|get|deployment/web|\n"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("config")).unwrap(),
                "apiVersion: v1\nkind: Config\n"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("mode")).unwrap(),
                "-rw-------\n"
            );
            let config = std::fs::read_to_string(dir.join("path")).unwrap();
            assert!(!std::path::Path::new(config.trim()).exists(), "{config}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Without a kubeconfig, that of the machine; every container, five minutes.
        let k = Kubernetes {
            deployment: "web".into(),
            namespace: None,
            container: None,
            image: "acme/web".into(),
            timeout: None,
            kubeconfig: None,
        };
        // When it does not end, why: its pods, the newest one, its log.
        let (deploy, why) = k
            .deploy()
            .split_once(" || ")
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .unwrap();
        assert!(
            why.contains(" logs \"$runix_p\" ") && why.ends_with("exit $runix_code; }"),
            "{why}"
        );
        assert_eq!(
            deploy,
            "set -e; kubectl --namespace default set image deployment/web \"*=acme/web:$RUNIX_WITH_VERSION\"; kubectl --namespace default annotate deployment/web --overwrite \"runix/version=$RUNIX_WITH_VERSION\" \"kubernetes.io/change-cause=runix: $RUNIX_WITH_VERSION to $RUNIX_WITH_ENVIRONMENT\"; kubectl --namespace default rollout status deployment/web --timeout=300s"
        );

        let wrong = |change: &dyn Fn(&mut Environment), why: &str| {
            let mut w = e.clone();
            change(&mut w);
            let problems = w.problems();
            assert!(
                problems.iter().any(|p| p.contains(why)),
                "{why}: {problems:?}"
            );
        };
        wrong(
            &|w| w.kubernetes.as_mut().unwrap().deployment = "Web".into(),
            "is not the name of a Deployment",
        );
        wrong(
            &|w| w.kubernetes.as_mut().unwrap().namespace = Some("a;b".into()),
            "is not the name of a namespace",
        );
        wrong(
            &|w| w.kubernetes.as_mut().unwrap().image = "acme/web:1".into(),
            "kubernetes: `acme/web:1` has a tag",
        );
        wrong(&|w| w.instances = 3, "rolling, one instance");
        wrong(&|w| w.strategy = Strategy::Canary, "rolling, one instance");
        wrong(
            &|w| w.deploy = "./deploy.sh".into(),
            "not with a deploy command beside it",
        );
        wrong(
            &|w| {
                w.ssh = Some(Ssh {
                    hosts: vec!["a@b".into()],
                    key: None,
                    known_hosts: None,
                })
            },
            "not with ssh beside it",
        );
        wrong(
            &|w| w.kubernetes.as_mut().unwrap().kubeconfig = Some("conf".into()),
            "kubeconfig: conf is not a secret name",
        );
    }

    #[test]
    fn ssh_runs_the_commands_on_the_server_of_each_instance() {
        let mut e = env(Strategy::Recreate);
        e.instances = 2;
        e.deploy = "echo \"deployed $RUNIX_WITH_VERSION on $RUNIX_WITH_INSTANCE, it's $(hostname -s >/dev/null && echo here)\"".into();
        e.ssh = Some(Ssh {
            hosts: vec![
                "deploy@web-1.internal".into(),
                "deploy@10.0.0.2:2222".into(),
            ],
            key: Some("DEPLOY_KEY".into()),
            known_hosts: None,
        });
        e.secrets = vec!["TOKEN".into()];
        assert_eq!(e.problems(), Vec::<String>::new());
        let text = workflow(&e, "1.2.0", Kind::Deploy);
        let wf = runix_workflow::parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
        let plan = runix_workflow::plan(&wf, &Default::default());
        let commands = |job: usize| -> Vec<String> {
            plan.jobs[job]
                .actions
                .iter()
                .filter_map(|a| match a {
                    runix_workflow::Action::Run { command, .. } => Some(command.clone()),
                    _ => None,
                })
                .collect()
        };
        // The key goes to every job, beside the secrets of the environment.
        assert_eq!(plan.jobs[2].secrets, ["TOKEN", "DEPLOY_KEY"]);
        // Stopped on every server, then each instance on its own.
        let stop = commands(0);
        assert_eq!(stop.len(), 2);
        assert!(stop[0].contains(" deploy@web-1.internal ") && stop[0].contains("./stop.sh"));
        assert!(stop[1].contains(" deploy@10.0.0.2 ") && stop[1].contains("-p 2222"));
        let second = commands(2);
        assert!(second[0].contains(" deploy@10.0.0.2 ") && second[1].contains("curl -f"));
        assert!(second[0].contains("StrictHostKeyChecking=accept-new"));

        // Run as a job runs it, with an ssh that runs the command here: what reaches
        // the server, and the key, kept for the time of the command only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("runix-ssh-{}", std::process::id()));
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let fake = bin.join("ssh");
            std::fs::write(
                &fake,
                "#!/bin/sh\nfor a; do last=$a; done\nprintf '%s\\n' \"$@\" > \"$OUT/args\"\nprev=\nfor a; do if [ \"$prev\" = -i ]; then cp \"$a\" \"$OUT/key\"; ls -l \"$a\" | cut -c1-10 > \"$OUT/mode\"; echo \"$a\" > \"$OUT/path\"; fi; prev=$a; done\nsh -c \"$last\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let path = format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let output = std::process::Command::new("sh")
                .args(["-c", &second[0]])
                .env("PATH", path)
                .env("OUT", &dir)
                .env("RUNIX_WITH_VERSION", "1.2.0")
                .env("RUNIX_WITH_ENVIRONMENT", "production")
                .env("RUNIX_WITH_INSTANCE", "2")
                .env_remove("RUNIX_WITH_SLOT")
                .env(
                    "DEPLOY_KEY",
                    "-----BEGIN KEY-----\nsecret\n-----END KEY-----",
                )
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{said}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(said, "on deploy@10.0.0.2\ndeployed 1.2.0 on 2, it's here\n");
            let args = std::fs::read_to_string(dir.join("args")).unwrap();
            let args: Vec<&str> = args.lines().collect();
            assert!(args.windows(2).any(|w| w == ["-p", "2222"]), "{args:?}");
            assert!(args.contains(&"deploy@10.0.0.2"), "{args:?}");
            assert!(
                args.iter().any(|a| a.starts_with("env RUNIX_WITH_VERSION='1.2.0' RUNIX_WITH_ENVIRONMENT='production' RUNIX_WITH_INSTANCE='2' sh -c ")),
                "{args:?}"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("key")).unwrap(),
                "-----BEGIN KEY-----\nsecret\n-----END KEY-----\n"
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("mode")).unwrap(),
                "-rw-------\n"
            );
            let key = std::fs::read_to_string(dir.join("path")).unwrap();
            assert!(!std::path::Path::new(key.trim()).exists(), "{key}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Known hosts given: only those are trusted.
        e.ssh.as_mut().unwrap().known_hosts = Some("KNOWN_HOSTS".into());
        let text = workflow(&e, "1.2.0", Kind::Deploy);
        assert!(text.contains("StrictHostKeyChecking=yes") && !text.contains("accept-new"));

        let wrong = |change: &dyn Fn(&mut Environment), why: &str| {
            let mut w = e.clone();
            change(&mut w);
            let problems = w.problems();
            assert!(
                problems.iter().any(|p| p.contains(why)),
                "{why}: {problems:?}"
            );
        };
        wrong(
            &|w| w.instances = 3,
            "one server per instance: 3 instances, 2 servers",
        );
        wrong(
            &|w| w.ssh.as_mut().unwrap().hosts[0] = "-oProxyCommand=x".into(),
            "is not a server",
        );
        wrong(
            &|w| w.ssh.as_mut().unwrap().hosts[0] = "deploy@web:0".into(),
            "is not a server",
        );
        wrong(
            &|w| w.ssh.as_mut().unwrap().hosts[0] = "a b@web".into(),
            "is not a server",
        );
        wrong(
            &|w| w.ssh.as_mut().unwrap().key = Some("key".into()),
            "ssh: key: key is not a secret name",
        );
        wrong(
            &|w| w.runner = "windows".into(),
            "from a linux or macos runner",
        );
        wrong(
            &|w| {
                w.deploy = String::new();
                w.plugin = Some("deployer".into());
                w.check = None;
                w.stop = None;
                w.switch = None;
            },
            "not with ssh beside it",
        );
        // Docker on the servers: the containers are run there.
        let mut d = e.clone();
        d.deploy = String::new();
        d.check = None;
        d.docker = Some(Docker {
            image: "acme/app".into(),
            publish: Vec::new(),
        });
        assert_eq!(d.problems(), Vec::<String>::new());
        let text = workflow(&d, "1.2.0", Kind::Deploy);
        assert!(text.contains("docker run -d") && text.contains("deploy@web-1.internal"));
    }

    #[test]
    fn a_deployment_is_verified_before_anything_is_deployed() {
        for strategy in [
            Strategy::Rolling,
            Strategy::Recreate,
            Strategy::BlueGreen,
            Strategy::Canary,
            Strategy::Progressive,
        ] {
            let mut e = env(strategy);
            e.verify = Some("./verify.sh".into());
            let text = workflow(&e, "1.2.0", Kind::Deploy);
            let wf = runix_workflow::parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
            let before = jobs(strategy);
            let gated: Vec<(&String, &Vec<String>)> =
                wf.jobs.iter().map(|(id, j)| (id, &j.depends_on)).collect();
            // First, needing nothing; every job that started first before waits for it.
            assert_eq!(gated[0], (&"verify".to_string(), &Vec::new()), "{text}");
            for (id, needs) in &gated[1..] {
                let was = &before.iter().find(|(b, _)| b == *id).unwrap().1;
                if was.is_empty() {
                    assert_eq!(*needs, &["verify"], "{strategy:?} {id}");
                } else {
                    assert_eq!(*needs, was, "{strategy:?} {id}");
                }
            }
            let plan = runix_workflow::plan(&wf, &Default::default());
            let runix_workflow::Action::Run { command, .. } = &plan.jobs[0].actions[1] else {
                panic!()
            };
            assert_eq!(command, "./verify.sh");
            // A rollback is never held back by it.
            let back = workflow(&e, "1.1.0", Kind::Rollback);
            assert!(!back.contains("verify"), "{back}");
        }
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
    fn a_progressive_deployment_goes_by_waves() {
        let mut e = env(Strategy::Progressive);
        e.instances = 10;
        e.waves = parse_waves("10%, 50%,100").unwrap();
        assert_eq!(e.waves, [10, 50, 100]);
        assert!(e.problems().is_empty(), "{:?}", e.problems());
        assert_eq!(e.waves(), [vec![1], vec![2, 3, 4, 5], vec![6, 7, 8, 9, 10]]);
        let text = workflow(&e, "2.0.0", Kind::Deploy);
        let wf = runix_workflow::parse(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
        let needs: BTreeMap<&str, &[String]> = wf
            .jobs
            .iter()
            .map(|(id, job)| (id.as_str(), job.depends_on.as_slice()))
            .collect();
        assert_eq!(needs.len(), 10);
        assert!(needs["wave-1-instance-1"].is_empty());
        assert_eq!(needs["wave-2-instance-4"], ["wave-1-instance-1"]);
        assert_eq!(
            needs["wave-3-instance-10"],
            [
                "wave-2-instance-2",
                "wave-2-instance-3",
                "wave-2-instance-4",
                "wave-2-instance-5"
            ]
        );
        // Each instance is deployed then checked.
        let plan = runix_workflow::plan(&wf, &Default::default());
        let job = plan
            .jobs
            .iter()
            .find(|j| j.id == "wave-3-instance-10")
            .unwrap();
        let runix_workflow::Action::Run { with, .. } = &job.actions[1] else {
            panic!()
        };
        assert_eq!(with["instance"], "10");
        assert_eq!(job.actions.len(), 3);
        // By default: a quarter, half, then all; with 3 instances, 1, 2, then 3.
        e.waves.clear();
        e.instances = 3;
        assert_eq!(e.waves(), [vec![1], vec![2], vec![3]]);
        // A wave that adds nobody is left out.
        e.instances = 2;
        assert_eq!(e.waves(), [vec![1], vec![2]]);
        e.instances = 1;
        assert_eq!(e.waves(), [vec![1]]);
        // Waves that do not grow, do not end at 100, or are not progressive.
        e.instances = 4;
        for bad in [
            vec![50, 10, 100],
            vec![10, 50],
            vec![0, 100],
            vec![10, 10, 100],
        ] {
            e.waves = bad.clone();
            assert_eq!(e.problems().len(), 1, "{bad:?}");
        }
        assert!(parse_waves("10,101").is_err());
        assert!(parse_waves("0,100").is_err());
        assert!(parse_waves("half").is_err());
        let mut rolling = env(Strategy::Rolling);
        rolling.waves = vec![50, 100];
        assert_eq!(
            rolling.problems(),
            ["waves: only a progressive deployment has waves"]
        );
        assert_eq!(Strategy::parse("progressive"), Some(Strategy::Progressive));
        assert_eq!(Strategy::Progressive.name(), "progressive");
    }

    #[test]
    fn a_window_is_days_and_hours_in_utc() {
        let w = Window::parse("mon-fri 09:00-17:30").unwrap();
        assert_eq!(w.days, [true, true, true, true, true, false, false]);
        assert_eq!((w.from, w.to), (540, 1050));
        // Monday 2026-12-07, 00:00 UTC.
        let monday = 1_796_601_600;
        assert!(!w.contains(monday + 8 * 3600 + 59 * 60));
        assert!(w.contains(monday + 9 * 3600));
        assert!(w.contains(monday + 17 * 3600 + 29 * 60));
        assert!(!w.contains(monday + 17 * 3600 + 30 * 60));
        assert!(!w.contains(monday - 12 * 3600));
        assert!(w.contains(monday + 4 * 86_400 + 10 * 3600));
        assert!(!w.contains(monday + 5 * 86_400 + 10 * 3600));
        // Days around the end of the week, lists, and the whole day.
        let w = Window::parse("fri-mon 00:00-24:00").unwrap();
        assert_eq!(w.days, [true, false, false, false, true, true, true]);
        assert!(w.contains(monday - 1));
        let w = Window::parse("sat,SUN 10:00-12:00").unwrap();
        assert_eq!(w.days, [false, false, false, false, false, true, true]);
        assert_eq!(Window::parse("daily 08:00-20:00").unwrap().days, [true; 7]);
        for bad in [
            "mon-fri",
            "someday 09:00-17:00",
            "mon 17:00-09:00",
            "mon 09:00-25:00",
            "mon 9h-17h",
        ] {
            assert!(Window::parse(bad).is_err(), "{bad}");
        }
        let mut e = env(Strategy::Rolling);
        e.after = vec!["staging".into(), "production".into()];
        e.window = Some("mon 9-17".into());
        assert_eq!(e.problems().len(), 2, "{:?}", e.problems());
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
        let runix_workflow::Action::Run { command, with, .. } = &plan.jobs[0].actions[1] else {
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

    /// An environment deployed by a plugin.
    fn by_plugin(strategy: Strategy) -> Environment {
        let mut e = env(strategy);
        e.deploy = String::new();
        e.check = None;
        e.stop = None;
        e.switch = None;
        e.plugin = Some("deployer@1".into());
        e.inputs = [("region".to_owned(), "eu-west".to_owned())].into();
        e
    }

    /// The inputs of a step, in order.
    type Inputs = Vec<(String, String)>;

    /// The plugin steps of each job: their inputs, as given.
    fn plugin_steps(text: &str) -> Vec<(String, Vec<Inputs>)> {
        let wf = runix_workflow::parse(text).unwrap();
        let plan = runix_workflow::plan(&wf, &Default::default());
        plan.jobs
            .iter()
            .map(|j| {
                let steps = j
                    .actions
                    .iter()
                    .filter_map(|a| match a {
                        runix_workflow::Action::Plugin { plugin, with } => {
                            assert_eq!(plugin, "deployer@1");
                            Some(with.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                        }
                        _ => None,
                    })
                    .collect();
                (j.id.clone(), steps)
            })
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_plugin_deploys_checks_stops_and_switches() {
        let mut e = by_plugin(Strategy::BlueGreen);
        e.instances = 1;
        assert_eq!(e.problems(), Vec::<String>::new());
        let steps = plugin_steps(&workflow(&e, "1.2.0", Kind::Deploy));
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].0, "green-1");
        assert_eq!(
            steps[0].1,
            [
                pairs(&[
                    ("action", "deploy"),
                    ("version", "1.2.0"),
                    ("environment", "production"),
                    ("instance", "1"),
                    ("slot", "green"),
                    ("region", "eu-west")
                ]),
                pairs(&[
                    ("action", "check"),
                    ("version", "1.2.0"),
                    ("environment", "production"),
                    ("instance", "1"),
                    ("slot", "green"),
                    ("region", "eu-west")
                ]),
            ]
        );
        assert_eq!(
            steps[1],
            (
                "switch".to_owned(),
                vec![pairs(&[
                    ("action", "switch"),
                    ("version", "1.2.0"),
                    ("environment", "production"),
                    ("slot", "green"),
                    ("region", "eu-west")
                ])]
            )
        );
        let mut e = by_plugin(Strategy::Recreate);
        e.instances = 1;
        let steps = plugin_steps(&workflow(&e, "1.2.0", Kind::Deploy));
        assert_eq!(steps[0].1[0][0], ("action".to_owned(), "stop".to_owned()));
        assert_eq!(steps[1].1.len(), 2);

        // A preview: deployed and checked, then destroyed, by the plugin.
        let mut e = by_plugin(Strategy::Rolling);
        e.instances = 1;
        e.preview = Some(Preview {
            url: "https://pr-{number}.example.org".into(),
            destroy: String::new(),
            expires: None,
            services: Vec::new(),
            tests: None,
            report: None,
        });
        assert_eq!(e.problems(), Vec::<String>::new());
        let steps = plugin_steps(&preview_workflow(&e, 7, "abc", false));
        assert_eq!(steps[0].1.len(), 2);
        assert_eq!(
            steps[0].1[0],
            pairs(&[
                ("action", "deploy"),
                ("version", "abc"),
                ("environment", "production-pr-7"),
                ("pull_request", "7"),
                ("url", "https://pr-7.example.org"),
                ("region", "eu-west")
            ])
        );
        let steps = plugin_steps(&preview_workflow(&e, 7, "abc", true));
        assert_eq!(
            steps[0].1[0][0],
            ("action".to_owned(), "destroy".to_owned())
        );
    }

    #[test]
    fn a_plugin_takes_the_place_of_the_commands() {
        let mut e = by_plugin(Strategy::Rolling);
        e.check = Some("./check.sh".into());
        e.inputs.insert("version".into(), "2".into());
        e.inputs.insert("a b".into(), "x".into());
        let problems = e.problems();
        assert!(
            problems.contains(
                &"plugin: it deploys, checks, stops, switches and destroys: no command for them"
                    .to_owned()
            ),
            "{problems:?}"
        );
        assert!(
            problems.contains(&"inputs: `version` is given by the deployment itself".to_owned()),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("inputs: `a b` is not a name")),
            "{problems:?}"
        );
        let mut e = by_plugin(Strategy::Rolling);
        e.plugin = Some("Deployer".into());
        assert!(e.problems()[0].starts_with("plugin: `Deployer` is not a name of a plugin"));
        // Inputs without a plugin.
        let mut e = env(Strategy::Rolling);
        e.inputs.insert("region".into(), "eu".into());
        assert_eq!(
            e.problems(),
            ["inputs: they are given to a plugin, and there is none"]
        );
    }
}
