//! The YAML format of a RUNIX workflow, as it is written in `.runix/pipeline.yml`.
//!
//! Two layouts are accepted: the jobs under `pipeline:` (with its name, triggers and
//! concurrency), or directly under `jobs:` at the top of the file. A job declares where
//! it runs with `runner:` (a label, or an operating system) or with `machine:` (an
//! operating system, a pool, and whether it really runs or is simulated).

use std::fmt;

use indexmap::IndexMap;
use serde::Deserialize;
use serde::de::IgnoredAny;

/// The file as it is written, before it is checked.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Document {
    #[serde(default)]
    pub version: Option<Scalar>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub pipeline: Option<PipelineSection>,
    #[serde(default)]
    pub jobs: Option<IndexMap<String, Job>>,
    /// Other files, whose templates and jobs are its own ([`crate::include`]).
    #[serde(default)]
    pub include: Option<crate::include::Includes>,
    /// Jobs that do not run by themselves: what others take with `extends:`.
    #[serde(default)]
    pub templates: IndexMap<String, Job>,
    /// What every job has unless it, or a template of it, says otherwise.
    #[serde(default)]
    pub defaults: Option<Box<Job>>,
    /// The pipeline ends once its jobs that must pass are done (with `jobs:` at the top).
    #[serde(default)]
    pub fast_finish: Option<bool>,
    /// Values given when a pipeline is started ([`crate::parameters`]).
    #[serde(default)]
    pub parameters: IndexMap<String, Option<crate::parameters::Written>>,
    /// Variables given to the steps of every job (with `jobs:` at the top).
    #[serde(default)]
    pub env: IndexMap<String, Scalar>,
}

/// `pipeline:`: the name, the triggers, the concurrency and the jobs.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PipelineSection {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub trigger: Option<Trigger>,
    #[serde(default)]
    pub concurrency: Option<Concurrency>,
    /// Its jobs are handed out before those of pipelines of a lower priority.
    #[serde(default)]
    pub priority: Option<Priority>,
    /// The pipeline ends once its jobs that must pass are done: those allowed to fail
    /// that still run are cancelled.
    #[serde(default)]
    pub fast_finish: Option<bool>,
    /// Variables given to the steps of every job.
    #[serde(default)]
    pub env: IndexMap<String, Scalar>,
    /// Values given when it is started ([`crate::parameters`]).
    #[serde(default)]
    pub parameters: IndexMap<String, Option<crate::parameters::Written>>,
    #[serde(default)]
    pub jobs: IndexMap<String, Job>,
}

/// What starts the pipeline.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Trigger {
    #[serde(default, deserialize_with = "push")]
    pub push: Option<Filter>,
    #[serde(default)]
    pub pull_request: Option<Switch>,
    #[serde(default)]
    pub merge_request: Option<Switch>,
    #[serde(default)]
    pub tag: Option<Switch>,
    #[serde(default)]
    pub release: Option<bool>,
    /// The push that makes a branch, and the end of one: any, or those of `branches:`.
    #[serde(default)]
    pub branch_created: Option<Switch>,
    #[serde(default)]
    pub branch_deleted: Option<Switch>,
    #[serde(default)]
    pub manual: Option<bool>,
    #[serde(default)]
    pub webhook: Option<bool>,
    /// Cron schedules, e.g. `"0 3 * * *"`.
    #[serde(default)]
    pub cron: Vec<String>,
    /// The pipelines of other repositories whose end starts one.
    #[serde(default, deserialize_with = "one_or_more_after")]
    pub pipeline: Vec<After>,
    /// Only for a project written in one of them ([`crate::languages`]), whatever the event;
    /// somebody still starts it by hand.
    #[serde(default)]
    pub languages: Vec<String>,
}

/// `push: true` is a filter that refuses nothing.
fn push<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<Filter>, D::Error> {
    Ok(match Option::<Switch>::deserialize(from)? {
        None | Some(Switch::On(false)) => None,
        Some(Switch::On(true)) => Some(Filter::default()),
        Some(Switch::Filter(filter)) => Some(filter),
    })
}

/// Pipelines of another repository, for `trigger: pipeline:`.
#[derive(Clone, Debug, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct After {
    /// As `git clone` takes it.
    pub repository: String,
    /// The name of the pipeline; any when it is not said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Those of these branches (patterns); of any branch or tag when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<String>,
    /// How it ended.
    #[serde(default)]
    pub when: Ended,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Ended {
    #[default]
    Passed,
    Failed,
    /// However it did.
    Ended,
}

