//! `runix`: the command line tool of RUNIX.
//!
//! ```text
//! runix init                      create .runix/pipeline.yml
//! runix validate [FILE]           check a workflow
//! runix pipeline inspect [FILE]   the plan of a pipeline: its jobs, in stages
//! runix pipeline run [FILE]       run the pipeline on this machine
//! runix pipeline list             the runs of the project
//! runix pipeline retry [--run N]   run again what did not pass
//! runix job logs JOB [--run N]     the log of a job
//! runix tests                     failed, slowest and flaky tests, across runs
//! runix affected [--since REF]     monorepo: what a change really touches
//! runix lab fault …                RUNIX LAB: inject faults into a --lab server
//! runix lab benchmark NAME         RUNIX under load: scheduler, queue, pipeline, api…
//! runix agent status [--json]      what this machine is and what it can run
//! runix agent run --server URL     join a RUNIX server: take its jobs and run them
//! runix simulator run --server URL a simulated machine of RUNIX LAB
//! runix server [--database URL]   a RUNIX server: the queue, the agents, the API
//! runix pipeline submit [FILE]     send a pipeline to a server, and follow it (--wait)
//! runix pipeline replay ID         replay it at the same commit, and compare
//! runix release create|publish|…   releases: notes, checksums, provenance
//! runix env set|show|rollback …     environments, their journal
//! runix deploy VERSION --to ENV     deploy a release (rolling, blue-green, canary…)
//! ```

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// A program that runs on every Linux (`--target x86_64-unknown-linux-musl`): with the
/// allocator of musl, a server answers half as many requests.
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

// Those of the standard library end the program in the middle of what it does when nobody
// reads it any more: here, and in the modules below, `printed` says what happens then.
macro_rules! print {
    ($($what:tt)*) => { $crate::printed(format_args!($($what)*)) };
}
macro_rules! println {
    () => { $crate::printed(format_args!("\n")) };
    ($($what:tt)*) => { $crate::printed(format_args!("{}\n", format_args!($($what)*))) };
}
macro_rules! eprintln {
    () => { $crate::warned(format_args!("\n")) };
    ($($what:tt)*) => { $crate::warned(format_args!("{}\n", format_args!($($what)*))) };
}

mod apple;
mod ask;
mod backup;
mod bench;
#[cfg(test)]
mod docs;
mod doctor;
mod host;
mod images;
mod included;
mod interrupt;
mod kubernetes;
mod lab;
mod lock;
mod logfile;
mod plugin;
mod profile;
mod remote;
mod scenario;
mod service;
mod socket;
mod starter;
mod verify;

use clap::{CommandFactory, Parser, Subcommand};
use runix_executor::{Event, Options, Outcome, Status, Stream};
use runix_workflow::{Context, Execution, Plan, Skip, Workflow};

/// Where a project keeps its workflow.
const DEFAULT_FILE: &str = ".runix/pipeline.yml";

/// The workflow `runix init` writes: the first example of the RUNIX specification, with
/// a `checkout` in each job so that `runix pipeline run` works on it as it is.

#[derive(Parser)]
#[command(name = "runix", version, about = "RUNIX — BUILD. TEST. SHIP.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

