<div align="center">

<img src="public/icons/icon-192.png" width="96" height="96" alt="RUNIX"/>

# RUNIX

**BUILD. TEST. SHIP.** The Rust-native delivery engine.

**English** · [Français](README.fr.md) · [Español](README.es.md)

[Website on Heroku](https://runix-06dd8c1944df.herokuapp.com/) · [Website on GitHub Pages](https://maxlestage.github.io/RUNIX/)

</div>

---

RUNIX is a complete CI/CD platform, 100% Rust, designed to automate the whole life of a
piece of software: from the commit to the build, the tests, the security checks, the
artifacts and the deployment. An independent alternative to GitHub Actions and GitLab
CI, with a distributed architecture, autonomous runners and a professional interface.

The project is in development (phase 01 of 12). This repository holds **the platform**,
one crate per component, and **its presentation website**: what RUNIX is, its twenty-nine modules, its simulation lab, its architecture and its roadmap.

## The platform

RUNIX is built phase by phase, following [its roadmap](https://maxlestage.github.io/RUNIX/en/roadmap/).
What exists today:

| Crate | Does |
|---|---|
| [`crates/runix-workflow`](crates/runix-workflow) | the workflow format (YAML), its checks (unknown jobs, cycles, matrices, resources, retries, `if:` conditions), and its plan: every job, matrices expanded, in stages of a DAG |
| [`crates/runix-executor`](crates/runix-executor) | runs a pipeline on this machine: a job starts as soon as its dependencies pass, several at once, each attempt in a new working directory (`checkout` copies the project); logs, exit codes, timeouts, retries, approvals, artifacts with their SHA-256. Simulated jobs are never run, and a job that needs another operating system is reported as unavailable. A job with `container: <image>` runs in a new Docker container, destroyed afterwards, and its resources are enforced by Docker (CPUs, memory without extra swap, processes, no network) |
| [`crates/runix-runner-agent`](crates/runix-runner-agent) | the agent of a machine: what it is (OS, architecture, CPUs, memory, free disk) and what it can run (Git, Docker, Cargo, Node, Python, Go, Java, Swift, SwiftPM; on a Mac: Xcode, iOS SDK, simulators, XCTest, XCUITest, archives, IPA export, notarization), detected by running the tools. It never opens a keychain by itself: signing stays "not checked". The CI checks it on a real Mac with Xcode |
| [`crates/runix-scheduler`](crates/runix-scheduler) | places each job on a machine that can run it (operating system, architecture, pool, Docker for a container), the least loaded one; a job waits when every compatible machine is busy, and when no machine fits it says why, machine by machine. `runix pipeline run` checks every job against what this machine really is |
| [`crates/runix-runner`](crates/runix-runner) | the protocol between a server and the agents (HTTP and JSON; the agent always speaks first, so a machine behind a firewall needs no open port) and the agent loop: it registers with a registration token, gets a secret of its own, asks for the jobs its machine can run, clones the source at the commit, runs them for real, streams their lines and reports their results |
| [`crates/runix-api`](crates/runix-api) | the RUNIX server (Axum, Tokio): pipelines are submitted to it, the scheduler hands each job to the least loaded agent that can run it (a job for a Mac only ever goes to a Mac; a job no machine can run says why), the jobs of an agent that stops answering go back to the queue when their `retry: { on: [runner_lost] }` allows it. Agent secrets are kept as SHA-256 only. Its web interface (signed in with a token: an `HttpOnly`, `SameSite=Strict` session cookie) shows the pipelines, their jobs with why each waits, the logs and the agents; rendered by the server, no JavaScript, mobile first, a strict Content Security Policy, pages that reload themselves while something runs. With `--database`, every change is written through to PostgreSQL and reloaded when the server starts again: agents keep their credentials, jobs their state and logs |
| Git | `POST /api/v1/hooks/git` takes the webhooks of GitHub, Gitea and Forgejo, signed with HMAC-SHA256 (`runix server --webhook-secret`, or `RUNIX_WEBHOOK_SECRET`): for a push, the server reads `.runix/pipeline.yml` at the pushed commit, checks its `trigger:` (branches, tags, changed paths, as globs: `release/*`, `src/**`) and starts the pipeline at that commit, or answers why not |
| [`crates/runix-artifacts`](crates/runix-artifacts) | the artifacts: an agent sends the files of the artifacts of a job that passed (only those the server does not have), the server keeps each content once under its SHA-256 (deduplicated, in `runix server --data`), refuses a file whose content does not match its announced SHA-256, checks it again at every download and never serves a damaged one. Listed in the API and the web interface, downloaded with a token or a session |
| [`crates/runix-secrets`](crates/runix-secrets) | the secrets: encrypted at rest on the server (AES-256-GCM, a random nonce each time, the repository and the name bound to the ciphertext; the key in `RUNIX_SECRETS_KEY` or a file of the data folder readable by its owner only), scoped to a repository and some of its branches, given only to the jobs that name them (`secrets: [DEPLOY_TOKEN]`), masked as `***` in the logs by the executor and again by the server, never in a command line. `runix secret set` reads the value from the standard input; `list` never shows a value; `set` again rotates, `delete` revokes. Locally, `runix pipeline run` takes them from the environment |
| Releases | `runix release create --pipeline ID --version 1.2.0` makes a draft from a pipeline that passed: its notes (written from the pipeline, or given), the checksums of its files (the artifacts of the pipeline, `SHA256SUMS` as `sha256sum` writes it) and its provenance (repository, commit, branch, pipeline, each job with its result, the machine and tools that ran it, its tests). `publish`, `unpublish` (never deleted, its history stays), `list`, `show`; a Releases page in the web interface. A failed pipeline makes no release; a hybrid one only a simulated release, never published. `runix release simulate` shows what a release would be, here, and publishes nothing |
| Deployments | environments (`runix env set production --deploy CMD --check CMD --strategy canary --instances 3 --approval --published-only --auto-rollback`) say how a release is deployed there; `runix deploy 1.2.0 --to production --wait` turns it into a real pipeline at the commit of the release, cut by the strategy (rolling: one instance after the other; recreate: stop, then all; blue-green: the idle colour, then the switch; canary: one instance, then the rest), run by the agents. Approvals, locked environments, a journal (`runix env show`), a rollback by hand (`runix env rollback`) or by itself when a health check fails, and what changes from the version before. A simulated release is never deployed |
| Preview environments | `runix env set preview --deploy CMD --preview-url 'https://pr-{number}.preview.example.org' --preview-destroy CMD --preview-expires 72h`: every pull request whose pipeline passes is deployed to its own environment at its head commit (its commands get the commit, `preview-pr-N` and the address), the pull request is told its address in a comment of its own, replaced as it goes, and the preview is destroyed when the pull request is closed or when it expires. A fork is never deployed. `runix env previews` lists them. Tested with a real agent and a real Git repository: deployed, a fork left out, destroyed on closing, and destroyed on expiry |
| Job services | `services:` in a job: containers started before its steps and removed after them (PostgreSQL, MySQL, Redis, RabbitMQ, Elasticsearch, any OCI image), on a network of their own, with `env`, `ports`, a `ready` command run until it succeeds and its `timeout`. The steps reach them through `RUNIX_SERVICE_{NAME}_HOST` and `_PORT`: a port published on 127.0.0.1 on the machine, or by name from a job in a container. A service that stops or is never ready fails the job before its steps, with its last lines; the scheduler only sends such a job to a machine with Docker. Tested with real PostgreSQL containers: a query from a container, a connection from the machine, a service never ready, one that stops, nothing left behind |
| Roles and tokens | the roles of the spec, each a set of permissions (`read`, `run`, `approve`, `deploy`, `release`, `secrets`, `runners`, `audit`, `admin`): owner, admin, maintainer, developer, viewer, runner-admin, security-admin (the new crate `runix-auth`). Every route asks for one permission, and a token whose role does not give it is refused (403, naming what is missing), from the API and the web interface alike. `runix token create ci-bot --role developer --expires 90d`, `runix token list`, `runix token revoke`, `runix token whoami`: named tokens made by owners and admins (an admin not of its own kind), shown once, kept as their SHA-256 in PostgreSQL, refused once revoked (their web sessions end) or expired; the audit trail names them. Tested with a real server: every role against what it may and may not do, an agent registered only with `runners`, revocation and expiry, and the tokens kept across a restart on PostgreSQL |
| Cargo registry | the first registry of phase 09 (the new crate `runix-registry`): the server is a Cargo registry as Cargo's documentation specifies it, the sparse index (`sparse+https://SERVER/registry/cargo/index/`), publishing, downloading, yanking and searching. `cargo publish --registry runix`, `cargo yank`, `cargo search`, and projects that depend on `{ version = "0.1", registry = "runix" }`. Every request needs a token, publishing and yanking the `release` permission; a version is never replaced (409), only yanked; a `.crate` file is refused unless it is the crate and version it says it is. The index in PostgreSQL, the files in the folder of the server and in the backups; the audit trail says who published and yanked what. Tested with the official `cargo` client against a real server: publish, a project built from the registry, yank and unyank changing what it resolves to, search, the refusals, and the crates kept across a restart on PostgreSQL |
| Container registry | the second registry of phase 09, in `runix-registry`: the server is a container registry as the OCI Distribution Specification defines it, under `/v2/`. `docker login SERVER` with a token as the password, `docker push`, `docker pull`: blobs uploaded in one piece or in chunks and checked against their digest, kept once whatever the repository; Docker's and OCI's manifests, images and indexes, refused when a blob they need was never pushed; tags, the catalog, deletions. Pulling needs `read`, pushing `release`; a request without credentials gets `WWW-Authenticate: Basic` (and no longer counts as a failed authentication). The repositories and tags in PostgreSQL, the blobs in the folder of the server and in the backups; the audit trail says who pushed what (`image.push`). Tested with the official `docker` client against a real server: login, push, the image removed and pulled back with the same file in it, a viewer refused, a wrong digest and a missing blob refused; and, by HTTP, a blob in chunks, tags and deletions, kept across a restart on PostgreSQL |
| npm registry | the third registry of phase 09, in `runix-registry`: the server is an npm registry under `/registry/npm/`. `npm publish`, `npm install`, `npm view`, `npm dist-tag`, `npm search`, `npm whoami`, scoped packages (`@team/app`) or not, with `//SERVER/registry/npm/:_authToken=TOKEN` in `.npmrc`. A version is never replaced nor unpublished (409, 403); a tarball is refused unless its `package.json` is the package and version it is published as and its SHA-512 the `integrity` it came with. Publishing and dist-tags need `release`. The packages in PostgreSQL, the tarballs in the folder of the server and in the backups; the audit trail says who published and tagged what. Tested with the official `npm` client against a real server: publish, a project installed from the registry (`^1.0.0`, then a dist-tag), `view`, `whoami`, `search`, the refusals, and the packages kept across a restart on PostgreSQL |
| Python package index | the fourth registry of phase 09, in `runix-registry`: the server is a Python package index under `/registry/pypi/`. `twine upload --repository-url SERVER/registry/pypi/legacy/` publishes wheels and source distributions, `pip install --index-url SERVER/registry/pypi/simple/` installs from it (PEP 503: each file with its SHA-256 and `Requires-Python`), the token as the password (`__token__`). A file is never replaced (`File already exists`); it is refused unless its metadata (`METADATA`, `PKG-INFO`) is the project and version it is uploaded as and its SHA-256 the one it came with. Uploading needs `release`. What is known of the files in PostgreSQL, the files in the folder of the server and in the backups; the audit trail says who uploaded which file. Tested with the official clients `twine` and `pip` against a real server: two versions and a source distribution uploaded, the latest and a pinned version installed in virtual environments, the refusals, and the files kept across a restart on PostgreSQL |
| Generic packages | the fifth registry of phase 09: any file (binaries, archives, installers, reports) under a package and a version, at `/registry/generic/PACKAGE/VERSION/FILE`. Put with `curl --upload-file` or `runix package push`, fetched with `curl -O` or `runix package pull`, listed with `runix package list`. Files are streamed to disk (up to 1 GiB) with their SHA-256 computed as they arrive, checked against `X-Checksum-Sha256` and sent back with every download; `pull` writes a file only once its SHA-256 matches. A file is never replaced (409) nor removed; putting one needs `release`, the token as `Bearer` or as the password of Basic. What is known of the files in PostgreSQL, the files in the folder of the server and in the backups; the audit trail says who put which file. Tested with the real `curl` against a real server (a file of 3 MiB both ways, the refusals: twice, a wrong checksum, a viewer, no token, a path out of the registry; the files kept across a restart on PostgreSQL) and with `runix package` against `runix server` |
| Replay | `runix pipeline replay ID --wait` (or the button of a pipeline in the web interface) runs a past pipeline again at the same commit with the same plan (inputs, matrix values and conditions as declared then), then compares it with the original job by job: the same result, the same artifacts byte for byte (by SHA-256), and which tools or system changed on the machine (each job records them). Exit code 0 when it reproduces, 1 when not, with every difference |
| [`crates/runix-simulator`](crates/runix-simulator) | RUNIX LAB, the machine simulator: `runix simulator run --server URL --profile mac-mini` (or `mac-pro`, `arm`, or a machine profile file as written in the specification) joins a server as a simulated machine. It only takes the jobs marked `execution: simulated` (never a real one, and a real job never goes to it), plays their steps with deterministic durations, writes logs where every line says `[simulated]`, and can simulate failures and exit codes, reproducibly (`--failure-rate`, `--seed`). The server never takes a pass from it as real: the pipeline is hybrid. Without a simulated machine of the right kind, a simulated job is marked simulated without being played, and says so. On a simulated Mac, the Mac simulation engine answers for the Apple tools: `swift build/test`, `xcodebuild` (build, test, archive, `-exportArchive`, `-showsdks`), `xcrun simctl`, `codesign`, `xcrun notarytool`, App Store Connect uploads; it checks their parameters against the simulated machine (its SDKs: iOS, macOS, watchOS, tvOS, visionOS; its simulator devices) and fails with the exit codes of the real tools (64, 70…), and says, line by line, that nothing was built, signed, notarized or sent |
| [`crates/runix-tests`](crates/runix-tests) | the test engine: a `- tests: junit.xml` step (a file, or a folder of reports) reads JUnit XML, the common language of cargo-nextest, pytest, jest, xcodebuild…, even when a step before it failed; every test is kept with the run (suite, name, result, duration, why it failed). `runix tests` gives the last run, the failed and the slowest tests, the **flaky** ones (passed and failed on the same commit, with nothing uncommitted) and the duration regressions. The agents send their tests to the server, which keeps them (in the database too) and does the same across pipelines, by branch, runner and platform: `GET /api/v1/tests`, `runix tests --server URL [--branch --runner --platform]`, the Tests page of the web interface, and the tests of each job on its page |
| [`crates/runix-monorepo`](crates/runix-monorepo) | monorepo intelligence: the packages of a Cargo or npm workspace and their dependencies, read from the repository (`runix affected --graph`); the packages a change touches, directly or through what depends on them (`runix affected --since REF`); a job with `packages: [api]` runs only when a change touches one of them (`runix pipeline run --since REF`), and says why it does not; on the server, a push received by webhook does the same with the files of the push (a new branch or a forced push runs everything). Conservative: a lockfile, a workspace manifest, the CI configuration, a file in no package, or not knowing what changed: every job runs |
| Benchmarks (RUNIX LAB) | `runix lab benchmark scheduler\|queue\|pipeline\|api\|machine` runs RUNIX under load against the real code: the scheduler itself, or a real server started in the process, driven by real agents through its API (by default 1000 pipelines, 10000 jobs, 1000 simulated machines). The report: count, duration, throughput, median, p95 and p99 latency, peak memory and CPU, failures, saturation, and the comparison with the previous report, kept in `.runix/benchmarks/`. In release on one computer: 10000 jobs of 1000 pipelines through the API in about 8 s, with no failure |
| Faults (RUNIX LAB) | on a server started with `--lab` only, `runix lab fault` injects faults with real effects, each one a command to script and replay: `machine offline NAME` (the agent is no longer heard: no job, counted lost, its jobs go back to the queue or fail), `machine unhealthy NAME` (no new job), `network latency --ms 500` (every answer late), `job timeout --job NAME`, `job fail --job NAME --code 42` (the job really runs out of time or fails), `storage disk-full` (new artifacts refused); `--duration 30s` to end by itself, `list`, `clear` |
| Observability | `GET /metrics` in the Prometheus text format (with a token): HTTP requests by route, method and status with a histogram of their durations, agents online/offline and real/simulated with their running jobs and capacity, jobs by state, pipelines by outcome, scheduler placements and the time jobs waited in the queue (a histogram), artifact uploads by result, deployments, faults of the lab. `GET /api/v1/health` checks every service for real: PostgreSQL answers a query, the artifact store writes a file and reads it back, the secrets key opens, the agents online (503 when a service is down). `GET /api/v1/alerts`: built-in rules (a service down, jobs waiting with no agent online, jobs no online machine can run, most recent pipelines failing, faults in force). `runix status --server URL` shows them and fails when a service is down or an alert is critical. With `--otlp-endpoint` (or `OTEL_EXPORTER_OTLP_ENDPOINT`), every pipeline that ends goes to an OpenTelemetry collector over OTLP/HTTP as a trace: the pipeline as root span, each job as a child span from its queueing to its end, with its result, agent, attempts and time in the queue; tested against the official collector, in Docker |
| Recovery | a server that stops and comes back on its database loses nothing of the jobs that were running: the agent keeps running them, keeps their lines and their results while the server does not answer (or a proxy answers 502–504), and delivers them when it is back; the lines are numbered by attempt and a result names its attempt, so a batch or a result sent again (its answer lost) is received once, and a report of another attempt is refused. Tested with PostgreSQL: the server stopped for 4 s in the middle of a job, the job ends meanwhile, its 20 lines, its artifact and its result arrive once, at its first attempt |
| Pause, resume, cancel | `runix pipeline pause/resume/cancel ID --server URL` (and `--job NAME` to cancel one job): a paused pipeline hands out none of its jobs until it is resumed; a cancelled one ends what had not ended as cancelled, and a job that runs is stopped on its machine, its process group killed, within about a second (the agent learns it from its heartbeat); what depends on a cancelled job does not run, and a cancelled pipeline gives no release. Tested with a real agent: a `sleep 30` stopped in under 5 s, the machine free for the next pipeline |
| Multi-node | `runix server --database URL --node NAME` runs a node of a cluster on one PostgreSQL: the node that holds an advisory lock of the database leads and serves, the others stand by (503, saying which node leads) and try to take the lock every half second. When the leader dies, PostgreSQL releases its lock, a standby takes it, loads the state from the database and serves; a leader whose lock connection stops answering stops serving. `GET /api/v1/nodes`, answered by any node: the nodes, their role, their address (`--advertise`). The agents take every node (`--server URL,URL…`) and go to the one that answers, delivering there what waited. The nodes share their `--data` folder (artifacts, key of the secrets). Tested on one computer: two nodes, the leader killed in the middle of a job, the standby leads within seconds, the job ends at its first attempt, its lines once, its artifact downloadable from the new leader. Active/passive: one node serves at a time |
| Backups | `runix backup --database URL --data DIR --output DIR` writes every table of the database, row by row in JSON, as one snapshot (the server may keep running), with its migrations, and the files of the server (artifacts, keys of the secrets and of the releases); `runix restore` puts it into an empty database, at the schema of this version (an older backup restores into a newer RUNIX), and a folder without other keys. Generic: a table added by a migration is backed up as it is. Tested with two PostgreSQL databases: after restoring, the same pipeline, log, artifact, secret, signed release and audit trail, and the server numbers the next pipeline after them |
| Diagnosis | `runix doctor` (named in the specification) says what is right and wrong, and only reads: this machine (system, CPUs, memory, disk free where the jobs run, Git, Docker, the tools an agent would announce), the workflow of the project, a server (`--server`: answers and how fast, clock against this one, token, version against this command's, each service) and a database (`--database`: PostgreSQL and the migrations of RUNIX on it, none applied). Exit code 1 on a problem, `--json`. Tested with the binary: a good and a wrong token, a server that does not answer, a workflow that does not hold, a new then migrated PostgreSQL |
| Hardening | every client address has a budget of requests (`--rate-limit`, 200 per second by default, twice as many at once): beyond, 429 with `Retry-After`, which the agents wait out; an address whose authentications fail 20 times in a minute (`--auth-failures`) gets 429 until the minute ends, so tokens and agent secrets cannot be guessed at speed. Every action (POST, PUT, PATCH, DELETE, except the traffic of the agents about their jobs) goes into the audit trail: when, who (a fingerprint of the token, never the token; `web`, `webhook` or `anonymous`), from which address, the route, the path, what it was and on what (`secret.set` · `secret DEPLOY_KEY`, `token.revoke` · `token ci-bot`) and the answer, in PostgreSQL when there is one (it survives restarts and a change of leader). Addresses kept whole, masked to their network (`--audit-addresses masked`) or not at all; actions kept as long as `--audit-retention` says (`365d`), then removed by the collection (every 10 minutes). `runix audit --since 7d --actor token:ci-bot --action pipeline.cancel`, and exports, the oldest first: `--format csv` or `jsonl` (`GET /api/v1/audit?format=csv`). Tested with a real server and PostgreSQL: the action and its object, masked addresses, the filters, both exports, and the expiry. Every answer says `nosniff`, no framing, no referrer |
| Artifact retention | an artifact expires after the `expire_in:` of its step (`7d`, `12h`…) or the retention of the server (`--artifact-retention`, 30 days by default, or `never`); beyond `--artifact-quota` the oldest expire first; the artifacts of a release are kept as long as the release. Every ten minutes, or with `runix artifacts collect` (`POST /api/v1/artifacts/collect`), the server expires what is due (said in the log of the job) and deletes the files no artifact references any more, except those received or asked about in the last hour. Tested with a real agent: expiry, a release keeping its files, the quota dropping the oldest, a file just received kept |
| Release signatures | a release is signed when it is published (Ed25519, with a key the server keeps in `signing.key`, or `RUNIX_SIGNING_KEY`): its version, repository, commit, pipeline, date of publication and the SHA-256 of every file. `runix release key` prints the public key (`GET /api/v1/signing-key`); `runix release verify VERSION --key KEY FILES…` checks the signature against a key you keep and that the files are files of the release, byte for byte (exit code 1 otherwise). Tested: a file or commit changed, and the signature no longer holds |
| SBOM | `runix sbom` (the new crate `runix-security`) writes the software bill of materials of a project from its lockfiles (`Cargo.lock`, `package-lock.json` versions 2 and 3): every third-party package, its exact version, package URL, checksum (SHA-256 for crates, the npm integrity) and its dependencies (npm resolved as Node does, from the closest `node_modules`), as CycloneDX 1.6 or SPDX 2.3 in JSON. Checked by the official tools: the CycloneDX of this repository (347 crates) by `cyclonedx-cli`, in a test; CycloneDX and SPDX of a real npm project by `cyclonedx-cli` and `spdx-tools` |
| Vulnerabilities | `runix vulns` asks OSV (osv.dev: RustSec, GitHub, npm advisories…) about every package of the lockfiles: each known vulnerability once, under all its ids (RUSTSEC, GHSA, CVE), its severity from its CVSS v3 vector (the base score computed as the specification does) or its advisory, and the versions that fix it; exit code 1 at `--fail-on` (critical by default), so a job blocks the release. Tested against the real OSV database. On this repository it finds 9 advisories of `heapless 0.8`, pulled by the site's 3D engine (`parry3d` → `rstar 0.13`), whose fix waits for `parry3d` |
| Leaked secrets | `runix leaks` finds credentials of known services (AWS, GitHub, GitLab, Slack, Stripe, npm, PyPI, SendGrid, Google, private keys) in the files of the project and, with `--history`, in every commit of every branch, with the commit that added each one, even if a later one removed it; never shown whole; `runix:allow` ignores a line; exit code 1. On the server, a credential printed in a job's log is redacted as it arrives, said in the log, and raised by the `secrets-in-logs` alert. Tested: a key removed from the files still found in the history, a key printed by a real job never kept. The text files of every artifact are checked as they are received: what is found is kept with it (path, line, rule, never the credential), said in the log, raised by `secrets-in-artifacts`, and with `runix server --block-leaks` such a release is not published |
| Pull requests and forks | the Git webhook also takes pull requests (GitHub, Gitea, Forgejo) opened or updated: the pipeline runs at their head commit, from the repository they come from, when `pull_request:` accepts their target branch. From a fork, no secret is ever given to a job, whatever the secrets set for its repository, and with `runix server --isolate-forks` its jobs run only in a container, the others not at all. The pipeline says which pull request it tests and whether it comes from a fork. Tested with a real agent and a real fork: the repository's own pull request gets its secret, the fork's does not |
| Status checks | with a token of the forge (`RUNIX_FORGE_TOKEN`), a pipeline started by a webhook reports `pending` on its commit, then `success`, `failure` (naming the failed jobs) or `error` (cancelled), in the context `runix/NAME`, linked to the pipeline (`--public-url`): the pull request shows it. GitHub, Gitea and Forgejo take the same request; the statuses go out in order. Tested with a stand-in forge and a real agent |
| Pull request comment | with the same token, the pipeline of a pull request writes one comment on it when it ends, and replaces it (never repeats it) when the pull request is updated: its result and link, each job with its tests and its coverage, the failed tests with their message, and what the scans found in the logs and artifacts. Tested with a stand-in forge and a real agent: a red run, then a green one, one comment |
| Coverage | a `coverage:` step reads an LCOV report (cargo-llvm-cov, grcov, Istanbul/Jest, c8) or a Cobertura XML one (coverage.py, cargo-llvm-cov, Istanbul), even after a failed step: the lines that ran, file by file, several reports of a job added up; kept with the job (database, API), and shown in the pull request comment. Tested: the formats as their tools write them, then a real job's report up to the comment |
| Notifications | `runix server --notify notify.yml` (the new crate `runix-notifications`): channels of kind webhook, Slack, Discord, Teams (Adaptive Card of a Workflows webhook), Matrix or email (SMTP, SMTPS), each with its events (`failed`, `passed`, `cancelled`, `approval`, `deployment`, `security`, `stuck`: a job no online machine can run for `stuck_after`; `slow`: a job running for `slow_after`; all but successes and cancellations by default), or a daily or weekly digest instead (`digest:`: the pipelines that ended and which failed, the deployments, the approvals waiting) and its pipelines, branches (globs) and environments. Each event once, in order, with a link to the pipeline. Tested with a real agent: a failure, a success, an approval and another branch, each channel getting what it asked for; and with a real SMTP server (Mailpit, in Docker): a stuck job and a failure, by email, once; and a digest summing up three pipelines, a slow job said once |
| Release policies | a release finds its SBOM among the artifacts of its pipeline (the first CycloneDX or SPDX JSON file), and its signature covers it. `runix server --require-sbom`: no SBOM, no publication. `--block-vulnerabilities critical` (or high, medium, low): its packages are checked against OSV when it is published, and a known vulnerability at that level stops it, named in the refusal; OSV out of reach, nothing is published. `runix release verify` shows the SBOM it was signed with. Tested with a real agent and a stand-in for OSV: no SBOM, a critical flaw and OSV down are refused, a clean SBOM is published and signed |
| Documentation | [`docs/`](docs/README.md): a quick start on one computer, the workflow format, every command of `runix`, every route of the API, and running a server (database, files, agents, cluster, observability, limits and audit, RUNIX LAB). Checked by the tests: every workflow of its examples is read by the workflow parser, every `runix` command line by the command line parser, every command of `runix` is documented, and the API table names every route of the code, no more, each one asked of a real server. In English |
| [`crates/runix-cache`](crates/runix-cache) | the cache that explains itself: a job with `cache: true` (or `cache: { inputs: ['src/**', Cargo.lock] }`) reuses its earlier result when its steps and its input files are unchanged on the same system and architecture, artifacts included. Every hit and miss is written in its log, with the reason (`src/a.rs changed`, `its steps changed since run #12`) and the time saved; entries expire after 30 days, at most 1000 are kept |
| [`crates/runix-db`](crates/runix-db) | the database of the server: PostgreSQL 18 through SQLx, its schema in migrations applied at connection (agents with only the SHA-256 of their secret, pipelines with their plan, jobs, log lines); tested against a real PostgreSQL in Docker |
| [`crates/runix-cli`](crates/runix-cli) | the `runix` command: `server`, `agent run --server URL`, `pipeline submit --server URL --wait` (the token in `RUNIX_TOKEN`), `agent status` (the profile of this machine, also in JSON), `pipeline inspect --here` (whether this machine can run each job, and why not), `init`, `validate`, `pipeline inspect` (the plan, also in JSON), `pipeline run` (exit code 0 passed or hybrid, 1 failed, 3 waiting for an approval), `pipeline list` (the runs, recorded in `.runix/runs/<n>/run.json`), `pipeline retry` (runs again what did not pass, with the workflow as it was, reusing the jobs that passed), `job logs` |

```sh
cargo run -p runix-cli -- init                       # .runix/pipeline.yml
cargo run -p runix-cli -- validate                   # ✓ workflow valid · 3 jobs · 3 stages · DAG acyclic
cargo run -p runix-cli -- pipeline inspect --branch dev
cargo run -p runix-cli -- pipeline run                 # logs in .runix/runs/, artifacts in .runix/artifacts/

# A server, an agent, and the pipeline of this repository sent to it
export RUNIX_TOKEN=$(openssl rand -hex 24)
cargo run -p runix-cli -- server --database postgres://… &         # http://127.0.0.1:7878, without --database: in memory
cargo run -p runix-cli -- agent run --server http://127.0.0.1:7878 &
cargo run -p runix-cli -- pipeline submit --server http://127.0.0.1:7878 --wait
```

This repository describes its own pipeline in the RUNIX format, in
[`.runix/pipeline.yml`](.runix/pipeline.yml), and the CI checks it with `runix validate`.

## The website

Written in Rust only, with [Paquets](https://github.com/maxlestage/Paquets):

| | |
|---|---|
| Server | a `paquets::App`: pages rendered on the server, with their SEO tags and a strict Content-Security-Policy |
| Browser | one WebAssembly bundle compiled from the same crate: islands (menu, live pipeline, live lab, Apple pipeline, Mac agent, workflow tabs, terminal) and the page motion |
| Styles | written in Rust too (`src/server/style.rs`), served at `/site.css` |
| Languages | English, French and Spanish: a missing translation does not compile |
| Mobile first | designed for a phone first; nothing ever scrolls sideways |
| Installable | a PWA: web app manifest per language, offline service worker, icons |
| Static export | `runix-site export dist` writes the whole site as files, for GitHub Pages |

| Path | Page |
|---|---|
| `/` | goes to `/en/`, `/fr/` or `/es/` (the language of the browser) |
| `/{lang}/` | overview: vision, live pipeline, workflows, runners, sandbox, cache, security, signature features, CLI, deployment |
| `/{lang}/platform/` | the twenty-nine modules |
| `/{lang}/lab/` | RUNIX LAB: a whole CI infrastructure on one computer, real Linux containers and simulated machines, with a live fleet to break |
| `/{lang}/apple/` | the Apple pipeline: three execution engines, what really runs on Linux, and what needs a Mac |
| `/{lang}/mac/` | the Mac Native Runner: a native agent turns your Mac into a real build machine, with its pools and its security |
| `/{lang}/architecture/` | services, stack, monorepo, principles |
| `/{lang}/roadmap/` | the twelve phases |

```text
src/
├── main.rs            the server, and `export <dir>`
├── lib.rs             what the server and the browser share
├── i18n.rs            the three languages
├── routes.rs          the URLs, behind an optional base path
├── icons.rs           inline SVG icons and the RUNIX mark
├── islands.rs         the interactive parts (rendered by the server, hydrated in the browser)
├── client/            browser only (wasm32): motion, 2D canvas, timers
└── server/            native only: pages, content, styles, PWA, static export
public/                icons, fonts, social image
tests/                 every page, every language, the static export
```

## Run it

```sh
./heroku-build.sh                  # the server and the browser bundle (pkg/)
target/release/runix-site          # http://localhost:3000 (PORT to change it)
```

Or step by step, while developing:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked     # the version of Cargo.lock
cargo build --lib --target wasm32-unknown-unknown --profile wasm-release
wasm-bindgen --target web --no-typescript --out-dir pkg \
  target/wasm32-unknown-unknown/wasm-release/runix_site.wasm
cargo run
```

Checks, the ones the CI runs:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --lib --target wasm32-unknown-unknown -- -D warnings
cargo test
```

## Everything from a phone

Three GitHub workflows do the work. Nothing needs a computer.

| Workflow | When | Does |
|---|---|---|
| [`ci.yml`](.github/workflows/ci.yml) | every push | formatting, Clippy (server and WebAssembly), tests, static export; when everything is green, **merges the branch into `master`** (except branches named `wip/...`), then starts the two deployments |
| [`pages.yml`](.github/workflows/pages.yml) | after each merge, pushes to `master`, by hand | exports the site and publishes it on GitHub Pages |
| [`heroku.yml`](.github/workflows/heroku.yml) | after each merge, pushes to `master`, by hand | deploys `master` to Heroku through the Heroku Platform API |

Two settings to make once, in the GitHub app or the mobile website:

1. **GitHub Pages**: *Settings → Pages → Build and deployment → Source* → **GitHub
   Actions**. Then *Actions → Deploy to GitHub Pages → Run workflow*.
2. **Heroku**: *Settings → Secrets and variables → Actions → New repository secret*,
   named `HEROKU_API_KEY` (Heroku → *Account settings* → *API Key* → *Reveal*). Then
   *Actions → Deploy to Heroku → Run workflow*. The app is `runix` (variable
   `HEROKU_APP_NAME` to change it).

Until they are made, both workflows say what is missing and stop, in green.

### Heroku

The app is built by the [emk/rust buildpack](https://elements.heroku.com/buildpacks/emk/heroku-buildpack-rust)
on the heroku-26 stack: [`RustConfig`](RustConfig) installs Rust,
[`heroku-build.sh`](heroku-build.sh) builds the server and the browser bundle, the
[`Procfile`](Procfile) starts it. [`app.json`](app.json) describes it for the
*Deploy to Heroku* button:
`https://heroku.com/deploy?template=https://github.com/maxlestage/RUNIX`.

By hand, on an existing app: *Settings → Buildpacks → Add buildpack* → `emk/rust`.

## Credits

Designed and developed by Maxime Nathan Lestage, in the same family of Rust projects as
[Paquets](https://github.com/maxlestage/Paquets), [Active](https://github.com/maxlestage/Active),
[Vitesse](https://github.com/maxlestage/Vitesse), [Securite](https://github.com/maxlestage/Securite),
[Memoire](https://github.com/maxlestage/Memoire) and [Nuage DB](https://github.com/maxlestage/Nuage).

The licence of RUNIX is still to be defined (open source or a hybrid model).