/// `pipeline: { repository: … }`, or a list of them.
fn one_or_more_after<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<After>, D::Error> {
    #[derive(Deserialize)]
    #[serde(
        untagged,
        expecting = "pipeline: takes { repository: URL, name, branches, when: passed | failed | ended }, or a list of them"
    )]
    enum Written {
        #[serde(deserialize_with = "keyed")]
        One(After),
        More(Vec<Keyed>),
    }
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct Keyed(#[serde(deserialize_with = "keyed")] After);
    Ok(match Written::deserialize(from)? {
        Written::One(one) => vec![one],
        Written::More(more) => more.into_iter().map(|Keyed(after)| after).collect(),
    })
}

/// Branches, tags and paths that a trigger is limited to.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    #[serde(default)]
    pub branches: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
}

/// `true`, `false`, or a filter.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "a trigger takes true, false, or { branches, tags, paths }"
)]
pub enum Switch {
    On(bool),
    #[serde(deserialize_with = "keyed")]
    Filter(Filter),
}

/// At most `limit` pipelines of the same `group` at a time.
#[derive(Clone, Debug, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Concurrency {
    pub group: String,
    pub limit: u32,
}

/// `extends: rust`, or `extends: [rust, slow]`.
fn one_or_more<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(
        untagged,
        expecting = "extends: takes the name of a template, or a list of them"
    )]
    enum Names {
        One(String),
        More(Vec<String>),
    }
    Ok(match Names::deserialize(from)? {
        Names::One(name) => vec![name],
        Names::More(names) => names,
    })
}

/// `files: "tests/**"`, or `files: ["unit/**", "web/**"]`.
fn patterns<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(
        untagged,
        expecting = "split: `files` takes a pattern of files (\"tests/**/*.spec.ts\"), or a list of them"
    )]
    enum Patterns {
        One(String),
        More(Vec<String>),
    }
    Ok(match Patterns::deserialize(from)? {
        Patterns::One(pattern) => vec![pattern],
        Patterns::More(patterns) => patterns,
    })
}

/// A job, as it is written.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Job {
    /// The templates it takes what it does not say from (a name, or a list whose last wins);
    /// empty once the workflow is read.
    #[serde(default, deserialize_with = "one_or_more")]
    pub extends: Vec<String>,
    /// `false`: it takes nothing of the `defaults:` of the workflow.
    #[serde(default)]
    pub defaults: Option<bool>,
    #[serde(default)]
    pub runner: Option<Runner>,
    #[serde(default)]
    pub machine: Option<Machine>,
    /// Runs the steps in a new container of this image (Linux), destroyed afterwards.
    #[serde(default)]
    pub container: Option<Container>,
    /// The jobs that must succeed first: a list, or the name of one. `needs:` is
    /// accepted too.
    #[serde(default, alias = "needs", deserialize_with = "names")]
    pub depends_on: Vec<String>,
    /// A condition, e.g. `branch == "main"`.
    #[serde(default, rename = "if")]
    pub condition: Option<String>,
    /// When it runs, after the jobs it depends on: `success` (each let it through, as when
    /// it is not said), `failure` (one before it failed), `always` (however they ended).
    #[serde(default)]
    pub when: Option<String>,
    /// Waits for an approval before it runs.
    #[serde(default)]
    pub manual: Option<bool>,
    /// One job per combination of the values of the axes.
    #[serde(default)]
    pub matrix: Option<Matrix>,
    /// Its parts, that run side by side: an axis `shard` of its matrix, `1/4`, `2/4`…
    #[serde(default)]
    pub parallel: Option<u32>,
    /// Its failure does not fail the pipeline, nor stop the jobs that depend on it:
    /// it is shown, as allowed to fail.
    #[serde(default)]
    pub allow_failure: Option<bool>,
    /// What it keeps is built twice, from nothing, on two machines when there are two,
    /// and compared: the same source gives the same files, or why not.
    #[serde(default)]
    pub reproducible: Option<bool>,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default)]
    pub resources: Option<Resources>,
    #[serde(default)]
    pub retry: Option<Retry>,
    /// A duration, e.g. `30m`.
    #[serde(default)]
    pub timeout: Option<String>,
    /// Reuse its earlier result when its steps and inputs are unchanged.
    #[serde(default)]
    pub cache: Option<Cache>,
    /// The secrets it is given, by name, as environment variables; masked in its log.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// What a job on a Mac signs with, from its secrets.
    #[serde(default)]
    pub signing: Option<Signing>,
    /// Variables given to its steps (`RUST_LOG: debug`), over those of the workflow;
    /// `${{ matrix.NAME }}` is filled in.
    #[serde(default)]
    pub env: IndexMap<String, Scalar>,
    /// The variables it gives to the jobs that depend on it, near or far, out of those its
    /// steps write in `$RUNIX_ENV`; `${{ matrix.NAME }}` is filled in.
    #[serde(default)]
    pub outputs: Vec<String>,
    /// The toolchains its steps use, by language (`node: 22`, `go: "1.23"`): installed
    /// on its machine from their official site, kept there, first in its `PATH`.
    #[serde(default)]
    pub toolchains: IndexMap<String, Scalar>,
    /// The shell its steps run in ([`SHELLS`]): `sh` by default, PowerShell on Windows.
    #[serde(default)]
    pub shell: Option<String>,
    /// The packages of the monorepo it builds or tests: it runs only when a change
    /// touches one of them (or what they depend on). Every change touches it when empty.
    #[serde(default)]
    pub packages: Vec<String>,
    /// Containers started before its steps and removed after them (a database, a
    /// queue…), by name.
    #[serde(default)]
    pub services: IndexMap<String, Service>,
}