// Parsed once, then taken apart: the size of its largest variant (the options of a
// server) costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum Command {
    /// Create a workflow to start from, in .runix/pipeline.yml: for the kind of project
    /// its files say (Cargo.toml, package.json, go.mod, pyproject.toml or requirements.txt,
    /// pom.xml or build.gradle, a project of .NET, deno.json, Gemfile, composer.json,
    /// Package.swift, pubspec.yaml, mix.exs, CMakeLists.txt, rythme.toml), with the version
    /// of the language it pins (rust-toolchain.toml, .nvmrc, go.mod, .python-version,
    /// pom.xml, global.json, .fvmrc, .tool-versions) as its toolchains.
    Init {
        /// Replace the file if it exists.
        #[arg(long)]
        force: bool,
        /// The kind of project, instead of the one its files say.
        #[arg(long, value_enum)]
        template: Option<starter::Template>,
    },
    /// Check a workflow: its format, its jobs, its dependencies.
    Validate {
        /// The workflow file, or the name of one in .runix: `ios` for .runix/ios.yml.
        #[arg(default_value = DEFAULT_FILE, value_parser = workflow_file)]
        file: PathBuf,
        /// Print it as the servers read it: its text, then those of the files it includes.
        #[arg(long)]
        whole: bool,
    },
    /// Lock what the workflow is built with, in .runix/lock.toml, to commit: the exact
    /// version and the SHA-256 of each toolchain, the digest of each image. The jobs then
    /// get these and no others, on every machine, until --update; one that is not in it
    /// does not start.
    Lock {
        /// Write nothing: exit code 1 when the lock is not that of the workflow.
        #[arg(long, conflicts_with = "update")]
        check: bool,
        /// Move to the versions of the day: everything, or one language (`node`) or one
        /// image (`rust:1`).
        #[arg(long, value_name = "NAME", num_args = 0..=1)]
        update: Option<Option<String>>,
    },
    /// Sign in to a server: its token is checked, then kept with the server as a profile
    /// (readable by this user only) that the commands which talk to a server use when not
    /// given --server, and its token when not given one. The token: RUNIX_TOKEN, else
    /// typed when asked (not shown), else read from the standard input.
    Login {
        /// The server, e.g. https://ci.example.org.
        #[arg(long)]
        server: String,
        /// The name of the profile; it becomes the current one.
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// Forget a profile of runix login, the current one by default. Its token still
    /// works on the server until it is revoked there.
    Logout {
        /// The profile.
        #[arg(long)]
        profile: Option<String>,
    },
    /// The profiles of runix login: one per server, or per token.
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// Update runix from a server: the newest version of the generic package runix there
    /// with a file for this machine (runix-OS-ARCH, put with `runix package push`), when it
    /// is newer than this one; checked against its SHA-256, put in place of this binary,
    /// which comes back if the new one does not run.
    Update {
        /// Only say whether a newer version is there.
        #[arg(long)]
        check: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Print the completion script of a shell, to complete runix commands, their
    /// options and their values with Tab: `source <(runix completion bash)`.
    Completion {
        /// The shell: bash, zsh, fish, powershell or elvish.
        shell: clap_complete::Shell,
    },
    /// Pipelines.
    Pipeline {
        #[command(subcommand)]
        command: PipelineCommand,
    },
    /// Jobs of the runs.
    Job {
        #[command(subcommand)]
        command: JobCommand,
    },
    /// The agent of this machine (also: runner).
    #[command(visible_alias = "runner", alias = "machine")]
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// RUNIX LAB: simulated machines (a Mac, an ARM box) that join a server, take only
    /// the jobs marked `execution: simulated`, and play them with logs marked simulated.
    Simulator {
        #[command(subcommand)]
        command: SimulatorCommand,
    },
    /// The artifacts of a RUNIX server: each one expires (its `expire_in:`, or the
    /// retention of the server), the oldest go first beyond its quota, the files of the
    /// releases are kept.
    #[command(visible_alias = "artifact")]
    Artifacts {
        #[command(subcommand)]
        command: ArtifactsCommand,
    },
    /// The software bill of materials of the project, from its lockfiles (Cargo.lock,
    /// package-lock.json, go.sum, uv.lock…): every third-party package, its exact version, package URL,
    /// checksum and dependencies, as CycloneDX 1.6 or SPDX 2.3 (JSON). With --image,
    /// that of the packages of a container image.
    Sbom {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// A container image instead: an archive of `docker image save`, or an image
        /// of the local Docker (saved first).
        #[arg(long, conflicts_with = "project")]
        image: Option<String>,
        /// cyclonedx or spdx.
        #[arg(long, default_value = "cyclonedx")]
        format: String,
        /// Where to write it (the standard output otherwise).
        #[arg(long)]
        output: Option<PathBuf>,
        /// With the licence of each package (its SPDX expression), looked up like
        /// `runix licenses` does: on this machine, else in the registry of each one.
        #[arg(long)]
        licenses: bool,
        #[command(flatten)]
        sites: LicenceSites,
    },
    /// The known vulnerabilities of the packages of the project (its lockfiles), from
    /// OSV (osv.dev: RustSec, GitHub, npm and other advisories): each one with its
    /// severity, its ids and the versions that fix it. Exit code 1 when one is at least
    /// as serious as --fail-on: a step that blocks a release. A package known to be
    /// malicious fails at every level but never, and a vulnerability nobody rated at low.
    /// The lockfiles of its sub-folders are read too; one that RUNIX does not read
    /// (Cartfile.resolved, the binary bun.lockb…) is named, and fails as well: nothing is known of its packages.
    /// With --image, those of the packages installed in a container image (Alpine, Wolfi,
    /// Debian, Ubuntu, Red Hat, Rocky, Alma, SUSE, Azure Linux…), and of those of npm,
    /// Python, Ruby, PHP, .NET, Java, Go and Rust it holds; with --sbom, those an SBOM lists.
    Vulns {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// A container image instead: an archive of `docker image save`, or an image
        /// of the local Docker (saved first).
        #[arg(long, conflicts_with = "project")]
        image: Option<String>,
        /// An SBOM instead, in JSON (CycloneDX or SPDX, whatever wrote it): the packages
        /// it lists, of any ecosystem OSV knows (npm, crates, PyPI, Maven, Go…).
        #[arg(long, conflicts_with_all = ["project", "image"])]
        sbom: Option<PathBuf>,
        /// critical, high, medium, low, or never.
        #[arg(long, default_value = "critical")]
        fail_on: String,
        /// Pass although some lockfiles of the project were not read: they are named.
        #[arg(long)]
        allow_unread: bool,
        /// A vulnerability accepted until a day, included (`GHSA-…=2027-01-31`): it is
        /// shown, and fails again the day after. A malicious package, by its `MAL-` id
        /// only. As many times as needed.
        #[arg(long = "except", value_name = "ID=DATE", value_parser = exception)]
        exceptions: Vec<runix_security::vulns::Exception>,
        /// The OSV API (or RUNIX_OSV_URL).
        #[arg(long)]
        osv: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check files against their provenance, offline: signed by this key, built from this
    /// repository (and for this tag, at this commit, by this server when asked), by the
    /// workflow of the commit. No server, no network, no account. The key must come from
    /// elsewhere than the server that gives the files. Exit code 0 when everything holds,
    /// 5 when something is refused (each reason said), 1 when something cannot be read.
    Verify {
        /// The files, or folders of them: each one must be in the provenance.
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// The provenance: `provenance.sigstore.json` or `provenance.intoto.jsonl`, beside
        /// the files of a release.
        #[arg(long, value_name = "FILE")]
        provenance: PathBuf,
        /// The public key of the server that built them (`runix release key --pem`); a
        /// file that holds several accepts any of them.
        #[arg(long, value_name = "FILE")]
        key: PathBuf,
        /// The repository they must come from.
        #[arg(long, value_name = "REPOSITORY")]
        source: String,
        /// The tag they must have been built for.
        #[arg(long)]
        tag: Option<String>,
        /// The branch they must have been built for.
        #[arg(long, conflicts_with = "tag")]
        branch: Option<String>,
        /// The commit they must have been built at (at least its first 7 digits).
        #[arg(long)]
        commit: Option<String>,
        /// The server that must have built them, as its provenance names it.
        #[arg(long, value_name = "ID")]
        builder: Option<String>,
        /// Accept too a workflow the server could not tie to a branch or a tag
        /// (`unreferenced`), that is not the one of the commit (`caller`), or that it
        /// could not compare (`unresolved`).
        #[arg(long, value_name = "ORIGIN", value_delimiter = ',')]
        allow_origin: Vec<String>,
        /// As JSON: what holds, what is refused, and the whole provenance.
        #[arg(long)]
        json: bool,
    },
    /// The packages of the project (its lockfiles) at risk, as their registries tell
    /// (the sparse index of crates.io, the npm registry, Packagist, pub.dev, hex.pm, and
    /// deps.dev for Python, Go, Ruby, Maven and NuGet): high, a version yanked from
    /// crates.io or a package (or version) its registry no longer has; medium, a version
    /// marked deprecated, retired or abandoned; low, an npm package that runs a script when installed. The exit
    /// code is 1 when one is at --fail-on or above.
    Risky {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// high, medium, low, or never.
        #[arg(long, default_value = "high")]
        fail_on: String,
        #[command(flatten)]
        sites: RegistrySites,
        /// Every package at risk, as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The packages of the project (its lockfiles) behind their latest version, as
    /// their registries publish it (the sparse index of crates.io, the npm registry,
    /// Packagist, pub.dev, hex.pm, and deps.dev for Python, Go, Ruby, Maven and NuGet):
    /// how far behind (major, minor, patch) and whether the update is breaking (out of
    /// a caret requirement). With --fail-on any or breaking, the exit code is then 1.
    Outdated {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// any, breaking, or never.
        #[arg(long, default_value = "never")]
        fail_on: String,
        #[command(flatten)]
        sites: RegistrySites,
        /// Every package, as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The licences of the packages of the project (its lockfiles): the SPDX
    /// expression of each one, from what its tool installed here (or its
    /// package-lock.json), else from its registry; a package that only holds the text of
    /// its licence is known by it. With --deny or --allow, a policy:
    /// a package is refused when no way its expression allows avoids the refused
    /// licences, and the exit code is then 1. With --image, those of the packages of a
    /// container image, of its distribution and of languages, as they say them in it.
    Licenses {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// A container image instead: an archive of `docker image save`, or an image
        /// of the local Docker (saved first).
        #[arg(long, conflicts_with = "project")]
        image: Option<String>,
        /// Licences refused, separated by commas (`GPL-3.0-only,AGPL-3.0-only`).
        #[arg(long, value_delimiter = ',')]
        deny: Vec<String>,
        /// The only licences accepted, separated by commas (`MIT,Apache-2.0`): a package
        /// without an SPDX licence is then refused too.
        #[arg(long, value_delimiter = ',')]
        allow: Vec<String>,
        #[command(flatten)]
        sites: LicenceSites,
        /// Every package, as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Dynamic analysis of a running application (DAST), in a controlled environment:
    /// only the origin given is visited, with GET requests, up to --max-pages pages.
    /// Its security headers, cookies and CORS, versions disclosed, directory listings,
    /// error traces, `/.git/config` and `/.env` served, parameters reflected unescaped.
    /// Exit code 1 when a weakness is at least as serious as --fail-on.
    Dast {
        /// The address of the application (http or https).
        url: String,
        /// The most pages visited.
        #[arg(long, default_value_t = 50)]
        max_pages: usize,
        /// critical, high, medium, low, or never.
        #[arg(long, default_value = "high")]
        fail_on: String,
        /// Rules not reported, separated by commas.
        #[arg(long, value_delimiter = ',')]
        ignore: Vec<String>,
        /// Also written to this file in SARIF, for a `sarif:` step (or another tool): the
        /// server keeps them, and shows them.
        #[arg(long, value_name = "FILE")]
        sarif: Option<PathBuf>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Secrets that leaked: credentials of known services (AWS, GitHub, GitLab, Slack,
    /// Stripe, npm, Google, private keys…) in the files of the project, and with
    /// --history in every commit of its Git history. Never shown whole. A line is
    /// ignored with `runix:allow` on it. Exit code 1 when one is found.
    Leaks {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// Also every commit, on every branch.
        #[arg(long)]
        history: bool,
        /// Also written to this file in SARIF, for a `sarif:` step (or another tool): the
        /// server keeps them, and shows them.
        #[arg(long, value_name = "FILE")]
        sarif: Option<PathBuf>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// The infrastructure as code of the project: its Dockerfiles, Kubernetes manifests,
    /// charts of Helm (written by the `helm` of the machine) and Compose files, checked for privileged containers, the Docker socket, the
    /// namespaces of the host, root, added capabilities, secrets written in them,
    /// scripts piped from the network and `latest` images; and its Terraform or OpenTofu
    /// files, for ports, storage and databases open to everyone, every right given, data
    /// in clear, secrets, and modules of no version. A file ignores a rule with a
    /// comment `runix:allow RULE`. Exit code 1 when one is at least as serious as
    /// --fail-on.
    Iac {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// critical, high, medium, low, or never.
        #[arg(long, default_value = "high")]
        fail_on: String,
        /// Also written to this file in SARIF, for a `sarif:` step (or another tool): the
        /// server keeps them, and shows them.
        #[arg(long, value_name = "FILE")]
        sarif: Option<PathBuf>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// The Apple projects of the folder, read and checked without a Mac: Xcode projects
    /// and workspaces, projects of XcodeGen, Swift packages. Says their targets, minimum
    /// versions, identifiers, signing, schemes and packages, then what is wrong: files
    /// that are not there, settings, identifiers, versions, signing, entitlements,
    /// Info.plist and the sentences the system asks for, privacy manifest, icons,
    /// translations, schemes, packages of no fixed version. They are checks of RUNIX:
    /// only Xcode compiles and signs. A file ignores a rule with a comment
    /// `runix:allow RULE`. Exit code 1 when one is at least as serious as --fail-on.
    Apple {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// critical, high, medium, low, or never.
        #[arg(long, default_value = "high")]
        fail_on: String,
        /// A rule to leave out, for what Xcode writes itself and takes no comment;
        /// repeatable.
        #[arg(long, value_name = "RULE")]
        allow: Vec<String>,
        /// Also written to this file in SARIF, for a `sarif:` step (or another tool): the
        /// server keeps them, and shows them.
        #[arg(long, value_name = "FILE")]
        sarif: Option<PathBuf>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// The scripts of the project: its shell scripts and the `run:` steps of its
    /// workflows, checked for downloads piped to an interpreter, the checks of TLS
    /// turned off, downloads over plain HTTP, files anyone may change, and `rm -r` of a
    /// path made from a variable that may be empty. A script ignores a rule with a
    /// comment `runix:allow RULE`. Exit code 1 when one is at least as serious as
    /// --fail-on.
    Scripts {
        /// The project.
        #[arg(default_value = ".")]
        project: PathBuf,
        /// critical, high, medium, low, or never.
        #[arg(long, default_value = "high")]
        fail_on: String,
        /// Also written to this file in SARIF, for a `sarif:` step (or another tool): the
        /// server keeps them, and shows them.
        #[arg(long, value_name = "FILE")]
        sarif: Option<PathBuf>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// What is wrong, and right, with this machine (an agent's needs), the workflow of
    /// the project, a server (--server: version, token, services, clock) and a database
    /// (--database: PostgreSQL, migrations). It only reads. Exit code 1 on a problem.
    Doctor {
        /// A server to check (with RUNIX_TOKEN, or --token).
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        token: Option<String>,
        /// A database to check (or RUNIX_DATABASE_URL).
        #[arg(long)]
        database: Option<String>,
        /// Where the jobs would run here.
        #[arg(long, default_value = ".")]
        work: PathBuf,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Back up a RUNIX server: its database (every table, row by row) and its files
    /// (the artifacts, the key of the secrets, the key of the releases), into a folder.
    /// The server may keep running: the database is read as one snapshot. With the
    /// --bucket and the --bucket-replica of the server, what --data lacks is taken from
    /// them.
    Backup {
        /// The database (postgres://…, or RUNIX_DATABASE_URL).
        #[arg(long)]
        database: Option<String>,
        /// The folder of the server's files.
        #[arg(long, default_value = "runix-data")]
        data: PathBuf,
        /// The folder of the backup (new, or empty).
        #[arg(long)]
        output: PathBuf,
        #[command(flatten)]
        buckets: Buckets,
    },
    /// Restore a backup into a new server: an empty database (brought to the schema of
    /// this version first) and a folder of files without other keys.
    Restore {
        /// The database (postgres://…, or RUNIX_DATABASE_URL), empty.
        #[arg(long)]
        database: Option<String>,
        /// The folder of the server's files.
        #[arg(long, default_value = "runix-data")]
        data: PathBuf,
        /// The folder of the backup.
        #[arg(long)]
        input: PathBuf,
        /// Only check the backup, restore nothing (no database needed): each file
        /// against its SHA256SUMS, each table against the rows its manifest announces,
        /// each artifact file against its SHA-256. A restore checks it first anyway.
        #[arg(long)]
        check: bool,
    },
    /// The audit trail of a RUNIX server: every action (what changes something), who
    /// did it (the name of the token, never the token), from where, what and on what,
    /// and the answer; narrowed by time, actor and action, or exported.
    Audit {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// How many actions, the newest: 50 by default, every one in an export.
        #[arg(long)]
        limit: Option<usize>,
        /// From this moment on: a date (2026-12-01), a time (2026-12-01T09:00:00Z), or
        /// how long ago (7d, 12h).
        #[arg(long)]
        since: Option<String>,
        /// Before this moment (the same forms).
        #[arg(long)]
        until: Option<String>,
        /// Only this actor (`token:ci-bot`, `web:alice`, `webhook`…).
        #[arg(long)]
        actor: Option<String>,
        /// Only this action (`token.revoke`, `secret.set`, `pipeline.create`…).
        #[arg(long)]
        action: Option<String>,
        /// Only what is about this project (`acme/app`).
        #[arg(long)]
        project: Option<String>,
        /// `text`, `json`, or an export, the oldest first: `csv` or `jsonl`.
        #[arg(long, default_value = "text")]
        format: String,
        /// As JSON (the same as `--format json`).
        #[arg(long)]
        json: bool,
    },
    /// Runner cost and efficiency over a period, from the pipelines of a server: the
    /// machine time used by runner and by machine, how long the jobs waited for a
    /// machine once they could start (median, 90th percentile, the longest), and the
    /// capacity lost on jobs that failed, ran out of time or were cancelled. With
    /// --rate, the estimated cost: RUNIX knows no price, the rates are yours.
    Efficiency {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// From this moment on: a date (2026-12-01), a time (2026-12-01T09:00:00Z), or
        /// how long ago (7d, 12h).
        #[arg(long, default_value = "7d")]
        since: String,
        /// Before this moment (the same forms); now by default.
        #[arg(long)]
        until: Option<String>,
        /// The cost of a minute of a runner: `linux=0.008`, `macos=0.08` (a runner is
        /// matched by its whole name, else by its first word). Repeatable.
        #[arg(long = "rate")]
        rates: Vec<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// What would make the pipelines of a server faster, read from how the last ones
    /// went: a job slower since a commit, one that waits for another for nothing, cells
    /// of a matrix that never fail alone, dependencies downloaded at each run, jobs that
    /// wait for a machine. What saves the most first.
    Advise {
        /// Of this project only (acme/app).
        #[arg(long)]
        project: Option<String>,
        /// From the pipelines of this branch only.
        #[arg(long)]
        branch: Option<String>,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// How a period went, from what a server keeps: the pipelines that passed, failed
    /// or were cancelled and how long they took (median, 90th percentile), the same job
    /// by job, and the deliveries (releases made and published, deployments, their
    /// failures, rollbacks), for one branch or all of them; --against compares with the
    /// period before or with another branch.
    Analytics {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// From this moment on: a date (2026-12-01), a time (2026-12-01T09:00:00Z), or
        /// how long ago (7d, 12h).
        #[arg(long, default_value = "7d")]
        since: String,
        /// Before this moment (the same forms); now by default.
        #[arg(long)]
        until: Option<String>,
        /// Only the pipelines of this branch.
        #[arg(long)]
        branch: Option<String>,
        /// Compared with `previous` (the period before, of the same length) or with
        /// `branch:NAME` (the same period, on that branch).
        #[arg(long)]
        against: Option<String>,
        /// Compared by branch, commit, project, organisation, runner (the agent that ran
        /// each job), platform (the system it ran on), job (of the workflow) or
        /// environment (the pipelines of its deployments): each group's pipelines, their
        /// share that passed and how long they took, and its jobs, their failure rate,
        /// how long they ran and waited for a machine.
        #[arg(long, conflicts_with = "against")]
        by: Option<String>,
        /// As JSON (with --against: `current` and `against`; with --by: `report`, `by`
        /// and `groups`).
        #[arg(long)]
        json: bool,
    },
    /// The toolchains this machine keeps for its jobs (`toolchains:`), with their size and
    /// when a job last used them (in ~/.cache/runix/toolchains, or RUNIX_TOOLCHAINS).
    #[command(args_conflicts_with_subcommands = true)]
    Toolchains {
        #[command(subcommand)]
        command: Option<ToolchainsCommand>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// How the caches of the jobs did over a period, from the pipelines of a server:
    /// how often each job that keeps a cache was reused (on its machine, or from
    /// another one through the server), the machine time that saved, what made it run
    /// anyway (no earlier result, its steps or its inputs changed, an expired result),
    /// the input files that invalidate the caches the most, and what keeps a job that
    /// is rarely reused from being reused. `runix cache inspect`: the cache of this
    /// project, here.
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Cache {
        #[command(subcommand)]
        command: Option<CacheCommand>,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: Option<String>,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// From this moment on: a date (2026-12-01), a time (2026-12-01T09:00:00Z), or
        /// how long ago (7d, 12h).
        #[arg(long, default_value = "7d")]
        since: String,
        /// Before this moment (the same forms); now by default.
        #[arg(long)]
        until: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// RUNIX on Kubernetes: the manifests of a server and its agents.
    Kubernetes {
        #[command(subcommand)]
        command: KubernetesCommand,
    },
    /// The state of a RUNIX server: every service checked (database, artifact store,
    /// secrets, agents) and the alerts in force. Fails when a service is down or an
    /// alert is critical.
    Status {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// The state as JSON.
        #[arg(long)]
        json: bool,
    },
    /// The alerts of a server: what is wrong now with it, its machines and its queue,
    /// since when and who is on it; with --all, those that are over too, the latest
    /// first. Fails when one is critical.
    Alerts {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// Those that are over too.
        #[arg(long, conflicts_with = "acknowledge")]
        all: bool,
        /// Say that you are on it: its number.
        #[arg(long, value_name = "ALERT")]
        acknowledge: Option<u64>,
        /// With --acknowledge: what is being done.
        #[arg(long, requires = "acknowledge")]
        note: Option<String>,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
    },
    /// The schedules of `trigger: cron:` a server keeps, by repository and branch (those
    /// of the last push to the branch): their next minute, and what the last started.
    Schedules {
        /// Of this repository (or project) only.
        #[arg(long)]
        repository: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// What changes on a server, as it happens (a WebSocket): pipelines made and their
    /// outcomes, jobs and their states, the agents, and with --logs the lines of the
    /// logs. With --pipeline, until that pipeline ends; its exit code is then that of
    /// the pipeline (0 passed, 1 failed, 3 waiting for an approval).
    Events {
        /// Only this pipeline.
        #[arg(long)]
        pipeline: Option<u64>,
        /// The lines of the logs of the jobs too.
        #[arg(long)]
        logs: bool,
        /// Each event as a line of JSON, as the server sends it.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The tests of the last run that had test reports, and their memory across runs:
    /// failed tests, the slowest, flaky tests (passed and failed on the same commit),
    /// duration regressions.
    Tests {
        /// How many runs to look back on.
        #[arg(long, default_value_t = 20)]
        runs: usize,
        /// The tests of the pipelines of a RUNIX server instead of this project's runs.
        #[arg(long)]
        server: Option<String>,
        /// With --server: only the pipelines of this branch.
        #[arg(long)]
        branch: Option<String>,
        /// With --server: only the jobs run by this agent.
        #[arg(long)]
        runner: Option<String>,
        /// With --server: only the jobs run on this system (linux, macos…).
        #[arg(long)]
        platform: Option<String>,
        /// With --server: the token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// Only the names of the tests to run first, one per line (for a test runner):
        /// those that failed lately and the new ones, the most likely to fail first.
        #[arg(long)]
        first: bool,
    },
    /// How what the jobs measured (`measures:` steps: benchmarks, load tests) changed over
    /// the runs of each branch, the worst change first: a job that is a little slower each
    /// time is never much slower than its last runs.
    Measures {
        /// Of these projects only (`acme/app`, `acme/*`).
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        job: Option<String>,
        /// Only those whose name has this in it.
        #[arg(long)]
        name: Option<String>,
        /// Over how many of the last runs of each job.
        #[arg(long, default_value_t = 50)]
        runs: usize,
        /// As the server gives them, each with its runs.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Releases: a version made from a pipeline that is done, with its notes, the
    /// checksums of its files and its provenance; draft, published, unpublished.
    Release {
        #[command(subcommand)]
        command: ReleaseCommand,
    },
    /// Plugins: steps a workflow names (`plugin: NAME`), in .runix/plugins of the
    /// project, then in the folders of RUNIX_PLUGIN_PATH on this machine.
    Plugin {
        #[command(subcommand)]
        command: PluginCommand,
    },
    /// Generic packages: any file under a package and a version, put into a server
    /// (`push`), fetched and checked (`pull`), listed.
    Package {
        #[command(subcommand)]
        command: PackageCommand,
    },
    /// The named tokens of a server and their roles (owner, admin, maintainer,
    /// developer, viewer, runner-admin, security-admin, runner): made, listed, revoked.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Invitations to a server: a code of a role (and its projects) that the person
    /// invited takes once for a named token of their own.
    Invite {
        #[command(subcommand)]
        command: InviteCommand,
    },
    /// The teams of a server: a role and its projects, which the tokens of their members
    /// take, whatever they become.
    Team {
        #[command(subcommand)]
        command: TeamCommand,
    },
    /// The projects of a server: each made from its repository and named by its path
    /// (`acme/app`), the name tokens, teams and secrets are restricted to; in its
    /// organisation before its first pipeline.
    Project {
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// The organisations of a server: the owners of the projects of its pipelines, their
    /// jobs running and those waiting for their quota (`runix server --quota`).
    Org {
        #[command(subcommand)]
        command: OrgCommand,
    },
    /// The security policies of a server, changed while it runs and kept over a restart:
    /// what a release needs, the jobs of forks, the badges.
    Policy {
        #[command(subcommand)]
        command: PolicyCommand,
    },
    /// The environments of a server (staging, production…): how a release is deployed
    /// there, and their journal.
    Env {
        #[command(subcommand)]
        command: EnvCommand,
    },
    /// Deploy a release to an environment of a server: a real pipeline cut by its
    /// strategy, rolled back by itself when it fails if the environment says so.
    Deploy {
        /// The version of the release.
        version: String,
        /// The environment, which says how: at once, rolling, blue/green or canary
        /// (`runix env set ENV --strategy canary`).
        #[arg(long, visible_alias = "env")]
        to: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
        /// Follow it to its end (exit code 0 when it succeeded).
        #[arg(long)]
        wait: bool,
    },
    /// Monorepo: the packages the changes since a Git reference touch (directly, or
    /// through what depends on them), or the graph of the packages.
    Affected {
        /// The Git reference to compare with (a commit, a branch, a tag).
        #[arg(long, default_value = "HEAD")]
        since: String,
        /// The packages and their dependencies only.
        #[arg(long)]
        graph: bool,
        #[arg(long)]
        json: bool,
    },
    /// The catalogue of the Linux images of RUNIX, each ready for one kind of job (Rust,
    /// Node.js, Python, Go, Java, C++, .NET, Swift, tests, security…): built here, on the
    /// official images, for the `container:` of a job and for the machines of a lab.
    #[command(visible_alias = "image")]
    Images {
        #[command(subcommand)]
        command: ImagesCommand,
    },
    /// RUNIX LAB: a whole CI on this computer, to try, to break and to measure.
    Lab {
        #[command(subcommand)]
        command: LabCommand,
    },
    /// The secrets of a RUNIX server: encrypted there, given only to the jobs that name
    /// them, masked in the logs.
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Run a RUNIX server: agents register with it and take its jobs; pipelines are
    /// submitted to it. The token comes from RUNIX_TOKEN (at least 16 characters).
    #[command(args_conflicts_with_subcommands = true)]
    Server {
        #[command(subcommand)]
        action: Option<ServerCommand>,
        /// The address to listen on.
        #[arg(long, default_value = "127.0.0.1:7878")]
        listen: String,
        /// Seconds without news after which an agent is lost and its jobs go back to
        /// the queue (when their retry allows it).
        #[arg(long, default_value_t = 30)]
        offline_after: u64,
        /// How often each agent renews its secret, between two jobs: 24h, 7d…, or
        /// `never`. The one it renewed is refused once it used the new one.
        #[arg(long, default_value = "24h")]
        renew_agent_credentials: String,
        /// Serve HTTPS with this certificate chain (PEM, the server's first), its key in
        /// --tls-key.
        #[arg(long, requires = "tls_key", value_name = "PEM")]
        tls_cert: Option<PathBuf>,
        /// The private key of --tls-cert (PEM).
        #[arg(long, requires = "tls_cert", value_name = "PEM")]
        tls_key: Option<PathBuf>,
        /// Mutual TLS for the agents: every request of their protocol presents a
        /// certificate signed by this authority (PEM), or is refused, whatever secret
        /// it holds (with --tls-cert).
        #[arg(long, requires = "tls_cert", value_name = "PEM")]
        agent_ca: Option<PathBuf>,
        /// The token (better: RUNIX_TOKEN, which stays out of the list of processes).
        #[arg(long)]
        token: Option<String>,
        /// A PostgreSQL database (postgres://…, or RUNIX_DATABASE_URL) that keeps the
        /// agents, the pipelines and their logs across restarts. Without it, the state
        /// is in memory only.
        #[arg(long)]
        database: Option<String>,
        /// The secret shared with the Git forge that signs its webhooks (GitHub, Gitea,
        /// Forgejo, Bitbucket), or that GitLab sends as its secret token (better: RUNIX_WEBHOOK_SECRET). A push then starts
        /// the pipeline of the repository: point the forge at /api/v1/hooks/git.
        #[arg(long)]
        webhook_secret: Option<String>,
        /// Where the server keeps its files (the artifacts).
        #[arg(long, default_value = "runix-data")]
        data: PathBuf,
        /// RUNIX LAB: allow faults to be injected (`runix lab fault …`). Never on a
        /// server that runs real work.
        #[arg(long)]
        lab: bool,
        /// Run as a node of a cluster on the database (--database): one node leads and
        /// serves, the others stand by and take over when it dies. The nodes share
        /// their --data folder (the artifacts and the key of the secrets).
        #[arg(long)]
        node: Option<String>,
        /// With --node: the address the agents and the other nodes reach this node at
        /// (by default http://LISTEN).
        #[arg(long)]
        advertise: Option<String>,
        /// Requests per second one client address, or one agent, may make, on average
        /// (twice as many at once); beyond, 429. 0: no limit.
        #[arg(long, default_value_t = 200)]
        rate_limit: u32,
        /// Failed authentications in a minute after which an address is locked out
        /// until the minute ends. 0: never.
        #[arg(long, default_value_t = 20)]
        auth_failures: u32,
        /// How long the artifacts are kept when their step does not say (`expire_in:`):
        /// 30d, 12h…, or `never`.
        #[arg(long, default_value = "30d")]
        artifact_retention: String,
        /// The most the artifacts may take (e.g. 50GB): beyond, the oldest expire first.
        /// The files of the releases are always kept.
        #[arg(long)]
        artifact_quota: Option<String>,
        /// How long an archive of folders a job keeps (`cache: cargo`, or `directories`) stays on
        /// the server once no job used it: 30d, 12h…, or `never`.
        #[arg(long, default_value = "30d")]
        cache_retention: String,
        /// The most the archives of folders of a repository may take on the server (e.g.
        /// 5GB): beyond, the one unused the longest goes first.
        #[arg(long)]
        cache_quota: Option<String>,
        /// How long the actions of the audit trail are kept: 365d, 90d…, or `never`
        /// (they are then kept forever).
        #[arg(long, default_value = "never")]
        audit_retention: String,
        /// How long the pipelines are kept once they ended, with all they hold: 365d, 90d… (a
        /// day or more), or `never` (they are then kept forever). Those that still serve
        /// stay: of a release, of what an environment runs, the last of each branch.
        #[arg(long, default_value = "never")]
        pipeline_retention: String,
        /// How long the logs of the jobs are kept once their pipeline ended: 90d… (a day or
        /// more), or `never` (they are then kept as long as it).
        #[arg(long, default_value = "never")]
        log_retention: String,
        /// A backup of the server itself in this folder, every --backup-every, while it
        /// runs: its database and its files, as `runix backup`, checked once written
        /// (`runix restore --check`). On another disk, it survives this one. Needs a
        /// database; in a cluster, the leader makes them.
        #[arg(long, value_name = "DIR")]
        backup_dir: Option<PathBuf>,
        /// How often: 24h, 6h… A server started again counts from its last backup.
        #[arg(long, default_value = "24h", requires = "backup_dir")]
        backup_every: String,
        /// How many of these backups are kept: beyond, the oldest go once a new one is
        /// there.
        #[arg(long, default_value_t = 7, requires = "backup_dir", value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        backup_keep: u32,
        /// What the audit trail keeps of the address of each action: `full`, `masked`
        /// (its network: /24, /48) or `none`.
        #[arg(long, default_value = "full")]
        audit_addresses: String,
        /// The proxies in front of the server (nginx, HAProxy, a load balancer…), by address
        /// or network (`127.0.0.1,10.0.0.0/8`): the address of who asks is then the one
        /// their `X-Forwarded-For` gives, for the limits of each address and the audit
        /// trail. Nobody else is believed.
        #[arg(
            long,
            default_value = "",
            hide_default_value = true,
            value_name = "ADDRESSES"
        )]
        trusted_proxies: String,
        /// An OpenTelemetry collector the traces of the pipelines go to, over OTLP/HTTP
        /// (e.g. http://localhost:4318; or OTEL_EXPORTER_OTLP_TRACES_ENDPOINT, or
        /// OTEL_EXPORTER_OTLP_ENDPOINT).
        #[arg(long)]
        otlp_endpoint: Option<String>,
        /// Policy: a release is published only with an SBOM (CycloneDX or SPDX, in JSON)
        /// among the artifacts of its pipeline.
        #[arg(long)]
        require_sbom: bool,
        /// Policy: a release is not published with a known vulnerability at or above this
        /// level (critical, high, medium, low), checked against OSV from its SBOM.
        #[arg(long)]
        block_vulnerabilities: Option<String>,
        /// Policy: nor with a finding at or above this level (critical, high, medium, low)
        /// in the analysis of its code (`sarif:` steps), nor without one.
        #[arg(long, value_name = "LEVEL")]
        block_findings: Option<String>,
        /// The OSV API the vulnerabilities are checked against.
        #[arg(long, default_value = "https://api.osv.dev")]
        osv: String,
        /// How often the releases in service are checked again, under
        /// --block-vulnerabilities: those that run in an environment, and those published
        /// for less than 90 days.
        #[arg(long, value_name = "DURATION", default_value = "24h")]
        recheck_every: String,
        /// Policy: a release is not published when a credential of a known service was
        /// found in its files.
        #[arg(long)]
        block_leaks: bool,
        /// Policy: a release is published only when each package of its SBOM has one of
        /// these licences (SPDX ids: `MIT,Apache-2.0`; an `OR` needs one of its sides),
        /// as `runix sbom --licenses` writes them.
        #[arg(long, value_delimiter = ',', value_name = "IDS")]
        allow_licenses: Vec<String>,
        /// Policy: nor with a package under one of these licences (`GPL-3.0-only`).
        #[arg(long, value_delimiter = ',', value_name = "IDS")]
        deny_licenses: Vec<String>,
        /// Policy: nor unless its pipeline reported at least this many passing tests
        /// (`tests:` steps).
        #[arg(long, value_name = "N")]
        min_tests: Option<u64>,
        /// Policy: nor unless its pipeline covered this share of its lines, all its jobs
        /// together (`coverage:` steps), in percent.
        #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u8).range(1..=100))]
        min_coverage: Option<u8>,
        /// Policy: a runner is given jobs only when its machine has these capabilities
        /// (`docker,git`, as `runix agent status` names them); the others stay
        /// registered, not compliant, and take no job.
        #[arg(long, value_delimiter = ',', value_name = "CAPABILITIES")]
        runner_capabilities: Vec<String>,
        /// Policy: nor unless its agent is at least this version (`0.2.0`).
        #[arg(long, value_name = "VERSION")]
        min_agent_version: Option<String>,
        /// Policy: the jobs whose ids match one of these patterns (`test*,lint`; `*` for
        /// any characters) get no network, whatever their workflow says.
        #[arg(long, value_delimiter = ',', value_name = "PATTERNS")]
        offline_jobs: Vec<String>,
        /// Policy: an artifact is served, and a release holding it published, only
        /// when the signature the server made of it when it received it still holds
        /// (an artifact kept before, or changed since, is refused).
        #[arg(long)]
        require_signed_artifacts: bool,
        /// Policy: the jobs of a pull request from a fork run only in a container
        /// (`container:`); the others are not run. (A fork is never given a secret.)
        #[arg(long)]
        isolate_forks: bool,
        /// Policy: the pipeline of a pull request from a fork waits, none of its jobs
        /// run, until someone with the `approve` permission approves it (`runix pipeline
        /// approve ID`).
        #[arg(long)]
        approve_forks: bool,
        /// Policy: the network of the jobs of a pull request from a fork, whatever
        /// their workflow says: `none`, or `restricted` to the hosts of --fork-hosts
        /// only (their own `hosts` are not used).
        #[arg(long, value_name = "none|restricted")]
        fork_network: Option<String>,
        /// With --fork-network restricted: the only hosts the jobs of a fork may reach
        /// (`github.com,*.crates.io`).
        #[arg(long, value_delimiter = ',', value_name = "HOSTS")]
        fork_hosts: Vec<String>,
        /// Policy: the most jobs of an organisation (the owner of the projects of their
        /// pipelines) that run at once: `acme=4`, or `*=8` for every organisation without
        /// a quota of its own (repeatable). The others wait, and say why.
        #[arg(long = "quota", value_name = "ORGANISATION=JOBS", value_parser = runix_api::Quota::parse)]
        quotas: Vec<runix_api::Quota>,
        /// The badges of the branches (`/badge.svg?branch=main`) are served to
        /// everybody, without a token: for a public repository.
        #[arg(long)]
        public_badges: bool,
        /// Policy: the hashes the files of the artifacts get beside their SHA-256,
        /// computed by the server from the bytes it holds: sha512, sha3-256, blake3
        /// (comma-separated). Given with each file, its downloads and the archives.
        #[arg(long, value_name = "HASH,…", value_delimiter = ',')]
        artifact_hashes: Vec<runix_artifacts::Hash>,
        /// A token of the Git forge allowed to set commit statuses (better:
        /// RUNIX_FORGE_TOKEN): the pipelines started by its webhooks report their state
        /// on their commit, and on their pull request.
        #[arg(long)]
        forge_token: Option<String>,
        /// The address of this server as people reach it, for the link of a status.
        #[arg(long)]
        public_url: Option<String>,
        /// How the provenance of what this server builds names it: an address of yours
        /// that does not change (`https://acme.example/builder`). Its --public-url when
        /// absent, or else its key. Whoever checks a provenance compares it.
        #[arg(long, value_name = "URI")]
        builder_id: Option<String>,
        /// Where notifications go: a YAML file of channels (webhook, slack, discord,
        /// teams, matrix), each with its events, pipelines, branches, environments.
        #[arg(long)]
        notify: Option<PathBuf>,
        /// Sign in to the web interface with an identity provider too (OpenID
        /// Connect): its issuer. Needs --oidc-client-id, --oidc-allow and --public-url
        /// (the provider sends people back to PUBLIC_URL/login/oidc/callback). The
        /// secret of a confidential client: RUNIX_OIDC_CLIENT_SECRET.
        #[arg(long, requires_all = ["oidc_client_id", "oidc_allow", "public_url"])]
        oidc_issuer: Option<String>,
        /// This server as a client of the identity provider.
        #[arg(long, requires = "oidc_issuer")]
        oidc_client_id: Option<String>,
        /// Who may sign in with the identity provider: an email address the provider
        /// verified, or every address of a domain (`@acme.com`). Repeatable.
        #[arg(long, requires = "oidc_issuer")]
        oidc_allow: Vec<String>,
        /// The role of those who sign in with the identity provider.
        #[arg(long, default_value = "viewer", requires = "oidc_issuer")]
        oidc_role: String,
        /// Sign in to the web interface with GitHub too (OAuth2): the client ID of an
        /// OAuth App whose callback is PUBLIC_URL/login/github/callback. Needs
        /// --github-allow, --public-url and its secret in RUNIX_GITHUB_CLIENT_SECRET.
        #[arg(long, requires_all = ["github_allow", "public_url"])]
        github_client_id: Option<String>,
        /// Who may sign in with GitHub: a GitHub login, an address GitHub verified, or
        /// every verified address of a domain (`@acme.com`). Repeatable.
        #[arg(long, requires = "github_client_id")]
        github_allow: Vec<String>,
        /// The role of those who sign in with GitHub.
        #[arg(long, default_value = "viewer", requires = "github_client_id")]
        github_role: String,
        /// A GitHub Enterprise Server instead of github.com: its address
        /// (`https://github.acme.com`); its API is URL/api/v3 unless --github-api-url.
        #[arg(long, requires = "github_client_id")]
        github_url: Option<String>,
        /// The API of GitHub, when it is not where it usually is.
        #[arg(long, requires = "github_client_id")]
        github_api_url: Option<String>,
        #[command(flatten)]
        buckets: Buckets,
        /// How often every copy of the files kept (in --data, the bucket and its
        /// replicas) is read again and checked, slowly, while the server runs; those
        /// damaged or missing are put back from a sound one. 30d, 7d…, or 0 for never.
        #[arg(long, default_value = "30d")]
        store_check_every: String,
        /// The most that check reads in a second (e.g. 50MB).
        #[arg(long, default_value = "10MB")]
        store_check_rate: String,
        /// An assistant that explains failed jobs (optional): the base of a chat
        /// completions API, such as a local model server
        /// (`http://127.0.0.1:11434/v1`). Its key, if it needs one: RUNIX_ASSISTANT_KEY.
        #[arg(long, requires = "assistant_model")]
        assistant_url: Option<String>,
        /// The model it runs.
        #[arg(long, requires = "assistant_url")]
        assistant_model: Option<String>,
        /// Policy: the last lines of a log the assistant is sent (the secrets of the job
        /// masked).
        #[arg(long, default_value_t = runix_api::ASSISTANT_LINES)]
        assistant_lines: usize,
        /// Policy: the assistant is sent the whole log of a job, not only its last lines.
        #[arg(long)]
        assistant_full_logs: bool,
        /// Policy: what the assistant may be asked about, and so what it is sent, among
        /// `failures` (why a job failed), `pipelines` (a summary of a pipeline or a pull
        /// request: no line of a log), `releases` and `workflows` (write one).
        #[arg(long, value_delimiter = ',', default_value = "failures")]
        assistant_about: Vec<runix_api::AssistantAbout>,
        /// The other RUNIX the `federate` steps of the jobs may run pipelines on, and
        /// for which repositories: a file of peers, their tokens in the environment
        /// variables it names.
        #[arg(long)]
        peers: Option<PathBuf>,
        /// What opens the private repositories over HTTPS, by the start of their
        /// address: a file of credentials, their tokens in the environment variables it
        /// names. The server reads their workflows with them, their jobs clone with them.
        #[arg(long)]
        git_credentials: Option<PathBuf>,
        /// How the server writes its log on the standard error: `text`, or `json` (one
        /// object a line: its time, level, target, message and fields).
        #[arg(long, default_value = "text")]
        log_format: String,
        /// What the log keeps: `error`, `warn`, `info`, `debug` (with the traffic of the
        /// agents and of the monitoring), `trace`, or directives (`info,runix::http=warn`);
        /// or RUNIX_LOG.
        #[arg(long)]
        log_level: Option<String>,
        /// The log in this file, instead of the standard error. Once it is full
        /// (--log-rotate) it becomes FILE.1, the one before FILE.2…
        #[arg(long, value_name = "FILE")]
        log_file: Option<PathBuf>,
        /// The most the file of the log holds before a new one is begun.
        #[arg(long, default_value = "100MB", requires = "log_file")]
        log_rotate: String,
        /// How many full ones are kept.
        #[arg(long, default_value_t = 9, requires = "log_file")]
        log_keep: usize,
    },
}

#[derive(Subcommand)]
enum KubernetesCommand {
    /// The manifests of a server and its agents, for `kubectl apply -f -`: the server
    /// (one replica, its files on a volume of its own, behind the service `runix`), the
    /// agents (named after their pods, joining it through the service), each container
    /// as the user of the image, without privileges, on a read-only root filesystem,
    /// within limits. The token is a secret made apart: `kubectl create secret generic
    /// runix --namespace runix --from-literal=token=...`.
    Manifests {
        /// The namespace of RUNIX.
        #[arg(long, default_value = "runix")]
        namespace: String,
        /// The image of RUNIX with its tag (built from its Dockerfile).
        #[arg(long, default_value = concat!("runix:", env!("CARGO_PKG_VERSION")))]
        image: String,
        /// The image of the agents, when it is not the same: one whose jobs find a C
        /// compiler (`docker build --target agent`), or what else they need.
        #[arg(long, value_name = "IMAGE")]
        agent_image: Option<String>,
        /// The secret whose key `token` is the token of the server.
        #[arg(long, default_value = "runix")]
        secret: String,
        /// The secret whose key `url` is the address of a PostgreSQL database, that
        /// keeps the state of the server across restarts.
        #[arg(long)]
        database_secret: Option<String>,
        /// The size of the volume of the server (its artifacts).
        #[arg(long, default_value = "10Gi")]
        storage: String,
        /// How many agents.
        #[arg(long, default_value_t = 2)]
        agents: u32,
        /// The jobs each agent runs at once.
        #[arg(long, default_value_t = 1)]
        capacity: u32,
        /// The CPUs each agent may use.
        #[arg(long, default_value = "2")]
        agent_cpu: String,
        /// The memory each agent may use.
        #[arg(long, default_value = "4Gi")]
        agent_memory: String,
    },
}

#[derive(Subcommand)]
enum ServerCommand {
    /// The log of a running server, its own events (the database that fails, a forge
    /// that refuses a status, a node that takes the lead…), the last 1000 it kept at its
    /// `--log-level`. Needs the `admin` permission.
    Logs {
        /// Each line after when it was written.
        #[arg(long)]
        timestamps: bool,
        /// Only the lines of this level or worse: error, warning, info or debug.
        #[arg(long)]
        level: Option<String>,
        /// Each line as a JSON object, one a line (JSON Lines).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Upgrade the database of a server to this version of RUNIX: say which migrations
    /// are missing, back the server up (with its --bucket and --bucket-replica, what
    /// --data lacks is taken from them), apply them. Refused on a database a later RUNIX
    /// wrote, and while a server is connected to it.
    Upgrade {
        /// The database (postgres://…, or RUNIX_DATABASE_URL).
        #[arg(long)]
        database: Option<String>,
        /// The folder of the server's files, backed up with the database.
        #[arg(long, default_value = "runix-data")]
        data: PathBuf,
        /// The folder of the backup made first (new, or empty).
        #[arg(long, required_unless_present_any = ["no_backup", "check"], conflicts_with = "no_backup")]
        backup: Option<PathBuf>,
        /// Upgrade without a backup.
        #[arg(long)]
        no_backup: bool,
        /// Only say what would be done.
        #[arg(long)]
        check: bool,
        #[command(flatten)]
        buckets: Buckets,
    },
    /// Install the server as a service of this machine, started with it and again when
    /// it stops: a unit of systemd on Linux (of the user; of the system with --system),
    /// a LaunchAgent of launchd on a Mac, a service on Windows (from a terminal opened as
    /// administrator). Its token (RUNIX_TOKEN) and, when they are
    /// set, RUNIX_DATABASE_URL and the other secrets of the server go in a file only you
    /// read; the other options of `runix server` come after `--`.
    Install {
        /// The address to listen on.
        #[arg(long, default_value = "127.0.0.1:7878")]
        listen: String,
        /// Its folder (by default ~/.local/share/runix, ~/Library/Application
        /// Support/RUNIX on a Mac, C:\ProgramData\RUNIX\server\work on Windows,
        /// /var/lib/runix with --system).
        #[arg(long)]
        data: Option<PathBuf>,
        /// A service of the system (Linux, as root) rather than of the user.
        #[arg(long)]
        system: bool,
        /// Start it now.
        #[arg(long)]
        start: bool,
        /// The other options of `runix server`, e.g. -- --artifact-retention 7d.
        #[arg(last = true)]
        options: Vec<String>,
    },
    /// Start the service of the server installed here (`runix server install`).
    Start {
        /// The service of the system (Linux, as root).
        #[arg(long)]
        system: bool,
    },
    /// Stop the service of the server installed here: it stays installed, and starts
    /// again with its machine.
    Stop {
        /// The service of the system (Linux, as root).
        #[arg(long)]
        system: bool,
    },
    /// The service of the server installed here: its state, its address, and the
    /// health of the server it runs (every service checked, the alerts), asked with its
    /// own token. Fails when no server is installed or it is not healthy.
    Status {
        /// The service of the system (Linux, as root).
        #[arg(long)]
        system: bool,
    },
    /// Stop the service of the server and remove it (its folder and its database stay).
    Uninstall {
        /// The service of the system (Linux, as root).
        #[arg(long)]
        system: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum ArtifactsCommand {
    /// Inside a job, from the script of one of its steps: keeps a file or a folder as an
    /// artifact of the job, once the step ends, as the step `artifact:` of the workflow
    /// does. It writes `NAME=PATH` in the file `$RUNIX_ARTIFACTS`, which a script can do
    /// itself where the command `runix` is not there (a container).
    Upload {
        /// The files or the folders, each an artifact.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// The name of the artifact (that of the file or the folder by default).
        #[arg(long)]
        name: Option<String>,
    },
    /// The artifacts the jobs kept, the newest pipeline first: pipeline, job, name,
    /// files, size, project, branch, commit.
    List {
        /// Only those of this project (`owner/name`).
        #[arg(long)]
        project: Option<String>,
        /// Only those of the pipelines of this branch.
        #[arg(long)]
        branch: Option<String>,
        /// Only those of the pipelines of this name.
        #[arg(long)]
        pipeline: Option<String>,
        /// Only the artifacts of this name.
        #[arg(long)]
        name: Option<String>,
        /// This page of the list, from 1.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        page: Option<u32>,
        /// How many a page holds (100 at most; 30 by default).
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100))]
        per_page: Option<u32>,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Reconcile the artifact store with the database: each file the pipelines, the
    /// releases, the registries and the kept folders reference, every copy of it (in the
    /// folder of the server, its bucket, the replicas) read again and checked against its
    /// digest; those missing or damaged, with what uses them; the files nothing
    /// references. Exit code 1 when one is missing or damaged. Needs `admin`.
    Check {
        /// Put back each copy missing or damaged from a sound one. The archives of
        /// folders no copy can give back are forgotten: the next jobs make them again.
        /// Exit code 1 when something cannot be put back.
        #[arg(long)]
        repair: bool,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// Collect now (the server does every ten minutes): expire what is due, delete the
    /// files nothing references any more.
    Collect {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// The provenance of the artifacts of a pipeline that passed, signed by the server:
    /// where they come from, for `runix verify` or cosign to check later without it.
    Provenance {
        /// The pipeline.
        #[arg(long)]
        pipeline: u64,
        /// `sigstore` (a bundle, for cosign) or `dsse` (an in-toto line).
        #[arg(long, default_value = "sigstore")]
        format: String,
        /// Where to write it; the standard output when absent.
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// Download the artifacts a job kept, or one of them: each file into
    /// DIR/ARTIFACT/PATH, checked against the SHA-256 the server recorded when it
    /// received it, never written outside DIR.
    Download {
        /// The pipeline.
        #[arg(long, required_unless_present = "latest", conflicts_with = "latest")]
        pipeline: Option<u64>,
        /// The job that kept them (with --latest: only a version this job kept).
        #[arg(long, required_unless_present = "latest")]
        job: Option<String>,
        /// Only this artifact.
        #[arg(long)]
        artifact: Option<String>,
        /// The newest version of --artifact, kept by a job that passed, of the
        /// pipelines the token reaches (of --branch, of --project).
        #[arg(long, requires = "artifact")]
        latest: bool,
        /// With --latest: of this branch.
        #[arg(long, requires = "latest")]
        branch: Option<String>,
        /// With --latest: of this project (owner/name).
        #[arg(long, requires = "latest")]
        project: Option<String>,
        /// Where to put them.
        #[arg(long, default_value = ".")]
        to: PathBuf,
        /// What was downloaded, as JSON.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Download the artifacts of a pipeline (of a job, of a name) as one archive, ZIP
    /// or TAR.GZ: each file at JOB/ARTIFACT/PATH and a SHA256SUMS beside them. The
    /// archive is checked, file by file, against its SHA256SUMS before it takes its
    /// place.
    Archive {
        /// The pipeline.
        #[arg(long)]
        pipeline: u64,
        /// Only the artifacts of this job.
        #[arg(long)]
        job: Option<String>,
        /// Only the artifacts of this name.
        #[arg(long)]
        artifact: Option<String>,
        /// The archive to write: its format follows its extension (.zip, .tar,
        /// .tar.gz, .tgz); by default pipeline-ID-artifacts.zip.
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Checks the signature the server made of an artifact when it received it
    /// (repository, commit, pipeline, job, files), against a key you trust, and that
    /// the files given are files of it, byte for byte. Exit code 1 otherwise.
    Verify {
        /// The pipeline.
        #[arg(long)]
        pipeline: u64,
        /// The job that kept it.
        #[arg(long)]
        job: String,
        /// The artifact.
        #[arg(long)]
        artifact: String,
        /// The public key to check with: in hexadecimal, or a file that holds it
        /// (`runix release key`).
        #[arg(long)]
        key: Option<String>,
        /// Files to check against those of the artifact.
        files: Vec<PathBuf>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum SimulatorCommand {
    /// Join a server as a simulated machine.
    Run {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// A built-in profile (mac-mini, mac-pro, mac-intel, arm, tiny, small, medium, large,
        /// heavy) or a machine profile file.
        #[arg(long, default_value = "mac-mini")]
        profile: String,
        /// The registration token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// Jobs it plays at the same time.
        #[arg(long, default_value_t = 2)]
        capacity: usize,
        /// How long each step takes, in milliseconds.
        #[arg(long, default_value_t = 200)]
        step_ms: u64,
        /// The share of jobs that fail on purpose, from 0 to 1.
        #[arg(long, default_value_t = 0.0)]
        failure_rate: f64,
        /// The seed of the failures: the same seed, the same failures.
        #[arg(long, default_value_t = 0)]
        seed: u64,
    },
}

#[derive(Subcommand)]
pub(crate) enum ReleaseCommand {
    /// Make a release (a draft) from a pipeline of a server.
    Create {
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        pipeline: u64,
        /// MAJOR.MINOR.PATCH, e.g. 1.2.0 or v2.0.0-beta.1.
        #[arg(long)]
        version: String,
        /// The notes, from a file (written from the pipeline otherwise).
        #[arg(long)]
        notes_file: Option<PathBuf>,
        /// A simulated release, from a pipeline with simulated jobs: never published.
        #[arg(long)]
        simulated: bool,
        #[arg(long)]
        token: Option<String>,
    },
    /// Publish a draft (or an unpublished release).
    Publish {
        version: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Unpublish a published release: it stays, with its history.
    Unpublish {
        version: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The releases of a server.
    List {
        /// Only those that hold this package, named by their SBOM or locked by their
        /// commit, and where they run: `pkg:npm/chalk@5.6.1`, or `pkg:npm/chalk` for every
        /// version.
        #[arg(long, value_name = "PURL")]
        package: Option<String>,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// A release: its notes, its checksums (SHA256SUMS) and its provenance.
    Show {
        version: String,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Have the assistant of the server sum up a release, against the one before it (when
    /// the server has one, that may be asked about releases: `--assistant-about`).
    Summary {
        version: String,
        /// What the assistant was sent, after its summary.
        #[arg(long)]
        sent: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The public key the server signs its releases with (Ed25519): keep it, to check
    /// the releases with it later.
    Key {
        /// As a PEM file, for `runix verify`, cosign and openssl.
        #[arg(long)]
        pem: bool,
        /// Every key the server knows: the current one, those it had before (what they
        /// signed still holds), and those distrusted.
        #[arg(long, conflicts_with = "pem")]
        all: bool,
        /// A key the server had before it kept them: what it signed holds again (the
        /// `policies` permission).
        #[arg(long, value_name = "HEX", conflicts_with_all = ["pem", "all"])]
        trust_former: Option<String>,
        /// A key that was stolen: nothing it signed holds any more (the `policies`
        /// permission). The server must sign with another one first.
        #[arg(long, value_name = "HEX", conflicts_with_all = ["pem", "all", "trust_former"])]
        distrust: Option<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Check a published release: its signature (with the key given, or else the one
    /// the server says), and that the files given are files of the release, byte for
    /// byte. Exit code 0 when everything checks, 1 otherwise.
    Verify {
        version: String,
        /// The public key to check with: in hexadecimal, or a file that holds it.
        #[arg(long)]
        key: Option<String>,
        /// Files to check against the checksums of the release.
        files: Vec<PathBuf>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Two releases compared, the first before the second: their commits, tests, SBOM
    /// and environments, the files added, removed or changed (by SHA-256), the jobs
    /// whose result or tests differ, the tools whose version differs. In a clone that
    /// has both commits, the commits between them too.
    Compare {
        /// The release before.
        from: String,
        /// The release after.
        to: String,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Release lineage: where a release comes from, link by link (its commit, its
    /// pipeline, each job with its machine, tools and tests, each artifact and the
    /// signature of the server over it, its SBOM, its own signature) and where it went
    /// (its deployments, the environments it runs in), each link checked against what
    /// the server holds now. With --file, the releases a file belongs to. Exit code 1
    /// when a link is broken.
    Lineage {
        /// The version.
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        version: Option<String>,
        /// A file: the releases it is a file of, by its SHA-256.
        #[arg(long)]
        file: Option<PathBuf>,
        /// As JSON.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Simulates a release here: what it would be (provenance from Git, checksums of
    /// the files given), marked simulated; nothing is published.
    Simulate {
        /// The version it would have.
        #[arg(long, default_value = "0.0.0-simulated")]
        version: String,
        /// Files or folders to put in it.
        files: Vec<PathBuf>,
    },
}

/// Where the files of a server are kept beside its folder.
#[derive(clap::Args, Clone, Debug, Default)]
struct Buckets {
    /// The bucket of an S3-compatible object store (`https://HOST[:PORT]/BUCKET`) where
    /// the artifacts and the files of the registries are kept too: --data is then their
    /// cache, and the nodes of a cluster need not share their artifacts. Its keys:
    /// RUNIX_BUCKET_ACCESS_KEY and RUNIX_BUCKET_SECRET_KEY.
    #[arg(long)]
    bucket: Option<String>,
    /// The region of the bucket.
    #[arg(long, default_value = "us-east-1", requires = "bucket")]
    bucket_region: String,
    /// Another bucket, of another store, that is a replica of the first (repeatable):
    /// files go on being received and read when one of them does not answer, and it is
    /// sent what it missed once it does. The keys of the first replica:
    /// RUNIX_BUCKET_REPLICA_1_ACCESS_KEY and RUNIX_BUCKET_REPLICA_1_SECRET_KEY; of the
    /// second: RUNIX_BUCKET_REPLICA_2_…
    #[arg(long, value_name = "URL", requires = "bucket")]
    bucket_replica: Vec<String>,
    /// The region of the replicas: one for all, or one for each, in their order
    /// (us-east-1 by default).
    #[arg(long, value_name = "REGION", requires = "bucket_replica")]
    bucket_replica_region: Vec<String>,
}

impl Buckets {
    /// The variables of the keys of the replica `n`, from 1; of the bucket itself, 0.
    fn variables(n: usize) -> [String; 2] {
        let of = match n {
            0 => "RUNIX_BUCKET".to_owned(),
            n => format!("RUNIX_BUCKET_REPLICA_{n}"),
        };
        [format!("{of}_ACCESS_KEY"), format!("{of}_SECRET_KEY")]
    }

    /// The variables of all their keys.
    fn keys(&self) -> Vec<String> {
        let places = self.bucket.iter().chain(&self.bucket_replica).enumerate();
        places.flat_map(|(n, _)| Self::variables(n)).collect()
    }

    /// The bucket and its replicas, with their keys; none without `--bucket`.
    fn open(&self) -> Result<runix_artifacts::Copies, String> {
        let Some(first) = &self.bucket else {
            return Ok(runix_artifacts::Copies::default());
        };
        let open = |n: usize, option: &str, url: &str, region: &str| {
            let names = Self::variables(n);
            let [access, secret] = names
                .each_ref()
                .map(|v| std::env::var(v).unwrap_or_default());
            runix_artifacts::Bucket::new(url, region, &access, &secret)
                .map_err(|e| format!("{option}: {e} (its keys: {}, {})", names[0], names[1]))
        };
        let regions = &self.bucket_replica_region;
        if regions.len() > 1 && regions.len() != self.bucket_replica.len() {
            return Err(format!(
                "--bucket-replica-region: {} regions for {} replicas: one for all, or one for each",
                regions.len(),
                self.bucket_replica.len()
            ));
        }
        let bucket = open(0, "--bucket", first, &self.bucket_region)?;
        let mut urls = vec![bucket.url()];
        let mut replicas = Vec::new();
        for (i, url) in self.bucket_replica.iter().enumerate() {
            let region = regions.get(i).or(regions.first());
            let region = region.map_or("us-east-1", String::as_str);
            let replica = open(i + 1, &format!("--bucket-replica {url}"), url, region)?;
            if urls.contains(&replica.url()) {
                return Err(format!(
                    "--bucket-replica {}: given twice: a replica is another bucket",
                    replica.url()
                ));
            }
            urls.push(replica.url());
            replicas.push(replica);
        }
        Ok(runix_artifacts::Copies::new(bucket, replicas))
    }
}

/// What makes an environment a template of previews.
#[derive(clap::Args)]
pub(crate) struct PreviewArgs {
    /// Makes it a template of previews, one per pull request whose pipeline
    /// passes, at this address (`{number}` is the number of the pull request).
    #[arg(long)]
    preview_url: Option<String>,
    /// The command that destroys a preview (when its pull request is closed); with
    /// --plugin, the plugin does.
    #[arg(long, requires = "preview_url")]
    preview_destroy: Option<String>,
    /// A preview is destroyed by itself this long after it is deployed (72h…).
    #[arg(long, requires = "preview_url")]
    preview_expires: Option<String>,
    /// A service of each preview, a container of its own kept until the preview is
    /// destroyed: `NAME=IMAGE[,port=N][,env=KEY=VALUE]…[,ready=COMMAND]`
    /// (`db=postgres:16,port=5432,env=POSTGRES_PASSWORD=preview,ready=pg_isready`); its
    /// commands find it at `RUNIX_PREVIEW_{NAME}_HOST` and `_PORT`. Again for each.
    #[arg(
        long = "preview-service",
        value_name = "SERVICE",
        requires = "preview_url"
    )]
    preview_services: Vec<String>,
    /// The end-to-end tests of each preview: a command run against it once it is
    /// deployed and checked (its address in `RUNIX_WITH_URL`); the pull request is told
    /// what they said, and a preview whose tests fail stays deployed.
    #[arg(long, value_name = "COMMAND", requires = "preview_url")]
    preview_tests: Option<String>,
    /// The JUnit XML report (or folder of them) the end-to-end tests write: the pull
    /// request is told how many tests ran and which failed.
    #[arg(long, value_name = "PATH", requires = "preview_tests")]
    preview_report: Option<String>,
}

// Parsed once, then taken apart, as `Command`.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
pub(crate) enum EnvCommand {
    /// Create an environment, or change how it deploys.
    Set {
        name: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The command that deploys one instance (it gets RUNIX_WITH_VERSION,
        /// RUNIX_WITH_INSTANCE, RUNIX_WITH_ENVIRONMENT, RUNIX_WITH_SLOT).
        #[arg(
            long,
            required_unless_present_any = ["plugin", "docker", "kubernetes"],
            conflicts_with_all = ["plugin", "docker", "kubernetes"]
        )]
        deploy: Option<String>,
        /// A plugin deploys, checks, stops, switches and destroys instead of commands
        /// (`deployer`, `deployer@1`): it gets the input `action` and the values the
        /// commands get, as inputs (version, environment, instance, slot…).
        #[arg(long)]
        plugin: Option<String>,
        /// An input of its own for the plugin, KEY=VALUE (again for each).
        #[arg(long = "input", value_name = "KEY=VALUE", requires = "plugin")]
        inputs: Vec<String>,
        /// Deploy as Docker containers of this image (without a tag: the version of
        /// the release is its tag), one per instance, instead of a deploy command.
        #[arg(long, value_name = "IMAGE", conflicts_with = "plugin")]
        docker: Option<String>,
        /// With --docker: a port, HOST:CONTAINER, the first instance on HOST, the next
        /// on HOST + 1… (again for each).
        #[arg(long = "publish", value_name = "HOST:CONTAINER", requires = "docker")]
        publish: Vec<String>,
        /// Deploy, check and stop on servers, through ssh: one server per instance,
        /// `user@host` or `user@host:port` (again for each). The commands get the
        /// values RUNIX_WITH_* there; the secrets stay on the machine of the
        /// deployment.
        #[arg(
            long = "ssh",
            value_name = "USER@HOST[:PORT]",
            conflicts_with = "plugin"
        )]
        ssh: Vec<String>,
        /// With --ssh: the secret that holds the private key (else the keys of the
        /// machine of the deployment).
        #[arg(long, value_name = "SECRET", requires = "ssh")]
        ssh_key: Option<String>,
        /// With --ssh: the secret that holds the known_hosts lines of the servers, the
        /// only keys trusted (else a server is trusted the first time, then held to its
        /// key).
        #[arg(long, value_name = "SECRET", requires = "ssh")]
        ssh_known_hosts: Option<String>,
        /// Deploy to Kubernetes: this Deployment takes the image of --image at the
        /// version of the release (its tag), then RUNIX waits for its rollout;
        /// Kubernetes rolls the pods itself. Through kubectl, on the machine of the
        /// deployment.
        #[arg(
            long,
            value_name = "DEPLOYMENT",
            requires = "image",
            conflicts_with_all = ["plugin", "docker", "ssh"]
        )]
        kubernetes: Option<String>,
        /// With --kubernetes: the image, without its tag.
        #[arg(long, value_name = "IMAGE", requires = "kubernetes")]
        image: Option<String>,
        /// With --kubernetes: its namespace (default).
        #[arg(long, requires = "kubernetes")]
        namespace: Option<String>,
        /// With --kubernetes: the container whose image changes (every one by default).
        #[arg(long, requires = "kubernetes")]
        container: Option<String>,
        /// With --kubernetes: how long the rollout may take (5m by default).
        #[arg(long, value_name = "DURATION", requires = "kubernetes")]
        rollout_timeout: Option<String>,
        /// With --kubernetes: the secret that holds the kubeconfig (else the one of the
        /// machine of the deployment).
        #[arg(long, value_name = "SECRET", requires = "kubernetes")]
        kubeconfig: Option<String>,
        /// A service of systemd: once --deploy put the version in place, its unit is
        /// reloaded and restarted, and it is healthy while active (unless --check says
        /// otherwise). A template, `web@.service`, is one unit per instance. With --ssh,
        /// on the servers.
        #[arg(
            long,
            value_name = "UNIT",
            requires = "deploy",
            conflicts_with_all = ["docker", "kubernetes", "plugin"]
        )]
        service: Option<String>,
        /// With --service: a unit of the user (`systemctl --user`), not of the system.
        #[arg(long, requires = "service")]
        user_service: bool,
        /// A check before anything is deployed (once, as the job `verify`, before every
        /// instance): if it fails, nothing is deployed. A rollback does not run it.
        #[arg(long)]
        verify: Option<String>,
        /// The health check of an instance, after it is deployed.
        #[arg(long)]
        check: Option<String>,
        /// How long an instance has to pass its check, tried again until then (60s by
        /// default with --docker and --service, once otherwise; 0s: once).
        #[arg(long, value_name = "DURATION", conflicts_with = "plugin")]
        check_timeout: Option<String>,
        /// rolling, blue-green, canary, recreate or progressive.
        #[arg(long, default_value = "rolling")]
        strategy: String,
        /// 1 by default; with --ssh, one per server.
        #[arg(long)]
        instances: Option<u32>,
        /// progressive: the share of the instances deployed once each wave is done,
        /// growing up to 100 (`10,50,100`); 25, 50, then 100 by default.
        #[arg(long)]
        waves: Option<String>,
        /// A version is deployed here only once it was deployed with success to this
        /// environment (again for each): `--after staging`.
        #[arg(long = "after", value_name = "ENV")]
        after: Vec<String>,
        /// A deployment starts only within these days and hours, in UTC:
        /// `mon-fri 09:00-17:00`. A rollback is never held back.
        #[arg(long)]
        window: Option<String>,
        /// Where the deployment runs: linux, macos, windows.
        #[arg(long, default_value = "linux")]
        runner: String,
        /// recreate: the command that stops everything.
        #[arg(long)]
        stop: Option<String>,
        /// blue-green: the command that switches the traffic.
        #[arg(long)]
        switch: Option<String>,
        /// A deployment waits for an approval.
        #[arg(long)]
        approval: bool,
        /// Only published releases.
        #[arg(long)]
        published_only: bool,
        /// A failed deployment goes back to the version before by itself.
        #[arg(long)]
        auto_rollback: bool,
        /// Bring the files of the release into this folder of the workspace, each checked
        /// against its SHA-256, before the version is verified and before each instance is
        /// deployed: `dist` has `dist/ARTIFACT/FILE`. The commands find the folder in
        /// RUNIX_WITH_FILES; with --ssh it is sent to the server.
        #[arg(long, value_name = "FOLDER", conflicts_with_all = ["docker", "kubernetes"])]
        files: Option<String>,
        /// A secret its deployments are given, by name (again for each): the secret of
        /// this environment (`runix secret set NAME --environment ENV`), or else the one
        /// of the repository; never to a preview.
        #[arg(long = "secret", value_name = "NAME")]
        secrets: Vec<String>,
        #[command(flatten)]
        preview: Box<PreviewArgs>,
        #[arg(long)]
        token: Option<String>,
    },
    /// The preview environments of the pull requests, and their addresses.
    Previews {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The environments and the version each runs.
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// An environment and its journal.
    Show {
        name: String,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// No deployment while locked.
    Lock {
        name: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    Unlock {
        name: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Back to the version before the one that runs.
    Rollback {
        name: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Approve a deployment that waits for an approval.
    Approve {
        deployment: u64,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Cancel a deployment that waits for an approval.
    Cancel {
        deployment: u64,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The incidents of the deployments: a deployment that failed, and what followed
    /// (the rollback, how it ended, a deployment that brought the environment back).
    /// Those not resolved, or all of them with --all.
    Incidents {
        /// The resolved ones too.
        #[arg(long)]
        all: bool,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Acknowledge an incident: someone is on it.
    Acknowledge {
        incident: u64,
        /// What is being done.
        #[arg(long)]
        note: Option<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Resolve an incident, with a note on what happened.
    Resolve {
        incident: u64,
        #[arg(long)]
        note: Option<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum LabCommand {
    /// Start a whole CI on this computer, in the background: a server, real Linux agents
    /// and simulated machines. The lab there was, when nothing is said of it.
    Start {
        /// Its size: tiny (2 machines), developer (6), standard (16), large (50), stress
        /// (120), or custom (those of --machine only). The Linux machines are real, up to
        /// what this computer can hold; the others are simulated.
        #[arg(long, value_enum)]
        mode: Option<lab::Mode>,
        /// How many machines of a kind, as KIND=COUNT, repeatable: linux (real), macos,
        /// macos-pro, macos-intel, linux-arm64, linux-tiny, linux-small, linux-medium,
        /// linux-large, linux-heavy (simulated), this (this computer itself), or a machine
        /// profile file.
        #[arg(long = "machine", value_name = "KIND=COUNT")]
        machines: Vec<String>,
        /// The address of its server (127.0.0.1:7878 by default).
        #[arg(long)]
        listen: Option<String>,
        /// Make its Linux machines containers of this image, one of the catalogue
        /// (`runix images list`; runix-linux-base by default) or yours, with `runix`: a
        /// new one for each job.
        #[arg(long, value_name = "IMAGE", num_args = 0..=1, default_missing_value = images::DEFAULT)]
        docker: Option<String>,
        /// The processors a container gets at most.
        #[arg(long)]
        cpus: Option<String>,
        /// The memory a container gets at most (2g).
        #[arg(long)]
        memory: Option<String>,
        /// The PostgreSQL its server keeps its state in: in memory otherwise.
        #[arg(long)]
        database: Option<String>,
        /// How long a step of a simulated job takes, in milliseconds (200 by default).
        #[arg(long)]
        step_ms: Option<u64>,
        /// The share of the simulated jobs that fail, from 0 to 1.
        #[arg(long)]
        failure_rate: Option<f64>,
        /// The same seed, the same failures.
        #[arg(long)]
        seed: Option<u64>,
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Stop the lab; `start` starts it again as it was.
    Stop {
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Stop the lab and start it again.
    Restart {
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// The lab, its machines, what it runs and the faults in force. Exit code 1 when it is
    /// stopped or a machine is missing.
    Status {
        #[arg(long)]
        json: bool,
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// How the lab is made, or one of its machines: what it can do, what it ran, what it
    /// uses.
    Inspect {
        machine: Option<String>,
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Change how many machines of a kind there are, while it runs or not.
    Scale {
        /// A kind of machine, as for `start --machine`.
        kind: String,
        #[arg(long)]
        count: usize,
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// What the server says, or the controller, or a machine.
    Logs {
        /// server, controller, or the name of a machine.
        #[arg(default_value = "server")]
        of: String,
        /// How many of the last lines.
        #[arg(long, default_value_t = 100)]
        lines: usize,
        /// Go on with what comes next.
        #[arg(long, short)]
        follow: bool,
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Make the lab as new: its machines stay, its pipelines, artifacts and logs go.
    Reset {
        /// Do not ask first.
        #[arg(long, short)]
        yes: bool,
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Stop the lab and remove everything it made.
    Destroy {
        /// Do not ask first.
        #[arg(long, short)]
        yes: bool,
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// What goes wrong in a CI infrastructure, played on the lab that runs here, and what
    /// RUNIX must do of it checked.
    Scenario {
        #[command(subcommand)]
        command: ScenarioCommand,
    },
    /// What `start` leaves in the background.
    #[command(hide = true)]
    Control {
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// RUNIX under load, against the real code (a real server in this process, real
    /// agents through its API): scheduler, queue, pipeline, api, machine. The report
    /// (throughput, median, p95 and p99 latency, memory, CPU, failures, saturation) is
    /// kept in .runix/benchmarks and compared with the previous one.
    Benchmark {
        name: String,
        /// Pipelines (pipeline benchmark).
        #[arg(long, default_value_t = 1000)]
        pipelines: usize,
        /// Jobs, placements or requests in all.
        #[arg(long, default_value_t = 10000)]
        jobs: usize,
        /// Simulated machines.
        #[arg(long, default_value_t = 1000)]
        machines: usize,
        /// Threads at once.
        #[arg(long, default_value_t = 16)]
        workers: usize,
        #[arg(long)]
        json: bool,
    },
    /// Inject a fault, with real effects: `machine offline|unhealthy|quarantine|crash|reboot
    /// NAME`, `network latency|loss`, `network partition NAME...`, `job
    /// fail|timeout|oom|denied|disk-full|offline --job NAME`, `storage
    /// disk-full|unavailable`, `cache unavailable`, `registry unavailable`, `database
    /// unavailable`, `api failure`, `scheduler stopped`, `server crash`; or `clear`, `list`.
    Fault {
        words: Vec<String>,
        /// The job of a job fault (its name, or its id in a matrix).
        #[arg(long)]
        job: Option<String>,
        /// The latency, in milliseconds.
        #[arg(long)]
        ms: Option<u64>,
        /// The exit code of a failing job.
        #[arg(long)]
        code: Option<i32>,
        /// The share of the requests that `network loss` (20) and `api failure` (100) touch.
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
        percent: Option<u8>,
        /// How long it lasts (30s, 5m); until cleared otherwise.
        #[arg(long)]
        duration: Option<String>,
        /// The server (started with --lab); the lab that runs here otherwise.
        #[arg(long)]
        server: Option<String>,
        /// The folder of the lab that runs here (that of this user otherwise).
        #[arg(long, conflicts_with = "server")]
        dir: Option<PathBuf>,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum ScenarioCommand {
    /// The scenarios there are.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Play some of them, or `all`, one after the other. Exit code 1 when RUNIX did not do
    /// what it must in one.
    Run {
        #[arg(required = true)]
        names: Vec<String>,
        #[arg(long)]
        json: bool,
        /// The folder of the lab (one of this user otherwise).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum PluginCommand {
    /// The plugins a job run here would find, in the order they are looked for, and
    /// those whose manifest is wrong (exit code 1).
    List {
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check the manifest of a plugin, in its folder.
    Check {
        /// The folder of the plugin, e.g. .runix/plugins/greet.
        dir: PathBuf,
    },
    /// Put a plugin on a server, for other projects to take: its folder in one file, the
    /// version its manifest says, kept with its SHA-256 and never replaced.
    Push {
        /// The folder of the plugin, e.g. .runix/plugins/greet.
        dir: PathBuf,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Put a plugin of a server in the project (.runix/plugins/NAME), to commit: the newest
    /// version that is taken, checked against its SHA-256. The jobs run the one of their
    /// commit: the server is not asked again.
    Add {
        /// The plugin, and the versions taken, as a step writes them: `greet`, `greet@1.2`,
        /// `greet@=1.2.0`.
        plugin: String,
        /// Replace the one the project has, whatever was changed in it.
        #[arg(long)]
        force: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The plugins a server has, and their versions.
    Available {
        /// As JSON.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum PackageCommand {
    /// Put files into a version of a generic package of a server: each kept with its
    /// SHA-256, never replaced.
    Push {
        /// The package, e.g. `tools`.
        package: String,
        /// Its version, e.g. `1.4.0`.
        version: String,
        /// The files, put under their own names.
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// Fetch a file of a generic package, checked against its SHA-256.
    Pull {
        package: String,
        version: String,
        file: String,
        /// Where to write it: its name in the current folder otherwise.
        #[arg(long, short)]
        output: Option<PathBuf>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The generic packages of a server, or the versions and files of one.
    List {
        package: Option<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum TokenCommand {
    /// Make a named token with a role; its value is printed this once.
    Create {
        /// Its name: lowercase letters, digits, `-`, `_` and `.`.
        name: String,
        /// owner, admin, maintainer, developer, viewer, runner-admin, security-admin, or
        /// runner, which registers agents and does nothing else.
        #[arg(long, required_unless_present = "team", conflicts_with = "team")]
        role: Option<String>,
        /// The team it joins: its role and projects are the team's, whatever they become.
        #[arg(long, conflicts_with = "projects")]
        team: Option<String>,
        /// It is refused after this long (90d, 12h…); never otherwise.
        #[arg(long)]
        expires: Option<String>,
        /// Its role holds only for the pipelines of these projects, the paths of their
        /// repositories (`acme/app,acme/*`); for every project otherwise.
        #[arg(long, value_delimiter = ',', value_name = "PROJECTS")]
        projects: Vec<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token that makes it: an owner's or an admin's (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// The named tokens, their roles, who made them, and whether they still work.
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Revoke a named token: refused from now on, and its web sessions end.
    Revoke {
        name: String,
        /// Without being asked first, on a terminal.
        #[arg(long, short)]
        yes: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The name, role and permissions of the token used.
    Whoami {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

/// `GHSA-…=2027-01-31`.
fn exception(text: &str) -> Result<runix_security::vulns::Exception, String> {
    let (id, until) = text
        .split_once('=')
        .ok_or("an id and its last day: GHSA-…=2027-01-31")?;
    runix_security::vulns::Exception::new(id, until)
}

/// `on` or `off`.
fn switch(text: &str) -> Result<bool, String> {
    match text {
        "on" | "true" | "yes" => Ok(true),
        "off" | "false" | "no" => Ok(false),
        _ => Err(format!("`{text}`: on or off")),
    }
}

#[derive(Subcommand)]
pub(crate) enum PolicyCommand {
    /// The security policies, as they are now.
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Accept a known vulnerability until a day, included (the `policies` permission):
    /// the policy on them lets it through until then, and blocks again the day after. A
    /// malicious package is accepted by its `MAL-` id only.
    Except {
        /// `GHSA-…`, `CVE-…`, `RUSTSEC-…`, `MAL-…`.
        id: String,
        /// Its last day, UTC: `2027-01-31`.
        #[arg(long, value_name = "DATE", required_unless_present = "remove")]
        until: Option<String>,
        /// Why: kept with it, and in the audit trail.
        #[arg(long, required_unless_present = "remove")]
        reason: Option<String>,
        /// Accept it no more.
        #[arg(long, conflicts_with_all = ["until", "reason"])]
        remove: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Change some of them at once (the `policies` permission: owner, admin,
    /// security-admin); those not named stay as they are.
    Set {
        /// A release is published only with an SBOM among its files.
        #[arg(long, value_name = "on|off", value_parser = switch)]
        require_sbom: Option<bool>,
        /// Nor with a known vulnerability at or above this level.
        #[arg(long, value_name = "critical|high|medium|low|off")]
        block_vulnerabilities: Option<String>,
        /// Nor with a finding at or above this level in the analysis of its code
        /// (`sarif:` steps), nor without one.
        #[arg(long, value_name = "critical|high|medium|low|off")]
        block_findings: Option<String>,
        /// Nor with a credential of a known service in its files.
        #[arg(long, value_name = "on|off", value_parser = switch)]
        block_leaks: Option<bool>,
        /// Only when each package of its SBOM has one of these licences (SPDX ids:
        /// `MIT,Apache-2.0`); `none`: any licence.
        #[arg(long, value_name = "IDS|none")]
        allow_licenses: Option<String>,
        /// Nor with a package under one of these licences; `none`: none refused.
        #[arg(long, value_name = "IDS|none")]
        deny_licenses: Option<String>,
        /// Nor unless its pipeline passed this many tests; 0: none.
        #[arg(long, value_name = "N")]
        min_tests: Option<u64>,
        /// Nor unless its pipeline covered this share of its lines; 0: none.
        #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u8).range(0..=100))]
        min_coverage: Option<u8>,
        /// The capabilities a runner needs to be given jobs; `none`: none.
        #[arg(long, value_name = "CAPABILITIES|none")]
        runner_capabilities: Option<String>,
        /// The oldest version of the agent given jobs; `off`: any.
        #[arg(long, value_name = "VERSION|off")]
        min_agent_version: Option<String>,
        /// The jobs that get no network (patterns of their ids, `test*`); `none`: none.
        #[arg(long, value_name = "PATTERNS|none")]
        offline_jobs: Option<String>,
        /// An artifact is served, and a release published, only signed by the server.
        #[arg(long, value_name = "on|off", value_parser = switch)]
        require_signed_artifacts: Option<bool>,
        /// The jobs of a pull request from a fork run only in a container.
        #[arg(long, value_name = "on|off", value_parser = switch)]
        isolate_forks: Option<bool>,
        /// The pipeline of a pull request from a fork waits for an approval.
        #[arg(long, value_name = "on|off", value_parser = switch)]
        approve_forks: Option<bool>,
        /// The badges of the branches are served to everybody.
        #[arg(long, value_name = "on|off", value_parser = switch)]
        public_badges: Option<bool>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum OrgCommand {
    /// The organisations: their projects, pipelines, jobs running, held, and quota.
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Who reaches the projects of an organisation: the tokens that work there, with
    /// the role they hold, their projects of it, their team (never their values).
    Members {
        /// The organisation: the owner of its projects (`acme` for `acme/api`).
        organisation: String,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Change the quota of an organisation while the server runs, kept over a restart:
    /// the most of its jobs that run at once (`*` for every organisation without one of
    /// its own); those waiting for it go at once if it rises.
    Quota {
        /// The organisation: the owner of its projects (`acme` for `acme/api`), or `*`.
        organisation: String,
        /// The most of its jobs that run at once.
        #[arg(required_unless_present = "none", conflicts_with = "none")]
        jobs: Option<usize>,
        /// No quota of its own (that of `*`, if there is one).
        #[arg(long)]
        none: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum TeamCommand {
    /// Make a team, or change it: its members take its new role and projects at once.
    Set {
        /// Its name: lowercase letters, digits, `-`, `_` and `.`.
        name: String,
        /// owner, admin, maintainer, developer, viewer, runner-admin, security-admin, or
        /// runner, which registers agents and does nothing else.
        #[arg(long)]
        role: String,
        /// Its role holds only for the pipelines of these projects (`acme/app,acme/*`).
        #[arg(long, value_delimiter = ',', value_name = "PROJECTS")]
        projects: Vec<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// An owner's or an admin's token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// The teams, their roles, projects and members.
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Remove a team: the tokens of its members are refused from then on.
    Delete {
        name: String,
        /// Without being asked first, on a terminal.
        #[arg(long, short)]
        yes: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum ProjectCommand {
    /// Make a project from its repository: its name is the path of the repository
    /// (`acme/app` for https://github.com/acme/app.git).
    Create {
        /// Its repository, as `git clone` takes it.
        repository: String,
        /// What it is, in one line.
        #[arg(long)]
        description: Option<String>,
        /// The project made, as JSON.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// An owner's or an admin's token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// The projects the token reaches, with their pipelines.
    List {
        /// As JSON.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Remove a project, by its name: its pipelines stay.
    Delete {
        name: String,
        /// Without being asked first, on a terminal.
        #[arg(long, short)]
        yes: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum InviteCommand {
    /// Invite someone: a code of a role, printed this once, to hand to them.
    Create {
        /// owner, admin, maintainer, developer, viewer, runner-admin, security-admin, or
        /// runner, which registers agents and does nothing else.
        #[arg(long, required_unless_present = "team", conflicts_with = "team")]
        role: Option<String>,
        /// The team the token it gives joins, instead of a role of its own.
        #[arg(long, conflicts_with = "projects")]
        team: Option<String>,
        /// The role holds only for the pipelines of these projects (`acme/app,acme/*`).
        #[arg(long, value_delimiter = ',', value_name = "PROJECTS")]
        projects: Vec<String>,
        /// It can no longer be taken after this long (7d when not said).
        #[arg(long)]
        expires: Option<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token that invites: an owner's or an admin's (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// The invitations, what they give, who made them, and who took them.
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Revoke an invitation not taken yet.
    Revoke {
        id: String,
        /// Without being asked first, on a terminal.
        #[arg(long, short)]
        yes: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Take an invitation: its code (better: RUNIX_INVITATION) for a named token of
    /// your own, printed this once; no token needed.
    Accept {
        /// The code; read from RUNIX_INVITATION when not given.
        code: Option<String>,
        /// The name of your token: lowercase letters, digits, `-`, `_` and `.`.
        #[arg(long)]
        name: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum SecretCommand {
    /// Set a secret, or replace it (rotation). Its value is read from the standard
    /// input, never from the command line: `printf %s "$TOKEN" | runix secret set NAME …`.
    Set {
        /// Its name, as the jobs ask for it: capitals, digits and `_`.
        name: String,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The repository whose pipelines get it, as their source says.
        #[arg(long, required_unless_present = "organisation")]
        repository: Option<String>,
        /// For every repository of this organisation instead (`acme` for
        /// github.com/acme/…), after a secret of the same name of the repository itself;
        /// a token limited to projects needs `acme/*`.
        #[arg(long, conflicts_with = "repository")]
        organisation: Option<String>,
        /// Only for these branches (globs, repeatable); every branch otherwise.
        #[arg(long, conflicts_with = "environment")]
        branch: Vec<String>,
        /// Only for these jobs (globs on their id, repeatable): kept from every other
        /// job, even one that names it.
        #[arg(long = "job", value_name = "JOB")]
        jobs: Vec<String>,
        /// Only for these pipelines (globs on their name, `main` when the workflow names
        /// none; repeatable): kept from the other pipelines of the repository.
        #[arg(long = "pipeline", value_name = "PIPELINE")]
        pipelines: Vec<String>,
        /// Only for the deployments to this environment (that name it in `--secret`),
        /// before a secret of the same name of the whole repository; never for another
        /// pipeline.
        #[arg(long)]
        environment: Option<String>,
        /// A temporary secret: given to no job once this time is up (`30m`, `24h`,
        /// `7d`), then removed by the server.
        #[arg(long, value_name = "DURATION")]
        expires: Option<String>,
        /// Only for a manual job (`manual: true`) a person approved, one with the
        /// `approve` permission: kept from every job that runs without one.
        #[arg(long)]
        approval: bool,
        /// Kept in the HashiCorp Vault of the server (its `VAULT_ADDR` and
        /// `VAULT_TOKEN`): `PATH#FIELD`, the path of the Vault API after `/v1/`
        /// (`secret/data/app#password`). The server reads the value there, and again
        /// when it changes; none is read on the standard input.
        #[arg(long, value_name = "PATH#FIELD", conflicts_with = "dynamic_from_vault")]
        from_vault: Option<String>,
        /// Issued by the HashiCorp Vault of the server for each job that asks for it,
        /// under a lease revoked when the job ends (a user of a database made for the
        /// job: `database/creds/ci`): `PATH`, each field of the answer given as
        /// `NAME_FIELD` (`DB_USERNAME`, `DB_PASSWORD`), or `PATH#FIELD`, that field as
        /// `NAME`. Nothing is kept; none is read on the standard input.
        #[arg(long, value_name = "PATH[#FIELD]")]
        dynamic_from_vault: Option<String>,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
    },
    /// The secrets of the server, without their values.
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Remove a secret (revocation).
    Delete {
        name: String,
        /// Without being asked first, on a terminal.
        #[arg(long, short)]
        yes: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long, required_unless_present = "organisation")]
        repository: Option<String>,
        /// The secret of this organisation, not of a repository.
        #[arg(long, conflicts_with = "repository")]
        organisation: Option<String>,
        /// The secret of this environment, not the one of the whole repository.
        #[arg(long)]
        environment: Option<String>,
        #[arg(long)]
        token: Option<String>,
    },
}

/// The most a job gets of a machine, as its owner says.
#[derive(clap::Args, Clone, Debug, Default)]
pub(crate) struct JobMost {
    /// The most CPUs a job gets, and each of its services: a job that names none has
    /// these, one that asks for more goes to another machine.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    job_cpus: Option<u32>,
    /// The most memory a job gets, and each of its services (`4GB`).
    #[arg(long)]
    job_memory: Option<String>,
    /// The most a job writes on the disk (`20GB`).
    #[arg(long)]
    job_disk: Option<String>,
}

impl JobMost {
    fn read(&self) -> Result<runix_runner_agent::Most, String> {
        let size = |name: &str, text: &Option<String>| {
            text.as_deref()
                .map(|t| runix_workflow::units::parse_size(t).map_err(|e| format!("{name}: {e}")))
                .transpose()
        };
        Ok(runix_runner_agent::Most {
            cpus: self.job_cpus,
            memory: size("--job-memory", &self.job_memory)?,
            disk: size("--job-disk", &self.job_disk)?,
        })
    }

    /// As the options of `runix agent run`.
    fn options(&self) -> Vec<String> {
        [
            ("--job-cpus", self.job_cpus.map(|n| n.to_string())),
            ("--job-memory", self.job_memory.clone()),
            ("--job-disk", self.job_disk.clone()),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some([name.to_owned(), value?]))
        .flatten()
        .collect()
    }
}

#[derive(Subcommand)]
pub(crate) enum AgentCommand {
    /// What this machine is and what it can run, detected on the machine itself: the
    /// profile the agent sends to the scheduler.
    Status {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Join a RUNIX server: register this machine with what it really is, take the jobs
    /// it can run, run them for real (a fresh clone of the source for each) and report.
    Run {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The registration token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// The name of this agent (by default, the name of the machine).
        #[arg(long)]
        name: Option<String>,
        /// The most jobs it runs at the same time (by default, what it registered with when it is
        /// resumed without a token, else 1). Within it, a job
        /// that asks for `resources` waits until the jobs running there leave it that much.
        #[arg(long)]
        capacity: Option<usize>,
        /// Where the sources of the jobs go while they run.
        #[arg(long)]
        work: Option<PathBuf>,
        /// Keep the sources and working directories after the jobs.
        #[arg(long)]
        keep: bool,
        /// Reserve it to these organisations (the owners of the projects, `acme` for
        /// `acme/api`): it takes their jobs only. By default, it is shared.
        #[arg(long, value_delimiter = ',')]
        organisations: Vec<String>,
        /// Reserve it to these projects (`acme/api`, the path of their repository) or
        /// groups of projects (`acme/mobile/*`, every project under it): it takes their
        /// jobs, and those of the organisations of `--organisations`, only.
        #[arg(long, value_delimiter = ',')]
        projects: Vec<String>,
        /// Its tags (`gpu,eu-west`): what its owner says of it, for the jobs whose
        /// `runner: { labels }` name them. Changed, it registers again (RUNIX_TOKEN).
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[command(flatten)]
        most: JobMost,
        /// Keep its jobs apart from this machine (Linux, macOS): one that runs on the
        /// machine itself sees neither the folder of the agent (its identity, its other
        /// jobs), nor the credentials of its user (SSH keys, tokens, keychains), nor what
        /// was in the temporary folder of the machine, nor Docker, nor any process but its
        /// own; it has a home of its own, removed with it. The agent does not start where
        /// that cannot hold.
        #[arg(long)]
        isolate: bool,
        /// With --isolate on a Mac: its jobs use the simulators all the same (the tests of
        /// an iOS app). A simulator runs what it is given as the user of the agent, out of
        /// what holds the job: for the jobs of people you know.
        #[arg(long, requires = "isolate")]
        simulators: bool,
        /// Run the containers of its jobs, services included, with this runtime of Docker
        /// rather than its usual one: `runsc` (gVisor), or one that gives each a virtual
        /// machine (`io.containerd.kata.v2`), for the jobs of people you do not know. The
        /// agent does not start where Docker does not have it.
        #[arg(long)]
        container_runtime: Option<String>,
        /// Hold the containers of its jobs, services included, by this profile of AppArmor
        /// rather than that of Docker (Linux): one the owner of the machine wrote and
        /// loaded there. The agent does not start where Docker has no AppArmor.
        #[arg(long, value_name = "PROFILE")]
        container_apparmor: Option<String>,
        /// Ephemeral: registered with the token, it takes one job, runs it in a folder
        /// of its own, reports it, removes that folder and leaves the server, which
        /// refuses its secret from then on. No identity is kept.
        #[arg(long, conflicts_with = "capacity")]
        ephemeral: bool,
    },
    /// Register this machine with a server once, with a registration token: its
    /// identity (the agent it is, and its credential) is kept in its working folder,
    /// readable by its owner only. `runix agent run` with that folder then needs no
    /// token, and its restarts are the same agent (paused or not, its history).
    /// Registered already in that folder, it is the same agent, as it is now.
    Register {
        /// The server, e.g. https://ci.example.org.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The registration token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// The name of this agent (by default, the name of the machine).
        #[arg(long)]
        name: Option<String>,
        /// The most jobs it runs at the same time (1 when not said). Within it, a job
        /// that asks for `resources` waits until the jobs running there leave it that much.
        #[arg(long)]
        capacity: Option<usize>,
        /// Its working folder, where its identity is kept.
        #[arg(long)]
        work: Option<PathBuf>,
        /// Reserve it to these organisations: it takes their jobs only.
        #[arg(long, value_delimiter = ',')]
        organisations: Vec<String>,
        /// Reserve it to these projects (`acme/api`) or groups of projects
        /// (`acme/mobile/*`): it takes their jobs only.
        #[arg(long, value_delimiter = ',')]
        projects: Vec<String>,
        /// Its tags (`gpu,eu-west`): what its owner says of it, for the jobs whose
        /// `runner: { labels }` name them. Changed, it registers again (RUNIX_TOKEN).
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[command(flatten)]
        most: JobMost,
    },
    /// Install the agent as a service of this machine, started with it and again when it
    /// stops: a unit of systemd on Linux (of the user; of the system with --system), a
    /// LaunchAgent of launchd on a Mac (in the session of the user, where Xcode and the
    /// simulators are), a service on Windows (under an account of its own, from a terminal
    /// opened as administrator). The token goes in a file only you read (RUNIX_TOKEN).
    Install {
        /// The server, e.g. https://ci.example.org.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The registration token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// The name of this agent (by default, the name of the machine).
        #[arg(long)]
        name: Option<String>,
        /// The most jobs it runs at the same time (by default, what this machine registered
        /// with, else 1). Within it, a job
        /// that asks for `resources` waits until the jobs running there leave it that much.
        #[arg(long)]
        capacity: Option<usize>,
        /// Where the sources of the jobs go while they run.
        #[arg(long)]
        work: Option<PathBuf>,
        /// Keep the sources and working directories after the jobs.
        #[arg(long)]
        keep: bool,
        /// Reserve it to these organisations (the owners of the projects, `acme` for
        /// `acme/api`): it takes their jobs only. By default, it is shared.
        #[arg(long, value_delimiter = ',')]
        organisations: Vec<String>,
        /// Reserve it to these projects (`acme/api`, the path of their repository) or
        /// groups of projects (`acme/mobile/*`, every project under it): it takes their
        /// jobs, and those of the organisations of `--organisations`, only.
        #[arg(long, value_delimiter = ',')]
        projects: Vec<String>,
        /// Its tags (`gpu,eu-west`): what its owner says of it, for the jobs whose
        /// `runner: { labels }` name them. Changed, it registers again (RUNIX_TOKEN).
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[command(flatten)]
        most: JobMost,
        /// Keep its jobs apart from this machine (Linux, macOS): one that runs on the
        /// machine itself sees neither the folder of the agent (its identity, its other
        /// jobs), nor the credentials of its user (SSH keys, tokens, keychains), nor what
        /// was in the temporary folder of the machine, nor Docker, nor any process but its
        /// own; it has a home of its own, removed with it. The agent does not start where
        /// that cannot hold.
        #[arg(long)]
        isolate: bool,
        /// With --isolate on a Mac: its jobs use the simulators all the same (the tests of
        /// an iOS app). A simulator runs what it is given as the user of the agent, out of
        /// what holds the job: for the jobs of people you know.
        #[arg(long, requires = "isolate")]
        simulators: bool,
        /// Run the containers of its jobs, services included, with this runtime of Docker
        /// rather than its usual one: `runsc` (gVisor), or one that gives each a virtual
        /// machine (`io.containerd.kata.v2`), for the jobs of people you do not know. The
        /// agent does not start where Docker does not have it.
        #[arg(long)]
        container_runtime: Option<String>,
        /// Hold the containers of its jobs, services included, by this profile of AppArmor
        /// rather than that of Docker (Linux): one the owner of the machine wrote and
        /// loaded there. The agent does not start where Docker has no AppArmor.
        #[arg(long, value_name = "PROFILE")]
        container_apparmor: Option<String>,
        /// A service of the system (Linux, as root) rather than of the user.
        #[arg(long)]
        system: bool,
        /// Start it now.
        #[arg(long)]
        start: bool,
    },
    /// Stop the service of the agent and remove it (its working folder stays, with its
    /// identity).
    Uninstall {
        /// The service of the system (Linux, as root).
        #[arg(long)]
        system: bool,
    },
    /// Start the service of the agent installed here (`runix agent install`).
    Start {
        /// The service of the system (Linux, as root).
        #[arg(long)]
        system: bool,
    },
    /// Stop the service of the agent installed here: it stays installed, and starts
    /// again with its machine (its server finds it offline, as when its machine stops).
    Stop {
        /// The service of the system (Linux, as root).
        #[arg(long)]
        system: bool,
    },
    /// The agents of a server: online or not, paused, reserved, their jobs, and what their
    /// machine uses (memory, load, disk).
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// An agent of a server and its history: its machine, the jobs it ran (the newest
    /// first, the last 100, of the pipelines the token sees) and what they add up to
    /// (passed, failed, the time they ran).
    Show {
        /// Its id (agent-3), or its name.
        agent: String,
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The log of an agent of a server: what it said (registered, the jobs it took and
    /// how they ended, the server it could not reach…) and what the server noted about
    /// it (offline, back online, paused), the last 500 lines.
    Logs {
        /// Its id (agent-3), or its name.
        agent: String,
        /// Each line after when it was written.
        #[arg(long)]
        timestamps: bool,
        /// Only the lines of this level or worse: error, warning, info or debug.
        #[arg(long)]
        level: Option<String>,
        /// Each line as a JSON object, one a line (JSON Lines).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Pause an agent of a server: it takes no new job, and finishes those it runs.
    Pause {
        /// Its id (agent-3), or its name.
        agent: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Put an agent of a server in quarantine, one that looks compromised or broken: the jobs
    /// it runs are stopped at once and go back to the queue, and it takes no other, over
    /// its restarts and those of the server, until it is resumed. Its history stays
    /// (`runix agent show`)
    Quarantine {
        /// Its id (agent-3), or its name.
        agent: String,
        /// Why: shown with it, and with the jobs that wait for it.
        #[arg(long)]
        reason: Option<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Resume an agent paused, or in quarantine: it takes jobs again.
    Resume {
        /// Its id (agent-3), or its name.
        agent: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Revoke an agent of a server: refused from now on (it stops), the jobs it ran go
    /// back to the queue.
    Revoke {
        /// Its id (agent-3), or its name.
        agent: String,
        /// Without being asked first, on a terminal.
        #[arg(long, short)]
        yes: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Change an agent from its server, without touching its machine: its tags, to whom
    /// it is reserved, its group, how many jobs it is given at once. What is not named
    /// stays; what is changed holds at once, and when the agent registers again.
    Set {
        /// Its id (agent-3), or its name.
        agent: String,
        /// Its tags (`gpu,eu-west`) instead of those its machine registered; `none`: no tag.
        #[arg(long, value_delimiter = ',', value_name = "TAGS|none")]
        tags: Option<Vec<String>>,
        /// Reserved to these organisations; `none`: to none.
        #[arg(long, value_delimiter = ',', value_name = "ORGANISATIONS|none")]
        organisations: Option<Vec<String>>,
        /// Reserved to these projects (`acme/api`, `acme/mobile/*`); `none`: to none.
        #[arg(long, value_delimiter = ',', value_name = "PROJECTS|none")]
        projects: Option<Vec<String>>,
        /// The runner group it goes in (`runix agent group list`).
        #[arg(long)]
        group: Option<String>,
        /// The most jobs it is given at once: at most what its machine registered with.
        #[arg(long, value_name = "N")]
        capacity: Option<usize>,
        /// Give these back: as its machine registered them, and in no group.
        #[arg(long, value_enum, value_delimiter = ',', value_name = "WHAT")]
        reset: Vec<AgentSetting>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The runner groups: machines reserved or paused together, which a job asks for by
    /// name (`machine: { os: macos, pool: macs }`). `runix agent set NAME --group macs`
    /// puts one there.
    Group {
        #[command(subcommand)]
        command: GroupCommand,
    },
}

/// What `runix agent set --reset` gives back.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum AgentSetting {
    Tags,
    Organisations,
    Projects,
    Group,
    Capacity,
}

#[derive(Subcommand)]
pub(crate) enum GroupCommand {
    /// Make a group, or change to whom its machines are reserved: nobody, when it is not
    /// said. A machine reserved itself takes only the jobs both accept.
    Set {
        /// Its name: lowercase letters, digits, `-`, `_` and `.`.
        name: String,
        /// Its machines take the jobs of these organisations (`acme` for `acme/api`) only.
        #[arg(long, value_delimiter = ',')]
        organisations: Vec<String>,
        /// Or of these projects (`acme/api`, `acme/mobile/*`).
        #[arg(long, value_delimiter = ',')]
        projects: Vec<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The groups: to whom they are reserved, their machines, what these run.
    List {
        /// As JSON, the answer of the server as it is (for `jq`).
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Pause a group: its machines take no new job, and finish those they run.
    Pause {
        name: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Resume a group: its machines take jobs again, but those paused themselves.
    Resume {
        name: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Remove a group, once no machine is in it.
    Delete {
        name: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
enum JobCommand {
    /// Print the log of a job (of the last run, by default).
    Logs {
        /// The job: its name, or its full id for a job of a matrix.
        job: String,
        /// The number of the run.
        #[arg(long)]
        run: Option<u32>,
    },
    /// Debug a job of a pipeline of a RUNIX server: it runs again, alone, on a machine
    /// that can run it, with its environment, its secrets, its container and its
    /// services; its checkouts done, a shell opens in its workspace instead of its other
    /// steps (each one written in $RUNIX_STEPS: `sh $RUNIX_STEPS/2.sh` runs step 2).
    /// What is typed here goes to that shell, one command a line; Ctrl-D, `exit` or the
    /// end of its time ends it. Only the roles with the `debug` permission (owner, admin,
    /// maintainer) may.
    Debug {
        pipeline: u64,
        /// The job: its name, or its full id for a job of a matrix.
        job: String,
        /// How long its shell may stay open: 30m when not said, 2h at most.
        #[arg(long)]
        time: Option<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Run again a job of a pipeline of a RUNIX server that ended without passing
    /// (failed, out of time, cancelled, or no machine for it): a new attempt, then the
    /// jobs left out because it did not pass. Needs the `run` permission.
    Retry {
        pipeline: u64,
        /// The job: its name, or its full id for a job of a matrix.
        job: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Why a job of a pipeline of a RUNIX server did not pass, read by the server from
    /// what it knows of it (no assistant needed): the step it stopped at, what its exit
    /// code means, its limits, and the lines of its log that show it.
    Diagnose {
        pipeline: u64,
        /// The job: its name, or its full id for a job of a matrix.
        job: String,
        /// As JSON.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Follow the log of a job of a pipeline of a RUNIX server as it is written: its
    /// lines so far, then each new one, until the job ends. Exits 0 if it passed.
    Follow {
        pipeline: u64,
        /// The job: its name, or its full id for a job of a matrix.
        job: String,
        /// Each line after when it was written.
        #[arg(long)]
        timestamps: bool,
        /// Only the lines of this level or worse: error, warning, info (all but the
        /// details) or debug.
        #[arg(long)]
        level: Option<String>,
        /// Each line as a JSON object, one a line (JSON Lines): its number, stream,
        /// time, level and text, and for a line that is itself JSON, its message and
        /// fields.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The history of a job of a pipeline of a RUNIX server: its runs in the pipelines of
    /// the same name of the same repository, newest first (30 at most), how each ended,
    /// for how long, on which branch and machine.
    History {
        pipeline: u64,
        /// The job: its name, or its full id for a job of a matrix.
        job: String,
        /// As JSON.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Approve a manual job of a pipeline of a RUNIX server that waits for an approval:
    /// it runs, then the jobs that waited for it. Needs the `approve` permission.
    Approve {
        pipeline: u64,
        /// The job: its name, or its full id for a job of a matrix.
        job: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Ask the assistant of a RUNIX server why a job of a pipeline failed (when the
    /// server has one: it is optional).
    Explain {
        pipeline: u64,
        /// The job: its name, or its full id for a job of a matrix.
        job: String,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
}

#[derive(Subcommand)]
enum ToolchainsCommand {
    /// Removes the toolchains no job has used for a while, and what an installation
    /// killed in its middle left. One a job is using stays. RUNIX does it by itself when
    /// it installs one, after 90 days (RUNIX_TOOLCHAINS_UNUSED: another duration, or
    /// `never`).
    Prune {
        /// How long without a job: 90d, 12h…
        #[arg(long, default_value = "90d")]
        unused: String,
        /// Says which, and removes nothing.
        #[arg(long)]
        dry_run: bool,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ImagesCommand {
    /// The images, what each holds, and which are built here.
    List {
        /// Before their names: that of your registry, `registry.example.org/ci/`.
        #[arg(long, default_value = "")]
        prefix: String,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Builds images with the Docker of this machine: `runix-linux-rust` for `rust`. The
    /// proxies and the certificates of this machine (SSL_CERT_FILE) serve what it
    /// downloads, and are not kept in them.
    Build {
        /// Their names: base, rust, node, python, go, java, cpp, dotnet, swift, docker,
        /// security, test, heavy, minimal.
        names: Vec<String>,
        /// All of them.
        #[arg(long, conflicts_with = "names")]
        all: bool,
        /// Before their names: that of your registry, `registry.example.org/ci/`.
        #[arg(long, default_value = "")]
        prefix: String,
        /// The `runix` for Linux they hold (this very program by default, where it is
        /// one of Linux).
        #[arg(long, value_name = "FILE")]
        program: Option<PathBuf>,
        /// Take the official images again, though they are here.
        #[arg(long)]
        pull: bool,
        /// Push each to its registry once built.
        #[arg(long, requires = "prefix")]
        push: bool,
    },
    /// The Dockerfile of an image, to make one of yours from it.
    Dockerfile {
        /// Its name.
        name: String,
    },
}

#[derive(Subcommand)]
enum CacheCommand {
    /// The cache of this project (.runix/cache), as the next `runix pipeline run` would
    /// find it: for each job that keeps one, whether it would reuse an earlier result
    /// (which run, the time it saves) or run, and why (no earlier result, its steps or
    /// which input files changed, an expired result, its artifacts gone); then the
    /// entries of jobs the workflow no longer has. Nothing runs, nothing changes.
    Inspect {
        /// The workflow file, or the name of one in .runix: `ios` for .runix/ios.yml.
        #[arg(default_value = DEFAULT_FILE, value_parser = workflow_file)]
        file: PathBuf,
        /// The branch (by default, the current Git branch).
        #[arg(long)]
        branch: Option<String>,
        /// The tag.
        #[arg(long)]
        tag: Option<String>,
        /// What would start it.
        #[arg(long, default_value = "manual")]
        event: String,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// What the cache decided for each job of a pipeline of a server, and why: reused
    /// (the result of which run, from this machine or another, the time that saved), or
    /// run (no earlier result, its steps or which input files changed, an expired
    /// result, its artifacts gone).
    Explain {
        /// The pipeline.
        pipeline: u64,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: Option<String>,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// The folders jobs keep (`cache: cargo`, or `directories`) that a server holds: by
    /// repository, branch and job, with their key, size, the machine that kept them,
    /// and when a job last used them.
    List {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: Option<String>,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// Those of this repository only (its address, as the pipelines give it).
        #[arg(long)]
        repository: Option<String>,
        /// Those of this branch only.
        #[arg(long)]
        branch: Option<String>,
        /// Those of this job only.
        #[arg(long)]
        job: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Forgets the folders a server holds for a repository (of a branch, of a job), as
    /// `travis cache --delete`: the next run of their jobs starts without them. Needs
    /// the `run` permission.
    Delete {
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: Option<String>,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// The repository (its address, as the pipelines give it).
        #[arg(long)]
        repository: String,
        /// Those of this branch only.
        #[arg(long)]
        branch: Option<String>,
        /// Those of this job only.
        #[arg(long)]
        job: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ProfileCommand {
    /// The profiles, the current one marked with *, never their tokens.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Make a profile the current one; with --here, that of the project here.
    Use {
        /// The profile.
        name: String,
        /// For the project here only: written to its .runix/config.toml (which holds no
        /// token, and can be committed), its commands use it whatever the current one.
        #[arg(long)]
        here: bool,
    },
}

#[derive(Subcommand)]
enum PipelineCommand {
    /// Show the plan of a pipeline before it runs: its jobs, in stages, where they run,
    /// the folders they keep from one run to the next (`cache: cargo`, or
    /// `directories`), and the ones its conditions skip.
    Inspect {
        /// The workflow file, or the name of one in .runix: `ios` for .runix/ios.yml.
        #[arg(default_value = DEFAULT_FILE, value_parser = workflow_file)]
        file: PathBuf,
        /// The branch the pipeline runs for.
        #[arg(long)]
        branch: Option<String>,
        /// The tag the pipeline runs for.
        #[arg(long)]
        tag: Option<String>,
        /// What started it: push, pull_request, tag, cron, manual…
        #[arg(long)]
        event: Option<String>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
        /// Say, for each job, whether this machine can run it, and why not.
        #[arg(long)]
        here: bool,
        /// Mark the jobs whose packages the changes since this Git reference do not
        /// touch (monorepo).
        #[arg(long)]
        since: Option<String>,
    },
    /// Run the pipeline on this machine: each job in its own working directory, logs in
    /// .runix/runs/. Exit code: 0 passed (or hybrid), 1 failed, 3 waiting for an approval.
    Run {
        /// The workflow file, or the name of one in .runix: `ios` for .runix/ios.yml.
        #[arg(default_value = DEFAULT_FILE, value_parser = workflow_file)]
        file: PathBuf,
        /// The branch the pipeline runs for (by default, the current Git branch).
        #[arg(long)]
        branch: Option<String>,
        /// The tag the pipeline runs for.
        #[arg(long)]
        tag: Option<String>,
        /// What started it (by default: manual).
        #[arg(long, default_value = "manual")]
        event: String,
        /// The value of a parameter of the workflow: NAME=VALUE. Repeatable.
        #[arg(long = "parameter", short = 'p', value_name = "NAME=VALUE", value_parser = parameter)]
        parameters: Vec<(String, String)>,
        /// Approve a manual job in advance (its name, or `all`). Repeatable.
        #[arg(long)]
        approve: Vec<String>,
        /// Jobs that may run at the same time (by default, the number of CPUs).
        #[arg(long)]
        jobs: Option<usize>,
        /// Keep the working directories of the jobs.
        #[arg(long)]
        keep: bool,
        /// Only the jobs whose packages the changes since this Git reference touch
        /// (monorepo; when in doubt, every job runs).
        #[arg(long)]
        since: Option<String>,
        /// The other RUNIX its `federate` steps may run pipelines on: a file of peers,
        /// their tokens in the environment variables it names.
        #[arg(long)]
        peers: Option<PathBuf>,
    },
    /// Send the pipeline to a RUNIX server, which hands its jobs to the agents of the
    /// machines that can run them. The source is this repository at its current commit.
    Submit {
        /// The workflow file, or the name of one in .runix: `ios` for .runix/ios.yml.
        #[arg(default_value = DEFAULT_FILE, value_parser = workflow_file)]
        file: PathBuf,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// The Git repository the agents clone (by default, this one).
        #[arg(long)]
        repository: Option<String>,
        /// The commit, branch or tag (by default, the current commit).
        #[arg(long)]
        revision: Option<String>,
        /// The branch the pipeline runs for (by default, the current Git branch).
        #[arg(long)]
        branch: Option<String>,
        /// The tag the pipeline runs for.
        #[arg(long)]
        tag: Option<String>,
        /// What started it.
        #[arg(long, default_value = "manual")]
        event: String,
        /// The value of a parameter of the workflow: NAME=VALUE. Repeatable.
        #[arg(long = "parameter", short = 'p', value_name = "NAME=VALUE", value_parser = parameter)]
        parameters: Vec<(String, String)>,
        /// Approve a manual job in advance (its name, or `all`). Repeatable.
        #[arg(long)]
        approve: Vec<String>,
        /// Follow the pipeline until it ends. Exit code: 0 passed (or hybrid), 1 failed,
        /// 3 waiting for an approval, 4 the server no longer answers (asked for 5 minutes):
        /// how it ends is not known here.
        #[arg(long)]
        wait: bool,
    },
    /// Start the workflow a repository has at a branch or a tag, on a RUNIX server, with the
    /// values of its parameters: nothing of this folder is sent. Its `trigger:`, when it has
    /// one, says `manual: true`. The event is `manual`.
    Start {
        /// The Git repository, as `git clone` takes it (by default, the `origin` of this one).
        #[arg(long)]
        repository: Option<String>,
        /// The branch or the tag (by default, the default branch of the repository).
        #[arg(long = "ref", value_name = "BRANCH_OR_TAG")]
        reference: Option<String>,
        /// The value of a parameter of the workflow: NAME=VALUE. Repeatable.
        #[arg(long = "parameter", short = 'p', value_name = "NAME=VALUE", value_parser = parameter)]
        parameters: Vec<(String, String)>,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// Follow the pipeline until it ends, with the exit codes of `submit --wait`.
        #[arg(long)]
        wait: bool,
    },
    /// Simulate the pipeline on a RUNIX server before it runs: the plan the server would
    /// make of it, where each job would go among its machines, how long it usually takes
    /// there and how it went lately, the secrets it would not be given, and how long the
    /// whole would take. Nothing is queued, nothing runs. Exit code 1 when something
    /// would stop it.
    Simulate {
        /// The workflow file, or the name of one in .runix: `ios` for .runix/ios.yml.
        #[arg(default_value = DEFAULT_FILE, value_parser = workflow_file)]
        file: PathBuf,
        /// The server, e.g. http://127.0.0.1:7878.
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        /// The token (better: RUNIX_TOKEN).
        #[arg(long)]
        token: Option<String>,
        /// The Git repository (by default, this one).
        #[arg(long)]
        repository: Option<String>,
        /// The commit, branch or tag (by default, the current commit).
        #[arg(long)]
        revision: Option<String>,
        /// The branch the pipeline would run for (by default, the current Git branch).
        #[arg(long)]
        branch: Option<String>,
        /// The tag the pipeline would run for.
        #[arg(long)]
        tag: Option<String>,
        /// What would start it.
        #[arg(long, default_value = "manual")]
        event: String,
        /// The value of a parameter of the workflow: NAME=VALUE. Repeatable.
        #[arg(long = "parameter", short = 'p', value_name = "NAME=VALUE", value_parser = parameter)]
        parameters: Vec<(String, String)>,
        /// Approve a manual job in advance (its name, or `all`). Repeatable.
        #[arg(long)]
        approve: Vec<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Replay a pipeline of a RUNIX server at the same commit with the same plan, then
    /// compare it with the original, job by job (result, artifacts by SHA-256, tools).
    /// Exit code with --wait: 0 reproducible, 1 not, 5 when no file of the two could be
    /// compared (no job kept one, or not of the same build).
    Replay {
        /// The pipeline to replay.
        pipeline: u64,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
        /// Wait for the replay, then print the comparison.
        #[arg(long)]
        wait: bool,
        /// Only this job (its name, or its full id for a job of a matrix), without those it
        /// needs.
        #[arg(long)]
        job: Option<String>,
        /// On this agent only.
        #[arg(long, value_name = "AGENT", conflicts_with = "elsewhere")]
        on: Option<String>,
        /// On another agent than the first time, when one can run it.
        #[arg(long)]
        elsewhere: bool,
    },
    /// Cancel a pipeline of a RUNIX server (or one of its jobs, with --job): what had
    /// not ended ends cancelled, and the agents stop what they run of it.
    Cancel {
        pipeline: u64,
        /// Only this job (its name, or its full id for a job of a matrix).
        #[arg(long)]
        job: Option<String>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The log of a pipeline of a RUNIX server: the lines of all its jobs, in the order
    /// they were written, each after the job that wrote it.
    Logs {
        pipeline: u64,
        /// Each line after when it was written.
        #[arg(long)]
        timestamps: bool,
        /// Only the lines of this level or worse: error, warning, info or debug.
        #[arg(long)]
        level: Option<String>,
        /// Each line as a JSON object, one a line (JSON Lines), with its job.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// What a pipeline of a RUNIX server measured (its `measures:` steps): each benchmark,
    /// each figure of a load test, beside what it usually is on the branch, the worst first.
    Measures {
        pipeline: u64,
        /// As JSON, job by job.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The lines the jobs of a pipeline of a RUNIX server ran (their `coverage:` steps),
    /// together, a line once: the share, then the files that miss the most, and which lines.
    Coverage {
        pipeline: u64,
        /// As JSON, every file.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The mutants of the code the tests of a pipeline of a RUNIX server did not notice (its
    /// `mutants:` steps): each with its place, what was changed and its job.
    Mutants {
        pipeline: u64,
        /// As JSON, job by job.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// What the analysis of the code found in a pipeline of a RUNIX server (its `sarif:`
    /// steps): each finding, the most serious first, with its place, its rule and its job.
    Findings {
        pipeline: u64,
        /// Only those of this level or more serious: critical, high, medium or low.
        #[arg(long)]
        severity: Option<String>,
        /// As JSON, job by job.
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Have the assistant of a RUNIX server sum up a pipeline that ended, or the pull
    /// request it ran for (when the server has one, that may be asked about pipelines:
    /// `--assistant-about`).
    Summary {
        pipeline: u64,
        /// What the assistant was sent, after its summary.
        #[arg(long)]
        sent: bool,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Have the assistant of a RUNIX server write a workflow from a few words, or change
    /// one (when the server has one, that may write workflows: `--assistant-about`). It is
    /// checked as `runix validate` does, and printed: nothing is written nor started.
    Write {
        /// What it should do: "test on stable and beta, then publish on a tag".
        wish: String,
        /// The workflow to change, instead of a new one.
        #[arg(long)]
        from: Option<PathBuf>,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Pause a pipeline of a RUNIX server: none of its jobs is handed out until it is
    /// resumed (those running go on).
    Pause {
        pipeline: u64,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Resume a paused pipeline.
    Resume {
        pipeline: u64,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// Approve a pipeline of a pull request from a fork that waits for an approval
    /// (`runix server --approve-forks`): its jobs run. Needs the `approve` permission.
    Approve {
        pipeline: u64,
        #[arg(long, default_value = profile::server(), required = profile::required())]
        server: String,
        #[arg(long)]
        token: Option<String>,
    },
    /// The runs of the project, the latest first.
    List {
        /// As JSON: the report of each run (with --server: the answer of the server as
        /// it is).
        #[arg(long)]
        json: bool,
        /// The pipelines of a RUNIX server instead of the runs of this machine.
        #[arg(long)]
        server: Option<String>,
        /// With --server: only those of this project (`owner/name`).
        #[arg(long, requires = "server")]
        project: Option<String>,
        /// With --server: only those of this branch.
        #[arg(long, requires = "server")]
        branch: Option<String>,
        /// With --server: only the pipelines of this name.
        #[arg(long, requires = "server")]
        name: Option<String>,
        /// With --server: only those in this state.
        #[arg(long, requires = "server", value_parser = ["running", "paused", "passed", "failed", "hybrid", "waiting", "cancelled"])]
        state: Option<String>,
        /// With --server: this page of the list, from 1.
        #[arg(long, requires = "server", value_parser = clap::value_parser!(u32).range(1..))]
        page: Option<u32>,
        /// With --server: how many a page holds (100 at most; 30 by default).
        #[arg(long, requires = "server", value_parser = clap::value_parser!(u32).range(1..=100))]
        per_page: Option<u32>,
        /// With --server: the token (better: RUNIX_TOKEN).
        #[arg(long, requires = "server")]
        token: Option<String>,
    },
    /// Run again what did not pass in a run (the last one, by default), with the workflow
    /// as it was then: the jobs that passed are reused, not run again.
    Retry {
        /// The number of the run to retry.
        #[arg(long)]
        run: Option<u32>,
        /// Approve a manual job in advance (its name, or `all`). Repeatable.
        #[arg(long)]
        approve: Vec<String>,
        /// Jobs that may run at the same time.
        #[arg(long)]
        jobs: Option<usize>,
        /// Keep the working directories of the jobs.
        #[arg(long)]
        keep: bool,
    },
}

/// Colours, only for a terminal, and never with NO_COLOR set.
struct Paint(bool);

impl Paint {
    fn new() -> Paint {
        Paint(std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none())
    }

    fn wrap(&self, code: &str, text: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn ok(&self, text: &str) -> String {
        self.wrap("32", text)
    }

    fn err(&self, text: &str) -> String {
        self.wrap("31", text)
    }

    fn dim(&self, text: &str) -> String {
        self.wrap("2", text)
    }
}

pub(crate) fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("{n} {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// The workflow file `said` on the command line: a name alone, when no file has it, is
/// that of a workflow of the project, `ios` for `.runix/ios.yml`.
fn workflow_file(said: &str) -> Result<PathBuf, std::convert::Infallible> {
    let file = PathBuf::from(said);
    let alone = file.extension().is_none() && file.components().count() == 1;
    if alone && !file.exists() {
        for extension in ["yml", "yaml"] {
            let named = Path::new(".runix").join(said).with_extension(extension);
            if named.is_file() {
                return Ok(named);
            }
        }
    }
    Ok(file)
}

/// Reads and checks a workflow, or prints why it cannot.
fn load(file: &Path, paint: &Paint) -> Result<Workflow, ExitCode> {
    load_with_source(file, paint).map(|(workflow, _)| workflow)
}

/// The workflow, and the file as it is.
fn load_with_source(file: &Path, paint: &Paint) -> Result<(Workflow, String), ExitCode> {
    let source = match std::fs::read_to_string(file) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("{} cannot read {}: {e}", paint.err("✗"), file.display());
            if file == Path::new(DEFAULT_FILE) {
                eprintln!("  create one with `runix init`");
            }
            return Err(ExitCode::FAILURE);
        }
    };
    let read = included::whole(file, &source).and_then(|source| {
        let workflow = runix_workflow::parse(&source)?;
        Ok((workflow, source))
    });
    read.map_err(|e| {
        let problems = e.problems();
        eprintln!(
            "{} workflow invalid · {} · {}",
            paint.err("✗"),
            plural(problems.len(), "problem"),
            file.display()
        );
        for problem in problems {
            eprintln!("  - {problem}");
        }
        ExitCode::FAILURE
    })
}

/// `--parameter NAME=VALUE`.
fn parameter(text: &str) -> Result<(String, String), String> {
    let (name, value) = text.split_once('=').ok_or("NAME=VALUE is expected")?;
    Ok((name.trim().to_owned(), value.to_owned()))
}

/// Gives the workflow the values of its parameters, or says what is wrong with them.
fn give(
    workflow: &mut Workflow,
    values: std::collections::BTreeMap<String, String>,
    paint: &Paint,
) -> Result<(), ExitCode> {
    runix_workflow::parameters::give(workflow, &values).map_err(|problems| {
        for problem in problems {
            eprintln!("{} {problem}", paint.err("✗"));
        }
        eprintln!("  give it with --parameter NAME=VALUE");
        ExitCode::FAILURE
    })
}

/// A finding of a scanner of RUNIX as a report tells it (line 0: none).
fn reported(
    tool: &str,
    severity: runix_security::vulns::Severity,
    rule: &str,
    message: String,
    path: &str,
    line: usize,
) -> runix_tests::sarif::Finding {
    use runix_security::vulns::Severity as Of;
    use runix_tests::sarif::Severity;
    runix_tests::sarif::Finding {
        severity: match severity {
            Of::Critical => Severity::Critical,
            Of::High => Severity::High,
            Of::Medium => Severity::Medium,
            Of::Low | Of::Unknown => Severity::Low,
        },
        tool: tool.to_owned(),
        rule: rule.to_owned(),
        message,
        path: Some(path.to_owned()),
        line: u64::try_from(line).ok().filter(|line| *line > 0),
    }
}

/// Writes what a scanner found in SARIF (`--sarif FILE`), its folder made if need be.
fn write_sarif(
    file: Option<&Path>,
    tool: &str,
    found: Vec<runix_tests::sarif::Finding>,
) -> Result<(), String> {
    let Some(file) = file else {
        return Ok(());
    };
    let failed = |e: std::io::Error| format!("{}: {e}", file.display());
    if let Some(folder) = file.parent().filter(|f| !f.as_os_str().is_empty()) {
        std::fs::create_dir_all(folder).map_err(failed)?;
    }
    let report = runix_tests::sarif::write(tool, env!("CARGO_PKG_VERSION"), &found);
    std::fs::write(file, format!("{report:#}\n")).map_err(failed)
}

/// `runix leaks`.
fn leaks(
    project: &Path,
    history: bool,
    sarif: Option<&Path>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let mut found = runix_security::leaks::in_tree(project);
    if history {
        match runix_security::leaks::in_history(project) {
            Ok(more) => found.extend(more),
            Err(e) => {
                eprintln!("{} history: {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        }
    }
    let told = found.iter().map(|l| {
        let commit = l.commit.as_deref().map(|c| &c[..c.len().min(12)]);
        let of = commit.map_or(String::new(), |c| format!(", in the commit {c}"));
        let message = format!("a secret: {}{of}", l.excerpt);
        reported(
            "runix leaks",
            runix_security::vulns::Severity::High,
            l.rule,
            message,
            &l.file,
            l.line,
        )
    });
    if let Err(e) = write_sarif(sarif, "runix leaks", told.collect()) {
        eprintln!("{} {e}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    if json {
        let list: Vec<serde_json::Value> = found
            .iter()
            .map(|l| {
                serde_json::json!({
                    "rule": l.rule, "file": l.file, "line": l.line,
                    "commit": l.commit, "excerpt": l.excerpt,
                })
            })
            .collect();
        println!("{}", serde_json::Value::Array(list));
    } else {
        for l in &found {
            let at = match &l.commit {
                Some(c) => format!(" · commit {}", &c[..c.len().min(12)]),
                None => String::new(),
            };
            println!(
                "{} {}:{} {} {}{}",
                paint.err("✗"),
                l.file,
                l.line,
                l.rule,
                paint.dim(&l.excerpt),
                paint.dim(&at)
            );
        }
        if found.is_empty() {
            println!(
                "{} no secret found{}",
                paint.ok("✓"),
                if history { ", history included" } else { "" }
            );
        }
    }
    if found.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// `runix iac`.
fn iac(project: &Path, fail_on: &str, sarif: Option<&Path>, json: bool, paint: &Paint) -> ExitCode {
    let Some(threshold) = threshold_of(fail_on, paint) else {
        return ExitCode::FAILURE;
    };
    if !project.is_dir() {
        eprintln!("{} {}: not a folder", paint.err("✗"), project.display());
        return ExitCode::FAILURE;
    }
    let scan = runix_security::iac::scan(project);
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    for (chart, why) in &scan.unread {
        let chart = match chart.trim_end_matches('/') {
            "" => ".",
            chart => chart,
        };
        eprintln!("{} chart {chart} not looked at: {why}", paint.err("–"));
    }
    let charts = match scan.charts {
        0 => String::new(),
        n => format!(" (those of {n} chart{} of Helm too)", plural(n)),
    };
    let looked = format!(
        "{} Dockerfile{}, {} Kubernetes object{}{charts}, {} Compose file{}, {} Terraform file{}",
        scan.dockerfiles,
        plural(scan.dockerfiles),
        scan.manifests,
        plural(scan.manifests),
        scan.compose,
        plural(scan.compose),
        scan.terraform,
        plural(scan.terraform),
    );
    let told = scan.findings.iter().map(|f| {
        let message = format!("{} ({})", f.message, f.place);
        reported("runix iac", f.severity, f.rule, message, &f.file, f.line)
    });
    if let Err(e) = write_sarif(sarif, "runix iac", told.collect()) {
        eprintln!("{} {e}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    findings(&scan.findings, threshold, &looked, json, paint)
}

/// `runix apple`.
fn apple_projects(
    project: &Path,
    fail_on: &str,
    allow: &[String],
    sarif: Option<&Path>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(threshold) = threshold_of(fail_on, paint) else {
        return ExitCode::FAILURE;
    };
    let scan = match apple::scan(project, allow) {
        Ok(scan) => scan,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let told = scan.findings.iter().map(|f| {
        let message = match f.place.as_str() {
            "" => f.message.clone(),
            place => format!("{} ({place})", f.message),
        };
        reported("runix apple", f.severity, f.rule, message, &f.file, f.line)
    });
    if let Err(e) = write_sarif(sarif, "runix apple", told.collect()) {
        eprintln!("{} {e}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    if json {
        let mut whole = scan.json();
        whole["findings"] = serde_json::Value::Array(listed(&scan.findings));
        println!("{whole}");
        let failing = threshold.is_some_and(|t| scan.findings.iter().any(|f| f.severity >= t));
        return match failing {
            true => ExitCode::FAILURE,
            false => ExitCode::SUCCESS,
        };
    }
    apple::told(&scan, paint);
    findings(
        &scan.findings,
        threshold,
        &apple::looked(&scan),
        false,
        paint,
    )
}

/// `runix scripts`.
fn scripts(
    project: &Path,
    fail_on: &str,
    sarif: Option<&Path>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let Some(threshold) = threshold_of(fail_on, paint) else {
        return ExitCode::FAILURE;
    };
    if !project.is_dir() {
        eprintln!("{} {}: not a folder", paint.err("✗"), project.display());
        return ExitCode::FAILURE;
    }
    let scan = runix_security::scripts::scan(project);
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let looked = format!(
        "{} script{}, {} workflow step{}",
        scan.scripts,
        plural(scan.scripts),
        scan.steps,
        plural(scan.steps),
    );
    let told = scan.findings.iter().map(|f| {
        let message = format!("{} ({})", f.message, f.place);
        reported(
            "runix scripts",
            f.severity,
            f.rule,
            message,
            &f.file,
            f.line,
        )
    });
    if let Err(e) = write_sarif(sarif, "runix scripts", told.collect()) {
        eprintln!("{} {e}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    findings(&scan.findings, threshold, &looked, json, paint)
}

/// The level of --fail-on (`Some(None)`: never), or `None` when it is no level.
fn threshold_of(fail_on: &str, paint: &Paint) -> Option<Option<runix_security::vulns::Severity>> {
    use runix_security::vulns::Severity;
    match fail_on {
        "never" => Some(None),
        other => match Severity::parse(other).filter(|s| *s > Severity::Unknown) {
            Some(s) => Some(Some(s)),
            None => {
                eprintln!(
                    "{} --fail-on: critical, high, medium, low or never",
                    paint.err("✗")
                );
                None
            }
        },
    }
}

/// Findings, for a program.
fn listed(found: &[runix_security::iac::Finding]) -> Vec<serde_json::Value> {
    let one = |f: &runix_security::iac::Finding| {
        serde_json::json!({
            "rule": f.rule, "severity": f.severity.name(), "file": f.file,
            "line": f.line, "place": f.place, "message": f.message,
        })
    };
    found.iter().map(one).collect()
}

/// Findings in files, as text or JSON, and whether one is at the threshold.
fn findings(
    found: &[runix_security::iac::Finding],
    threshold: Option<runix_security::vulns::Severity>,
    looked: &str,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_security::vulns::Severity;
    let failing = threshold.is_some_and(|t| found.iter().any(|f| f.severity >= t));
    if json {
        println!("{}", serde_json::Value::Array(listed(found)));
    } else {
        for f in found {
            let label = f.severity.name();
            let mark = match f.severity {
                Severity::Critical | Severity::High => paint.err(label),
                Severity::Medium => paint.wrap("33", label),
                _ => paint.dim(label),
            };
            println!(
                "{mark} {}:{} {} {} {}",
                f.file,
                f.line,
                f.rule,
                match f.place.as_str() {
                    "" => paint.dim("–"),
                    place => paint.dim(&format!("({place})")),
                },
                f.message
            );
        }
        let mark = if failing {
            paint.err("✗")
        } else {
            paint.ok("✓")
        };
        println!(
            "{mark} {} finding{} in {looked}",
            found.len(),
            if found.len() == 1 { "" } else { "s" },
        );
    }
    if failing {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// The packages of a container image: an archive of `docker image save`, or an image of
/// the local Docker, saved to a temporary archive first.
fn image_packages(image: &str) -> Result<runix_security::image::Image, String> {
    let path = Path::new(image);
    if path.is_file() {
        let mut read = runix_security::image::read_archive(path)?;
        name_jars(&mut read);
        return Ok(read);
    }
    let archive = std::env::temp_dir().join(format!("runix-image-{}.tar", std::process::id()));
    let saved = std::process::Command::new("docker")
        .args(["image", "save", image, "-o"])
        .arg(&archive)
        .output()
        .map_err(|e| format!("{image}: not an archive, and docker cannot be run ({e})"))?;
    if !saved.status.success() {
        let _ = std::fs::remove_file(&archive);
        return Err(format!(
            "{image}: not an archive, nor an image of the local Docker ({})",
            String::from_utf8_lossy(&saved.stderr).trim()
        ));
    }
    let read = runix_security::image::read_archive(&archive);
    let _ = std::fs::remove_file(&archive);
    let mut read = read?;
    name_jars(&mut read);
    Ok(read)
}

/// The jars of an image that do not say which one they are, looked for by their content.
fn name_jars(image: &mut runix_security::image::Image) {
    let site = std::env::var("RUNIX_DEPS_DEV_URL").ok();
    let site = site.unwrap_or_else(|| runix_security::outdated::Registries::default().deps_dev);
    if let Err(e) = image.name_jars(&site) {
        eprintln!("the jars without a name were not looked for: {e}");
    }
}

/// `runix dast`.
fn dast(
    url: &str,
    max_pages: usize,
    fail_on: &str,
    ignore: &[String],
    sarif: Option<&Path>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_security::vulns::Severity;
    let threshold = match fail_on {
        "never" => None,
        other => match Severity::parse(other) {
            Some(s) => Some(s),
            None => {
                eprintln!(
                    "{} --fail-on: critical, high, medium, low or never",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            }
        },
    };
    let options = runix_security::dast::Options {
        max_pages,
        ..Default::default()
    };
    let report = match runix_security::dast::scan(url, &options) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let findings: Vec<_> = report
        .findings
        .iter()
        .filter(|f| !ignore.iter().any(|i| i == f.rule))
        .collect();
    let told = findings.iter().map(|f| {
        reported(
            "runix dast",
            f.severity,
            f.rule,
            f.detail.clone(),
            &f.url,
            0,
        )
    });
    if let Err(e) = write_sarif(sarif, "runix dast", told.collect()) {
        eprintln!("{} {e}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    let failing = threshold.is_some_and(|t| findings.iter().any(|f| f.severity >= t));
    if json {
        let list: Vec<serde_json::Value> = findings
            .iter()
            .map(|f| {
                serde_json::json!({
                    "rule": f.rule,
                    "severity": f.severity.name(),
                    "url": f.url,
                    "detail": f.detail,
                    "also": f.also,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({ "pages": report.pages.len(), "findings": list })
        );
    } else {
        for f in &findings {
            let label = f.severity.name();
            let mark = match f.severity {
                Severity::Critical | Severity::High => paint.err(label),
                Severity::Medium => paint.wrap("33", label),
                _ => paint.dim(label),
            };
            println!(
                "{mark} {} {} {}{}",
                f.rule,
                f.url,
                f.detail,
                if f.also > 0 {
                    paint.dim(&format!(" · and {} other pages", f.also))
                } else {
                    String::new()
                }
            );
        }
        let mark = if failing {
            paint.err("✗")
        } else {
            paint.ok("✓")
        };
        println!(
            "{mark} {} finding{} on {} page{}",
            findings.len(),
            if findings.len() == 1 { "" } else { "s" },
            report.pages.len(),
            if report.pages.len() == 1 { "" } else { "s" }
        );
    }
    if failing {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Where what is published of a package is asked.
#[derive(clap::Args, Debug)]
struct RegistrySites {
    /// The sparse index of crates.io (or RUNIX_CRATES_INDEX).
    #[arg(long)]
    crates_index: Option<String>,
    /// The npm registry (or RUNIX_NPM_REGISTRY).
    #[arg(long)]
    npm_registry: Option<String>,
    /// deps.dev (or RUNIX_DEPS_DEV_URL), for Python, Go, Ruby, Maven and NuGet.
    #[arg(long)]
    deps_dev: Option<String>,
    /// The registry of Composer (or RUNIX_PACKAGIST_URL).
    #[arg(long)]
    packagist: Option<String>,
    /// The registry of Dart (or RUNIX_PUB_URL).
    #[arg(long)]
    pub_dev: Option<String>,
    /// The registry of Elixir (or RUNIX_HEX_URL).
    #[arg(long)]
    hex: Option<String>,
    /// That of the packages `jsr:` of Deno (or RUNIX_JSR_URL).
    #[arg(long)]
    jsr: Option<String>,
    /// That of CocoaPods (or RUNIX_COCOAPODS_URL). A pod of another one is not asked there.
    #[arg(long)]
    cocoapods: Option<String>,
}

/// The packages of the lockfiles of `project`, looked up in their registries.
fn looked_up(
    project: &Path,
    sites: RegistrySites,
) -> Result<Vec<runix_security::outdated::Package>, String> {
    use runix_security::outdated::Registries;
    let inventory = runix_security::inventory(project)?;
    let own = Registries::default();
    let of = |given: Option<String>, key: &str, own: String| {
        given.or_else(|| std::env::var(key).ok()).unwrap_or(own)
    };
    let registries = Registries {
        crates_index: of(sites.crates_index, "RUNIX_CRATES_INDEX", own.crates_index),
        npm: of(sites.npm_registry, "RUNIX_NPM_REGISTRY", own.npm),
        deps_dev: of(sites.deps_dev, "RUNIX_DEPS_DEV_URL", own.deps_dev),
        packagist: of(sites.packagist, "RUNIX_PACKAGIST_URL", own.packagist),
        pub_dev: of(sites.pub_dev, "RUNIX_PUB_URL", own.pub_dev),
        hex: of(sites.hex, "RUNIX_HEX_URL", own.hex),
        jsr: of(sites.jsr, "RUNIX_JSR_URL", own.jsr),
        cocoapods: of(sites.cocoapods, "RUNIX_COCOAPODS_URL", own.cocoapods),
    };
    runix_security::outdated::outdated(&inventory.components, &registries)
}

/// `runix risky`.
fn risky(
    project: &Path,
    fail_on: &str,
    sites: RegistrySites,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    let rank = |level: &str| match level {
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    };
    if !matches!(fail_on, "high" | "medium" | "low" | "never") {
        eprintln!(
            "{} --fail-on {fail_on}: high, medium, low or never",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    let packages = match looked_up(project, sites) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    // Each risk of each package, the highest first, then by name.
    let mut risks: Vec<(
        &runix_security::outdated::Package,
        &runix_security::outdated::Risk,
    )> = packages
        .iter()
        .flat_map(|p| p.risks.iter().map(move |r| (p, r)))
        .collect();
    risks.sort_by(|a, b| {
        rank(b.1.level())
            .cmp(&rank(a.1.level()))
            .then(a.0.name.cmp(&b.0.name))
            .then(a.0.version.cmp(&b.0.version))
    });
    let failed = fail_on != "never" && risks.iter().any(|(_, r)| rank(r.level()) >= rank(fail_on));
    if json {
        let list: Vec<serde_json::Value> = risks
            .iter()
            .map(|(p, r)| {
                serde_json::json!({
                    "package": p.purl,
                    "name": p.name,
                    "version": p.version,
                    "level": r.level(),
                    "risk": r.kind(),
                    "why": r.describe(),
                })
            })
            .collect();
        println!("{}", serde_json::Value::Array(list));
    } else {
        for (p, r) in &risks {
            let mark = match r.level() {
                "high" => paint.err("✗"),
                "medium" => paint.wrap("33", "!"),
                _ => paint.dim("·"),
            };
            println!(
                "{mark} {} · {} {} · {}",
                r.level(),
                p.name,
                p.version,
                r.describe()
            );
        }
        for p in packages.iter().filter(|p| p.risks.is_empty()) {
            if let Some(note) = &p.note {
                println!("{} {} {} · {note}", paint.dim("?"), p.name, p.version);
            }
        }
        let count = |level: &str| risks.iter().filter(|(_, r)| r.level() == level).count();
        let at_risk = packages.iter().filter(|p| !p.risks.is_empty()).count();
        let mark = if failed {
            paint.err("✗")
        } else if at_risk > 0 {
            paint.wrap("33", "!")
        } else {
            paint.ok("✓")
        };
        println!(
            "{mark} {at_risk} of {} packages at risk: {} high, {} medium, {} low",
            packages.len(),
            count("high"),
            count("medium"),
            count("low")
        );
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `runix outdated`.
fn outdated(
    project: &Path,
    fail_on: &str,
    sites: RegistrySites,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    if !matches!(fail_on, "any" | "breaking" | "never") {
        eprintln!(
            "{} --fail-on {fail_on}: any, breaking or never",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    let packages = match looked_up(project, sites) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let behind = packages.iter().filter(|p| p.behind.is_some()).count();
    let breaking = packages.iter().filter(|p| p.breaking).count();
    let failed = match fail_on {
        "any" => behind > 0,
        "breaking" => breaking > 0,
        _ => false,
    };
    if json {
        let list: Vec<serde_json::Value> = packages
            .iter()
            .map(|p| {
                serde_json::json!({
                    "package": p.purl,
                    "name": p.name,
                    "version": p.version,
                    "latest": p.latest,
                    "behind": p.behind.map(|b| b.as_str()),
                    "breaking": p.breaking,
                    "note": p.note,
                })
            })
            .collect();
        println!("{}", serde_json::Value::Array(list));
    } else {
        let mut listed: Vec<&runix_security::outdated::Package> =
            packages.iter().filter(|p| p.behind.is_some()).collect();
        // The most behind first, then by name.
        listed.sort_by(|a, b| {
            b.breaking
                .cmp(&a.breaking)
                .then(b.behind.cmp(&a.behind))
                .then(a.name.cmp(&b.name))
        });
        for p in listed {
            let level = p.behind.map(|b| b.as_str()).unwrap_or_default();
            let (mark, kind) = if p.breaking {
                (paint.wrap("33", "!"), format!("{level}, breaking"))
            } else {
                (paint.dim("·"), level.to_owned())
            };
            println!(
                "{mark} {} {} {} {} · {kind}",
                p.name,
                p.version,
                paint.dim("→"),
                p.latest.as_deref().unwrap_or_default()
            );
        }
        for p in packages.iter().filter(|p| p.note.is_some()) {
            println!(
                "{} {} {} · {}",
                paint.dim("?"),
                p.name,
                p.version,
                p.note.as_deref().unwrap_or_default()
            );
        }
        let mark = if failed {
            paint.err("✗")
        } else if behind > 0 {
            paint.wrap("33", "!")
        } else {
            paint.ok("✓")
        };
        println!(
            "{mark} {behind} of {} packages behind their latest version, {breaking} of them breaking",
            packages.len()
        );
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// The licences the packages of an image say they have in it.
type Told = std::collections::BTreeMap<String, Result<(String, String), String>>;

/// The packages of the project, or those of an image and what they say of their licences;
/// what is not read of it is told.
fn inventory_of(
    project: &Path,
    image: Option<&str>,
    paint: &Paint,
) -> Result<(runix_security::Inventory, Option<Told>), String> {
    let Some(name) = image else {
        return Ok((runix_security::inventory(project)?, None));
    };
    let mut found = image_packages(name)?;
    for what in &found.unread {
        eprintln!("{}", paint.err(&format!("not read: {what}")));
    }
    for jar in &found.nameless {
        eprintln!("no known package: {}", jar.path);
    }
    let told = std::mem::take(&mut found.licences);
    Ok((found.inventory(name), Some(told)))
}

fn licences_of(
    project: &Path,
    inventory: &runix_security::Inventory,
    told: Option<Told>,
    sites: LicenceSites,
) -> Result<Vec<runix_security::licenses::Licensed>, String> {
    let (packages, sites) = (&inventory.components, sites.read());
    match told {
        Some(told) => runix_security::licenses::of_image(&told, packages, &sites),
        None => runix_security::licenses::licenses(project, packages, &sites),
    }
}

/// `runix licenses`.
fn licenses(
    project: &Path,
    image: Option<&str>,
    deny: Vec<String>,
    allow: Vec<String>,
    sites: LicenceSites,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_security::licenses::{Policy, refused};
    let policy = Policy { allow, deny };
    let (inventory, told) = match inventory_of(project, image, paint) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let packages = match licences_of(project, &inventory, told, sites) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let verdicts: Vec<Option<String>> = packages.iter().map(|p| refused(&policy, p)).collect();
    let count = verdicts.iter().flatten().count();
    if json {
        let list: Vec<serde_json::Value> = packages
            .iter()
            .zip(&verdicts)
            .map(|(p, refusal)| {
                serde_json::json!({
                    "package": p.purl,
                    "license": p.license,
                    "from": p.from,
                    "refused": refusal,
                })
            })
            .collect();
        println!("{}", serde_json::Value::Array(list));
    } else {
        // How many packages under each licence, the most common first.
        let mut by: std::collections::BTreeMap<String, usize> = Default::default();
        for p in &packages {
            *by.entry(
                p.license
                    .clone()
                    .unwrap_or_else(|| "(no SPDX licence)".into()),
            )
            .or_default() += 1;
        }
        let mut by: Vec<(String, usize)> = by.into_iter().collect();
        by.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (license, n) in &by {
            println!("{n:>5} {license}");
        }
        for p in packages.iter().filter(|p| p.license.is_none()) {
            println!("{} {} {}", paint.dim("?"), p.purl, paint.dim(&p.from));
        }
        for (p, refusal) in packages.iter().zip(&verdicts) {
            if let Some(refusal) = refusal {
                println!("{} {} {refusal}", paint.err("✗"), p.purl);
            }
        }
        let mark = if count > 0 {
            paint.err("✗")
        } else {
            paint.ok("✓")
        };
        println!(
            "{mark} {} packages, {} licences ({}){}",
            packages.len(),
            by.len(),
            inventory.lockfiles.join(", "),
            if policy.is_empty() {
                String::new()
            } else {
                format!(", {count} refused")
            }
        );
    }
    if count > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `runix vulns`.
#[allow(clippy::too_many_arguments)]
fn vulns(
    project: &Path,
    image: Option<&str>,
    sbom: Option<&Path>,
    fail_on: &str,
    allow_unread: bool,
    exceptions: &[runix_security::vulns::Exception],
    osv: Option<String>,
    json: bool,
    paint: &Paint,
) -> ExitCode {
    use runix_security::vulns::Severity;
    let Some(threshold) = threshold_of(fail_on, paint) else {
        return ExitCode::FAILURE;
    };
    // Where the packages of languages of an image are.
    let mut places = std::collections::BTreeMap::new();
    // The packages, what they were read from, those nothing can be asked about, and the
    // lockfiles that were not read.
    let read = match (image, sbom) {
        (_, Some(sbom)) => std::fs::read_to_string(sbom)
            .map_err(|e| format!("{}: {e}", sbom.display()))
            .and_then(|text| {
                runix_security::read_sbom(&text).ok_or_else(|| {
                    format!(
                        "{}: not an SBOM in JSON (CycloneDX or SPDX)",
                        sbom.display()
                    )
                })
            })
            .map(|read| {
                let format = if read.format == "cyclonedx" {
                    "CycloneDX"
                } else {
                    "SPDX"
                };
                (
                    read.packages,
                    format!("{}: {format}", sbom.display()),
                    read.unidentified,
                    Vec::new(),
                )
            }),
        (Some(image), None) => image_packages(image).map(|i| {
            places = i.places;
            let mut name = match &i.distro {
                Some(distro) => format!("{} {}", distro.id, distro.version),
                None => "no distribution".into(),
            };
            if let Some(tag) = i.tags.first().filter(|t| t.as_str() != image) {
                name = format!("{tag}, {name}");
            }
            (
                i.components,
                format!("{image}: {name}"),
                i.nameless.into_iter().map(|jar| jar.path).collect(),
                i.unread,
            )
        }),
        (None, None) => runix_security::everything(project).and_then(|(components, found)| {
            if found.read.is_empty() {
                return Err(format!(
                    "{}: no lockfile it reads ({}){}",
                    project.display(),
                    runix_security::lockfiles::READ.join(", "),
                    if found.unread.is_empty() {
                        String::new()
                    } else {
                        format!(", but {}", found.unread.join(", "))
                    }
                ));
            }
            Ok((components, found.read.join(", "), Vec::new(), found.unread))
        }),
    };
    let (components, origin, unidentified, unread) = match read {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let osv = osv
        .or_else(|| std::env::var("RUNIX_OSV_URL").ok())
        .unwrap_or_else(|| "https://api.osv.dev".into());
    let runix_security::vulns::Scan {
        findings,
        mut uncovered,
    } = match runix_security::vulns::scan(&osv, &components) {
        Ok(scan) => scan,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    // None was asked about: that no flaw is known of them says nothing.
    let nothing_asked = !components.is_empty() && uncovered.len() >= components.len();
    uncovered.extend(unidentified);
    let incomplete = threshold.is_some() && !allow_unread && !unread.is_empty();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let accepted = |f: &runix_security::vulns::Finding| {
        exceptions
            .iter()
            .any(|e| e.accepts(&f.ids, f.malicious, now))
    };
    let failing = incomplete
        || threshold.is_some_and(|t| findings.iter().any(|f| f.blocks(t) && !accepted(f)));
    // Beside the list, on the error output with --json.
    let mut beside: Vec<String> = unread.iter().map(|f| format!("not read: {f}")).collect();
    if !uncovered.is_empty() {
        beside.push(format!(
            "not covered by OSV: {} package{} ({})",
            uncovered.len(),
            if uncovered.len() == 1 { "" } else { "s" },
            first_of(&uncovered, 5)
        ));
    }
    let unpinned: Vec<String> = components
        .iter()
        .filter(|c| c.unpinned)
        .map(|c| c.purl.clone())
        .collect();
    if !unpinned.is_empty() {
        beside.push(format!(
            "without a checksum in its lockfile: {} package{} ({})",
            unpinned.len(),
            if unpinned.len() == 1 { "" } else { "s" },
            first_of(&unpinned, 5)
        ));
    }
    if json {
        let list: Vec<serde_json::Value> = findings
            .iter()
            .map(|f| {
                let mut one = serde_json::json!({
                    "package": f.purl,
                    "ids": f.ids,
                    "summary": f.summary,
                    "severity": f.severity.name(),
                    "score": f.score,
                    "fixed": f.fixed,
                    "malicious": f.malicious,
                    "accepted": accepted(f),
                });
                if let Some(paths) = places.get(&f.purl) {
                    one["paths"] = serde_json::json!(paths);
                }
                one
            })
            .collect();
        println!("{}", serde_json::Value::Array(list));
        for line in &beside {
            eprintln!("{line}");
        }
    } else {
        for f in &findings {
            let label = f.severity.name();
            let mark = match f.severity {
                _ if f.malicious => paint.err("MALICIOUS"),
                _ if f.informational => paint.dim("notice"),
                Severity::Critical | Severity::High => paint.err(label),
                Severity::Medium => paint.wrap("33", label),
                _ => paint.dim(label),
            };
            // Judged by its name and version all the same: that may not be what it holds.
            let elsewhere = components
                .iter()
                .find(|c| c.purl == f.purl)
                .and_then(|c| c.from_elsewhere())
                .map(|from| paint.dim(&format!(" · from {from}")))
                .or_else(|| {
                    let paths = places.get(&f.purl)?;
                    Some(paint.dim(&format!(" · in {}", first_of(paths, 2))))
                })
                .unwrap_or_default();
            println!(
                "{mark} {} {} {}{}{elsewhere}{}",
                f.purl,
                f.ids.join(" "),
                f.summary,
                if f.malicious {
                    paint.dim(" · remove it, and change what it could read")
                } else if f.fixed.is_empty() {
                    paint.dim(" · no fixed version")
                } else {
                    paint.dim(&format!(" · fixed in {}", f.fixed.join(", ")))
                },
                if accepted(f) {
                    paint.dim(" · accepted for now")
                } else {
                    String::new()
                }
            );
        }
        for line in &beside {
            println!("{}", paint.wrap("33", line));
        }
        let mark = if failing {
            paint.err("✗")
        } else {
            paint.ok("✓")
        };
        let malicious = findings.iter().filter(|f| f.malicious).count();
        let unrated = findings
            .iter()
            .filter(|f| !f.malicious && !f.informational && f.severity == Severity::Unknown)
            .count();
        let flaws = findings.len() - malicious;
        if nothing_asked && findings.is_empty() {
            println!(
                "{} OSV knows no package of this kind: whether they have flaws is not known ({origin})",
                if failing {
                    mark
                } else {
                    paint.wrap("33", "–")
                },
            );
        } else {
            println!(
                "{mark} {}{flaws} vulnerabilit{}{} in {} packages ({origin})",
                match malicious {
                    0 => String::new(),
                    1 => "1 malicious package, ".into(),
                    n => format!("{n} malicious packages, "),
                },
                if flaws == 1 { "y" } else { "ies" },
                if unrated == 0 {
                    String::new()
                } else {
                    format!(" ({unrated} not rated)")
                },
                components.len(),
            );
        }
    }
    if incomplete {
        eprintln!(
            "{} the project was read in part: nothing is known of the packages of {}. Check them with an SBOM their tool writes (--sbom), or pass --allow-unread",
            paint.err("✗"),
            first_of(&unread, 5)
        );
    }
    if failing {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// The first `shown` of a list, and how many more.
pub(crate) fn first_of(list: &[String], shown: usize) -> String {
    let more = list.len().saturating_sub(shown);
    let named = list[..list.len().min(shown)].join(", ");
    if more == 0 {
        named
    } else {
        format!("{named} and {more} more")
    }
}

/// Where the licences of the packages that are not installed here are asked.
#[derive(clap::Args, Debug)]
struct LicenceSites {
    /// The API of crates.io (or RUNIX_CRATES_URL), for the licences of the crates Cargo
    /// did not unpack here.
    #[arg(long)]
    crates_io: Option<String>,
    /// The npm registry (or RUNIX_NPM_REGISTRY), for those of the packages that are not in
    /// node_modules.
    #[arg(long)]
    npm_registry: Option<String>,
    /// PyPI (or RUNIX_PYPI_URL), for those that are in no virtual environment.
    #[arg(long)]
    pypi: Option<String>,
    /// deps.dev (or RUNIX_DEPS_DEV_URL), for the Go modules whose files are not here or are
    /// no licence known. A private module (GOPRIVATE) is never asked.
    #[arg(long)]
    deps_dev: Option<String>,
    /// The licence of a package that says none for sure, once you have read it:
    /// PACKAGE=LICENCE, a package URL and an SPDX expression
    /// (`pkg:pypi/packaging@24.0=Apache-2.0 OR BSD-2-Clause`; without a version, for all
    /// of them). Can be given several times.
    #[arg(long, value_name = "PACKAGE=LICENCE", value_parser = known_licence)]
    known: Vec<(String, String)>,
}

fn known_licence(given: &str) -> Result<(String, String), String> {
    let (package, licence) = given
        .split_once('=')
        .map(|(package, licence)| (package.trim(), licence.trim()))
        .filter(|(package, _)| package.starts_with("pkg:"))
        .ok_or("PACKAGE=LICENCE, as pkg:pypi/packaging@24.0=Apache-2.0")?;
    runix_security::licenses::parse(licence)?;
    Ok((package.to_owned(), licence.to_owned()))
}

impl LicenceSites {
    fn given(&self) -> bool {
        [
            &self.crates_io,
            &self.npm_registry,
            &self.pypi,
            &self.deps_dev,
        ]
        .iter()
        .any(|site| site.is_some())
            || !self.known.is_empty()
    }

    fn read(self) -> runix_security::licenses::Sites {
        let own = runix_security::licenses::Sites::default();
        let of = |given: Option<String>, key: &str| given.or_else(|| std::env::var(key).ok());
        runix_security::licenses::Sites {
            known: self.known.into_iter().collect(),
            crates: match of(self.crates_io, "RUNIX_CRATES_URL") {
                // Another registry than crates.io itself is not held to its pace.
                Some(url) => runix_security::licenses::CratesIo {
                    url,
                    pace: std::time::Duration::ZERO,
                },
                None => own.crates,
            },
            npm: of(self.npm_registry, "RUNIX_NPM_REGISTRY").unwrap_or(own.npm),
            pypi: of(self.pypi, "RUNIX_PYPI_URL").unwrap_or(own.pypi),
            deps_dev: of(self.deps_dev, "RUNIX_DEPS_DEV_URL").unwrap_or(own.deps_dev),
        }
    }
}

/// `runix sbom`. `licenses`: looked up, from these sites, and written in the SBOM.
fn sbom(
    project: &Path,
    image: Option<&str>,
    format: &str,
    output: Option<&Path>,
    licenses: Option<LicenceSites>,
    paint: &Paint,
) -> ExitCode {
    let (mut inventory, told) = match inventory_of(project, image, paint) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let looked = licenses.is_some();
    if let Some(sites) = licenses {
        match licences_of(project, &inventory, told, sites) {
            Ok(found) => {
                inventory.licenses = found
                    .into_iter()
                    .filter_map(|p| Some((p.purl, p.license?)))
                    .collect();
            }
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                return ExitCode::FAILURE;
            }
        }
    }
    let document = match format {
        "cyclonedx" => runix_security::cyclonedx(&inventory),
        "spdx" => runix_security::spdx(&inventory),
        other => {
            eprintln!(
                "{} unknown format `{other}`: cyclonedx or spdx",
                paint.err("✗")
            );
            return ExitCode::FAILURE;
        }
    };
    let text = serde_json::to_string_pretty(&document).unwrap_or_default() + "\n";
    match output {
        Some(path) => {
            if let Err(e) = std::fs::write(path, &text) {
                eprintln!("{} {}: {e}", paint.err("✗"), path.display());
                return ExitCode::FAILURE;
            }
            let licensed = if looked {
                format!(" · {} with a licence", inventory.licenses.len())
            } else {
                String::new()
            };
            eprintln!(
                "{} {} packages from {}{licensed} · {format} · {}",
                paint.ok("✓"),
                inventory.components.len(),
                inventory.lockfiles.join(", "),
                path.display()
            );
        }
        None => print!("{text}"),
    }
    if image.is_some() {
        return ExitCode::SUCCESS;
    }
    // It describes the project at its root: the lockfiles it does not hold are said.
    match runix_security::lockfiles::find(project) {
        Ok(found) => {
            let others: Vec<String> = found
                .read
                .into_iter()
                .filter(|l| !inventory.lockfiles.contains(l))
                .chain(found.unread)
                .collect();
            if !others.is_empty() {
                eprintln!(
                    "{} not in this SBOM: the packages of {}",
                    paint.wrap("33", "!"),
                    first_of(&others, 10)
                );
            }
        }
        Err(e) => eprintln!("{} {e}", paint.wrap("33", "!")),
    }
    ExitCode::SUCCESS
}

fn init(force: bool, template: Option<starter::Template>, paint: &Paint) -> ExitCode {
    let path = Path::new(DEFAULT_FILE);
    if path.exists() && !force {
        eprintln!(
            "{} {DEFAULT_FILE} already exists (use --force to replace it)",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let found = starter::detect(&here);
    // Several kinds: asked on a terminal, the first one otherwise.
    let template = template
        .or_else(|| {
            let options: Vec<String> = found
                .iter()
                .map(|(t, file)| format!("{} ({file})", t.name()))
                .collect();
            let chosen = ask::choose("Which kind of project is it?", &options);
            found.get(chosen).map(|(t, _)| *t)
        })
        .unwrap_or(starter::Template::Generic);
    let text = starter::workflow(template, &here);
    // The runs and their artifacts stay out of Git.
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, &text))
        .and_then(|()| {
            std::fs::write(
                ".runix/.gitignore",
                "runs/\nartifacts/\ncache/\nbenchmarks/\n",
            )
        });
    if let Err(e) = written {
        eprintln!("{} cannot write {DEFAULT_FILE}: {e}", paint.err("✗"));
        return ExitCode::FAILURE;
    }
    let why = found
        .iter()
        .find(|(t, _)| *t == template)
        .map_or_else(String::new, |(_, file)| format!(" ({file})"));
    let pinned = starter::pinned(template, &here).map_or_else(String::new, |v| {
        format!(" · {} {v}", starter::language(template, &here))
    });
    println!(
        "{} created {DEFAULT_FILE} · {}{why}{pinned}",
        paint.ok("✓"),
        template.name()
    );
    for (other, file) in found.iter().filter(|(t, _)| *t != template) {
        println!(
            "  also {} ({file}): runix init --force --template {}",
            other.name(),
            other.name()
        );
    }
    ExitCode::SUCCESS
}

fn plugins(command: PluginCommand, paint: &Paint) -> ExitCode {
    fn describe(plugin: &runix_plugin::Plugin) -> (&runix_plugin::Manifest, Vec<String>) {
        let m = &plugin.manifest;
        let inputs: Vec<String> = m
            .inputs
            .iter()
            .map(|(name, input)| match (&input.default, input.required) {
                (Some(default), _) => format!("{name} = {default}"),
                (None, true) => format!("{name} (required)"),
                (None, false) => name.clone(),
            })
            .collect();
        (m, inputs)
    }
    match command {
        PluginCommand::Push { dir, server, token } => plugin::push(&dir, &server, token, paint),
        PluginCommand::Add {
            plugin,
            force,
            server,
            token,
        } => plugin::add(&plugin, force, &server, token, paint),
        PluginCommand::Available {
            json,
            server,
            token,
        } => plugin::available(json, &server, token, paint),
        PluginCommand::Check { dir } => {
            match runix_plugin::load(&dir, runix_plugin::Origin::Project) {
                Ok(plugin) => {
                    let (m, inputs) = describe(&plugin);
                    println!(
                        "{} plugin {} {} · run: {}{}",
                        paint.ok("✓"),
                        m.name,
                        m.version,
                        m.run,
                        if inputs.is_empty() {
                            String::new()
                        } else {
                            format!(" · inputs: {}", inputs.join(", "))
                        }
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{} {e}", paint.err("✗"));
                    ExitCode::FAILURE
                }
            }
        }
        PluginCommand::List { json } => {
            let here = std::env::current_dir().unwrap_or_default();
            let folders = runix_plugin::folders(Some(&here));
            let found = runix_plugin::list(&folders);
            let wrong = found.iter().any(Result::is_err);
            if json {
                let items: Vec<serde_json::Value> = found
                    .iter()
                    .map(|plugin| match plugin {
                        Ok(plugin) => {
                            let m = &plugin.manifest;
                            serde_json::json!({
                                "name": m.name,
                                "version": m.version.to_string(),
                                "origin": plugin.origin.to_string(),
                                "dir": plugin.dir,
                                "description": m.description,
                                "run": m.run,
                                "inputs": m.inputs.iter().map(|(name, input)| serde_json::json!({
                                    "name": name,
                                    "required": input.required,
                                    "default": input.default.as_ref().map(ToString::to_string),
                                    "description": input.description,
                                })).collect::<Vec<_>>(),
                            })
                        }
                        Err(e) => serde_json::json!({ "error": e }),
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items).unwrap_or_default()
                );
            } else if found.is_empty() {
                println!(
                    "no plugin: none in {} here, none in the folders of {}",
                    runix_plugin::PROJECT_DIR,
                    runix_plugin::PATH_VARIABLE
                );
            } else {
                for plugin in &found {
                    match plugin {
                        Ok(plugin) => {
                            let (m, inputs) = describe(plugin);
                            println!(
                                "{} {} {} {}{}",
                                m.name,
                                m.version,
                                paint.dim(&format!("{} · {}", plugin.origin, plugin.dir.display())),
                                m.description.as_deref().unwrap_or(""),
                                if inputs.is_empty() {
                                    String::new()
                                } else {
                                    format!("\n  inputs: {}", inputs.join(", "))
                                }
                            );
                        }
                        Err(e) => println!("{} {e}", paint.err("✗")),
                    }
                }
            }
            if wrong {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
    }
}

fn validate(file: &Path, paint: &Paint) -> ExitCode {
    let Ok(workflow) = load(file, paint) else {
        return ExitCode::FAILURE;
    };
    // Every job, whatever the branch: the conditions do not change the graph.
    let plan = runix_workflow::plan(&workflow, &Context::default());
    println!(
        "{} workflow valid · {} · {} · DAG acyclic",
        paint.ok("✓"),
        plural(plan.jobs.len(), "job"),
        plural(plan.stages.len(), "stage")
    );
    ExitCode::SUCCESS
}

fn print_plan(plan: &Plan, here: Option<&runix_runner_agent::Profile>, paint: &Paint) {
    println!(
        "pipeline {} · {} · {} · {} to run",
        plan.name,
        plural(plan.jobs.len(), "job"),
        plural(plan.stages.len(), "stage"),
        plan.runnable()
    );
    let width = plan
        .jobs
        .iter()
        .map(|j| j.id.chars().count())
        .max()
        .unwrap_or(0);
    for (number, stage) in plan.stages.iter().enumerate() {
        println!("{}", paint.dim(&format!("stage {}", number + 1)));
        for &index in stage {
            let job = &plan.jobs[index];
            let mark = if job.skip.is_some() {
                paint.dim("○")
            } else {
                paint.ok("●")
            };
            let mut line = format!(
                "  {mark} {:<width$}  {} · {}",
                job.id, job.target, job.execution
            );
            if job.manual {
                line.push_str(" · manual approval");
            }
            if !job.when.is_success() {
                line.push_str(&paint.dim(&format!("  when: {}", job.when)));
            }
            if let Some(condition) = &job.condition {
                line.push_str(&paint.dim(&format!("  decided then: if {condition}")));
            }
            if let Some(machine) = here
                && job.skip.is_none()
            {
                if job.execution == Execution::Simulated {
                    line.push_str(&paint.dim("  here: simulated, no machine needed"));
                } else {
                    match runix_scheduler::fits(&runix_scheduler::Need::of(job), machine) {
                        Ok(()) => line.push_str(&format!("  here: {}", paint.ok("✓"))),
                        Err(reason) => {
                            line.push_str(&format!("  here: {} {reason}", paint.err("✗")))
                        }
                    }
                }
            }
            match &job.skip {
                Some(Skip::Condition(condition)) => {
                    line.push_str(&paint.dim(&format!("  skipped: if {condition}")));
                }
                Some(Skip::Dependency(job)) => {
                    line.push_str(&paint.dim(&format!("  skipped: {job} will not run")));
                }
                Some(Skip::Unaffected(why)) => {
                    line.push_str(&paint.dim(&format!("  skipped: not affected ({why})")));
                }
                None => {}
            }
            println!("{line}");
            // The folders it keeps, those of its tools as they are in this project.
            if job.skip.is_none()
                && let Some(kit) = runix_executor::tools::kit(job, &project())
            {
                for line in kit.lines() {
                    println!("{}", paint.dim(&format!("      {line}")));
                }
            }
        }
    }
    let simulated = plan
        .jobs
        .iter()
        .filter(|j| j.skip.is_none() && j.execution == Execution::Simulated)
        .count();
    if simulated > 0 {
        println!(
            "{}",
            paint.dim(&format!(
                "{} simulated: their results will be marked as such",
                plural(simulated, "job")
            ))
        );
    }
}

/// The current Git branch of the folder, if any.
fn git_branch() -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()?;
    let branch = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !branch.is_empty() && branch != "HEAD").then_some(branch)
}

/// How a flaky test evolved, in one line.
fn flakiness(f: &runix_tests::Flakiness) -> String {
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    let since = match f.passed_since {
        0 => "failed in the latest run that ran it".to_owned(),
        1 => "passed in the run since".to_owned(),
        n => format!("passed in the {n} runs since"),
    };
    format!(
        "{} · flaky on {} · failed in {} of their {} · last failed in #{}, {}",
        f.test,
        plural(f.commits.len(), "commit"),
        f.failures,
        plural(f.runs, "run"),
        f.last_failure,
        since
    )
}

fn seconds(duration: Duration) -> String {
    format!("{:.1}s", duration.as_secs_f64())
}

/// The peers of a file (`--peers`), their tokens read from the environment.
/// The credentials of a file (`--git-credentials`), their tokens read from the
/// environment.
pub(crate) fn read_git_credentials(
    path: &Path,
) -> Result<Vec<runix_runner::credentials::GitCredential>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    runix_runner::credentials::read(&text, |name| std::env::var(name).ok())
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub(crate) fn read_peers(path: &Path) -> Result<Vec<runix_executor::federation::Peer>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    runix_executor::federation::peers(&text, |name| std::env::var(name).ok())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// `runix pipeline run`.
/// How a pipeline is started: what for, and whether it retries an earlier run.
struct Start {
    source: String,
    context: Context,
    retry: Option<runix_executor::Report>,
    /// Only what the changes since this Git reference touch.
    since: Option<String>,
    /// The other RUNIX its `federate` steps may use (`--peers`).
    peers: Vec<runix_executor::federation::Peer>,
}

/// `runix cache inspect`: what the cache of this project would decide for each job of
/// the plan now, and the entries no job of it has any more.
/// Asks, from a step of a job, for `paths` to be kept as artifacts: each one's name, and
/// where it is in the workspace.
fn upload(paths: &[PathBuf], name: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let variable = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let (Some(file), Some(workspace)) = (variable("RUNIX_ARTIFACTS"), variable("RUNIX_WORKSPACE"))
    else {
        return Err("no job here: a step of a job keeps its artifacts, by its script".into());
    };
    if name.is_some() && paths.len() > 1 {
        return Err("--name names one artifact: give one path, their folder for example".into());
    }
    let workspace = PathBuf::from(workspace);
    let workspace = workspace
        .canonicalize()
        .map_err(|e| format!("{}: {e}", workspace.display()))?;
    let mut kept = Vec::new();
    for path in paths {
        let shown = path.display();
        let whole = path.canonicalize().map_err(|e| format!("{shown}: {e}"))?;
        let inside = whole
            .strip_prefix(&workspace)
            .map_err(|_| format!("{shown} is not in the workspace of the job"))?;
        let text = |path: &std::ffi::OsStr| {
            let text = path.to_str().filter(|t| !t.contains(['\n', '\r']));
            text.map(str::to_owned)
                .ok_or_else(|| format!("{shown}: a name that is no text is not kept"))
        };
        let of = match (name, inside.file_name()) {
            (Some(name), _) => name.to_owned(),
            (None, Some(name)) => text(name)?,
            (None, None) => return Err("the whole workspace: say its name (--name)".into()),
        };
        if of.contains(['=', '\n', '\r']) || runix_executor::slug(&of).is_empty() {
            return Err(format!("`{of}` cannot be the name of an artifact (--name)"));
        }
        let mut at = text(inside.as_os_str())?;
        if cfg!(windows) {
            at = at.replace('\\', "/");
        }
        if at.is_empty() {
            at.push('.');
        }
        kept.push((of, at));
    }
    let lines: String = kept.iter().map(|(n, p)| format!("{n}={p}\n")).collect();
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut file| std::io::Write::write_all(&mut file, lines.as_bytes()))
        .map_err(|e| format!("{}: {e}", Path::new(&file).display()))?;
    Ok(kept)
}

fn inspect_cache(plan: &runix_workflow::Plan, json: bool, paint: &Paint) -> ExitCode {
    let project = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let cache = runix_cache::Cache::of(&project);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut jobs = Vec::new();
    for job in &plan.jobs {
        let Some(verdict) = runix_executor::cache_verdict(job, &project) else {
            continue;
        };
        let (verdict, entry) = match verdict {
            Ok(found) => found,
            Err(why) => (Err(runix_cache::Cause::Unavailable { why }), None),
        };
        jobs.push((job.id.clone(), verdict, entry));
    }
    let planned: std::collections::HashSet<&str> =
        plan.jobs.iter().map(|j| j.id.as_str()).collect();
    let entries = cache.entries();
    let gone: Vec<&runix_cache::Entry> = entries
        .iter()
        .map(|(_, e)| e)
        .filter(|e| !planned.contains(e.job.as_str()))
        .collect();
    let expires = |entry: &runix_cache::Entry| entry.at + cache.max_age.as_secs();
    if json {
        let jobs: Vec<serde_json::Value> = jobs
            .iter()
            .map(|(id, verdict, entry)| match verdict {
                Ok((run, saved)) => serde_json::json!({
                    "job": id,
                    "reused": true,
                    "run": run,
                    "saves_ms": u64::try_from(saved.as_millis()).unwrap_or(u64::MAX),
                    "inputs": entry.as_ref().map_or(0, |e| e.inputs.len()),
                    "expires_at": entry.as_ref().map(expires),
                }),
                Err(cause) => serde_json::json!({
                    "job": id,
                    "reused": false,
                    "cause": cause.kind(),
                    "why": cause.explain(),
                    "last_run": entry.as_ref().map(|e| e.run),
                }),
            })
            .collect();
        let gone: Vec<serde_json::Value> = gone
            .iter()
            .map(|e| serde_json::json!({ "job": e.job, "run": e.run, "at": e.at }))
            .collect();
        let report = serde_json::json!({
            "folder": runix_cache::DIR,
            "entries": entries.len(),
            "jobs": jobs,
            "not_in_the_workflow": gone,
        });
        return match serde_json::to_string_pretty(&report) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                ExitCode::FAILURE
            }
        };
    }
    if jobs.is_empty() {
        println!(
            "no job of {} keeps its result: add `cache: true` (or `cache: {{ inputs: [...] }}`) to a job",
            plan.name
        );
    }
    for (id, verdict, entry) in &jobs {
        match verdict {
            Ok((run, saved)) => {
                let left = entry
                    .as_ref()
                    .map(|e| expires(e).saturating_sub(now) / (24 * 3600))
                    .unwrap_or_default();
                println!(
                    "{} {id} · reused: the result of run #{run}, saves {} · {} input file{} · expires in {left} d",
                    paint.ok("✓"),
                    seconds(*saved),
                    entry.as_ref().map_or(0, |e| e.inputs.len()),
                    if entry.as_ref().map_or(0, |e| e.inputs.len()) == 1 {
                        ""
                    } else {
                        "s"
                    },
                );
            }
            Err(cause) => println!("{} {id} · runs: {}", paint.wrap("33", "↻"), cause.explain()),
        }
    }
    for entry in &gone {
        println!(
            "· {} · run #{} · no longer a job of the workflow: its entry expires with the others",
            entry.job, entry.run
        );
    }
    println!(
        "{} · {} entr{}",
        runix_cache::DIR,
        entries.len(),
        if entries.len() == 1 { "y" } else { "ies" }
    );
    ExitCode::SUCCESS
}

fn run_pipeline(
    workflow: &Workflow,
    start: Start,
    approve: Vec<String>,
    jobs: Option<usize>,
    keep: bool,
    paint: &Paint,
) -> ExitCode {
    let Start {
        source,
        context,
        retry,
        since,
        peers,
    } = start;
    let mut plan = runix_workflow::plan(workflow, &context);
    if let Some(reference) = &since {
        narrow(&mut plan, reference, paint);
    }
    let width = plan
        .jobs
        .iter()
        .map(|j| j.id.chars().count())
        .max()
        .unwrap_or(0);
    println!(
        "pipeline {} · {} · branch {}",
        plan.name,
        plural(plan.jobs.len(), "job"),
        context.branch.as_deref().unwrap_or("none")
    );
    let colour = paint.0;
    let allowed: std::collections::HashSet<String> = plan
        .jobs
        .iter()
        .filter(|j| j.allow_failure)
        .map(|j| j.id.clone())
        .collect();
    // In a CI (GitHub Actions, GitLab CI): the log of each job whole once it ends, in a
    // group of that CI, its failure an annotation, the jobs the summary of the step.
    let ci = host::Host::detect();
    let held: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>> =
        Arc::default();
    let rows: Arc<std::sync::Mutex<Vec<host::Row>>> = Arc::default();
    let (held_by_print, rows_by_print) = (held.clone(), rows.clone());
    // A step as its workflow calls it.
    let planned = plan.jobs.clone();
    let told = move |id: &str, step: usize| {
        (planned.iter().find(|j| j.id == id))
            .map_or_else(|| format!("step {step}"), |j| j.step(step))
    };
    let print = move |event: &Event| {
        let paint = Paint(colour);
        match event {
            // In a CI too, where its log comes whole at its end: what runs is seen.
            Event::Started { job, attempt } if *attempt == 1 => {
                println!("{} {job}", paint.dim("▸"));
            }
            Event::Started { .. } => {}
            Event::Line { job, stream, text } => {
                // A command of several lines is one entry.
                let lines = text.trim_end_matches('\n').split('\n');
                let lines = lines.map(|line| match stream {
                    Stream::Runix => paint.dim(line),
                    Stream::Stderr => paint.wrap("33", line),
                    Stream::Stdout => line.to_owned(),
                });
                if ci.is_some() {
                    if let Ok(mut held) = held_by_print.lock() {
                        held.entry(job.clone()).or_default().extend(lines);
                    }
                } else {
                    let job = paint.dim(&format!("{job:<width$} │"));
                    lines.for_each(|line| println!("{job} {line}"));
                }
            }
            Event::Finished(result) => {
                let id = &result.id;
                let line = match &result.status {
                    Status::Passed => {
                        let tries = if result.attempts > 1 {
                            format!(" after {} attempts", result.attempts)
                        } else {
                            String::new()
                        };
                        format!(
                            "{} {id} passed in {}{tries}",
                            paint.ok("✓"),
                            seconds(result.duration)
                        )
                    }
                    Status::Failed { step, code } => format!(
                        "{} {id} failed at {}{}",
                        paint.err("✗"),
                        told(id, *step),
                        code.map(|c| format!(" (exit code {c})"))
                            .unwrap_or_default()
                    ),
                    Status::TimedOut { step } => {
                        format!(
                            "{} {id} ran out of time at {}",
                            paint.err("✗"),
                            told(id, *step)
                        )
                    }
                    Status::Simulated => format!(
                        "{} {id} simulated: not run, its result is marked as simulated",
                        paint.wrap("35", "◇")
                    ),
                    Status::Skipped(why) => format!("{} {id} skipped: {why}", paint.dim("○")),
                    Status::Unavailable(why) => {
                        format!("{} {id} unavailable: {why}", paint.err("⊘"))
                    }
                    Status::WaitingApproval => format!(
                        "{} {id} waits for an approval: runix pipeline run --approve {id}",
                        paint.wrap("33", "‖")
                    ),
                    Status::Reused(run) => {
                        format!("{} {id} reused: it passed in run #{run}", paint.ok("↺"))
                    }
                    Status::Cancelled(why) => format!("{} {id} cancelled: {why}", paint.dim("⊗")),
                };
                let allowed_to_fail = allowed.contains(id) && result.status.is_failure();
                let line = if allowed_to_fail {
                    format!("{line} {}", paint.dim("(allowed to fail)"))
                } else {
                    line
                };
                let usage = result.usage.as_ref().map(|usage| {
                    let mut said = vec![
                        format!("CPU {:.2}s", usage.cpu_ms as f64 / 1000.0),
                        format!("peak memory {}", size(usage.memory)),
                    ];
                    if let Some(disk) = usage.disk {
                        said.push(format!("workspace {}", size(disk)));
                    }
                    if let (Some(received), Some(sent)) = (usage.received, usage.sent)
                        && received + sent >= 100_000
                    {
                        said.push(format!("network {} in, {} out", size(received), size(sent)));
                    }
                    format!("  {}", paint.dim(&said.join(" · ")))
                });
                let Some(ci) = ci else {
                    println!("{line}");
                    if let Some(usage) = usage {
                        println!("{usage}");
                    }
                    return;
                };
                let mut lines = held_by_print
                    .lock()
                    .ok()
                    .and_then(|mut held| held.remove(id))
                    .unwrap_or_default();
                lines.extend(usage);
                let Ok(mut rows) = rows_by_print.lock() else {
                    return;
                };
                print!("{}", host::group(ci, rows.len(), id, &line, &lines));
                // What it became, without its mark nor its name.
                let said = line
                    .split_once(&format!("{id} "))
                    .map_or(line.as_str(), |(_, rest)| rest)
                    .to_owned();
                if result.status.is_failure() {
                    let level = if allowed_to_fail { "warning" } else { "error" };
                    if let Some(a) = host::annotation(
                        ci,
                        level,
                        &format!("runix: {id}"),
                        &format!("{id} {said}"),
                        None,
                    ) {
                        println!("{a}");
                    }
                }
                rows.push(host::Row {
                    job: id.clone(),
                    result: said,
                    duration: seconds(result.duration),
                });
            }
        }
    };
    let mut options = Options::new(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    options.approve = approve;
    options.keep = keep;
    if let Some(jobs) = jobs {
        options.parallel = jobs.max(1);
    }
    options.on_event = Arc::new(print);
    options.context = context.clone();
    options.source = Some(source);
    options.retry = retry;
    // The scheduler places every job against what this machine really is.
    options.machine = Some(runix_runner_agent::detect(&options.project));
    // On this machine, the secrets a job names come from the environment of the same
    // name; a job whose secret is not set does not run, and says why.
    let mut names: Vec<&String> = plan.jobs.iter().flat_map(|j| &j.secrets).collect();
    names.sort();
    names.dedup();
    options.commit = clean_commit();
    options.peers = peers;
    options.secrets = names
        .into_iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|v| (name.clone(), runix_secrets::Value(v)))
        })
        .collect();
    options.cancel = interrupt::heard();
    let report = match runix_executor::run(&plan, &options) {
        Ok(report) => report,
        Err(e) => {
            eprintln!("{} cannot run the pipeline: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let count = |f: fn(&Status) -> bool| report.jobs.iter().filter(|j| f(&j.status)).count();
    let passed = count(|s| *s == Status::Passed);
    let reused = count(|s| matches!(s, Status::Reused(_)));
    let simulated = count(|s| *s == Status::Simulated);
    let logs = report
        .dir
        .strip_prefix(&options.project)
        .unwrap_or(&report.dir)
        .display()
        .to_string();
    let (mark, word, code) = match report.outcome {
        Outcome::Passed => (paint.ok("✓"), "passed", ExitCode::SUCCESS),
        Outcome::Hybrid => (paint.wrap("35", "◐"), "hybrid", ExitCode::SUCCESS),
        Outcome::Failed => (paint.err("✗"), "failed", ExitCode::FAILURE),
        Outcome::Waiting => (
            paint.wrap("33", "‖"),
            "waiting for an approval",
            ExitCode::from(3),
        ),
        Outcome::Cancelled if options.cancel.load(std::sync::atomic::Ordering::Relaxed) => {
            (paint.dim("⊗"), "interrupted", ExitCode::from(130))
        }
        Outcome::Cancelled => (paint.dim("⊗"), "cancelled", ExitCode::FAILURE),
    };
    let mut summary = format!(
        "{mark} pipeline {word} · run #{} · {} passed",
        report.run, passed
    );
    if reused > 0 {
        summary.push_str(&format!(" · {reused} reused"));
    }
    if simulated > 0 {
        summary.push_str(&format!(
            " · {simulated} simulated (nothing to publish from them)"
        ));
    }
    if let Some(run) = report.retry_of {
        summary.push_str(&format!(" · retry of #{run}"));
    }
    summary.push_str(&format!(" · {} · logs in {logs}", seconds(report.duration)));
    println!("{summary}");
    if let Some(ci) = ci {
        let rows = rows
            .lock()
            .map(|mut r| std::mem::take(&mut *r))
            .unwrap_or_default();
        let title = format!(
            "RUNIX · pipeline {} {word} · run #{}",
            plan.name, report.run
        );
        if let Err(e) = host::summary(ci, &title, &rows) {
            eprintln!(
                "{} the summary of the step is not written: {e}",
                paint.err("✗")
            );
        }
    }
    drop(held);
    code
}

/// Whether this command runs jobs: it ends them, whether somebody still reads what it
/// prints or not (`runix pipeline run | tee log`, where Ctrl-C ends `tee` too).
static RUNS_JOBS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What `print!` and `println!` do here. `runix sbom | head`: once nobody reads what it
/// prints, the command ends without a word, as the others do (with the code a shell gives
/// those that a closed pipe stopped).
fn printed(text: std::fmt::Arguments) {
    use std::io::Write;
    let Err(e) = std::io::stdout().lock().write_fmt(text) else {
        return;
    };
    if RUNS_JOBS.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if e.kind() == std::io::ErrorKind::BrokenPipe {
        std::process::exit(141);
    }
    eprintln!("runix: cannot write what it says: {e}");
    std::process::exit(1);
}

/// What `eprint!` and `eprintln!` do here: an error nobody reads stops nothing.
fn warned(text: std::fmt::Arguments) {
    use std::io::Write;
    let _ = std::io::stderr().lock().write_fmt(text);
}

fn main() -> ExitCode {
    // Run again by the sandbox of a job, to start one of its commands (Windows).
    if let Some(code) = runix_sandbox::launched() {
        std::process::exit(code);
    }
    // Started by the manager of the services of Windows, as the agent or the server.
    if let Some(code) = service::hosted() {
        return code;
    }
    let cli = match lab::child() {
        Some(told) => Cli::parse_from(told),
        None => Cli::parse(),
    };
    let paint = Paint::new();
    // What runs jobs ends them, whether somebody still reads what it prints or not.
    let runs = matches!(
        &cli.command,
        Command::Agent { .. }
            | Command::Server { .. }
            | Command::Lab {
                command: LabCommand::Control { .. }
            }
            | Command::Pipeline {
                command: PipelineCommand::Run { .. } | PipelineCommand::Retry { .. }
            }
    );
    RUNS_JOBS.store(runs, std::sync::atomic::Ordering::Relaxed);
    match cli.command {
        Command::Init { force, template } => init(force, template, &paint),
        Command::Validate { file, whole: false } => validate(&file, &paint),
        Command::Validate { file, whole: true } => match load_with_source(&file, &paint) {
            Ok((_, source)) => {
                print!("{source}");
                ExitCode::SUCCESS
            }
            Err(code) => code,
        },
        Command::Lock { check, update } => lock::run(check, update, &paint),
        Command::Update {
            check,
            server,
            token,
        } => remote::update(&server, token, check, &paint),
        Command::Login { server, profile } => remote::login(&server, &profile, &paint),
        Command::Logout { profile } => remote::logout(profile, &paint),
        Command::Profile { command } => remote::profiles(command, &paint),
        Command::Completion { shell } => {
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "runix", &mut script);
            // Read by a shell, or by `head`: a pipe closed early is not an error.
            match std::io::Write::write_all(&mut std::io::stdout(), &script) {
                Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
                    eprintln!("{} {e}", paint.err("✗"));
                    ExitCode::FAILURE
                }
                _ => ExitCode::SUCCESS,
            }
        }
        Command::Pipeline {
            command:
                PipelineCommand::Inspect {
                    file,
                    branch,
                    tag,
                    event,
                    json,
                    here,
                    since,
                },
        } => {
            let Ok(workflow) = load(&file, &paint) else {
                return ExitCode::FAILURE;
            };
            let mut plan = runix_workflow::plan(
                &workflow,
                &Context {
                    branch,
                    tag,
                    event,
                    ..Context::default()
                }
                .of_project(&project()),
            );
            if let Some(reference) = &since {
                narrow(&mut plan, reference, &paint);
            }
            if json {
                match serde_json::to_string_pretty(&plan) {
                    Ok(text) => println!("{text}"),
                    Err(e) => {
                        eprintln!("{} {e}", paint.err("✗"));
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                let machine = here.then(|| runix_runner_agent::detect(&project()));
                print_plan(&plan, machine.as_ref(), &paint);
            }
            ExitCode::SUCCESS
        }
        Command::Pipeline {
            command:
                PipelineCommand::Run {
                    file,
                    branch,
                    tag,
                    event,
                    parameters,
                    approve,
                    jobs,
                    keep,
                    since,
                    peers,
                },
        } => {
            let Ok((mut workflow, source)) = load_with_source(&file, &paint) else {
                return ExitCode::FAILURE;
            };
            if let Err(code) = give(&mut workflow, parameters.into_iter().collect(), &paint) {
                return code;
            }
            let peers = match peers.as_deref().map(read_peers).transpose() {
                Ok(peers) => peers.unwrap_or_default(),
                Err(e) => {
                    eprintln!("{} {e}", paint.err("✗"));
                    return ExitCode::FAILURE;
                }
            };
            let start = Start {
                source,
                context: Context {
                    branch: branch.or_else(git_branch),
                    tag,
                    event: Some(event),
                    ..Context::default()
                }
                .of_project(&project()),
                retry: None,
                since,
                peers,
            };
            run_pipeline(&workflow, start, approve, jobs, keep, &paint)
        }
        Command::Pipeline {
            command: PipelineCommand::List {
                json, server: None, ..
            },
        } => list_runs(json, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::List {
                    json,
                    server: Some(server),
                    project,
                    branch,
                    name,
                    state,
                    page,
                    per_page,
                    token,
                },
        } => remote::pipelines(
            &server,
            token,
            remote::Filters {
                project,
                branch,
                name,
                state,
                artifact: None,
                page,
                per_page,
            },
            json,
            &paint,
        ),
        Command::Artifacts {
            command:
                ArtifactsCommand::List {
                    project,
                    branch,
                    pipeline,
                    name,
                    page,
                    per_page,
                    json,
                    server,
                    token,
                },
        } => remote::artifacts(
            &server,
            token,
            remote::Filters {
                project,
                branch,
                name: pipeline,
                state: None,
                artifact: name,
                page,
                per_page,
            },
            json,
            &paint,
        ),
        Command::Pipeline {
            command:
                PipelineCommand::Retry {
                    run,
                    approve,
                    jobs,
                    keep,
                },
        } => {
            let Some(previous) = find_run(run, &paint) else {
                return ExitCode::FAILURE;
            };
            if matches!(previous.outcome, Outcome::Passed | Outcome::Hybrid) {
                println!(
                    "{} nothing to retry: run #{} passed",
                    paint.ok("✓"),
                    previous.run
                );
                return ExitCode::SUCCESS;
            }
            let file = previous.dir.join(runix_executor::WORKFLOW_FILE);
            let Ok((mut workflow, source)) = load_with_source(&file, &paint) else {
                return ExitCode::FAILURE;
            };
            if let Err(code) = give(&mut workflow, previous.parameters.clone(), &paint) {
                return code;
            }
            let start = Start {
                source,
                context: Context {
                    branch: previous.branch.clone(),
                    tag: previous.tag.clone(),
                    event: previous.event.clone(),
                    ..Context::default()
                }
                .of_project(&project()),
                retry: Some(previous),
                since: None,
                peers: Vec::new(),
            };
            run_pipeline(&workflow, start, approve, jobs, keep, &paint)
        }
        Command::Job {
            command: JobCommand::Logs { job, run },
        } => job_logs(&job, run, &paint),
        Command::Job {
            command:
                JobCommand::Explain {
                    pipeline,
                    job,
                    server,
                    token,
                },
        } => remote::explain(pipeline, &job, &server, token, &paint),
        Command::Job {
            command:
                JobCommand::Debug {
                    pipeline,
                    job,
                    time,
                    server,
                    token,
                },
        } => remote::debug(pipeline, &job, &server, token, time, &paint),
        Command::Job {
            command:
                JobCommand::Approve {
                    pipeline,
                    job,
                    server,
                    token,
                },
        } => remote::approve(pipeline, &job, &server, token, &paint),
        Command::Job {
            command:
                JobCommand::Diagnose {
                    pipeline,
                    job,
                    json,
                    server,
                    token,
                },
        } => remote::diagnose(pipeline, &job, json, &server, token, &paint),
        Command::Job {
            command:
                JobCommand::Follow {
                    pipeline,
                    job,
                    timestamps,
                    level,
                    json,
                    server,
                    token,
                },
        } => remote::follow_log(
            pipeline,
            &job,
            timestamps,
            level.as_deref(),
            json,
            &server,
            token,
            &paint,
        ),
        Command::Job {
            command:
                JobCommand::History {
                    pipeline,
                    job,
                    json,
                    server,
                    token,
                },
        } => remote::history(pipeline, &job, json, &server, token, &paint),
        Command::Job {
            command:
                JobCommand::Retry {
                    pipeline,
                    job,
                    server,
                    token,
                },
        } => remote::retry(pipeline, &job, &server, token, &paint),
        Command::Agent {
            command: AgentCommand::Status { json },
        } => agent_status(json, &paint),
        Command::Agent {
            command:
                command @ (AgentCommand::List { .. }
                | AgentCommand::Show { .. }
                | AgentCommand::Pause { .. }
                | AgentCommand::Quarantine { .. }
                | AgentCommand::Resume { .. }
                | AgentCommand::Revoke { .. }),
        } => remote::agents(command, &paint),
        Command::Agent {
            command: command @ AgentCommand::Set { .. },
        } => remote::agent_set(command, &paint),
        Command::Agent {
            command: AgentCommand::Group { command },
        } => remote::groups(command, &paint),
        Command::Agent {
            command:
                AgentCommand::Logs {
                    agent,
                    timestamps,
                    level,
                    json,
                    server,
                    token,
                },
        } => remote::print_log(
            &format!("{}/{agent}/log", runix_runner::protocol::AGENTS),
            timestamps,
            level.as_deref(),
            json,
            &server,
            token,
            &paint,
        ),
        Command::Agent {
            command:
                AgentCommand::Install {
                    server,
                    token,
                    name,
                    capacity,
                    work,
                    keep,
                    organisations,
                    projects,
                    tags,
                    most,
                    isolate,
                    simulators,
                    container_runtime,
                    container_apparmor,
                    system,
                    start,
                },
        } => service::install(
            service::Install {
                server,
                token,
                name,
                capacity,
                work,
                keep,
                organisations,
                projects,
                tags,
                most,
                isolate,
                simulators,
                container_runtime,
                container_apparmor,
                system,
                start,
            },
            &paint,
        ),
        Command::Agent {
            command: AgentCommand::Uninstall { system },
        } => service::uninstall(service::Kind::Agent, system, &paint),
        Command::Agent {
            command: AgentCommand::Start { system },
        } => service::start(service::Kind::Agent, system, &paint),
        Command::Agent {
            command: AgentCommand::Stop { system },
        } => service::stop(service::Kind::Agent, system, &paint),
        Command::Agent {
            command:
                AgentCommand::Run {
                    server,
                    token,
                    name,
                    capacity,
                    work,
                    keep,
                    organisations,
                    projects,
                    tags,
                    most,
                    isolate,
                    simulators,
                    container_runtime,
                    container_apparmor,
                    ephemeral,
                },
        } => remote::agent_run(
            remote::AgentRun {
                server,
                token,
                name,
                capacity,
                work,
                keep,
                organisations,
                projects,
                tags,
                most,
                isolate,
                simulators,
                container_runtime,
                container_apparmor,
                ephemeral,
            },
            &paint,
        ),
        Command::Agent {
            command:
                AgentCommand::Register {
                    server,
                    token,
                    name,
                    capacity,
                    work,
                    organisations,
                    projects,
                    tags,
                    most,
                },
        } => remote::agent_register(
            remote::AgentRun {
                server,
                token,
                name,
                capacity,
                work,
                keep: false,
                organisations,
                projects,
                tags,
                most,
                isolate: false,
                simulators: false,
                container_runtime: None,
                container_apparmor: None,
                ephemeral: false,
            },
            &paint,
        ),
        Command::Secret { command } => remote::secret(command, &paint),
        Command::Token { command } => remote::tokens(command, &paint),
        Command::Invite { command } => remote::invitations(command, &paint),
        Command::Team { command } => remote::teams(command, &paint),
        Command::Project { command } => remote::projects(command, &paint),
        Command::Events {
            pipeline,
            logs,
            json,
            server,
            token,
        } => remote::events(&server, token, pipeline, logs, json, &paint),
        Command::Org { command } => remote::organisations(command, &paint),
        Command::Policy { command } => remote::policies(command, &paint),
        Command::Package { command } => remote::package(command, &paint),
        Command::Plugin { command } => plugins(command, &paint),
        Command::Lab {
            command:
                LabCommand::Benchmark {
                    name,
                    pipelines,
                    jobs,
                    machines,
                    workers,
                    json,
                },
        } => bench::run(
            &name,
            &bench::Size {
                pipelines,
                jobs,
                machines,
                workers,
            },
            json,
            &paint,
        ),
        Command::Lab {
            command:
                LabCommand::Fault {
                    words,
                    job,
                    ms,
                    code,
                    percent,
                    duration,
                    server,
                    dir,
                    token,
                },
        } => {
            // What only the controller of a lab does: it started them.
            let what: Vec<&str> = words.iter().map(String::as_str).collect();
            let crash = match what.as_slice() {
                ["machine", how @ ("crash" | "reboot"), name] => Some((*how, *name)),
                ["server", "crash"] => Some(("crash", "server")),
                _ => None,
            };
            if let Some((how, name)) = crash {
                return lab::crash(dir, name, how == "reboot", duration.as_deref(), &paint);
            }
            let named = dir.is_some();
            let (server, token) = match (server, lab::here(dir)) {
                (Some(server), _) => (server, token),
                (None, Some((server, its))) => (server, token.or(Some(its))),
                (None, None) => match profile::server() {
                    Some(server) if !named => (server.to_owned(), token),
                    _ => {
                        eprintln!(
                            "{} no lab runs here: runix lab start, or --server",
                            paint.err("✗")
                        );
                        return ExitCode::FAILURE;
                    }
                },
            };
            remote::lab_fault(
                &words, job, ms, code, percent, duration, &server, token, &paint,
            )
        }
        Command::Images { command } => match command {
            ImagesCommand::List { prefix, json } => images::list(&prefix, json, &paint),
            ImagesCommand::Dockerfile { name } => images::dockerfile(&name, &paint),
            ImagesCommand::Build {
                names,
                all,
                prefix,
                program,
                pull,
                push,
            } => images::build(
                &images::Build {
                    names,
                    all,
                    prefix,
                    program,
                    pull,
                    push,
                },
                &paint,
            ),
        },
        Command::Lab { command } => match command {
            LabCommand::Start {
                mode,
                machines,
                listen,
                docker,
                cpus,
                memory,
                database,
                step_ms,
                failure_rate,
                seed,
                dir,
            } => lab::start(
                dir,
                lab::Start {
                    mode,
                    machines,
                    listen,
                    docker,
                    cpus,
                    memory,
                    database,
                    step_ms,
                    failure_rate,
                    seed,
                },
                &paint,
            ),
            LabCommand::Stop { dir } => lab::stop(dir, &paint),
            LabCommand::Restart { dir } => lab::restart(dir, &paint),
            LabCommand::Status { json, dir } => lab::status(dir, json, &paint),
            LabCommand::Inspect { machine, dir } => lab::inspect(dir, machine.as_deref(), &paint),
            LabCommand::Scale { kind, count, dir } => lab::scale(dir, &kind, count, &paint),
            LabCommand::Logs {
                of,
                lines,
                follow,
                dir,
            } => lab::logs(dir, &of, lines, follow, &paint),
            LabCommand::Reset { yes, dir } => lab::reset(dir, yes, &paint),
            LabCommand::Destroy { yes, dir } => lab::destroy(dir, yes, &paint),
            LabCommand::Scenario {
                command: ScenarioCommand::List { json },
            } => {
                scenario::list(json);
                ExitCode::SUCCESS
            }
            LabCommand::Scenario {
                command: ScenarioCommand::Run { names, json, dir },
            } => lab::play(dir, &names, json, &paint),
            LabCommand::Control { dir } => lab::control(dir, &paint),
            LabCommand::Benchmark { .. } | LabCommand::Fault { .. } => unreachable!(),
        },
        Command::Affected { since, graph, json } => affected_report(&since, graph, json, &paint),
        Command::Env { command } => remote::env(command, &paint),
        Command::Deploy {
            version,
            to,
            server,
            token,
            wait,
        } => remote::deploy(&version, &to, &server, token, wait, &paint),
        Command::Release { command } => remote::release(command, &paint),
        Command::Status {
            server,
            token,
            json,
        } => remote::status(&server, token, json, &paint),
        Command::Alerts {
            server,
            token,
            all,
            acknowledge,
            note,
            json,
        } => remote::alerts(
            &server,
            token,
            all,
            acknowledge.map(|id| (id, note)),
            json,
            &paint,
        ),
        Command::Schedules {
            repository,
            json,
            server,
            token,
        } => remote::schedules(&server, token, repository.as_deref(), json, &paint),
        Command::Kubernetes {
            command:
                KubernetesCommand::Manifests {
                    namespace,
                    image,
                    agent_image,
                    secret,
                    database_secret,
                    storage,
                    agents,
                    capacity,
                    agent_cpu,
                    agent_memory,
                },
        } => match kubernetes::manifests(&kubernetes::Options {
            namespace,
            image,
            agent_image,
            secret,
            database_secret,
            storage,
            agents,
            capacity,
            agent_cpu,
            agent_memory,
        }) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                ExitCode::FAILURE
            }
        },
        Command::Artifacts {
            command: ArtifactsCommand::Collect { server, token },
        } => remote::collect(&server, token, &paint),
        Command::Artifacts {
            command: ArtifactsCommand::Upload { paths, name },
        } => match upload(&paths, name.as_deref()) {
            Ok(kept) => {
                for (name, path) in kept {
                    println!(
                        "{} {path} kept as {name}, once the step ends",
                        paint.ok("✓")
                    );
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                ExitCode::FAILURE
            }
        },
        Command::Artifacts {
            command:
                ArtifactsCommand::Provenance {
                    pipeline,
                    format,
                    output,
                    server,
                    token,
                },
        } => remote::provenance(&server, token, pipeline, &format, output.as_deref(), &paint),
        Command::Artifacts {
            command:
                ArtifactsCommand::Check {
                    repair,
                    json,
                    server,
                    token,
                },
        } => remote::check_store(&server, token, repair, json, &paint),
        Command::Artifacts {
            command:
                ArtifactsCommand::Download {
                    pipeline,
                    job,
                    artifact,
                    latest,
                    branch,
                    project,
                    to,
                    json,
                    server,
                    token,
                },
        } => remote::download_artifacts(
            &server,
            token,
            remote::Wanted {
                pipeline,
                job,
                artifact,
                latest: latest.then_some(remote::Latest { branch, project }),
                to,
                json,
            },
            &paint,
        ),
        Command::Artifacts {
            command:
                ArtifactsCommand::Archive {
                    pipeline,
                    job,
                    artifact,
                    output,
                    server,
                    token,
                },
        } => remote::archive_artifacts(
            &server,
            token,
            remote::Bundled {
                pipeline,
                job,
                artifact,
                output,
            },
            &paint,
        ),
        Command::Artifacts {
            command:
                ArtifactsCommand::Verify {
                    pipeline,
                    job,
                    artifact,
                    key,
                    files,
                    server,
                    token,
                },
        } => remote::verify_artifact(
            &server, token, pipeline, &job, &artifact, key, &files, &paint,
        ),
        Command::Sbom {
            licenses, sites, ..
        } if !licenses && sites.given() => {
            eprintln!(
                "{} what tells the licences goes with --licenses",
                paint.err("✗")
            );
            ExitCode::from(2)
        }
        Command::Sbom {
            project,
            image,
            format,
            output,
            licenses,
            sites,
        } => sbom(
            &project,
            image.as_deref(),
            &format,
            output.as_deref(),
            licenses.then_some(sites),
            &paint,
        ),
        Command::Vulns {
            project,
            image,
            sbom,
            fail_on,
            allow_unread,
            exceptions,
            osv,
            json,
        } => vulns(
            &project,
            image.as_deref(),
            sbom.as_deref(),
            &fail_on,
            allow_unread,
            &exceptions,
            osv,
            json,
            &paint,
        ),
        Command::Verify {
            files,
            provenance,
            key,
            source,
            tag,
            branch,
            commit,
            builder,
            allow_origin,
            json,
        } => verify::verify(
            &verify::Asked {
                files,
                provenance,
                key,
                source,
                tag,
                branch,
                commit,
                builder,
                allow_origin,
                json,
            },
            &paint,
        ),
        Command::Dast {
            url,
            max_pages,
            fail_on,
            ignore,
            sarif,
            json,
        } => dast(
            &url,
            max_pages,
            &fail_on,
            &ignore,
            sarif.as_deref(),
            json,
            &paint,
        ),
        Command::Risky {
            project,
            fail_on,
            sites,
            json,
        } => risky(&project, &fail_on, sites, json, &paint),
        Command::Outdated {
            project,
            fail_on,
            sites,
            json,
        } => outdated(&project, &fail_on, sites, json, &paint),
        Command::Licenses {
            project,
            image,
            deny,
            allow,
            sites,
            json,
        } => licenses(&project, image.as_deref(), deny, allow, sites, json, &paint),
        Command::Leaks {
            project,
            history,
            sarif,
            json,
        } => leaks(&project, history, sarif.as_deref(), json, &paint),
        Command::Iac {
            project,
            fail_on,
            sarif,
            json,
        } => iac(&project, &fail_on, sarif.as_deref(), json, &paint),
        Command::Apple {
            project,
            fail_on,
            allow,
            sarif,
            json,
        } => apple_projects(&project, &fail_on, &allow, sarif.as_deref(), json, &paint),
        Command::Scripts {
            project,
            fail_on,
            sarif,
            json,
        } => scripts(&project, &fail_on, sarif.as_deref(), json, &paint),
        Command::Doctor {
            server,
            token,
            database,
            work,
            json,
        } => {
            let mut checks = Vec::new();
            doctor::machine(&work, &mut checks);
            doctor::workflow(Path::new(".runix/pipeline.yml"), &mut checks);
            if let Some(server) = server {
                let token = token
                    .or_else(|| std::env::var("RUNIX_TOKEN").ok())
                    .filter(|t| !t.is_empty())
                    .or_else(|| profile::token_for(&server));
                doctor::server(&server, token.as_deref(), &mut checks);
            }
            if let Some(url) = database
                .or_else(|| std::env::var("RUNIX_DATABASE_URL").ok())
                .filter(|d| !d.is_empty())
            {
                doctor::database(&url, &mut checks);
            }
            doctor::report(&checks, json, &paint)
        }
        Command::Backup {
            database,
            data,
            output,
            buckets,
        } => match buckets.open() {
            Ok(copies) => backup::backup(database, &data, &output, &copies, &paint),
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                ExitCode::FAILURE
            }
        },
        Command::Restore {
            input, check: true, ..
        } => backup::check_only(&input, &paint),
        Command::Restore {
            database,
            data,
            input,
            check: false,
        } => backup::restore(database, &data, &input, &paint),
        Command::Audit {
            server,
            token,
            limit,
            since,
            until,
            actor,
            action,
            project,
            format,
            json,
        } => remote::audit(
            remote::AuditQuery {
                server,
                token,
                limit,
                since,
                until,
                actor,
                action,
                project,
                format: if json { "json".into() } else { format },
            },
            &paint,
        ),
        Command::Efficiency {
            server,
            token,
            since,
            until,
            rates,
            json,
        } => remote::efficiency(
            &server,
            token,
            &since,
            until.as_deref(),
            &rates,
            json,
            &paint,
        ),
        Command::Advise {
            project,
            branch,
            json,
            server,
            token,
        } => remote::advise(
            &server,
            token,
            project.as_deref(),
            branch.as_deref(),
            json,
            &paint,
        ),
        Command::Analytics {
            server,
            token,
            since,
            until,
            branch,
            against,
            by,
            json,
        } => remote::analytics(
            &server,
            token,
            &since,
            until.as_deref(),
            branch.as_deref(),
            against.as_deref(),
            by.as_deref(),
            json,
            &paint,
        ),
        Command::Toolchains { command, json } => toolchains(command, json, &paint),
        Command::Cache {
            command:
                Some(CacheCommand::Inspect {
                    file,
                    branch,
                    tag,
                    event,
                    json,
                }),
            ..
        } => {
            let Ok(workflow) = load(&file, &paint) else {
                return ExitCode::FAILURE;
            };
            let context = Context {
                branch: branch.or_else(git_branch),
                tag,
                event: Some(event),
                ..Context::default()
            }
            .of_project(&project());
            inspect_cache(&runix_workflow::plan(&workflow, &context), json, &paint)
        }
        Command::Cache {
            command:
                Some(CacheCommand::List {
                    server: Some(server),
                    token,
                    repository,
                    branch,
                    job,
                    json,
                }),
            ..
        } => remote::caches(
            &server,
            token,
            remote::CacheWhich {
                repository,
                branch,
                job,
            },
            false,
            json,
            &paint,
        ),
        Command::Cache {
            command:
                Some(CacheCommand::Delete {
                    server: Some(server),
                    token,
                    repository,
                    branch,
                    job,
                    json,
                }),
            ..
        } => remote::caches(
            &server,
            token,
            remote::CacheWhich {
                repository: Some(repository),
                branch,
                job,
            },
            true,
            json,
            &paint,
        ),
        Command::Cache {
            command:
                Some(CacheCommand::Explain {
                    pipeline,
                    server: Some(server),
                    token,
                    json,
                }),
            ..
        } => remote::explain_cache(&server, token, pipeline, json, &paint),
        Command::Cache {
            command:
                Some(
                    CacheCommand::Explain { .. }
                    | CacheCommand::List { .. }
                    | CacheCommand::Delete { .. },
                ),
            ..
        } => {
            eprintln!("{} --server is needed", paint.err("✗"));
            ExitCode::FAILURE
        }
        Command::Cache {
            command: None,
            server,
            token,
            since,
            until,
            json,
        } => match server {
            Some(server) => remote::cache(&server, token, &since, until.as_deref(), json, &paint),
            None => {
                eprintln!("{} --server is needed", paint.err("✗"));
                ExitCode::FAILURE
            }
        },
        Command::Tests {
            runs,
            server: Some(server),
            branch,
            runner,
            platform,
            token,
            first,
        } => match remote::tests(&server, token, runs, branch, runner, platform, &paint) {
            Ok(report) => print_tests(&report, first, &paint),
            Err(code) => code,
        },
        Command::Measures {
            project,
            branch,
            job,
            name,
            runs,
            json,
            server,
            token,
        } => {
            let runs = runs.to_string();
            let asked = [
                ("project", project.as_deref()),
                ("branch", branch.as_deref()),
                ("job", job.as_deref()),
                ("name", name.as_deref()),
                ("runs", Some(runs.as_str())),
            ];
            remote::trends(&server, token, &asked, json, &paint)
        }
        Command::Tests { runs, first, .. } => tests_report(runs, first, &paint),
        Command::Simulator { command } => remote::simulator(command, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Replay {
                    pipeline,
                    server,
                    token,
                    wait,
                    job,
                    on,
                    elsewhere,
                },
        } => remote::replay(
            pipeline,
            &server,
            token,
            wait,
            &runix_runner::protocol::Replaying { job, on, elsewhere },
            &paint,
        ),
        Command::Pipeline {
            command:
                PipelineCommand::Logs {
                    pipeline,
                    timestamps,
                    level,
                    json,
                    server,
                    token,
                },
        } => remote::print_log(
            &format!("{}/{pipeline}/log", runix_runner::protocol::PIPELINES),
            timestamps,
            level.as_deref(),
            json,
            &server,
            token,
            &paint,
        ),
        Command::Pipeline {
            command:
                PipelineCommand::Measures {
                    pipeline,
                    json,
                    server,
                    token,
                },
        } => remote::measures(pipeline, json, &server, token, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Coverage {
                    pipeline,
                    json,
                    server,
                    token,
                },
        } => remote::coverage(pipeline, json, &server, token, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Mutants {
                    pipeline,
                    json,
                    server,
                    token,
                },
        } => remote::mutants(pipeline, json, &server, token, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Findings {
                    pipeline,
                    severity,
                    json,
                    server,
                    token,
                },
        } => remote::findings(pipeline, severity.as_deref(), json, &server, token, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Summary {
                    pipeline,
                    sent,
                    server,
                    token,
                },
        } => remote::summary(
            &format!("pipeline #{pipeline}"),
            &format!("{}/summary", runix_runner::protocol::pipeline(pipeline)),
            sent,
            &server,
            token,
            &paint,
        ),
        Command::Pipeline {
            command:
                PipelineCommand::Write {
                    wish,
                    from,
                    server,
                    token,
                },
        } => remote::write_workflow(wish, from.as_deref(), &server, token, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Cancel {
                    pipeline,
                    job,
                    server,
                    token,
                },
        } => remote::control(pipeline, "cancel", job, &server, token, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Pause {
                    pipeline,
                    server,
                    token,
                },
        } => remote::control(pipeline, "pause", None, &server, token, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Resume {
                    pipeline,
                    server,
                    token,
                },
        } => remote::control(pipeline, "resume", None, &server, token, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Approve {
                    pipeline,
                    server,
                    token,
                },
        } => remote::control(pipeline, "approve", None, &server, token, &paint),
        Command::Server {
            action: Some(action),
            ..
        } => match action {
            ServerCommand::Logs {
                timestamps,
                level,
                json,
                server,
                token,
            } => remote::print_log(
                "/api/v1/system/log",
                timestamps,
                level.as_deref(),
                json,
                &server,
                token,
                &paint,
            ),
            ServerCommand::Upgrade {
                database,
                data,
                backup,
                no_backup: _,
                check,
                buckets,
            } => match buckets.open() {
                Ok(copies) => {
                    let backup = backup.as_deref().map(|output| (output, &copies));
                    backup::upgrade(database, &data, backup, check, &paint)
                }
                Err(e) => {
                    eprintln!("{} {e}", paint.err("✗"));
                    ExitCode::FAILURE
                }
            },
            ServerCommand::Install {
                listen,
                data,
                system,
                start,
                options,
            } => match server_options(&options) {
                Ok(secrets) => service::install_server(
                    service::ServerInstall {
                        listen,
                        data,
                        options,
                        secrets,
                        system,
                        start,
                    },
                    &paint,
                ),
                Err(e) => {
                    eprintln!("{} {e}", paint.err("✗"));
                    ExitCode::FAILURE
                }
            },
            ServerCommand::Uninstall { system } => {
                service::uninstall(service::Kind::Server, system, &paint)
            }
            ServerCommand::Start { system } => {
                service::start(service::Kind::Server, system, &paint)
            }
            ServerCommand::Stop { system } => service::stop(service::Kind::Server, system, &paint),
            ServerCommand::Status { system } => service::status(system, &paint),
        },
        Command::Server {
            action: None,
            listen,
            offline_after,
            renew_agent_credentials,
            tls_cert,
            tls_key,
            agent_ca,
            token,
            database,
            webhook_secret,
            data,
            lab,
            node,
            advertise,
            rate_limit,
            auth_failures,
            artifact_retention,
            artifact_quota,
            cache_retention,
            cache_quota,
            audit_retention,
            pipeline_retention,
            log_retention,
            audit_addresses,
            trusted_proxies,
            backup_dir,
            backup_every,
            backup_keep,
            otlp_endpoint,
            require_sbom,
            block_vulnerabilities,
            block_findings,
            osv,
            recheck_every,
            block_leaks,
            allow_licenses,
            deny_licenses,
            min_tests,
            min_coverage,
            runner_capabilities,
            min_agent_version,
            offline_jobs,
            require_signed_artifacts,
            isolate_forks,
            approve_forks,
            fork_network,
            fork_hosts,
            quotas,
            public_badges,
            artifact_hashes,
            forge_token,
            public_url,
            builder_id,
            notify,
            oidc_issuer,
            oidc_client_id,
            oidc_allow,
            oidc_role,
            github_client_id,
            github_allow,
            github_role,
            github_url,
            github_api_url,
            buckets,
            store_check_every,
            store_check_rate,
            assistant_url,
            assistant_model,
            assistant_lines,
            assistant_full_logs,
            assistant_about,
            peers,
            git_credentials,
            log_format,
            log_level,
            log_file,
            log_rotate,
            log_keep,
        } => remote::server(
            remote::ServerOptions {
                listen,
                offline_after,
                renew_agent_credentials,
                tls: match (tls_cert, tls_key) {
                    (Some(cert), Some(key)) => Some(runix_api::tls::Tls {
                        cert,
                        key,
                        agent_ca,
                    }),
                    _ => None,
                },
                token,
                database,
                webhook_secret,
                data,
                lab,
                node,
                advertise,
                limits: runix_api::Limits {
                    per_second: rate_limit,
                    burst: rate_limit.saturating_mul(2),
                    auth_failures,
                },
                artifact_retention,
                artifact_quota,
                cache_retention,
                cache_quota,
                audit_retention,
                pipeline_retention,
                log_retention,
                audit_addresses,
                trusted_proxies,
                backup_dir,
                backup_every,
                backup_keep,
                otlp_endpoint,
                require_sbom,
                block_vulnerabilities,
                block_findings,
                osv,
                recheck_every,
                block_leaks,
                allow_licenses,
                deny_licenses,
                min_tests,
                min_coverage,
                runner_capabilities,
                min_agent_version,
                offline_jobs,
                require_signed_artifacts,
                isolate_forks,
                approve_forks,
                fork_network,
                fork_hosts,
                quotas,
                public_badges,
                artifact_hashes,
                forge_token,
                oidc: match (oidc_issuer, oidc_client_id) {
                    (Some(issuer), Some(client_id)) => {
                        let Some(role) = runix_auth::Role::parse(&oidc_role) else {
                            eprintln!(
                                "{} --oidc-role: owner, admin, maintainer, developer, viewer, runner-admin or security-admin",
                                paint.err("✗")
                            );
                            return ExitCode::FAILURE;
                        };
                        Some(runix_api::Oidc {
                            issuer,
                            client_id,
                            client_secret: std::env::var("RUNIX_OIDC_CLIENT_SECRET")
                                .ok()
                                .filter(|s| !s.is_empty()),
                            public_url: public_url.clone().unwrap_or_default(),
                            allow: oidc_allow,
                            role,
                        })
                    }
                    _ => None,
                },
                github: match github_client_id {
                    Some(client_id) => {
                        let Some(role) = runix_auth::Role::parse(&github_role) else {
                            eprintln!(
                                "{} --github-role: owner, admin, maintainer, developer, viewer, runner-admin or security-admin",
                                paint.err("✗")
                            );
                            return ExitCode::FAILURE;
                        };
                        let Some(client_secret) = std::env::var("RUNIX_GITHUB_CLIENT_SECRET")
                            .ok()
                            .filter(|s| !s.is_empty())
                        else {
                            eprintln!(
                                "{} --github-client-id: the secret of the OAuth App goes in RUNIX_GITHUB_CLIENT_SECRET",
                                paint.err("✗")
                            );
                            return ExitCode::FAILURE;
                        };
                        let url = github_url
                            .unwrap_or_else(|| "https://github.com".into())
                            .trim_end_matches('/')
                            .to_owned();
                        let api = github_api_url.unwrap_or_else(|| {
                            if url == "https://github.com" {
                                "https://api.github.com".into()
                            } else {
                                format!("{url}/api/v3")
                            }
                        });
                        Some(runix_api::GitHubLogin {
                            url,
                            api,
                            client_id,
                            client_secret,
                            public_url: public_url.clone().unwrap_or_default(),
                            allow: github_allow,
                            role,
                        })
                    }
                    None => None,
                },
                copies: match buckets.open() {
                    Ok(copies) => copies,
                    Err(e) => {
                        eprintln!("{} {e}", paint.err("✗"));
                        return ExitCode::FAILURE;
                    }
                },
                store_check_every,
                store_check_rate,
                public_url,
                builder_id,
                notify,
                assistant: assistant_url.zip(assistant_model).map(|(url, model)| {
                    runix_api::Assistant {
                        url,
                        model,
                        key: std::env::var("RUNIX_ASSISTANT_KEY")
                            .ok()
                            .filter(|k| !k.is_empty()),
                        lines: assistant_lines,
                        full_logs: assistant_full_logs,
                        about: assistant_about.into_iter().collect(),
                    }
                }),
                peers,
                git_credentials,
                log_format,
                log_level: log_level
                    .or_else(|| std::env::var("RUNIX_LOG").ok().filter(|l| !l.is_empty()))
                    .unwrap_or_else(|| "info".to_owned()),
                log_file: log_file.map(|file| (file, log_rotate, log_keep)),
            },
            &paint,
        ),
        Command::Pipeline {
            command:
                PipelineCommand::Submit {
                    file,
                    server,
                    token,
                    repository,
                    revision,
                    branch,
                    tag,
                    event,
                    parameters,
                    approve,
                    wait,
                },
        } => remote::submit(
            remote::SubmitOptions {
                file,
                server,
                token,
                repository,
                revision,
                branch,
                tag,
                event,
                parameters,
                approve,
                wait,
                simulate: None,
            },
            &paint,
        ),
        Command::Pipeline {
            command:
                PipelineCommand::Start {
                    repository,
                    reference,
                    parameters,
                    server,
                    token,
                    wait,
                },
        } => remote::start(
            &server,
            token,
            repository,
            reference,
            parameters.into_iter().collect(),
            wait,
            &paint,
        ),
        Command::Pipeline {
            command:
                PipelineCommand::Simulate {
                    file,
                    server,
                    token,
                    repository,
                    revision,
                    branch,
                    tag,
                    event,
                    parameters,
                    approve,
                    json,
                },
        } => remote::submit(
            remote::SubmitOptions {
                file,
                server,
                token,
                repository,
                revision,
                branch,
                tag,
                event,
                parameters,
                approve,
                wait: false,
                simulate: Some(json),
            },
            &paint,
        ),
    }
}

/// `8.0 GB`, `512.0 MB`.
pub(crate) fn size(bytes: u64) -> String {
    let gb = bytes as f64 / f64::from(1u32 << 30);
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.1} MB", bytes as f64 / f64::from(1u32 << 20))
    }
}

/// `runix toolchains`, and `prune`.
fn toolchains(command: Option<ToolchainsCommand>, json: bool, paint: &Paint) -> ExitCode {
    use runix_toolchains::stored::{Stored, prune, stored};
    let home = runix_toolchains::home();
    let days = |s: &Stored| Some(s.used?.elapsed().unwrap_or_default().as_secs() / 86_400);
    let print = |all: &[Stored]| {
        let all: Vec<_> = all
            .iter()
            .map(|s| {
                let used = s
                    .used
                    .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
                serde_json::json!({
                    "language": s.language,
                    "version": (!s.locked).then_some(&s.version),
                    "sha256": s.locked.then_some(&s.version),
                    "url": s.url,
                    "folder": s.folder,
                    "bytes": s.bytes,
                    "used_at": used.map(|at| at.as_secs()),
                })
            })
            .collect();
        println!("{:#}", serde_json::Value::from(all));
        ExitCode::SUCCESS
    };
    let total = |all: &[Stored]| size(all.iter().map(|s| s.bytes).sum());
    let lines = |all: &[Stored]| {
        let width = all
            .iter()
            .map(|s| s.name().chars().count())
            .max()
            .unwrap_or(0);
        for s in all {
            let used = match days(s) {
                None => "used before RUNIX wrote it down".to_owned(),
                Some(0) => "used today".to_owned(),
                Some(n) => format!("used {} ago", plural(n as usize, "day")),
            };
            println!(
                "  {:<width$}  {:>9}  {}",
                s.name(),
                size(s.bytes),
                paint.dim(&used)
            );
        }
    };
    let Some(ToolchainsCommand::Prune {
        unused,
        dry_run,
        json,
    }) = command
    else {
        let all = stored(&home);
        if json {
            return print(&all);
        }
        if all.is_empty() {
            println!("no toolchain in {}", home.display());
            return ExitCode::SUCCESS;
        }
        println!(
            "{} in {}, {}",
            plural(all.len(), "toolchain"),
            home.display(),
            total(&all)
        );
        lines(&all);
        return ExitCode::SUCCESS;
    };
    let age = match runix_workflow::units::parse_duration(&unused) {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(e) => {
            eprintln!("{} --unused: {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let gone = prune(&home, age, dry_run);
    if json {
        return print(&gone);
    }
    if gone.is_empty() {
        println!("no toolchain unused for {unused} in {}", home.display());
        return ExitCode::SUCCESS;
    }
    let (mark, done) = match dry_run {
        true => (paint.dim("·"), "would be removed"),
        false => (paint.ok("✓"), "removed"),
    };
    println!(
        "{mark} {} {done}, {}",
        plural(gone.len(), "toolchain"),
        total(&gone)
    );
    lines(&gone);
    ExitCode::SUCCESS
}

fn agent_status(json: bool, paint: &Paint) -> ExitCode {
    let profile = runix_runner_agent::detect(&project());
    if json {
        return match serde_json::to_string_pretty(&profile) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{} {e}", paint.err("✗"));
                ExitCode::FAILURE
            }
        };
    }
    let m = &profile.machine;
    println!("machine:");
    println!("  name: {}", m.name);
    println!("  platform: {}", m.platform);
    println!("  execution: {}", m.execution);
    println!("  architecture: {}", m.architecture);
    println!("  os: {}", m.os_version);
    println!("  resources:");
    println!("    cpu: {}", m.cpus);
    println!("    memory: {}", size(m.memory));
    println!("    disk free: {}", size(m.disk_free));
    println!("    gpu: {}", m.gpus);
    println!("capabilities:");
    let width = profile
        .capabilities
        .iter()
        .map(|c| c.name.len())
        .max()
        .unwrap_or(0);
    for c in &profile.capabilities {
        let value = if c.available {
            paint.ok("true ")
        } else {
            paint.dim("false")
        };
        println!(
            "  {:<width$} {value}  {}",
            format!("{}:", c.name),
            paint.dim(&format!("# {}", c.detail)),
            width = width + 1
        );
    }
    if !profile.simulators.is_empty() {
        println!("simulators:");
        for simulator in &profile.simulators {
            println!("  - {simulator}");
        }
    }
    if profile.pools.is_empty() {
        println!("pools: []");
    } else {
        println!("pools: [{}]", profile.pools.join(", "));
    }
    // What a job on this machine (not in a container) can be held to.
    println!("sandbox: {}", runix_sandbox::capabilities());
    ExitCode::SUCCESS
}

pub(crate) fn project() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// A recorded run: the one asked for, or the latest.
fn find_run(run: Option<u32>, paint: &Paint) -> Option<runix_executor::Report> {
    let project = project();
    let found = match run {
        Some(run) => runix_executor::load(&project, run).ok(),
        None => runix_executor::history(&project).into_iter().next(),
    };
    if found.is_none() {
        match run {
            Some(run) => eprintln!("{} no record of run #{run}", paint.err("✗")),
            None => eprintln!(
                "{} no run yet: start one with `runix pipeline run`",
                paint.err("✗")
            ),
        }
    }
    found
}

/// `12s ago`, `5 min ago`, `3 h ago`, `2 d ago`.
pub(crate) fn ago(started_at: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let s = now.saturating_sub(started_at);
    match s {
        0..60 => format!("{s}s ago"),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86400),
    }
}

/// `in 12s`, `in 5 min`, `in 3 h`, `in 2 d`; `now` once it is past.
pub(crate) fn within(at: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let s = at.saturating_sub(now);
    match s {
        0 => "now".into(),
        1..60 => format!("in {s}s"),
        60..3600 => format!("in {} min", s / 60),
        3600..86400 => format!("in {} h", s / 3600),
        _ => format!("in {} d", s / 86400),
    }
}

/// The commit of the project, when nothing is uncommitted (the runs of `.runix/` aside).
fn clean_commit() -> Option<String> {
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=normal"])
        .output()
        .ok()?;
    if !status.status.success() || !status.stdout.is_empty() {
        return None;
    }
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    let commit = String::from_utf8(head.stdout).ok()?.trim().to_owned();
    (head.status.success() && !commit.is_empty()).then_some(commit)
}

/// `runix tests`: the tests of the last run, and what their memory says.
fn tests_report(runs: usize, first: bool, paint: &Paint) -> ExitCode {
    let history = runix_executor::history(&project());
    let with_tests: Vec<&runix_executor::Report> = history
        .iter()
        .filter(|r| r.jobs.iter().any(|j| !j.tests.is_empty()))
        .take(runs.max(1))
        .collect();
    if with_tests.is_empty() {
        println!(
            "no test report yet: add a `tests:` step to a job (a JUnit XML report, or that of `rythme test` or `rythme verify` with `--format json`), then `runix pipeline run`"
        );
        return ExitCode::SUCCESS;
    }
    // A test is followed by its job and its name: the same test in two jobs of a matrix
    // is two tests.
    let as_run = |report: &runix_executor::Report| runix_tests::Run {
        run: report.run,
        commit: report.commit.clone(),
        cases: report
            .jobs
            .iter()
            .flat_map(|job| {
                job.tests.iter().map(move |t| runix_tests::TestCase {
                    flaky: None,
                    tried_again: false,
                    suite: format!("{} › {}", job.id, t.suite),
                    ..t.clone()
                })
            })
            .collect(),
    };
    let memory: Vec<runix_tests::Run> = with_tests.iter().map(|r| as_run(r)).collect();
    let mut report = runix_tests::analyze(&memory, 5);
    // The coverage of the last two runs that had a coverage report.
    let coverages: Vec<(u32, runix_tests::coverage::Coverage)> = history
        .iter()
        .filter_map(|r| {
            let mut total: Option<runix_tests::coverage::Coverage> = None;
            for c in r.jobs.iter().filter_map(|j| j.coverage.clone()) {
                total.get_or_insert_with(Default::default).merge(c);
            }
            total.map(|t| (r.run, t))
        })
        .take(2)
        .collect();
    report.coverage = runix_tests::coverage_trend(&coverages);
    print_tests(&report, first, paint)
}

/// Prints a test report; fails when the latest run has failed tests. With `first`,
/// only the names of the tests to run first, one per line.
pub(crate) fn print_tests(report: &runix_tests::Report, first: bool, paint: &Paint) -> ExitCode {
    if first {
        let mut seen = std::collections::BTreeSet::new();
        for f in &report.first {
            if seen.insert(&f.name) {
                println!("{}", f.name);
            }
        }
        return ExitCode::SUCCESS;
    }
    let Some(run) = report.run else {
        println!("no test report yet");
        return ExitCode::SUCCESS;
    };
    let s = report.summary;
    println!(
        "run #{run} · {} tests · {} passed · {} failed · {} skipped",
        s.passed + s.failed + s.skipped,
        s.passed,
        s.failed,
        s.skipped
    );
    for case in &report.failed {
        println!(
            "  {} {}{}",
            paint.err("✗"),
            case.key(),
            case.message
                .as_deref()
                .map(|m| paint.dim(&format!(" · {m}")))
                .unwrap_or_default()
        );
    }
    println!("slowest:");
    for case in &report.slowest {
        println!("  {:>8} {}", seconds(case.duration), case.key());
    }
    if report.flaky.is_empty() {
        println!(
            "{} no flaky test in the last {} runs",
            paint.ok("✓"),
            report.runs
        );
    } else {
        println!(
            "{} flaky: passed and failed on the same commit",
            paint.wrap("33", "!")
        );
        let runs = |list: &[u32]| {
            list.iter()
                .map(|r| format!("#{r}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        for f in &report.flaky {
            println!(
                "  {} · commit {} · passed in {}, failed in {}",
                f.test,
                &f.commit[..f.commit.len().min(10)],
                runs(&f.passed_in),
                runs(&f.failed_in)
            );
        }
        println!("over time:");
        for f in &report.flakiness {
            println!("  {}", flakiness(f));
        }
    }
    for r in &report.regressions {
        println!(
            "{} slower: {} · {} → {}",
            paint.wrap("33", "!"),
            r.test,
            seconds(r.before),
            seconds(r.now)
        );
    }
    if let Some(c) = &report.coverage {
        let since = match (c.before, c.dropped) {
            (Some((before, _)), Some(points)) => {
                format!(" · down {points:.1} points since #{before}")
            }
            (Some((before, was)), None) => format!(" · {was:.1}% in #{before}, no drop"),
            (None, _) => String::new(),
        };
        let mark = if c.dropped.is_some() {
            paint.wrap("33", "!")
        } else {
            paint.ok("✓")
        };
        println!(
            "{mark} coverage {:.1}% ({} of {} lines) in run #{}{since}",
            c.percent, c.covered, c.lines, c.run
        );
        for (path, was, is) in &c.files {
            println!("  {path} · {was:.1}% → {is:.1}%");
        }
    }
    if !report.first.is_empty() {
        println!(
            "{} first: the tests most likely to reveal a regression (`runix tests --first`)",
            paint.wrap("33", "↑")
        );
        for f in &report.first {
            let why = if f.new {
                "new".to_owned()
            } else {
                format!(
                    "failed in {}",
                    f.failed
                        .iter()
                        .map(|r| format!("#{r}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            println!("  {:>8} {} · {why}", seconds(f.duration), f.test);
        }
    }
    if !report.unneeded.is_empty() {
        println!(
            "{} possibly useless: to look at, RUNIX removes nothing",
            paint.dim("?")
        );
        for u in &report.unneeded {
            println!("  {} · {}", u.test, u.why);
        }
    }
    if let Some(e) = &report.estimate {
        let new = match e.new {
            0 => String::new(),
            1 => ", 1 new, timed once".to_owned(),
            n => format!(", {n} new, timed once"),
        };
        println!(
            "⏱ estimated {} for the {} tests of the next run (from {} to {}) · each at its usual duration over {} runs{new}",
            seconds(e.total),
            e.tests,
            seconds(e.low),
            seconds(e.high),
            e.runs
        );
    }
    if let Some(p) = &report.parallelism {
        let options = p
            .options
            .iter()
            .map(|(n, d)| format!("{n}: {}", seconds(*d)))
            .collect::<Vec<_>>()
            .join(", ");
        if p.shards > 1 {
            println!(
                "⇉ parallelism: {} tests, {} in all · {} shards would take {} at most · longest test {} ({options})",
                p.tests,
                seconds(p.total),
                p.shards,
                seconds(p.split[0].duration),
                seconds(p.longest)
            );
            for (i, shard) in p.split.iter().enumerate() {
                println!(
                    "  shard {} · {} · {} · {}",
                    i + 1,
                    seconds(shard.duration),
                    shard.count(),
                    shard.brief(3)
                );
            }
        } else {
            println!(
                "⇉ parallelism: {} tests, {} in all · no split worth it, the longest test takes {} ({options})",
                p.tests,
                seconds(p.total),
                seconds(p.longest)
            );
        }
    }
    if s.failed > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// The files changed since a Git reference, the uncommitted and new ones included,
/// relative to the root of the repository; `None` when Git cannot tell.
fn changed_since(reference: &str) -> Option<(PathBuf, Vec<String>)> {
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git").args(args).output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let root = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?.trim());
    let root_text = root.to_string_lossy().into_owned();
    // `-z`: the names as they are, never quoted (`"caf\303\251/a.js"`).
    let mut files = Vec::new();
    for list in [
        &["diff", "--name-only", "-z", reference, "--"][..],
        &["ls-files", "-z", "--others", "--exclude-standard"],
    ] {
        let names = git(&[&["-C", &root_text], list].concat())?;
        let names = names.split('\0').filter(|name| !name.is_empty());
        files.extend(names.map(str::to_owned));
    }
    files.sort();
    files.dedup();
    Some((root, files))
}

/// What the changes since `reference` touch, in the monorepo of this repository.
fn affected_since(
    reference: &str,
) -> (runix_monorepo::Graph, runix_monorepo::Affected, Vec<String>) {
    match changed_since(reference) {
        Some((root, files)) => match runix_monorepo::detect(&root) {
            Ok(graph) => {
                let affected = graph.affected(Some(&files));
                (graph, affected, files)
            }
            Err(e) => (
                runix_monorepo::Graph::default(),
                runix_monorepo::Affected::everything(e),
                files,
            ),
        },
        None => (
            runix_monorepo::Graph::default(),
            runix_monorepo::Affected::everything(format!(
                "Git cannot tell what changed since {reference}"
            )),
            Vec::new(),
        ),
    }
}

/// Marks the jobs no change since `reference` touches, and says what it found.
fn narrow(plan: &mut Plan, reference: &str, paint: &Paint) {
    let (graph, affected, files) = affected_since(reference);
    match &affected.all {
        Some(why) => println!("{} every job runs: {why}", paint.dim("monorepo ·")),
        None => println!(
            "{} {} changed since {reference} · touches {}",
            paint.dim("monorepo ·"),
            plural(files.len(), "file"),
            affected
                .direct
                .iter()
                .chain(&affected.dependents)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
    runix_monorepo::apply(plan, &graph, &affected);
}

/// `runix affected`: the packages the changes since a reference touch, and why.
fn affected_report(since: &str, graph_only: bool, json: bool, paint: &Paint) -> ExitCode {
    let (graph, affected, files) = affected_since(since);
    if json {
        let value = serde_json::json!({
            "since": since,
            "changed": files,
            "graph": graph,
            "affected": affected,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    if graph_only || !graph.packages.is_empty() {
        println!(
            "{} ({})",
            plural(graph.packages.len(), "package"),
            if graph.kinds.is_empty() {
                "no workspace".to_owned()
            } else {
                graph.kinds.join(" + ")
            }
        );
        if graph_only {
            for p in &graph.packages {
                let dir = if p.dir.is_empty() {
                    ".".to_owned()
                } else {
                    p.dir.clone()
                };
                if p.deps.is_empty() {
                    println!("  {} {}", p.name, paint.dim(&dir));
                } else {
                    println!("  {} {} → {}", p.name, paint.dim(&dir), p.deps.join(", "));
                }
            }
            return ExitCode::SUCCESS;
        }
    }
    println!("{} changed since {since}", plural(files.len(), "file"));
    if let Some(why) = &affected.all {
        println!("{} everything is affected: {why}", paint.wrap("33", "!"));
        return ExitCode::SUCCESS;
    }
    for name in &affected.direct {
        println!("  {} {name} {}", paint.ok("●"), paint.dim("changed"));
    }
    for name in &affected.dependents {
        println!(
            "  {} {name} {}",
            paint.wrap("36", "○"),
            paint.dim("depends on a change")
        );
    }
    let untouched: Vec<&str> = graph
        .packages
        .iter()
        .filter(|p| !affected.touches(&p.name))
        .map(|p| p.name.as_str())
        .collect();
    println!(
        "{} untouched: {}",
        plural(untouched.len(), "package"),
        untouched.join(", ")
    );
    ExitCode::SUCCESS
}

fn list_runs(json: bool, paint: &Paint) -> ExitCode {
    let runs = runix_executor::history(&project());
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&runs).expect("a report serializes")
        );
        return ExitCode::SUCCESS;
    }
    if runs.is_empty() {
        println!("no run yet: start one with `runix pipeline run`");
        return ExitCode::SUCCESS;
    }
    for report in runs {
        let (mark, word) = match report.outcome {
            Outcome::Passed => (paint.ok("✓"), "passed"),
            Outcome::Hybrid => (paint.wrap("35", "◐"), "hybrid"),
            Outcome::Failed => (paint.err("✗"), "failed"),
            Outcome::Waiting => (paint.wrap("33", "‖"), "waiting"),
            Outcome::Cancelled => (paint.dim("⊗"), "cancelled"),
        };
        let count = |f: fn(&Status) -> bool| report.jobs.iter().filter(|j| f(&j.status)).count();
        let mut jobs = vec![format!("{} passed", count(|s| *s == Status::Passed))];
        for (n, label) in [
            (
                count(|s| matches!(s, Status::Failed { .. } | Status::TimedOut { .. })),
                "failed",
            ),
            (count(|s| matches!(s, Status::Reused(_))), "reused"),
            (count(|s| *s == Status::Simulated), "simulated"),
            (
                count(|s| matches!(s, Status::Unavailable(_))),
                "unavailable",
            ),
        ] {
            if n > 0 {
                jobs.push(format!("{n} {label}"));
            }
        }
        let mut line = format!(
            "#{:<4} {mark} {word:<8} {:<12} {:<10} {:<34} {:>6}  {}",
            report.run,
            report.pipeline,
            report.branch.as_deref().unwrap_or("-"),
            jobs.join(" · "),
            seconds(report.duration),
            ago(report.started_at)
        );
        if let Some(run) = report.retry_of {
            line.push_str(&format!("  retry of #{run}"));
        }
        println!("{}", line.trim_end());
    }
    ExitCode::SUCCESS
}

fn job_logs(job: &str, run: Option<u32>, paint: &Paint) -> ExitCode {
    let Some(report) = find_run(run, paint) else {
        return ExitCode::FAILURE;
    };
    // The job asked for, or every job of its matrix.
    let exact: Vec<_> = report.jobs.iter().filter(|j| j.id == job).collect();
    let found = if exact.is_empty() {
        report
            .jobs
            .iter()
            .filter(|j| j.id.starts_with(&format!("{job} (")))
            .collect()
    } else {
        exact
    };
    if found.is_empty() {
        let ids: Vec<&str> = report.jobs.iter().map(|j| j.id.as_str()).collect();
        eprintln!(
            "{} no job `{job}` in run #{} (jobs: {})",
            paint.err("✗"),
            report.run,
            ids.join(", ")
        );
        return ExitCode::FAILURE;
    }
    for result in found {
        match &result.log {
            Some(log) => match std::fs::read_to_string(log) {
                Ok(text) => {
                    println!(
                        "{}",
                        paint.dim(&format!("── {} · run #{}", result.id, report.run))
                    );
                    print!("{text}");
                }
                Err(e) => {
                    eprintln!("{} cannot read {}: {e}", paint.err("✗"), log.display());
                    return ExitCode::FAILURE;
                }
            },
            None => println!(
                "{}",
                paint.dim(&format!(
                    "── {} did not run in run #{}: {:?}",
                    result.id, report.run, result.status
                ))
            ),
        }
    }
    ExitCode::SUCCESS
}

/// The options of `runix server` a service is installed with: options of the server,
/// none of them a secret (those go in its environment) nor given by the install itself.
/// Checks the options of `runix server` a service runs with, and gives the secrets they
/// read from the environment besides those of the server (the tokens of `--peers`).
fn server_options(options: &[String]) -> Result<Vec<(String, String)>, String> {
    for option in options {
        let name = option.split('=').next().unwrap_or("");
        match name {
            "--token" | "--database" | "--webhook-secret" | "--forge-token" => {
                let variable = match name {
                    "--token" => "RUNIX_TOKEN",
                    "--database" => "RUNIX_DATABASE_URL",
                    "--webhook-secret" => "RUNIX_WEBHOOK_SECRET",
                    _ => "RUNIX_FORGE_TOKEN",
                };
                return Err(format!(
                    "{name} would be on the command line of the service: set {variable} instead, it goes in a file only you read"
                ));
            }
            "--listen" | "--data" => {
                return Err(format!(
                    "{name} is an option of `runix server install` itself: give it before --"
                ));
            }
            _ => {}
        }
    }
    let line = ["runix", "server"]
        .into_iter()
        .map(str::to_owned)
        .chain(options.iter().cloned());
    match Cli::try_parse_from(line) {
        Ok(Cli {
            command:
                Command::Server {
                    action: None,
                    peers,
                    git_credentials,
                    backup_dir,
                    buckets,
                    ..
                },
        }) => {
            if let Some(dir) = backup_dir.filter(|d| d.is_relative()) {
                return Err(format!(
                    "--backup-dir {}: the service starts elsewhere, give the path from /",
                    dir.display()
                ));
            }
            let mut names = buckets.keys();
            for (option, path) in [("--peers", peers), ("--git-credentials", git_credentials)] {
                let Some(path) = path else {
                    continue;
                };
                if path.is_relative() {
                    return Err(format!(
                        "{option} {}: the service starts elsewhere, give the path from /",
                        path.display()
                    ));
                }
                // Checked as the server will read it, tokens included.
                let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                if option == "--peers" {
                    read_peers(&path)?;
                    names.extend(runix_executor::federation::variables(&text)?);
                } else {
                    read_git_credentials(&path)?;
                    names.extend(runix_runner::credentials::variables(&text)?);
                }
            }
            Ok(names
                .into_iter()
                // A key on one line, its line breaks written `\n`: read back as they were.
                .filter_map(|name| {
                    std::env::var(&name)
                        .ok()
                        .map(|value| (name, value.replace('\n', "\\n")))
                })
                .collect())
        }
        Ok(_) => Err("these are not options of `runix server`".into()),
        Err(e) => Err(format!(
            "not options of `runix server`: {}",
            e.to_string()
                .lines()
                .next()
                .unwrap_or("")
                .trim_start_matches("error: ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_that_reads_can_say_it_as_json() {
        crate::docs::on_a_large_stack(every_command_that_reads_can_say_it_as_json_here);
    }

    fn every_command_that_reads_can_say_it_as_json_here() {
        fn walk(command: &clap::Command, path: &str, missing: &mut Vec<String>) {
            for sub in command.get_subcommands() {
                let path = format!("{path} {}", sub.get_name());
                if sub.has_subcommands() {
                    walk(sub, &path, missing);
                }
                let reads = ["list", "show", "whoami", "previews"].contains(&sub.get_name());
                let json = sub
                    .get_arguments()
                    .any(|a| matches!(a.get_long(), Some("json" | "format")));
                if reads && !json {
                    missing.push(path);
                }
            }
        }
        use clap::CommandFactory;
        let mut missing = Vec::new();
        walk(&Cli::command(), "runix", &mut missing);
        assert!(missing.is_empty(), "no --json: {missing:?}");
    }

    #[test]
    fn the_command_line_is_well_formed() {
        crate::docs::on_a_large_stack(|| {
            use clap::CommandFactory;
            Cli::command().debug_assert();
        });
    }
}