/// `signing: { certificate: APPLE_CERTIFICATE, password: …, profiles: [APPLE_PROFILE] }`:
/// the secrets a job on a Mac signs with. They are read by RUNIX, which puts them in a
/// keychain of that job alone: its steps do not get them.
#[derive(Clone, Debug, PartialEq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signing {
    /// The secret that holds the certificate and its key (a PKCS#12 file, in Base64).
    pub certificate: String,
    /// The one that holds its password, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Those that hold provisioning profiles, each in Base64.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
}

impl Signing {
    /// The names of its secrets.
    pub fn secrets(&self) -> impl Iterator<Item = &String> {
        [&self.certificate]
            .into_iter()
            .chain(&self.password)
            .chain(&self.profiles)
    }
}

/// `services: { db: { image: postgres:18, env: {…}, ports: [5432], ready: pg_isready } }`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// The image (OCI) it runs.
    pub image: String,
    /// Its environment variables.
    #[serde(default)]
    pub env: IndexMap<String, Scalar>,
    /// The ports it listens on, reached by the steps.
    #[serde(default)]
    pub ports: Vec<u16>,
    /// A command run in it until it succeeds: the steps start once it is ready.
    #[serde(default)]
    pub ready: Option<String>,
    /// How long it may take to be ready (`60s` when not given).
    #[serde(default)]
    pub timeout: Option<String>,
    /// The volumes it shares with the job, or with its other services, by name.
    #[serde(default)]
    pub volumes: IndexMap<String, Volume>,
}

/// The tools whose downloads a job can keep by their name alone (`cache: cargo`): the
/// executor knows which folders, which variables and which lockfiles are theirs.
pub const CACHED_TOOLS: [&str; 17] = [
    "cargo", "npm", "pnpm", "yarn", "python", "maven", "gradle", "swift", "rythme", "go",
    "bundler", "composer", "nuget", "bun", "deno", "dart", "mix",
];

/// `cache: true`, or `cache: { inputs: ['src/**', Cargo.lock] }`: the files the job
/// reads (all the files of the project when none are given). Or the tools whose
/// downloads it keeps: `cache: cargo`, `cache: [cargo, npm]`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "cache: takes true, a tool (cargo), a list of them ([cargo, npm]), or { tools: [...], directories: [...], key: [...], inputs: [...] }, each a list"
)]
pub enum Cache {
    On(bool),
    Tool(String),
    Tools(Vec<String>),
    #[serde(deserialize_with = "keyed")]
    Spec(CacheSpec),
}

impl Cache {
    /// The tools it names, each once, in their order.
    pub fn tools(&self) -> Vec<String> {
        let named = match self {
            Cache::On(_) => &[][..],
            Cache::Tool(tool) => std::slice::from_ref(tool),
            Cache::Tools(tools) => tools,
            Cache::Spec(spec) => &spec.tools,
        };
        let mut tools: Vec<String> = Vec::new();
        for tool in named.iter().map(|t| t.trim()) {
            if !tools.iter().any(|t| t == tool) {
                tools.push(tool.to_owned());
            }
        }
        tools
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CacheSpec {
    /// Its result is reused when its steps and these files are unchanged (all of them
    /// when empty); not reused when absent beside `directories` or `tools`.
    #[serde(default)]
    pub inputs: Option<Vec<String>>,
    /// The tools whose downloads, and build output for some, are kept from one run to
    /// the next ([`CACHED_TOOLS`]).
    #[serde(default)]
    pub tools: Vec<String>,
    /// Folders of its workspace kept from one run to the next on its machine
    /// (dependencies, build output), as Travis CI's `cache: directories:`.
    #[serde(default)]
    pub directories: Vec<String>,
    /// The files whose content names what those folders hold (`Cargo.lock`); those of
    /// its `tools` are found without being named.
    #[serde(default)]
    pub key: Vec<String>,
}

/// Names in a list, or one alone (`needs: build`).
fn names<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<String>, D::Error> {
    struct Names;
    impl<'de> serde::de::Visitor<'de> for Names {
        type Value = Vec<String>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("the name of a job, or a list of them ([lint, test])")
        }

        fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<Self::Value, E> {
            Ok(vec![name.to_owned()])
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, list: A) -> Result<Self::Value, A::Error> {
            Deserialize::deserialize(serde::de::value::SeqAccessDeserializer::new(list))
        }
    }
    from.deserialize_any(Names)
}

/// What is written with its keys, and only so: read otherwise, a list would give its values
/// to the keys in their order (`runner: [macos, gpu]`, a Mac whose architecture is `gpu`).
pub(crate) fn keyed<'de, D, T>(from: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Keys<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Keys<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("keys and their values")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    from.deserialize_map(Keys(std::marker::PhantomData))
}

/// `runner: linux`, or `runner: { os: linux }`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "runner: takes a system (linux, macos, windows), or { os: linux, arch: arm64, labels: [gpu] }"
)]
pub enum Runner {
    Label(String),
    #[serde(deserialize_with = "keyed")]
    Spec(RunnerSpec),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RunnerSpec {
    pub os: String,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
}

/// `container: rust:1`, or `container: { image: rust:1 }`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "container: takes an image (rust:1), or { image: rust:1, volumes: { data: /srv/data } }"
)]
pub enum Container {
    Image(String),
    #[serde(deserialize_with = "keyed")]
    Spec(ContainerSpec),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ContainerSpec {
    pub image: String,
    /// The volumes it shares with the services of the job, by name.
    #[serde(default)]
    pub volumes: IndexMap<String, Volume>,
}

/// `volumes: { data: /srv/data }`, or `{ data: { path: /srv/data, read_only: true } }`:
/// where a volume of the job is in a container of it. It is made empty for the job, and
/// removed with it: never a folder of the machine.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "a volume takes its path in the container (/srv/data), or { path: /srv/data, read_only: true }"
)]
pub enum Volume {
    Path(String),
    #[serde(deserialize_with = "keyed")]
    Spec(VolumeSpec),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VolumeSpec {
    pub path: String,
    #[serde(default)]
    pub read_only: bool,
}

impl Volume {
    pub fn path(&self) -> &str {
        match self {
            Volume::Path(path) => path,
            Volume::Spec(spec) => &spec.path,
        }
    }

    pub fn read_only(&self) -> bool {
        matches!(self, Volume::Spec(spec) if spec.read_only)
    }
}

impl Container {
    pub fn image(&self) -> &str {
        match self {
            Container::Image(image) => image,
            Container::Spec(spec) => &spec.image,
        }
    }

    /// The volumes it names, none when only its image is given.
    pub fn volumes(&self) -> Option<&IndexMap<String, Volume>> {
        match self {
            Container::Image(_) => None,
            Container::Spec(spec) => Some(&spec.volumes),
        }
    }

    pub(crate) fn image_mut(&mut self) -> &mut String {
        match self {
            Container::Image(image) => image,
            Container::Spec(spec) => &mut spec.image,
        }
    }
}

/// `machine: { os: macos, execution: real, pool: mac-native }`.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    pub os: String,
    #[serde(default)]
    pub execution: Execution,
    #[serde(default)]
    pub pool: Option<String>,
    #[serde(default)]
    pub architecture: Option<String>,
}

/// The priority of a pipeline: when machines are scarce, the jobs of a `high` pipeline
/// are handed out first, those of a `low` one last; between pipelines of the same
/// priority, the oldest first.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Priority::Low => "low",
            Priority::Normal => "normal",
            Priority::High => "high",
        })
    }
}

/// Whether a job really runs, or is simulated (on a machine that is not there, such
/// as a Mac in the lab). A simulated result is never presented as a real one.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Execution {
    #[default]
    Real,
    Simulated,
}

impl fmt::Display for Execution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Execution::Real => "real",
            Execution::Simulated => "simulated",
        })
    }
}

/// A step of a job.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "a step is `checkout`, or an entry such as `run: cargo test`"
)]
pub enum Step {
    /// A built-in action, e.g. `checkout`.
    Action(String),
    /// `run: cargo test`, with optional parameters.
    #[serde(deserialize_with = "keyed")]
    Run(RunStep),
    /// `artifact: { upload: target/release, name: release-build }`.
    #[serde(deserialize_with = "keyed")]
    Artifact(ArtifactStep),
    /// `artifact: { download: release-build }`: what an earlier job kept, brought into
    /// the workspace.
    #[serde(deserialize_with = "keyed")]
    Download(DownloadStep),
    /// `tests: target/nextest/ci/junit.xml`: a test report (JUnit XML, that of
    /// `go test -json`, of `dotnet test --logger trx`, of `rythme test` or `rythme verify`),
    /// read even when a step before it failed.
    #[serde(deserialize_with = "keyed")]
    Tests(TestsStep),
    /// `coverage: lcov.info`: a coverage report (LCOV, Cobertura, Clover, JaCoCo, or the
    /// profile of Go), read even when a step before it failed.
    #[serde(deserialize_with = "keyed")]
    Coverage(CoverageStep),
    /// `sarif: report.sarif`: what an analysis of the code found, read even when a step
    /// before it failed.
    #[serde(deserialize_with = "keyed")]
    Sarif(SarifStep),
    /// `mutants: mutants.out/outcomes.json`: what the tests let through, read even when a
    /// step before it failed.
    #[serde(deserialize_with = "keyed")]
    Mutants(MutantsStep),
    /// `measures: bench.json`: how long its benchmarks take, what its load test serves,
    /// compared with what the branch usually gives; read even when a step before it failed.
    #[serde(deserialize_with = "keyed")]
    Measures(MeasuresStep),
    /// `split: { files: "tests/**/*.spec.ts", to: mine.txt }`: the share of this part of a
    /// `parallel:` job.
    #[serde(deserialize_with = "keyed")]
    Split(SplitStep),
    /// `plugin: greet@1.2`, with its inputs under `with:`.
    #[serde(deserialize_with = "keyed")]
    Plugin(PluginStep),
    /// `federate: { peer: eu, workflow: ci/release.yml }`: a pipeline run by another
    /// RUNIX, at the same commit, waited for.
    #[serde(deserialize_with = "keyed")]
    Federate(FederateStep),
    /// Anything else: reported by the validation, with its keys.
    Unknown(IndexMap<String, IgnoredAny>),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RunStep {
    pub run: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub with: IndexMap<String, Scalar>,
    /// When it runs: `success` (only while every step before it passed: by default),
    /// `failure` (only once one failed) or `always`, as Travis CI's `after_success`,
    /// `after_failure` and `after_script`.
    #[serde(default)]
    pub when: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FederateStep {
    #[serde(deserialize_with = "keyed")]
    pub federate: Federate,
}

/// A pipeline of another RUNIX: the peer (as the server names it), its workflow, and
/// what it runs for.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Federate {
    pub peer: String,
    /// The workflow file, in the project: `.runix/pipeline.yml` when absent.
    #[serde(default)]
    pub workflow: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    /// Artifacts of the pipeline of the peer, brought into the workspace once it passed,
    /// each in a folder of its name.
    #[serde(default)]
    pub artifacts: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PluginStep {
    /// The plugin, and the versions of it the step takes: `greet`, `greet@1.2`.
    pub plugin: String,
    #[serde(default)]
    pub name: Option<String>,
    /// Its inputs.
    #[serde(default)]
    pub with: IndexMap<String, Scalar>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CoverageStep {
    /// A report file in the working directory.
    pub coverage: String,
    /// The job fails when less than this share of the lines, in percent, ran.
    #[serde(default)]
    pub at_least: Option<u8>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SarifStep {
    /// A report file in the working directory.
    pub sarif: String,
    /// The job fails on a finding this serious (`critical`, `high`, `medium`, `low`), or
    /// more.
    #[serde(default)]
    pub fail_on: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MeasuresStep {
    /// A report file in the working directory.
    pub measures: String,
    /// The job fails when a measure is worse than usual by more than this, in percent.
    #[serde(default)]
    pub worse_by: Option<u16>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SplitStep {
    pub split: Split,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Split {
    /// Patterns of files of the project, those its `checkout` brought.
    #[serde(default, deserialize_with = "patterns")]
    pub files: Vec<String>,
    /// A file of the workspace that lists what to share, one by line.
    #[serde(default)]
    pub names: Option<String>,
    /// The file that is given the share of this part, one by line.
    pub to: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MutantsStep {
    /// A report file in the working directory.
    pub mutants: String,
    /// The job fails when fewer than this share of the mutants, in percent, is noticed by
    /// the tests.
    #[serde(default)]
    pub at_least: Option<u8>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TestsStep {
    /// A report file, or a folder of `.xml` reports, in the working directory.
    pub tests: String,
    /// The artifact the reports are kept in too, under this name: whether the job passes
    /// or fails, as the reports are read after a failure.
    #[serde(default)]
    pub artifact: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactStep {
    #[serde(deserialize_with = "keyed")]
    pub artifact: Artifact,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub upload: String,
    pub name: String,
    /// How long the server keeps it, e.g. `7d` (its retention otherwise).
    #[serde(default)]
    pub expire_in: Option<String>,
    /// `success` (by default: once every step before it passed), `failure` (only once
    /// one failed: what tells why, kept from a job that failed) or `always`.
    #[serde(default)]
    pub when: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DownloadStep {
    #[serde(deserialize_with = "keyed")]
    pub artifact: Download,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Download {
    /// The name of an artifact a job it depends on keeps.
    pub download: String,
    /// That job, when several keep an artifact of this name.
    #[serde(default)]
    pub from: Option<String>,
    /// The folder of the workspace its files come into (that of its name by default).
    #[serde(default)]
    pub to: Option<String>,
}

/// The resources a job is given, enforced by the runner.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    #[serde(default)]
    pub cpu: Option<u32>,
    /// GPUs: the machine has at least as many (and a container is given them).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<u32>,
    /// A size, e.g. `8GB`.
    #[serde(default)]
    pub memory: Option<String>,
    #[serde(default)]
    pub disk: Option<String>,
    #[serde(default)]
    pub timeout: Option<String>,
    #[serde(default)]
    pub network: Option<Network>,
    /// With `network: restricted`: the hosts it may reach, and those it may not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosts: Option<Hosts>,
}

/// The hosts a job whose network is `restricted` may reach (`allow`), and those it may
/// not even so (`deny`): each a host (`github.com`), an address, or `*.` and a domain
/// (`*.crates.io`, the hosts under it), and `:` and a port for that one only
/// (`github.com:443`, `[2001:db8::7]:5432`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hosts {
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<String>,
}

impl Hosts {
    /// Whether `pattern` is what a list may hold: a host, an address, or `*.` and a
    /// domain, with a port or without.
    pub fn valid(pattern: &str) -> Result<(), String> {
        let bare = pattern.parse::<std::net::Ipv6Addr>().is_ok();
        let named = match pattern.rsplit_once(':') {
            // The address of a page is told as such, not as a wrong port.
            Some((named, port)) if !bare && !pattern.contains('/') => {
                if !matches!(port.parse::<u16>(), Ok(1..)) || port.starts_with('+') {
                    return Err(format!(
                        "`{pattern}`: a port is a number from 1 to 65535 (`github.com:443`), and an address of IPv6 is in brackets before it (`[2001:db8::7]:443`)"
                    ));
                }
                match named.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
                    Some(v6) if v6.parse::<std::net::Ipv6Addr>().is_ok() => return Ok(()),
                    _ => named,
                }
            }
            _ => pattern,
        };
        let host = named.strip_prefix("*.").unwrap_or(named);
        if host.parse::<std::net::Ipv4Addr>().is_ok() || bare {
            return if host.len() == named.len() {
                Ok(())
            } else {
                Err(format!("`{pattern}`: an address has no hosts under it"))
            };
        }
        let label = |l: &str| {
            !l.is_empty()
                && l.len() <= 63
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !l.starts_with('-')
                && !l.ends_with('-')
        };
        if host.is_empty() || host.len() > 253 || !host.split('.').all(label) {
            return Err(format!(
                "`{pattern}` is not a host (`github.com`), an address, nor `*.` and a domain (`*.crates.io`), with a port or without"
            ));
        }
        Ok(())
    }
}

/// The network a job may reach.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    /// No network at all.
    None,
    /// Only what the policy allows.
    Restricted,
    /// Every host.
    Full,
}

impl Network {
    /// As a workflow names it, when it cuts a job from its machine: such a job reaches no
    /// service either, but from a Mac itself.
    pub fn cut(self) -> Option<&'static str> {
        match self {
            Network::None => Some("none"),
            Network::Restricted => Some("restricted"),
            Network::Full => None,
        }
    }
}

/// Runs a failed job again, for the reasons listed.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Retry {
    pub max: u32,
    #[serde(default)]
    pub on: Vec<RetryReason>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryReason {
    /// The runner disappeared during the job.
    RunnerLost,
    Timeout,
    /// The job itself failed.
    Failure,
}

/// The matrix of a job: its axes, whose every combination is a job, then the
/// combinations removed (`exclude`), added (`include`) and allowed to fail
/// (`allow_failures`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Matrix {
    pub axes: IndexMap<String, Vec<Scalar>>,
    /// Combinations removed: every one that has all these values.
    pub exclude: Vec<IndexMap<String, Scalar>>,
    /// Combinations added, after the removed ones (with values of their own, if need be).
    pub include: Vec<IndexMap<String, Scalar>>,
    /// The combinations that have all these values may fail.
    pub allow_failures: Vec<IndexMap<String, Scalar>>,
}

/// The words of a matrix that are not axes.
pub const MATRIX_WORDS: [&str; 3] = ["exclude", "include", "allow_failures"];

/// The shells a job may run its steps in (`shell:`).
pub const SHELLS: [&str; 5] = ["sh", "bash", "pwsh", "powershell", "cmd"];

/// The languages whose toolchain a job may declare (`toolchains:`).
pub const TOOLCHAINS: [&str; 12] = [
    "node", "go", "rust", "python", "java", "rythme", "dotnet", "bun", "deno", "dart", "flutter",
    "swift",
];

impl<'de> Deserialize<'de> for Matrix {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(
            untagged,
            expecting = "an axis of a matrix takes a list of values ([stable, beta]); `include`, `exclude` and `allow_failures`, a list of combinations ([{ rust: beta }])"
        )]
        enum Entry {
            Values(Vec<Scalar>),
            Combinations(Vec<IndexMap<String, Scalar>>),
        }
        let entries = IndexMap::<String, Entry>::deserialize(deserializer)?;
        let mut matrix = Matrix::default();
        for (key, entry) in entries {
            let list = match key.as_str() {
                "exclude" => &mut matrix.exclude,
                "include" => &mut matrix.include,
                "allow_failures" => &mut matrix.allow_failures,
                _ => match entry {
                    Entry::Values(values) => {
                        matrix.axes.insert(key, values);
                        continue;
                    }
                    Entry::Combinations(_) => {
                        return Err(serde::de::Error::custom(format!(
                            "matrix axis `{key}` is a list of values, e.g. [stable, beta]"
                        )));
                    }
                },
            };
            match entry {
                Entry::Combinations(combinations) => *list = combinations,
                Entry::Values(values) if values.is_empty() => {}
                Entry::Values(_) => {
                    return Err(serde::de::Error::custom(format!(
                        "matrix `{key}` is a list of combinations, e.g. [{{ os: linux, toolchain: beta }}]"
                    )));
                }
            }
        }
        Ok(matrix)
    }
}

/// A value of a matrix or of a parameter: text, a number or a boolean.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged, expecting = "a value is a text, a number, true or false")]
pub enum Scalar {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl fmt::Display for Scalar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Scalar::Bool(b) => write!(f, "{b}"),
            Scalar::Int(n) => write!(f, "{n}"),
            Scalar::Float(x) => write!(f, "{x}"),
            Scalar::Text(s) => f.write_str(s),
        }
    }
}
