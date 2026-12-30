# Workflows

A project describes its pipeline in `.runix/pipeline.yml`. `runix validate` checks it
(its format, its jobs, their dependencies, their conditions) before anything runs:
an unknown key, a dependency on a job that does not exist, a cycle or a condition that
does not parse is reported with where it is.

## Two layouts

The jobs directly under `jobs:`:

```yaml
jobs:
  lint:
    runner: linux
    steps:
      - checkout
      - run: cargo clippy -- -D warnings
  test:
    runner: linux
    depends_on: [lint]
    steps:
      - checkout
      - run: cargo test
```

Or under `pipeline:`, with a name, triggers, a concurrency limit and a priority:

```yaml
version: 1
project: app
pipeline:
  name: main
  trigger:
    push:
      branches: [main, "release/*"]
      paths: ["src/**"]
    pull_request: true
    tag: true
    manual: true
    cron: ["0 3 * * *"]
  concurrency:
    group: main
    limit: 1
  priority: high
  jobs:
    build:
      runner: linux
      steps:
        - checkout
        - run: cargo build --release
```

`version: 1` is the format of the file, and `project:` says to who reads it what it is
about: a RUNIX server names a project by its repository (`acme/api`).

Triggers: `push` (branches, tags, paths), `branch_created`, `branch_deleted`,
`pull_request` and `merge_request` (`true` or a filter on the target branch and the paths),
`tag`, `release`, `manual`, `webhook`, `cron`, `pipeline`. A push or a pull request received by the server's Git webhook (see
[operations](operations.md)) starts the pipeline when its trigger accepts it; a pull
request from a fork never gets a secret. The paths of a pull request are those it
changes since it left the branch it targets (its own commits, not those of that branch
since): the server fetches both sides, from the fork too, and compares the head with
the commit they share. When Git cannot tell (no commit shared, a repository out of
reach), every path counts.

The merge queue of GitHub merges pull requests on a branch of its own
(`gh-readonly-queue/main/pr-7-…`), and for good once the required checks of that commit
passed. The push of such a branch starts the pipelines a pull request into the same
branch does (or those whose `push:` takes that branch), whatever the paths it changes and
its message say: the queue waits for their checks. Their event is `merge_group` (`if:
event != "merge_group"` for a job that has nothing to do there).

`manual: true` lets somebody start it at a branch or a tag (`runix pipeline start`, the
page "Start a pipeline", or `POST /api/v1/pipelines/start`), `webhook: true` another system, with the secret of the
webhooks (see [operations](operations.md)): both with the values of its
[parameters](#parameters), and the events `manual` and `webhook`. A workflow without
`trigger:` is started by hand too, not by another system.

`branch_created:` (`true`, or `{ branches: ["feature/*"] }`) starts the pipeline for the push
that makes a branch, whatever its paths, with the event `branch_created`; without it, that
push is one as any other. `branch_deleted:`, written the same, starts it when a branch is
deleted, to clean what it had: the branch is no more, so the workflow and the commit are
those of the default branch, `branch` is the default one, and `RUNIX_DELETED_BRANCH` names
the one deleted. A branch deleted while the server was stopped starts it when the server
is back, as the [pushes it missed](operations.md) do.

`release: true` starts the pipeline when a release is published at the forge (GitHub,
Gitea, Forgejo, GitLab), at the commit of its tag, with the event `release` and that tag
(`if: event == "release"`); a draft, or a release changed or removed, starts nothing. The
push of the tag is another event, that `tag:` takes.

`languages: [rust, node]` keeps the pipeline for the projects written in one of them,
whatever the event; another answers why it starts nothing, and somebody still starts it by
hand. What a project is written in comes from the files at its root, as for `runix init`:
`rust`, `node`, `go`, `python`, `java`, `dotnet`, `deno`, `ruby`, `php`, `swift`, `xcode` (a
`.xcodeproj` or a `.xcworkspace`), `dart`, `elixir`, `cmake`, `rythme`, `docker` (a
`Dockerfile`). It is for a workflow that many repositories share, with a job for each
language (see [`if`](#jobs)):

```yaml
pipeline:
  trigger: { push: true, pull_request: true, languages: [rust, swift] }
  jobs:
    rust:
      runner: linux
      if: language == "rust"
      steps: [checkout, { run: cargo test }]
    swift:
      runner: linux
      if: language == "swift"
      toolchains: { swift: 6 }
      steps: [checkout, { run: swift test }]
```

A push whose last commit says so in its message starts no pipeline, as in Travis CI:
`[skip ci]`, `[ci skip]`, `[no ci]`, `[skip runix]` or `[runix skip]` anywhere in it
(in any case), or a line `skip-checks: true`. The webhook of GitHub, Gitea, GitLab or
Bitbucket is answered `200` with why (`{"skipped": "[skip ci] in the commit message",
...}`), and the server's log says it.
GitHub Actions and GitLab CI read the same words: in a repository that they build
too, such a commit is skipped by them as well.

`cron` schedules pipelines, as the cron builds of Travis CI: each entry is a cron
expression of five fields in UTC (minute, hour, day of the month, month, day of the
week; `*`, values, ranges `1-5`, steps `*/15`, lists `1,15`, the names `jan`–`dec` and
`sun`–`sat`, and `@hourly`, `@daily`, `@weekly`, `@monthly`, `@yearly`), checked by
`runix validate`. A push to a branch received by the webhook tells the server the
schedules of the workflow it brings (a push whose workflow has none forgets them); when
one comes due, the server starts a pipeline at the commit the branch is at then (asked
of the repository), with the event `cron` (`if: event == "cron"`), every job running.
What came due while the server was stopped is started when it is back, if it is within a
day: once, however many times it came due. A server killed as it starts one does not lose
it, nor start it twice.
`runix schedules` (or `GET /api/v1/schedules`) lists them with their next minute and
what the last one started; the audit trail says each one (actor `cron`).

`pipeline` starts one when a pipeline of another repository ends, as an application is
built again when its library is:

```yaml
pipeline:
  trigger:
    push: true
    pipeline:
      - repository: https://git.example.org/acme/lib.git
        name: main
        branches: [main]
        when: passed
  jobs:
    build:
      runner: linux
      steps:
        - checkout
        - run: ./build.sh --with-lib "$RUNIX_UPSTREAM_COMMIT"
```

`name` is that of the pipeline (any, when it is not said), `branches` those it ran for
(patterns; any branch or tag otherwise), `when` how it ended: `passed` (when it is not
written), `failed`, or `ended` for both and for one that was cancelled. The server learns
what a branch waits for as it learns its schedules, from the workflow a push brings, and
starts a pipeline at the commit the branch is at then, with the event `pipeline`, every
job running. Its steps have `RUNIX_UPSTREAM_PIPELINE` (its number),
`RUNIX_UPSTREAM_REPOSITORY` (`acme/lib`), `RUNIX_UPSTREAM_BRANCH`, `RUNIX_UPSTREAM_COMMIT`
and `RUNIX_UPSTREAM_RESULT` (`passed`, `failed`, `cancelled`).

- Only between repositories of the same owner on the same host: nobody learns, nor is
  started by, what the pipelines of others do. The pipelines of pull requests, and replays,
  start none.
- One that ended while the server was stopped starts them when it is back, within a day,
  and none twice; run again and passed after it failed, it starts those that wait for that.
- Repositories that start each other go round once: a branch does not start again from
  what it started. The log of the server names the circle.

`priority` is `high`, `normal` (when it is not written) or `low`. When the machines
are scarce, the server hands out the jobs of `high` pipelines first and those of `low`
ones last; between pipelines of the same priority, the oldest first. The page of the
pipeline and `GET /api/v1/pipelines/{pipeline}` show it.

`concurrency: { group: main, limit: 1 }`: on a server, at most that many pipelines of
the group run at a time, those of the same repository (a fork has its own groups). The
others wait, and say why (`the concurrency group main: 1 pipeline at once, #41 before
it`); when a place is free, the highest priority goes first, then the oldest. A pipeline
keeps its place from its first job to its last, and gives it back while it only waits for
someone (paused, or a manual job to approve): resumed or approved, it goes before those
that have not begun. Cancelled, it keeps it until its agents have stopped its jobs: two
deployments never cross. A job run to be debugged, or built again alone, is outside of its
group. `runix pipeline run`, on one machine, runs one pipeline and does not look at it.
The name may hold `${{ branch }}` (the branch, or the tag) and the
[parameters](#parameters): `group: "deploy ${{ parameters.target }}"` deploys to staging
while production is deployed, and `group: "${{ branch }}"` runs one pipeline for each
branch at a time.

`fast_finish: true` (under `pipeline:`, or at the top of the file with `jobs:`): the
pipeline ends as soon as every job that must pass is done; its jobs allowed to fail
(`allow_failure`, `allow_failures` of a matrix) that still run are stopped, those not
started yet are not started, and both are shown as cancelled by `fast_finish`, which
does not change the outcome. On a server, the agent that runs one stops it.

## Templates

What several jobs share is written once, under `templates:` at the top of the file, in
either layout. A template is written as a job, whole or not, and does not run; a job takes
it with `extends:`, by its name, or several (`extends: [rust, slow]`).

```yaml
templates:
  base:
    runner: linux
    timeout: 20m
    env: { CI: "true" }
  rust:
    extends: base
    toolchains: { rust: stable }
    cache: cargo

jobs:
  lint:
    extends: rust
    steps: [checkout, { run: cargo clippy }]
  test:
    extends: rust
    timeout: 40m
    env: { RUST_LOG: debug }
    steps: [checkout, { run: cargo test }]
```

What a job says takes the place of what its template says: its `steps`, whole, its
`timeout`, its `resources`. Only `env`, `toolchains` and `services` are put together, name
by name, the job's first. Of several templates, the last named wins over the ones before;
a template may extend others. A job that says `machine` does not take the `runner` of its
template, nor the other way round; a list left empty counts as not said. `runix pipeline
inspect` shows the jobs as they will run; a name that is no template, or templates that
extend each other in a circle, or more than 50 of them one from the next, are refused by
`runix validate`.

### Defaults

`defaults:`, at the top of the file, is what every job has unless it, or a template it
extends, says otherwise.

```yaml
defaults:
  runner: linux
  timeout: 20m
  retry: { max: 2 }
  env: { CI: "true" }

jobs:
  test:
    steps: [checkout, { run: cargo test }]
  package:
    runner: macos
    timeout: 1h
    steps: [checkout, { run: ./package.sh }]
  publish:
    defaults: false
    runner: linux
    steps: [{ run: ./publish.sh }]
```

It is written as a template is, and put together the same way: `env`, `toolchains` and
`services` name by name, the job's first, then those of its templates; the `env:` of the
workflow goes before that of its defaults. It may extend templates itself. A job that says
`defaults: false` takes nothing of it, nor does one whose template says so. `steps` and
`depends_on` are those of a job: `defaults:` does not take them.

### Several files

`include:`, at the top of the file, takes the templates and the jobs of others: files of
the repository, by their path from its root, or of another repository, at a branch, a tag
or a commit (`ref`; its default branch without it).

```yaml
include:
  - ci/lint.yml
  - repository: https://git.example.org/acme/ci.git
    ref: v2
    file: rust.yml

jobs:
  test:
    extends: rust
    steps: [checkout, { run: cargo test }]
```

`ci/lint.yml` holds jobs, `rust.yml` the template `rust`:

```yaml
templates:
  rust:
    runner: linux
    toolchains: { rust: stable }
    cache: cargo
```

A file included holds `templates:`, `jobs:`, [`defaults:`](#defaults) and other `include:`
(a path without a repository is then of its own), nothing else: the name, the triggers and the variables are
those of the workflow. A job or a template declared twice is refused, and says where; a
file included twice, or that includes itself, is read once. At most 50 files and 4 MB, all
together.

They are read when the pipeline starts, the ones of the repository at its commit, and kept
with it: a replay has the same. What its commit was built with is then the whole: the
SHA-256 of the workflow in the [provenance](provenance.md) is that of its text followed by
theirs, each under a line `# --- runix include: NAME`, as this prints it:

```sh
runix validate --whole
```

`runix pipeline run`, `validate` and `submit` read the files of the folder as they are, and
those of others with the Git of the user. The server reads those of others with its
`--git-credentials` when they are of the same host and the same owner; without any
otherwise, and then over HTTPS or SSH only. For a pull request from a fork, no credential,
and the host of its repository only. `packages:` of a monorepo looks at what changed in the
repository: a change of a shared file in another one starts nothing.

The `defaults:` of several files are put together, the last named over those before, and
those of the workflow over them all: a file of defaults in one repository is what every
project that includes it starts from, and each says what is its own.

## Jobs

| Key | What it does |
|---|---|
| `extends` | The [template](#templates) it takes what it does not say from, or a list of them |
| `defaults: false` | It takes nothing of the [defaults](#defaults) of the workflow |
| `runner` | Where it runs: an operating system (`linux`, `macos`, `windows`), a tag its machine must have (`gpu`: any other word, so that a mistyped one waits and says so, and never runs elsewhere), or `{ os, arch, labels }`: `labels` are tags its machine must have, all of them (`labels: [gpu, eu-west]`, `${{ matrix.NAME }}` filled in), those its owner gave it with `runix agent run --tags`; a machine without them is never given the job, and says why (`gpu-less: no tag gpu (it has none)`). `arch` is `x86_64` (or `amd64`, `x64`) or `arm64` (or `aarch64`), and `linux-arm64`, `linux-amd64`, `macos-arm64`, `macos-x86_64` name both at once; without it, either (see [Architectures and pools](#architectures-and-pools)) |
| `machine` | `{ os, execution, pool, architecture }`: `execution: simulated` for a machine that is not there (a Mac in RUNIX LAB); a simulated result is never presented as a real one; `pool` and `architecture`: see [Architectures and pools](#architectures-and-pools) |
| `container` | An image (`rust:1`, or `{ image: rust:1 }`): the steps run in a new Linux container, destroyed afterwards; of the architecture the job names, if it names one; with `volumes`, those it shares with its [services](#services) |
| `shell` | The shell its steps run in: `sh` (by default), `bash`, `pwsh`, `powershell` or `cmd` (below) |
| `depends_on` (or `needs`) | The jobs that must pass first: a list, or the name of one; the jobs form a DAG, run in stages |
| `if` | A condition on `branch`, `tag`, `event`, `language` (what the project is written in, from the files at its root: `language == "rust"`, true of each of them when it has several; a job runs when nobody could look), the [parameters](#parameters) (`parameters.NAME`) and what the jobs before it gave ([`outputs.NAME`](#from-one-job-to-another)), with `==`, `!=`, `&&`, `\|\|`, `!` and parentheses |
| `when` | `success` (when it is not said): once every job it depends on let it through; `failure`: once one before it failed; `always`: once they ended, however they did ([below](#after-the-others-however-they-ended)) |
| `manual` | Waits for an approval: given in advance (`--approve NAME` or `--approve all`), or, on a server, once it waits (`runix job approve PIPELINE JOB`, the button of its page in the web interface, or the API), with the `approve` permission; it then runs, and so do the jobs left out because it waited. Run again after it failed or was cancelled, it waits for an approval again, unless who asks may give it |
| `matrix` | One job per combination of the values of its axes; `${{ matrix.NAME }}` in the steps; `exclude`, `include` and `allow_failures`: the combinations removed, added and allowed to fail (below) |
| `parallel` | Its parts, from 2 to 64, that run side by side, each on a machine: `parallel: 4` ([below](#parts-that-share-the-tests-out)) |
| `allow_failure` | `true`: its failure does not fail the pipeline, nor stop the jobs that depend on it; it is shown as allowed to fail |
| `steps` | What it does, in order (below) |
| `resources` | `cpu`, `gpu` (GPUs: the NVIDIA ones its agent finds with `nvidia-smi`, on a Mac those with Metal; a container is given them with `docker run --gpus`), `memory`, `disk`, `timeout`, `network` (`none`, `restricted`, `full`), and with `restricted` its `hosts` (`allow`, `deny`: see below); the job is only given to a machine with at least as many CPUs and GPUs, as much memory and as much disk free (as its agent last measured it), the others saying why (`linux-01: 4 CPUs, the job asks for 8`, `no GPU, the job asks for 1`, `8 GB of memory, the job asks for 16 GB`, `20 GB of disk free, the job asks for 100 GB`), and only while its running jobs leave that much free (`linux-01: 2 of 8 CPUs free, the job asks for 4`): what a job asks for is held until it ends (see [operations](operations.md#agents)); in a container, Docker enforces CPUs, memory without extra swap, processes and the network, and `disk` is what the container writes (its writable layer, and the volumes its image declares where the agent can read them, the log saying when it cannot; measured every second; not what its services write), beyond which the running step is stopped, and the container killed when the step cannot be stopped otherwise; on the machine itself (Linux), the sandbox does: a cgroup of its own (v1 or v2) for memory without swap, CPUs and 1024 processes at most, a network namespace with only a loopback for `none`, and what the job leaves running is stopped; on a Mac, a Seatbelt profile (`sandbox-exec`) leaves `none` only the loopback, a watcher of the process groups of the job (every 100 ms) stops them beyond their memory or 1024 processes, and pauses them (`SIGSTOP`, then `SIGCONT`) when they use more time of CPU than their CPUs allow, and what the job leaves running is stopped by process group (as on Linux where no cgroup can be made); on Windows, a Job Object of its own: memory beyond its limit is refused (all its processes together), a process beyond 1024 is not created, its CPUs are a hard cap, what it leaves running is stopped (even if the agent dies), and for `none` an AppContainer of its own without any capability: no network, not even the loopback of the machine, and of the files only those Windows gives every application (the system, the programs) and those of the job (its workspace, the temporary folder of its AppContainer in `TEMP` and `TMP`, the scripts of its steps), each step started in it by the program of the agent run again, at the root of a drive letter of its own that names its workspace for the time of the step (`RUNIX_WORKSPACE` gives it: PowerShell reads back the folders above where it starts, which it may not list); on all of them, `disk` is the size of the workspace of the job, measured every second, beyond which what it runs is stopped; the log says what holds, what does not, and a command killed for lack of memory or disk |
| `retry` | `{ max, on: [runner_lost, timeout, failure] }`: runs a failed job again, for those reasons only |
| `timeout` | A duration: `90s`, `30m`, `2h`, `1d` (6 hours on an agent when it says none, no limit in `runix pipeline run`), counted from the start of its services and of its container, their images pulled included; the clone of its source, with the artifacts and the shared cache it receives, may take as long again, and no longer. A step ends with its command: a program it leaves running (`npm start &`) goes on for the next steps, and what it writes is shown for 5 s more (with `resources` or `--isolate`, it is stopped with the step or the job) |
| `cache` | `true`, or `{ inputs: [...] }`: its earlier result is reused when its steps and inputs are unchanged; on a server, the job goes first to the agent that holds its cache, and its result is shared with the other agents of the same system and architecture. `cargo`, or `[cargo, npm]`: what these tools download, and build, is kept from one run to the next. `{ tools: [...], directories: [...], key: [...], inputs: [...] }`: the same tools, other folders of its workspace, and the files their key is made of (below) |
| `secrets` | The secrets it is given as environment variables, by name; their values are masked in its log |
| `signing` | On a Mac: the secrets it signs with, a certificate and its provisioning profiles, put in a keychain of its own; see [signing for Apple](#signing-for-apple) |
| `env` | Variables given to its steps, over those of the workflow (see [Variables](#variables)) |
| `outputs` | The variables it gives to the jobs that depend on it, out of those its steps write in `$RUNIX_ENV` (see [From one job to another](#from-one-job-to-another)) |
| `packages` | The packages of the monorepo it builds or tests: it runs only when a change touches one of them, or what they depend on |
| `services` | Containers started before its steps and removed after them (a database, a queue, a search engine, any OCI image), by name: `image`, `env`, `ports`, `ready` (a command run in it until it succeeds), `timeout` (`60s` by default), `volumes` (shared with the job, or among them; see [below](#services)); the machine needs Docker |

```yaml
pipeline:
  jobs:
    test:
      runner: linux
      matrix:
        toolchain: [stable, beta]
      container: rust:1
      resources:
        cpu: 4
        memory: 8GB
        network: restricted
        hosts:
          allow: [static.rust-lang.org, "*.crates.io"]
      timeout: 30m
      retry:
        max: 2
        on: [runner_lost, timeout]
      cache:
        inputs: ["src/**", Cargo.lock]
      steps:
        - checkout
        - run: rustup default ${{ matrix.toolchain }} && cargo test
    publish:
      runner: linux
      depends_on: [test]
      if: branch == "main" && event == "push"
      manual: true
      secrets: [REGISTRY_TOKEN]
      steps:
        - checkout
        - run: ./publish.sh
```

A condition (`if:`) compares `branch`, `tag` and `event` with a text (`==`, `!=`), and
joins comparisons with `&&`, `||`, `!` and parentheses: 1,000 words and operators at most,
and 50 `!` and parentheses one in another.

### Architectures and pools

```yaml
jobs:
  build:
    runner: { os: linux, arch: "${{ matrix.arch }}" }
    matrix:
      arch: [x86_64, arm64]
    container: rust:1
    steps:
      - checkout
      - run: cargo build --release
      - artifact: { upload: target/release/app, name: "app-${{ matrix.arch }}" }
```

A job that names an architecture runs on a machine of that one, and nowhere else; the
others say why (`linux-01: needs arm64, this machine is x86_64`). `runner: linux-arm64` is
`{ os: linux, arch: arm64 }`; what follows the system may be something else (`macos-15`,
`ubuntu-24.04`), which names no architecture.

A job that names none may go to a machine of either, whichever is free: the day an ARM64
machine joins servers that were all x86_64, `runner: linux` builds on it too, and what it
makes is for ARM64. Name the `arch` of what is built.

A container has the architecture of its machine. When the job names one, its image is
pulled and run for that one (`docker pull --platform=linux/arm64`), even where the same tag
is already there for another; an image that does not exist for it cannot be pulled, and the
job fails saying so. A tag that moved in its registry is that of the new image for the next
job of every agent (`its tag moved` in the log); a registry that does not have the image,
or does not answer, leaves the job the one its machine has, and the log says so. `runix
pipeline run` uses the image that is there, as `docker run` does.
A registry that fails for a moment is asked again, for some forty
seconds, less when it does not answer at all, and within the `timeout` of the job. When
the job names no architecture, Docker decides: an image that is there keeps its own, run by
emulation if Docker has it. The images of its `services` are always left to Docker.

`machine: { os, pool, architecture }` asks for a pool. A machine joins them by itself, from
what its agent finds on it: `linux-general` (every Linux), `linux-heavy` (with Docker),
`mac-native` (Xcode), `mac-ios`, `mac-tvos`, `mac-watchos`, `mac-visionos` (Xcode and the
simulators of that system). They are the same for both architectures: `architecture` tells
an Intel Mac of `mac-native` from one with an Apple chip. `mac-release` is every Mac with
Xcode, for the jobs that [sign what they release](#signing-for-apple).

Any other name is that of a runner group, the machines put together on the server
(`runix agent set mac-mini --group macs`): `pool: macs` asks for one of them, and the job
waits, saying so, when no machine is in it. See [machines set from the
server](operations.md#machines-set-from-the-server).

### Matrix

Every combination of the values of the axes is a job, named after its values
(`test (linux, stable)`). Three words of a matrix are not axes:

- `exclude`: the combinations that have all these values are removed;
- `include`: combinations added after them, unless they are there already; they may
  give values of their own (`msrv: true`), that only their job has, in its name and in
  `${{ matrix.NAME }}`; a matrix of `include` alone is a list of jobs;
- `allow_failures`: the combinations that have all these values may fail, as a job with
  `allow_failure: true`: the pipeline passes when only they failed, and the jobs that
  depend on them still run.

A value of these lists that names no axis, or matches no combination, is refused by
`runix validate`; so is a matrix of more than 256 jobs, of more than 64 names, or whose
`include`, `exclude` or `allow_failures` has more than 1,024 lines.

A workflow makes 20,000 jobs at most, every combination of its matrices counted (those
they exclude too), with 1,000,000 dependencies at most between them: a matrix of 256 jobs
that needs another of 256 makes 65,536, and a job of its own between the two, 512. With
what they take from the templates, the variables of the workflow and their matrices, its
jobs hold 64 MB at most.

```yaml
jobs:
  test:
    runner: "${{ matrix.os }}"
    matrix:
      os: [linux, macos]
      rust: [stable, beta, nightly]
      exclude:
        - { os: macos, rust: beta }
      include:
        - { os: linux, rust: "1.85", msrv: true }
      allow_failures:
        - { rust: nightly }
    steps:
      - run: rustup default ${{ matrix.rust }} && cargo test
```

Six jobs: `test (linux, stable)`, `test (linux, beta)`, `test (linux, nightly)`,
`test (macos, stable)`, `test (macos, nightly)` and `test (linux, 1.85, true)`; the two
`nightly` ones may fail.

### Parts that share the tests out

`parallel: 4` runs a job in four parts, side by side on the machines there are: `test (1/4)`
to `test (4/4)`. Each does the same steps; what it is to do is what its `split:` step gives
it.

```yaml
jobs:
  web:
    runner: linux
    parallel: 4
    steps:
      - checkout
      - split: { files: "tests/**/*.spec.ts", to: mine.txt }
      - run: npx vitest run --reporter=junit --outputFile=junit.xml $(cat mine.txt)
      - tests: junit.xml
  server:
    runner: linux
    parallel: 3
    steps:
      - checkout
      - run: go list ./... > packages.txt
      - split: { names: packages.txt, to: mine.txt }
      - run: go test -json -coverprofile=cover.out $(cat mine.txt) > tests.json
      - tests: tests.json
      - coverage: cover.out
```

- `files` is a pattern of files of the project, or a list of them: those its `checkout`
  brought, never what a step made or installed (`node_modules`). `names` is a file of the
  workspace that lists what to share out, one by line. `to` is given the share, one by
  line: those that failed in the last runs and the new ones first, the most likely to fail
  before the others, then the rest in the order of the list. A tool that runs them in the
  order it is given then fails sooner. Without `parallel`, the job has them all, in that
  order.
- The shares take as long as each other, by how long the tests took in the last runs of the
  job (its [`tests:`](#steps)): the longest first, each to the part that has the least to do.
  A file is known by what the report says of its tests: their `file`, or their suite when it
  is a path, the end of one, or a module (`tests.test_cart`, `com.acme.CartTest`), as
  pytest, vitest, Playwright, RSpec and Maven write them; a package of Go, by its name. Jest
  says it once asked to:
  `JEST_JUNIT_ADD_FILE_ATTRIBUTE=true npx jest $(cat mine.txt) --reporters=jest-junit`. What
  was never seen counts as long as the median; when nothing was, each part has as many. The
  log says how long the share takes.
- No test is lost, nor run twice: all the parts of a job share out by what was known when
  the pipeline started, also one that is run again later. They must have the same list: one
  that changes from a machine to the other is not one to share out.
- The job fails when there is less to share out than parts: a tool given an empty list often
  runs everything.
- Each part has `RUNIX_SHARD` (from 1) and `RUNIX_SHARDS`, for the tools that share out by
  themselves: `cargo nextest run --partition count:$RUNIX_SHARD/$RUNIX_SHARDS`,
  `npx playwright test --shard=$RUNIX_SHARD/$RUNIX_SHARDS`. `${{ matrix.shard }}` is `1/4`.
- With a `matrix:`, each of its combinations has its parts (its `include` is then refused).
- The result of a part is not reused in place of a run (`cache: true`, `inputs`): folders
  and tools are kept as ever.

`runix tests`, and the page of the tests, say how many parts would be worth it. An agent of
an earlier version does not know `split:`.

### Folders kept from one run to the next

`cache: { directories: [...] }` keeps folders of the workspace of a job (dependencies,
build output) on its machine, as Travis CI's `cache: directories:`: restored before its
steps, kept once it passed (not when it failed). Its key is made of the job, the system
and architecture of the machine, the folders, and the content of the files under `key:`
(a lockfile): when no archive has that key, the newest one of the job is restored, and
its log says which key file changed since; the new key is kept once the job passed. With
`key:`, an archive is kept once for each key: name the files that say all there is in the
folders. Without it, the folders are kept again after each run that changed them (build
output). The three newest archives of a job stay. A path is relative to the workspace,
without `..`. Its steps still run: with `directories` or `tools` alone, its result is not
reused (add `inputs` for that).

Only what changed is kept: an archive is cut in pieces by its content, around 1 MB each,
and a piece is kept once on a machine for all the jobs and branches of a repository,
compressed unless that gains nothing. A change makes the pieces around it new, and no
other, even when all that follows moves. A piece damaged on the disk is told before
anything is restored, and fetched again from the server. One the server lost, or holds
damaged with no sound copy in its bucket, makes it forget the archive: the job does its
work without it, and sends what it kept again.

What Cargo, Make or Gradle built is not built again for having moved, nor for a new
checkout:

- a job that keeps folders always works in the same place, on every machine whose
  temporary folder is the same (`/tmp/runix-386fb286-build-1`; the next number when
  another of its runs is there at the same time);
- after `checkout`, the files of the project whose content is the one the folders were
  made from get their date of then; those that changed are new. The log says how many
  (`212 of 214 files of the project as when they were kept: their dates too`).

On a server, the folders are shared between its machines of the same system and
architecture: once the job passed, an agent sends the pieces the server has not of the
archive it kept; before the steps, an agent fetches the pieces it has not of the
server's (of that key, or else its newest). The server keeps the three newest of each job
and branch, by repository, in its store (`folders.json` in its data folder says which).
A job that waits for others (`depends_on`) has its folders brought beforehand: while the
last ones it needs run, the server foresees which machine will be given it, as it would
place it then, and that machine fetches the folders of the server meanwhile, so that the
job starts with them (`shared cache: 41.2 MB of the folders of this job were fetched while
it waited for those before it`). Once the job is there, it fetches what is still missing,
as the others do. It is only a guess: the job goes to the first machine that can run it,
and what was fetched for nothing serves the next job of the repository. A machine fetches
nothing beforehand when all its places are taken, or when it would take more than a
quarter of its free disk.
On the server the pieces are encrypted: the agent encrypts them before it sends them,
with AES-256-GCM, under a key of the repository that the server derives from its secrets
key and gives only with the jobs of that repository; it opens what it fetches with the
same key, and checks that it is the piece it asked for. The same piece of a repository is
encrypted the same, for the server to hold it once: whoever reads the store sees that two
archives share pieces and how large they are, nothing of what they hold. The server
refuses a piece that is not encrypted, so the store and the bucket never hold one in
clear. The jobs of a pull request from a fork read the folders of their repository and
never write them, on their machine or on the server.

Each branch keeps its own folders, as in Travis CI: a job restores those of the branch
of its pipeline, and when that branch has none of its key, those of its fallback branch
— the branch a pull request targets, or the default branch of the repository for a push
(as the webhook of GitHub, Gitea, Forgejo or GitLab says it). What it keeps goes to its
own branch, so a branch never changes the folders of another, and the three newest stay
for each branch. A pipeline submitted through the API, without a webhook, has no
fallback: a new branch starts empty. The log says where an archive came from: `restored
(key 3f2a… of branch main)`, `kept by build-1 for branch main`. The server forgets an
archive no job used for 30 days, and keeps a repository under its cache quota, the
archive unused the longest going first (see [operations](operations.md)). `runix cache
list` shows what the server holds, and `runix cache delete --repository URL [--branch B]`
forgets it, as `travis cache --delete`.

```yaml
jobs:
  build:
    runner: linux
    env:
      CARGO_HOME: .cargo
    cache:
      directories: [.cargo/registry, target]
    steps:
      - checkout
      - run: cargo build --locked
```

Each job of a matrix has folders, a key and `inputs` of its own when their paths name one
of its values:

```yaml
jobs:
  test:
    runner: linux
    matrix:
      package: [api, web]
    cache:
      directories: ["packages/${{ matrix.package }}/node_modules"]
      key: ["packages/${{ matrix.package }}/package-lock.json"]
    steps:
      - checkout
      - run: cd packages/${{ matrix.package }} && npm ci && npm test
```

The log of each run says what happened: `none kept yet for this job`, `restored (key
3f2a…)`, `no archive of key 9c01…; restored from the newest, of key 3f2a… (changed since:
Cargo.lock)`, `kept (key 9c01…, 41.2 MB, 1.3 MB of it new)`; and on a server `fetched and
decrypted, 1.3 MB of it: the rest was here`.

A job in a `container:` keeps its folders too. Its workspace is in the container, not on
the machine: the folders are put in it before the first step and read from it after the
last one, once what the steps left running is stopped, and nothing of them is written
elsewhere on the machine than in the archives. They belong to the user of the image, with
their dates, their rights and their links. The image is part of the key, and an archive
is only given to a job in the same image: what was built in one may not run in another.
With `resources: { disk: ... }`, the folders put back count, as they are written in the
container.

### Ready-made caches

`cache: cargo` keeps what Cargo downloads and builds, with nothing else to write; a list
names several tools. A tool that is not known is refused when the workflow is read, with
the list of those that are.

```yaml
jobs:
  api:
    runner: linux
    cache: cargo
    steps:
      - checkout
      - run: cargo test --locked
  site:
    runner: linux
    container: node:22
    cache:
      tools: [pnpm]
      directories: [.next/cache]
    steps:
      - checkout
      - run: corepack enable && pnpm install --frozen-lockfile && pnpm build
  script:
    runner: linux
    toolchains: { rythme: latest }
    cache: rythme
    steps:
      - checkout
      - run: rythme install
      - run: rythme test --format json > tests.json
      - run: rythme verify --format json > promises.json
      - tests: tests.json
      - tests: promises.json
```

| Tool | What is kept | Its key | Variables |
|------|--------------|---------|-----------|
| `cargo` | the registry and the Git dependencies, and `target` next to each `Cargo.lock` (or next to a `Cargo.toml` that is under none) | `Cargo.lock` | `CARGO_HOME`, `CARGO_INSTALL_ROOT` |
| `npm` | its cache | `package-lock.json`, `npm-shrinkwrap.json` | `npm_config_cache` |
| `pnpm` | its store and its cache; the pnpm that Corepack downloads | `pnpm-lock.yaml` | `npm_config_store_dir`, `npm_config_cache_dir`, the same two as `pnpm_config_…` (pnpm 11 and later), `COREPACK_HOME` |
| `yarn` | its cache (for Yarn 2 and 3, `.yarn/cache` next to each `yarn.lock`, unless the repository holds it); the Yarn that Corepack downloads | `yarn.lock` | `YARN_CACHE_FOLDER` (Yarn 1) or `YARN_GLOBAL_FOLDER` (later ones), `COREPACK_HOME` |
| `python` | the caches of pip, uv (and of the Pythons it downloads), Poetry, pdm and Pipenv | `requirements*.txt`, `requirements/*.txt`, `uv.lock`, `poetry.lock`, `pdm.lock`, `Pipfile.lock`, `pylock.toml`, `pylock.*.toml` | `PIP_CACHE_DIR`, `UV_CACHE_DIR`, `UV_PYTHON_CACHE_DIR`, `POETRY_CACHE_DIR`, `PDM_CACHE_DIR`, `PIPENV_CACHE_DIR` |
| `maven` | the local repository, and the Maven that `mvnw` downloads | `pom.xml`, `.mvn/extensions.xml`, `maven-wrapper.properties` | `MAVEN_OPTS` (`-Dmaven.repo.local=…`), `MAVEN_USER_HOME` |
| `gradle` | its caches, the Gradle that `gradlew` downloads, and the JDKs it downloads for a toolchain | `*.gradle`, `*.gradle.kts`, `gradle.lockfile`, `gradle/*.versions.toml`, `gradle-wrapper.properties` | `GRADLE_USER_HOME`, `GRADLE_OPTS` (`-Dorg.gradle.daemon=false`) |
| `swift` | the `.build` of SwiftPM next to each `Package.resolved` of a package, or `Package.swift` that is under none (not what Xcode keeps for a project of its own): the dependencies it cloned, and what it built | `Package.resolved` | none |
| `rythme` | the packages `rythme install` downloads (from the registry or from Git) | `rythme.lock` | `RYTHME_HOME` |
| `go` | the modules it downloads (and the Go of a `toolchain` line), and what it built | `go.sum`, `go.work.sum`, `go.mod` | `GOMODCACHE`, `GOCACHE` |
| `bundler` | the gems it installed, with what they compiled | `Gemfile.lock`, `gems.locked` | `BUNDLE_PATH` |
| `composer` | the packages it downloads | `composer.lock` | `COMPOSER_CACHE_DIR` |
| `nuget` | the packages `dotnet restore` downloads | `packages.lock.json`, `packages.*.lock.json`, `*.csproj`, `*.fsproj`, `*.vbproj`, `Directory.Packages.props`, `global.json` | `NUGET_PACKAGES` |
| `bun` | its cache | `bun.lock`, `bun.lockb` | `BUN_INSTALL_CACHE_DIR` |
| `deno` | the packages (npm, JSR) and the modules it downloads | `deno.lock` | `DENO_DIR` |
| `dart` | the packages Dart and Flutter download | `pubspec.lock`, `pubspec.yaml` | `PUB_CACHE` |
| `mix` | the packages of Hex, with the Hex and the Rebar that `mix local.hex --if-missing` and `mix local.rebar --if-missing` install | `mix.lock` | `HEX_HOME`, `MIX_HOME` |

- **Key.** It is made of all these files in the project, those of its sub-folders too (a
  monorepo), but not those under `vendor` or `node_modules`; the files under `key:` are
  added to them. They are read, as those of `key:`, in the commit the job runs for,
  before its first step: a lockfile that a step writes does not count. The lockfiles of
  npm, pnpm, Yarn, Bun, Deno, Bundler, Composer and Rythme say all there is in what is kept: it is kept once for each
  key, and again only when a job downloaded more files than were put back. What the other tools
  keep changes without them (`target`, a plugin of Maven) and is kept again after each
  run that changed it, only the pieces that changed being added.
- **Where.** The downloads are in `.runix-cache`, at the root of the workspace, which
  neither `git status` nor `cargo package` sees. The variables hold absolute paths, given
  when the job starts: a step may change folder. A step that needs an empty folder (`git
  clone … .`) finds this one: use `checkout`, or clone in a sub-folder. An artifact of the
  whole workspace (`upload: .`) leaves it out.
- **Variables of the workflow.** One that the workflow sets in `env:` is not changed: the
  folder it names is kept instead when it is in the workspace, and the log says so when it
  is not (``CARGO_HOME is `/root/.cargo`, not a folder of the workspace: not kept``).
  `MAVEN_OPTS` is kept, and `-Dmaven.repo.local` added to it unless it has one.
  `CARGO_TARGET_DIR` and `SWIFTPM_BUILD_DIR` say where the build output is.
- **Settings.** The files of the project (`.cargo/config.toml`, `.npmrc`, `.mvn`,
  `pip.conf`…) are read as ever; when one of them names a folder too, the tool decides
  between it and the variable. The settings of the user of the machine that the variables
  would hide (`config.toml` and `credentials.toml` of Cargo, `gradle.properties` and the
  init scripts of Gradle, `credentials.toml` of Rythme, `hex.config` of Hex) are linked where the tool now looks for them, except for a job
  kept apart (`runix agent run --isolate`); they are never kept. `cargo install` still
  installs where it did.
- **Build output.** `target` and `.build` are looked for where the tool puts them unless
  told otherwise. A project that builds elsewhere by its own files (`target-dir` in
  `.cargo/config.toml`) has nothing there: the log ends with `not there: target`, and the
  folder is kept once `CARGO_TARGET_DIR` or `directories` names it.
- **Maven.** What `mvn install` puts in the local repository is not kept, nor what else
  was there of the same artifacts, and the log names it: a module installed by another
  commit would be used in place of the one of this commit, and hide that it no longer
  builds. A job for one module alone builds those it needs too, as on a new machine
  (`mvn -pl app -am compile`).
- **Swift.** SwiftPM refuses what it built in another place. When the workspace is not
  where the folders were kept (another machine with another temporary folder), its
  dependencies alone are put back, and the project is built again, without a download.
- **Gradle.** It is asked to leave no daemon running once its command ends: one would go
  on writing in the workspace as it is read, then removed. A job with many Gradle commands
  gets it back with `GRADLE_OPTS: -Dorg.gradle.daemon=true`, and its last step ends it
  with `gradle --stop`.
- **pnpm.** npm 11 and later warn that they do not know the variables of pnpm; they still
  run.
- `target` holds what each version of the dependencies made, and grows with them: Cargo
  removes nothing there. `runix cache delete` forgets what a server holds of it.

The log names what is kept and its key: `cache cargo: CARGO_HOME in .runix-cache/cargo,
target; key: Cargo.lock`. `runix pipeline inspect` prints the same line before anything
runs.

### Variables

`env:` gives variables to the steps: at the top of the file (or under `pipeline:`) for
every job, and in a job for its own, over those of the workflow. A value may use
`${{ matrix.NAME }}`; it is given as written, never run through a shell.

```yaml
env:
  RUST_LOG: info
  CARGO_TERM_COLOR: always
jobs:
  test:
    runner: linux
    matrix:
      region: [eu, us]
    env:
      RUST_LOG: debug
      REGION: ${{ matrix.region }}
    steps:
      - run: cargo test
```

A name is made of letters, digits and `_`, and does not start with a digit. RUNIX
refuses, when it reads the workflow, a name starting with `RUNIX` (those it gives, below), `PATH` (its `toolchains:` come
first in it), and a name that is also one of the job's `secrets`. The variables reach
its steps on the machine and in its container; a change of one of them is a change of
the job, whose cached result is then not reused. The page of the job on a server lists
them, with the names of its secrets (never their values).

Those RUNIX gives to every step:

| Variable | What it is |
| --- | --- |
| `CI` | `true`, unless the workflow says otherwise: tools then ask nothing, watch nothing and leave the lockfile as it is |
| `RUNIX` | `true` |
| `RUNIX_PIPELINE`, `RUNIX_RUN` | the name of the pipeline, and its number |
| `RUNIX_JOB`, `RUNIX_MATRIX_*` | the job, and the values of its matrix |
| `RUNIX_WORKSPACE` | the folder it works in |
| `RUNIX_ENV` | the file where a step gives [variables to the next ones](#from-one-step-to-the-next) |
| `RUNIX_ARTIFACTS` | the file where a step names [the files it wants kept](#artifacts-a-script-keeps) |
| `RUNIX_COMMIT` | the commit it runs at; on your own machine, the one checked out, with what is not committed yet beside it |
| `RUNIX_BRANCH`, `RUNIX_TAG` | the branch, or the tag, it runs for: not set when there is none (a tag has no branch) |
| `RUNIX_EVENT` | what started it, as an `if:` sees it: `push`, `pull_request`, `tag`, `cron`… |
| `RUNIX_PROJECT` | on a server, its repository, as `acme/app` |
| `RUNIX_PULL_REQUEST`, `RUNIX_TARGET_BRANCH` | on a server, for a pull (or merge) request: its number, and the branch it would merge into (`RUNIX_BRANCH` is the one it comes from) |
| `RUNIX_DELETED_BRANCH` | for the event `branch_deleted`, the branch that is no more |
| `RUNIX_PARAMETER_*` | the [parameters](#parameters) |
| `RUNIX_UPSTREAM_*` | the pipeline whose end started this one |
| `RUNIX_SHARD`, `RUNIX_SHARDS` | for a job that is [`parallel`](#parts-that-share-the-tests-out), which part it is, from 1, and of how many |
| `RUNIX_BEFORE_STATUS` | for a job that says [`when`](#after-the-others-however-they-ended), how those before it ended |
| `RUNIX_JOB_STATUS` | for its last steps, how the job ended |

Only `${{ matrix.NAME }}` and `${{ parameters.NAME }}` are filled in: any other `${{ … }}`,
as `${{ github.sha }}` or `${{ secrets.TOKEN }}` of GitHub Actions, is refused when the
workflow is read, with the variable to use instead. So is any of them in the values of a
matrix and in the paths of `volumes:`, and a parameter in `cache:`. A command that writes one for another
tool has it between single quotes, or in a here-document whose word is quoted
(`<<'EOF'`): it is left as it is.

Who opens a pull request chooses the name of its branch: quote it (`"$RUNIX_BRANCH"`), as
any variable. A replay has those of the pipeline it replays. A change of the commit, the
branch, the tag or the event is not a change of the job for its cache: one whose
result depends on them should not have `cache:`.

### From one step to the next

Each step is a process of its own: what it `export`s ends with it. What the steps after it
need, it writes in the file `$RUNIX_ENV`, `NAME=VALUE` a line:

```yaml
jobs:
  build:
    runner: linux
    steps:
      - checkout
      - run: |
          echo "VERSION=$(git describe --tags)" >> "$RUNIX_ENV"
          echo "PATH=$PWD/tools/bin:$PATH" >> "$RUNIX_ENV"
      - run: echo "building $VERSION" && make
```

A value is taken as it is, up to the end of its line, quotes included. One of several
lines goes between `NAME<<WORD` and a line that holds `WORD` alone. In PowerShell it is
`"VERSION=1.2" >> $env:RUNIX_ENV`, in `cmd` `>>"%RUNIX_ENV%" echo VERSION=1.2`.

The steps after it (`run:` and `plugin:`) have them, instead of those of the workflow of
the same name, those that run after a failure too; the log says their names, never their
values. The file is read, then removed, when each step ends. A line that is no variable
fails the step, as do a name starting with `RUNIX`, one of the job's `secrets`, and more
than 64 KB at once. A value made from a secret is not hidden in the log as the secret is.
The other jobs have none of them, but those the job names in its
[`outputs:`](#from-one-job-to-another).

### From one job to another

A job gives variables to those that depend on it, directly or through another, on any
machine: its steps write them in `$RUNIX_ENV`, and its `outputs:` names them:

```yaml
jobs:
  version:
    runner: linux
    outputs: [VERSION]
    steps:
      - checkout
      - run: echo "VERSION=$(git describe --tags --always)" >> "$RUNIX_ENV"
  build:
    runner: linux
    depends_on: version
    steps:
      - checkout
      - run: make VERSION="$VERSION"
  publish:
    runner: linux
    depends_on: build
    steps:
      - run: echo "published $VERSION"      # given by version, through build
```

They are there instead of the variables of the workflow of the same name, and the log says
which job each comes from. The page of a job shows what it was given and what it gives: never
put there what nobody should read. A job that passes without one of its `outputs` fails, and
so does a step that writes one of the secrets of its job in one of them. Two jobs cannot give
the same name to a third; the jobs of a matrix name each its own
(`outputs: ["DIGEST_${{ matrix.arch }}"]`). A job allowed to fail gives, when it does, what it
wrote until then. They hold 64 KB in all for a job, and are a part of what the cache of the
jobs after it compares; a result reused gives them again, and a job replayed or debugged alone
has those of its pipeline. An agent of an earlier version gives none: its job fails, and says
so.

What a job gives may decide whether another runs, once the first ended:

```yaml
jobs:
  look:
    runner: linux
    outputs: [DOCS]
    steps:
      - checkout
      - run: echo "DOCS=$(test -d docs && echo yes || echo no)" >> "$RUNIX_ENV"
  site:
    runner: linux
    depends_on: look
    if: branch == "main" && outputs.DOCS == "yes"
    steps:
      - checkout
      - run: make site
```

`outputs.DOCS` alone holds when it was given, neither empty nor `false`. A job left out so
is skipped, with those that depend on it, and does not fail the pipeline.

Each job starts from nothing, on any machine: the files one makes and another needs are
an artifact. What is tested, then deployed, is the very file that was built:

```yaml
jobs:
  build:
    runner: linux
    steps:
      - checkout
      - run: cargo build --release
      - artifact: { upload: target/release/app, name: app }
  test:
    runner: linux
    depends_on: [build]
    steps:
      - artifact: { download: app }           # app/app
      - run: app/app --version
  deploy:
    runner: linux
    depends_on: [test]
    manual: true
    steps:
      - artifact: { download: app, to: bin }  # bin/app
      - run: ./deploy.sh bin/app
```

The artifact is that of a job this one depends on, directly or through another; the
workflow is refused when there is none, with the job to add to `depends_on`. The jobs of a
matrix each keep their own under a name of theirs (`name: "app-${{ matrix.os }}"`,
`download: "app-${{ matrix.os }}"`), or `from: "build (alpine)"` says which one. The reports
of a `tests:` step kept with `artifact: NAME` are downloaded the same way.

The files are where they were in the artifact, programs still run, and those already in the
folder stay, but the ones of the same name. Each is checked against the SHA-256 it had when
it was kept: the step fails if it changed, as it does if the job kept nothing (it failed and
is `allow_failure`). On a server, the agent asks for them before the steps of the job and is
given nothing else; with `require_signed_artifacts`, only an artifact whose signature holds.

An artifact does not expire while a job of a running pipeline is still to download it. One
that waits for an approval finds it as long as its `expire_in`, or the retention of the
server, lets it. A `cache:` compares the files downloaded as it does the inputs of the job; a
job run again alone (`runix pipeline replay 12 --job test`), or opened in a shell, works on those of its first
pipeline. A job that downloads what a [simulated job](#machines-that-are-not-there) would have
made is simulated too.

### After the others, however they ended

A job that failed stops those that depend on it. `when:` says otherwise, with the words of
the [steps](#after-a-failure): what must be taken down, or told, whatever became of the
rest.

```yaml
jobs:
  up:
    runner: linux
    outputs: [PLACE]
    steps:
      - checkout
      - run: echo "PLACE=$(./environment.sh up)" >> "$RUNIX_ENV"
  test:
    runner: linux
    depends_on: up
    steps:
      - checkout
      - run: make test-against "$PLACE"
  explain:
    runner: linux
    depends_on: test
    when: failure
    steps:
      - checkout
      - run: ./environment.sh logs "$PLACE"
  down:
    runner: linux
    depends_on: [test, explain]
    when: always
    steps:
      - checkout
      - run: ./environment.sh down "$PLACE"
      - run: echo "the jobs before ended with $RUNIX_BEFORE_STATUS"
```

- `failure`: once a job before it, near or far, failed, ran out of time or found no
  machine; not when only jobs allowed to fail did. Otherwise it is skipped, and says so.
- `always`: also when those before it were skipped or cancelled. Both wait until every job
  before them, near or far, ended, and an approval one of them waits for.
- Their steps are given `RUNIX_BEFORE_STATUS`: `success`, or `failure` where `when:
  failure` would run.
- The pipeline still fails for the job that failed; it ends once they ended.
- A job that is run again takes them with it: they run again, or are skipped, once it
  ended. While one of them runs, it is refused.
- A pipeline that is cancelled runs nothing more, not even them.

### Parameters

`parameters:`, at the top of the file (or under `pipeline:`), declares what whoever starts
the pipeline may give it:

```yaml
parameters:
  target:
    description: Where it goes
    options: [staging, production]
    default: staging
  dry_run: true
  version: { description: The version to publish }

pipeline:
  trigger: { manual: true, webhook: true }
  jobs:
    publish:
      runner: linux
      if: parameters.target == "production" && !parameters.dry_run
      env: { REGISTRY: "https://${{ parameters.target }}.example.org" }
      steps:
        - checkout
        - run: ./publish.sh "$RUNIX_PARAMETER_VERSION"
```

A parameter is its default alone (`dry_run: true`), or `type` (`text`, `number`,
`boolean`; that of its default otherwise), `default`, `options` (the only values it may
have) and `description`. One without a default has to be given: it is refused, when the
workflow is read, in one that something starts with nobody to give it (`push`,
`pull_request`, `tag`, `release`, `cron`); those take the defaults of the others.

- **In a step**, its variable: `RUNIX_PARAMETER_VERSION` for `version`.
- **In an `if:`**, `parameters.target`, compared as `branch` is; alone, it holds when it is
  neither empty nor `false`.
- **In the group of `concurrency:`**, `${{ parameters.target }}`: one deployment at a time
  for each place it goes to.
- **In what a job declares**, `${{ parameters.target }}`, where `${{ matrix.NAME }}` may
  be: its runner, its image, its variables, its artifacts. Never in a command, whose shell
  would read what somebody gave as a part of it: `runix validate` refuses it, and names the
  variable.

```sh
runix pipeline run --parameter version=1.2.0 --parameter dry_run=false
runix pipeline start --repository https://git.example.org/acme/app.git --ref main --parameter version=1.2.0 --server http://127.0.0.1:7878 --wait
```

`runix pipeline start` runs the workflow the repository has at a branch or a tag (its
default branch otherwise), on a server; "Start a pipeline", in its web interface, does the
same with a field for each parameter (a list when its values are known) and says there what
is wrong with one. `runix pipeline submit` and `simulate` take
`--parameter` too. A value has at most 4096 bytes, and no line break. A retry and a replay
have the same values. They are not secrets: the page of the pipeline shows them, and the
[provenance](provenance.md) of what it built holds them; a secret goes in `secrets:`.

### Toolchains

`toolchains:` names the version of each language its steps use, as Travis CI's
`node_js:`, `go:`, `rust:`, `python:` or `jdk:` do: `node` (Node.js), `go`, `rust`,
`python` (CPython), `java`, `rythme`, `dotnet` (the SDK of .NET), `bun`, `deno`, `dart`, `flutter` and `swift`. Before its first step, the machine that runs the
job resolves each version from the official index of the language, downloads it for its
system and processor (Linux, macOS or Windows, x86-64 or ARM64), and checks its SHA-256
(its SHA-512, for .NET) against the one its source publishes, or its signature for Swift: a mismatch fails the job and installs nothing. A site that
fails is asked again for some forty seconds before the job fails, and an archive it cuts
in its middle, or stops sending, goes on from there, as long as more of it comes each
time. A job cancelled or out of time meanwhile stops there. When a version that matches is on the machine, the job uses it without waiting.

| Language | Versions | From |
|---|---|---|
| `node` | `22` (the latest 22.x), `lts`, `latest`, `22.12.0` | nodejs.org |
| `go` | `"1.23"` (the latest 1.23.x), `latest`, `1.23.4` | go.dev |
| `rust` | `stable`, `beta`, `nightly`, `"1.84"` (the latest 1.84.x), `1.84.1` | static.rust-lang.org: its installer, run into the cache (`rustc`, `cargo`, the standard library) |
| `python` | `"3.13"` (the latest 3.13.x), `latest`, `3.13.1` | python-build-standalone (the builds `uv` uses; python.org has none for Linux) |
| `java` | `21` (the latest Java 21), `lts`, `latest` | Eclipse Temurin (api.adoptium.net); `JAVA_HOME` is set for the steps |
| `dotnet` | `10` or `"10.0"` (the latest SDK of .NET 10), `lts`, `latest`, `10.0.405` | Microsoft (builds.dotnet.microsoft.com); `DOTNET_ROOT` is set for the steps |
| `bun` | `1` (the latest 1.x), `"1.5"`, `latest`, `1.5.0` | its releases (github.com/oven-sh/bun), the list of its versions from the npm registry; `bunx` too |
| `deno` | `2` (the latest 2.x), `"2.9"`, `lts`, `latest`, `2.9.10` | dl.deno.land; a version whose SHA-256 is not published there (2.0, and 1.x) is not installed |
| `dart` | `3` (the latest 3.x), `"3.14"`, `stable`, `latest`, `3.14.5` | the archive of dart.dev (storage.googleapis.com/dart-archive), its stable releases |
| `flutter` | `3` (the latest 3.x), `"3.50"`, `stable`, `latest`, `3.50.4` | the archive of flutter.dev (storage.googleapis.com/flutter_infra_release), its stable releases, with their own `dart`; for Linux and Windows on x86-64 and for macOS: there is none for the others. It needs `git`, and some 4 GB on the machine |
| `swift` | `6` (the latest 6.x), `"6.4"`, `latest`, `6.4.4`; 5.9 and later | swift.org, for Linux: the archive built for Red Hat 9, that runs on every Linux with a glibc of 2.34 or later (Debian 12, Ubuntu 22.04…), or, where `libxml2` is the newer one (`libxml2.so.16`, as on Ubuntu 26.04), that built for Ubuntu 26.04, which 6.4 and later have. It publishes no SHA-256 but a signature, checked with the keys of its releases, which RUNIX carries; to lock it, `runix lock` reads its archives once, 1 GB each (two for each processor). Some 4 GB on the machine. On a Mac, Swift is that of its Xcode, without `toolchains:` |
| `rythme` | `"5.2"` (the latest 5.2.x), `latest`, `5.2.0` (see below) | the site of its releases (`pub-557c67d3ac8344c8a14acaf22f106562.r2.dev`) |

A toolchain brings its language, not what the language expects of the system. On a machine
that has little (a slim image), these are to be installed, or the job run in a
`container:`: on Linux, `libatomic1` for Node.js, `libicu…` for .NET, a C compiler
(`build-essential`, `gcc`) for Rust, which links with it, and for what npm, pip or Go build
in C; for Swift, that compiler with its C++ library (`build-essential`, `gcc-c++`) and
`libxml2` (`libxml2-16` on Ubuntu 26.04), `libncurses6`, `libsqlite3-0` and `libcurl4`; on a Mac, the command line tools of Xcode; on Windows, the build tools of Visual
Studio for Rust. A job that fails for want of one of them says which one, and its package.

The versions of Rythme are those its site lists in `versions.txt`, when it does, and its
`latest` does not say which one it is:

- `latest` is kept under the version its program says once its SHA-256 is checked, and
  only when the folder of that version (`releases/v5.2.0`) does not publish another
  program. It is downloaded again only when it changed. When it changes while it is
  downloaded, it is read again, whole;
- `5` or `"5.2"` is the newest one of the list that matches, or `latest` when the list
  does not name it yet. Without a list, it is
  `latest` when it matches, else the newest one kept on the machine that does, which the
  log says; else the job fails and says to name a whole version. Name one (`5.2.0`) for
  the same version on every machine;
- a version that is not published fails the job, and says so.

The downloads honour `SSL_CERT_FILE`, as curl does: behind a proxy that inspects TLS,
the agent trusts the authorities of that bundle. The programs of the steps have their own
ways (`NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`…, that a job kept apart gets from its
agent too); Java only knows the authorities it comes with, until the job says otherwise:
`env: { JAVA_TOOL_OPTIONS: -Djavax.net.ssl.trustStore=/etc/ssl/certs/java/cacerts }` (those
of a Debian or Ubuntu with its `ca-certificates-java`). A toolchain is kept in the cache of the machine
(`~/.cache/runix/toolchains`, or `RUNIX_TOOLCHAINS` for the agent; in its working folder
when its user has no home that can be written to, as in a container run under any number): the jobs that
follow, of any pipeline, find it there, and a whole version found there needs no
network (a partial one without network: the newest one kept that matches). Its `bin`
goes first in the `PATH` of the steps; the log says what was installed or found. When it
installs one, a machine removes those no job has used for 90 days
(`RUNIX_TOOLCHAINS_UNUSED`: another duration, `30d`, or `never`), never one a job is using;
`runix toolchains` shows what it keeps, with the size of each and its last use, and
`runix toolchains prune --unused 30d` removes some at once (as the user of the agent). The
server keeps the version each job got (`toolchains` in the view of its jobs), and a
replay of the pipeline asks for that very one (see `runix pipeline replay`).

What a job installs in its Node.js or its Python (`npm install -g`, `pip install`,
`corepack enable`) is for that job: the next one finds them as they were installed (`put
back as installed: what a job before had changed in it is undone (…)`), so that it never
passes thanks to another. A machine that runs several jobs at a time puts them back once
none is using them; jobs that run together see what each other installs there, unless the
agent keeps them apart (`--isolate`): each then changes its toolchains for itself alone.
To give programs to every job, install them on the machine, or in the image of the job.

```yaml
jobs:
  test:
    runner: linux
    matrix:
      node: ["20", "22", lts]
    toolchains:
      node: ${{ matrix.node }}
      go: "1.23"
    steps:
      - checkout
      - run: npm ci && npm test
      - run: go test ./...
```

On Windows:

- `python3`, `pip` and `pip3` are there under these names, as on the other systems, and
  what `pip` installs is in the `PATH` of the steps too;
- Rust is the one that links with the tools of Visual Studio (`x86_64-pc-windows-msvc`,
  `aarch64-pc-windows-msvc`): they must be on the machine (the "Desktop development with
  C++" of its Build Tools). Its installer is a script for `sh`, which a Windows has not:
  what it would copy is copied, but its documentation;
- there is no Rythme for ARM64: that of x86-64 is installed, which Windows runs there.
  Temurin has a Java for ARM64 for most versions, sometimes later than the others;
- a job without network (`network: none`) reads and runs its toolchains, and cannot
  change them.

Quote a version that ends in 0 (`"1.20"`): YAML reads 1.20 as the number 1.2. A
container brings its own tools: a job with `container:` cannot also declare toolchains.

### Lock

`node: "22"` or `container: rust:1` is not the same thing from one day to the next: an
agent asks the registry of an image, at each job, whether its tag moved.
`runix lock` writes `.runix/lock.toml`, to commit beside the workflow: for each toolchain
its exact version and the SHA-256 (for .NET, the SHA-512) of its archive on Linux, macOS and Windows, x86-64 and ARM64; for
each image of a `container:` or of a service, its digest.

```toml
version = 1

[[toolchain]]
language = "node"
wanted = "22"
version = "22.12.0"
[toolchain.sha256]
linux-x86_64 = "…"
macos-arm64 = "…"

[[image]]
name = "postgres:17"
digest = "sha256:…"
```

When this file is in the commit, each job gets what it says, on every machine: an archive
with another SHA-256 is not installed, an image is pulled by its digest even when its tag
has moved, and the log says `locked`. A toolchain or an image the workflow asks for and the
file does not hold fails the job before its first step, with the command to run. Without
the file, nothing changes: the versions are those of the day.

The file holds no address: RUNIX computes it from the version, on the official site of the
language. It is a promise about toolchains and images, not about what the steps download by
themselves (`apt-get install`, `curl`): the lockfiles of the languages are for that.

`runix lock` leaves what is locked already as it is; `runix lock --update` moves to the
versions of the day, and `runix lock --check`, in a job, fails when the file is not that of
the workflow. The cached result of a job is not reused when the toolchain or the image it
is locked to changes. An agent older than a platform the file names refuses the file, and
says which: update the agents before a lock written by a newer `runix`.

### Built twice

Does this source give this file? `reproducible: true` on a job answers it: once the job has
passed, the server queues it again, alone, at the same commit, on another agent when one can
run it, and compares the files of the two byte for byte.

```yaml
jobs:
  build:
    runner: linux
    reproducible: true
    steps:
      - checkout
      - run: gcc -g -ffile-prefix-map=$PWD=. main.c -o app
      - artifact: { upload: app, name: app }
```

RUNIX removes the differences it would cause itself. Both builds start from nothing (the
`cache:` of the job is ignored), with `SOURCE_DATE_EPOCH` and `RUNIX_COMMIT_DATE` at the date
of the commit, `TZ=UTC`, `LC_ALL=C`, umask 022, and the files of the checkout dated as the
commit with the modes Git knows. A variable of the workflow keeps its value.

The rest is up to the tools of the project, and RUNIX changes none of their options. When the
files differ, the page of the second build and `runix pipeline replay` say where, and why when
the files show it, with the usual cure:

- they name the folder they were built in, which changes with the temporary folder of the
  agent (never in a container, where it is `/workspace`): `--remap-path-prefix` for Rust,
  `-trimpath` for Go, `-ffile-prefix-map` for C and C++;
- they say when they were built: take `$SOURCE_DATE_EPOCH`;
- an archive keeps the dates or the order of its files: `tar --sort=name
  --mtime=@$SOURCE_DATE_EPOCH --owner=0 --group=0 --numeric-owner`, `gzip -n`.

A file that is a program in one and not in the other differs too.

What to know:

- The pipeline does not wait for the second build, which goes after the other jobs (priority
  `low`) and within the quota. With one agent only, it runs there, and that is said.
- One build asks for one other, no more: not a replay, a debug run, nor the pipeline of a
  fork. No release is made from it.
- It doubles the work of the job and gives up its cache: keep it for the job that makes what
  is released. A step that publishes would publish twice.
- `runix validate` refuses it on a job with `secrets:`, `manual:` or a `federate` step.
- An agent of an earlier version does not know this key, and the verdict is then `not
  comparable`, never `identical`. An earlier `runix` refuses the workflow.
- Both builds are told by one server, on machines of one owner: they show that the source
  gives these files, not that two parties who do not know each other agree.

Every job of an agent also has `RUNIX_COMMIT`, the commit it runs at (see
[Variables](#variables)).

### Shell

The steps of a job run in `sh`, unless it names its shell with `shell:`. On Windows,
a job that names none runs them in PowerShell, as GitHub Actions does: PowerShell 7
(`pwsh`) when the machine has it, else Windows PowerShell, which every Windows has (with
its own modules, whichever PowerShell started the agent).

| Shell | How a step runs |
|---|---|
| `sh` | `sh -e -c`: the step stops at the first command that fails, with its exit code |
| `bash` | `bash -e -o pipefail -c`: the same, and a command that fails in the middle of a pipe (`npm test \| tee log.txt`) fails the step too |
| `pwsh`, `powershell` | The step is written to a script that stops at its first error (`$ErrorActionPreference = 'Stop'`) and ends with the exit code of the last program it ran |
| `cmd` | The step is written to a batch file (`.cmd`), run with `cmd /D /E:ON /V:OFF`; it fails with the exit code of its last command |

```yaml
jobs:
  windows:
    runner: windows
    steps:
      - checkout
      - run: |
          $version = (Get-Content VERSION)
          cargo build --release
  installer:
    runner: windows
    shell: cmd
    steps:
      - run: build.cmd
```

Tests that fail in the middle of a step are thus never hidden by a command that passes
after them. A command that may fail says so: `grep -q TODO src || true`,
`if ! diff a b; then …`; `set +e` leaves the step go on. In `sh` a pipe is judged by its
last command: name `shell: bash` to judge the others. **PowerShell and `cmd` do not stop at
a program that fails** (PowerShell stops at its own errors only): give it a step of its
own, or follow it with `if ($LASTEXITCODE) { exit $LASTEXITCODE }` in PowerShell,
`|| exit /b 1` in `cmd`.

`cmd` and `powershell` are shells of Windows: a job of another system cannot name
them. A container runs `sh` or `bash`.

### Stopped

Out of time or cancelled, all that a step started (its process group, all that runs in its
container) is asked to end, by `SIGTERM`, and has 10 seconds for it: Terraform stops what it
does and gives back the lock of its state, a test removes what it made (`trap 'rm -rf data'
EXIT` in `bash`). What still runs then is killed, and the log says so. On Windows a step is
stopped at once, with every process it started (its whole tree).

Ctrl-C in `runix pipeline run` does the same of all its jobs, removes their containers and
ends with the exit code 130; a second one does not wait for them.

### Network

`network: none` cuts the network of a job but its loopback (on a Linux machine, each step
has its own: a server is started by the step that uses it). `network: restricted` cuts
it the same way, and gives the job a way out to the hosts its `hosts` allow, and to no
other:

```yaml
jobs:
  fetch:
    runner: linux
    resources:
      network: restricted
      hosts:
        allow: [github.com, "*.crates.io:443", 10.0.0.7]
        deny: [gist.github.com]
    steps:
      - run: cargo fetch
```

An entry is a host, an address, or `*.` and a domain for the hosts under it
(`*.crates.io` names `static.crates.io`, not `crates.io`). With a port, it names that one
only: `github.com:443`, `[2001:db8::7]:5432`; without, every port. A host in `deny` is
refused even when `allow` names it (with a port, at that one only). Without `allow`, `restricted` is no network at all.

A job with `network: none` or `restricted` cannot have [`services`](#services): they are
reached through a network, and its own is cut. Such a workflow is refused when it is
checked (`runix validate`, a run, a submission). A job on a Mac itself (`runner: macos`,
no `container`) may: it keeps the loopback of its machine, where they are published.

The way out is a proxy of the job, that listens on its loopback, given to its steps in
`HTTPS_PROXY`, `HTTP_PROXY` and `ALL_PROXY` (and in lowercase), with `NO_PROXY` for the
loopback. It takes HTTPS and any tunnel (`CONNECT host:port`), and plain HTTP. It
resolves the names itself: the job has no DNS, and a host it may not reach is not even
resolved. Nor does it reach the inside, whatever `allow` says: an address of a private
network, of the loopback of the agent, link-local (the metadata of a cloud,
`169.254.169.254`), shared, multicast or reserved is refused, even when an allowed name
resolves to it, unless the agent lets its jobs reach that network
(`RUNIX_INTERNAL_NETWORKS` in its environment: `10.1.2.0/24, 10.0.0.7`; see
[operations](operations.md#agents)). It connects to the very addresses it checked: a
name that resolves elsewhere a moment later does not get round it. Through the agent's
own proxy, which resolves the names again, a name that resolves here only inside is
refused, and one that does not resolve here is left to that proxy. A host refused answers `403`, and the log of the job says it once
(`sandbox: network: example.com refused (not in its allow-list)`,
`sandbox: network: github.com:22 refused (its allow-list names other ports of it)`,
`sandbox: network: 169.254.169.254 refused (an address inside, 169.254.169.254)`). A program that does
not use the proxy reaches nothing. When the agent itself goes through a proxy
(`HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY` in its environment), what the job may reach goes
through it too.

- In a container, the network is cut by Docker (`--network none`), and the agent opens
  the proxy in the network of the container: it must run as root on the machine of
  Docker. Otherwise the log says so, and the job has no network.
- On a Linux machine, the agent makes one network namespace for the whole job, its
  loopback up, where the proxy listens and each step goes (a server a step starts on
  the loopback is there for the next one). The agent must run as root; otherwise the
  log says so, and each step has no network.
- On a Mac, the steps run under the Seatbelt profile of `none`, which leaves them the
  loopback, where the proxy listens. As with `none`, Seatbelt counts the addresses of
  the machine itself as its loopback: a server of the Mac stays reachable without the
  proxy; the other machines do not.
- On Windows, the job is in an AppContainer of its own as for `none`, where the agent
  opens the port of the proxy before its first step: what runs in it reaches that port,
  and no other of the machine. The `curl.exe` of Windows checks whether a certificate was
  revoked without going through a proxy: give it `--ssl-revoke-best-effort`.
  Windows Server 2025 closes `NUL` to every AppContainer (Windows 11 25H2 does not), and
  most tools open it: git, cargo and npm fail there with `Access is denied`. An agent that
  is an administrator opens it to them, for the whole machine and until it restarts; its
  service is not one: run `runix agent status` as an administrator each time the machine
  starts (a scheduled task does it), which opens it too.

### What a container may do

A job in a `container:`, and each service of a job, is held by Docker whatever its
daemon gives by default:

- its root keeps only what installing and serving something need (`CHOWN`,
  `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `KILL`, `NET_BIND_SERVICE`, `SETFCAP`, `SETGID`,
  `SETPCAP`, `SETUID`, `SYS_CHROOT`): no raw packets, no devices; and nothing in it
  gains a privilege (`no-new-privileges`: `sudo` does nothing);
- it starts 1024 processes at most, a service 4096;
- two jobs never reach each other: the containers of jobs are on a network, `runix-jobs`
  (made by the first job that needs it, and left there), where each reaches the outside
  and none another; the services of a job are on a network of its own. A job on the
  machine itself, and the machine, do reach them. Where Docker cannot make that
  network, the log says so. These networks take the largest packet (MTU) and the IPv6 of
  the default network of Docker (`bridge`), as its daemon is set. One that is there is
  kept as it was made: after a change of the daemon (or for its IPv6, when an earlier
  RUNIX made it), remove it once with `docker network rm runix-jobs`, no job running;
- what it writes to the output of its first process is not kept: only the output of its
  steps is its log.

Its steps run as the user of its image. When that is not root, the workspace is given to
that user, with each `checkout` (by the `chown` of the image; the log says when it
cannot).

A container still shares the kernel of the machine, unless its agent was given
[another runtime](operations.md#a-kernel-of-their-own-for-its-containers), and what the machine listens on for
its own network is within its reach unless its `network` is `none` or `restricted`.

### Services

The services of a job start, on a network of their own, before its first step, and its
steps start once each one is ready: its `ready` command succeeds in it or, without one,
something listens on all its `ports` (not on its loopback only: a database that is being made
does). One that listens before it can answer needs a `ready`. A service that stops or is not ready in time
fails the job before its steps, with the last lines it wrote. Whatever the steps do, the
services and their network are removed afterwards. Their disk is not limited: the `disk`
of the job counts what the job writes, not what they do. A job whose `network` is `none`
or `restricted` cannot have any (but on a Mac itself); one that a policy of its server
cuts from the network fails before its steps in a container, and on the machine runs
without reaching them: its log says so.

The steps reach each one through `RUNIX_SERVICE_{NAME}_HOST`,
`RUNIX_SERVICE_{NAME}_PORT` (its first port) and `RUNIX_SERVICE_{NAME}_PORT_{PORT}`: on
the machine, a port published on `127.0.0.1`; in a container (`container:`), the job
joins their network and reaches them by name, on their own ports. The values of `env`
go to Docker through its environment, never on its command line, and are not written
in the log.

```yaml
pipeline:
  jobs:
    integration:
      runner: linux
      container: postgres:18-alpine
      services:
        db:
          image: postgres:18-alpine
          env: { POSTGRES_PASSWORD: test, POSTGRES_DB: shop }
          ports: [5432]
          ready: pg_isready -U postgres -d shop -h 127.0.0.1
        cache:
          image: redis:8-alpine
          ports: [6379]
          ready: redis-cli ping
          timeout: 2m
      steps:
        - checkout
        - run: PGPASSWORD=test psql -h "$RUNIX_SERVICE_DB_HOST" -p "$RUNIX_SERVICE_DB_PORT" -U postgres -d shop -f schema.sql
        - run: ./integration-tests.sh
```

A container of the job and its services may share volumes, by their name; each says where
the volume is in it, and may take it `read_only`:

```yaml
jobs:
  pages:
    runner: linux
    container:
      image: node:24
      volumes: { site: /srv/site }
    services:
      web:
        image: nginx:1
        ports: [80]
        volumes: { site: { path: /usr/share/nginx/html, read_only: true } }
    steps:
      - checkout
      - run: npm ci && npm run build -- --out /srv/site
      - run: curl --fail "http://$RUNIX_SERVICE_WEB_HOST:$RUNIX_SERVICE_WEB_PORT/"
```

A volume is made for the job, holds at first what the image that takes it first has there
(those of the services, in their order, then that of the job), and is removed with the job:
what is to be kept from one run to the next goes in its [cache](#ready-made-caches). It is never a
folder of the machine: a workflow cannot name one. What is written in a volume the job
itself has counts in its `disk`.

### Signing for Apple

```yaml
jobs:
  release:
    machine: { os: macos, pool: mac-release }
    signing:
      certificate: APPLE_CERTIFICATE
      password: APPLE_CERTIFICATE_PASSWORD
      profiles: [APPLE_PROFILE]
    steps:
      - checkout
      - run: xcodebuild archive -scheme App -archivePath build/App.xcarchive CODE_SIGN_STYLE=Manual CODE_SIGN_IDENTITY="$RUNIX_SIGNING_IDENTITY"
```

`signing:` names secrets, that RUNIX reads and the steps do not get: `certificate`, a
certificate with its private key, exported from Keychain Access (`.p12`), in Base64;
`password`, that of this file; `profiles`, provisioning profiles, in Base64 too. A secret
says [which jobs, branches and environments it serves](cli.md#secrets): the
certificate reaches those alone, never a fork.

```sh
base64 -i certificate.p12 | runix secret set APPLE_CERTIFICATE --server https://ci.example.org --repository https://example.org/app.git --job release --branch main
```

On the Mac, before the first step, the agent makes a keychain for this job, with a password
nobody reads, puts the certificate in it, puts it before the others in the list `codesign`
and `xcodebuild` search, and the profiles where Xcode looks for them. The steps are told
`RUNIX_SIGNING_IDENTITY` (the fingerprint of the certificate, for `codesign --sign` and
`CODE_SIGN_IDENTITY`) and `RUNIX_SIGNING_KEYCHAIN`. The log names the certificate, and what
macOS reproaches it (expired, not trusted). The key signs and is not given back: no step can
export it. When the job ends, whatever its end, the keychain
and the profiles go (a profile, once no other job of this Mac uses it); those of an agent that was killed go with the next job that signs. The
keychains of the user are not opened, nor changed; an agent that runs with `--isolate`
([a Mac](operations.md#on-a-mac)) keeps its jobs from reading them too. While the job runs, another job of the
same user on the same Mac could sign with it: a Mac that releases runs those jobs alone
(`--capacity 1`, `--projects acme/app`).

A `.p12` written by OpenSSL 3 needs its option `-legacy`: macOS does not read the other
format. To notarize, a job asks for the key of App Store Connect in its `secrets`, writes it
in a file and runs `xcrun notarytool submit --wait`.

### What a job consumes

The machine that runs a job measures what its steps consume: the
CPU time of each step (user and system, with the processes it waited for) added up, the
most memory one of its processes held at once (its peak resident set; on Windows, the
memory it was given), and what its workspace holds once its steps ended. `runix pipeline run` prints it after each job
(`CPU 0.46s · peak memory 105.8 MB · workspace 2.9 MB`), the report of the run
(`run.json`) keeps it, and on a server the page of the job shows it (with the CPUs it
kept busy on average), as `GET /api/v1/pipelines/{pipeline}` does, kept in PostgreSQL.
For a job in a `container:`, it is what the kernel says of the container: the CPU time of
all that ran in it, and the most memory it held as a whole, the files it read or wrote that
stay in memory included, which it gives back when it needs room. It is not measured when its
image has no `cat`, nor when its runtime has a kernel of its own that does not say it
(gVisor).

What it received from the network and sent is measured where its steps have a network of
their own: a container (its exchanges with its `services` included), and a job of
`network: restricted`, by the proxy that is its only way out (`network 48.2 MB in, 310.4 KB
out`). A job on the network of its machine is not measured: the machine does not say what
is whose. What RUNIX itself transfers (the sources, the artifacts, the images) is not
counted.

## Steps

| Step | What it does |
|---|---|
| `checkout` | The built-in action: the source of the pipeline, at its commit, with its [submodules and its files of Git LFS](operations.md#submodules-and-git-lfs) and its [history](#the-history-of-the-project) |
| `run: COMMAND` | A shell command, with optional `with:` parameters (given as `RUNIX_WITH_*` variables) and an optional `name:` (one line, `Install the tools`), said in its log and wherever the job is told to have failed (`failed at step 2 "Install the tools"`: its page, `runix job diagnose`, the notifications, the summary on the pull request); a failure stops the job with its exit code. `when:` says after which steps it runs: `success` (while every step before it passed: by default), `failure` (only once one failed, as Travis CI's `after_failure`) or `always` (`after_script`); see below |
| `artifact: { upload: PATH, name: NAME, expire_in: 7d }` | Keeps files of the job; on a server, they are sent to it (by SHA-256, each file once) and can be downloaded until they expire: after `expire_in` (`d`, `h`, `m`, `s`), or the retention of the server. `when:` as for `run`: with `failure` or `always`, kept from a job that failed too (its diagnostics); see below |
| `artifact: { download: NAME }` | Brings into the workspace the files a job it depends on kept, in the folder `NAME`, or `to: FOLDER` (`.`: the workspace itself); `from: JOB` when several keep an artifact of this name. See [From one job to another](#from-one-job-to-another) |
| `tests: PATH` | A JUnit XML report, that of `go test -json`, of `dotnet test --logger trx`, or of `rythme test` or `rythme verify` with `--format json` (or a folder of them), read even when a step before it failed; a failed test fails the job, whatever the command that ran it said (`\|\| true`), unless its tool tried it again and it passed (gotestsum, the retry plugin of Gradle, Surefire, nextest: it is then one of the flaky ones); `allow_failure: true` on the job lets its tests fail: the tests, the failed ones with why (the first cause the report gives; a test turned off, `DISABLED_` of GoogleTest or `DISABLED` of CTest, is skipped), the slowest, the flaky ones and how each evolved over the commits (and, with `coverage:`, whether the coverage dropped since the run before, and where), which tests to run first and which may be useless, how long the tests would take on the next run, and how many shards they would split into with a real gain. With `artifact: NAME` beside it, the reports are kept too, as an artifact of that name, whether the job passes or fails |
| `coverage: PATH` | A coverage report: LCOV (cargo-llvm-cov, grcov, Istanbul/Jest, c8), Cobertura XML (coverage.py, cargo-llvm-cov, Istanbul, coverlet), Clover XML (PHPUnit, Istanbul), the XML of JaCoCo, the profile of `go test -coverprofile`, the JSON of `llvm-cov export` (what `swift test --enable-code-coverage` writes at `swift test --show-codecov-path`; its tests and `.build` are left out) or that of `xcrun xccov view --archive --json` (Xcode); read even when a step before it failed: the lines that ran, file by file. Each file is named by its path in the project, also when its report names it from a folder of sources, by its package (JaCoCo) or by its module (Go), unless two files may be it. The reports of a job, and those of the jobs of a pipeline (the parts of a `parallel:` one, unit and integration tests), are added up line by line: a line counts once, and ran when it did in one of them. The page of the job, and that of the pipeline, show the files that miss the most lines, and which lines, as `runix pipeline coverage` does. `at_least: 80` fails the job when less than 80 % of the lines of this report ran; not in a `parallel` job, whose parts are judged together by `--min-coverage` ([Releases](operations.md)) |
| `sarif: PATH` | What an analysis of the code found, in SARIF, the format most tools write (Semgrep, CodeQL, Bandit, Ruff, gosec, ESLint, Clippy through `clippy-sarif`…), read even when a step before it failed; `fail_on: high` (or `critical`, `medium`, `low`) fails the job on a finding that serious, or more (see [Analysis of the code](#analysis-of-the-code)) |
| `mutants: PATH` | What the tests let through, from the report of a tool that changes the code to try them (cargo-mutants, Stryker, PIT), read even when a step before it failed; `at_least: 80` fails the job when fewer than 80 % of the mutants are noticed (see [Mutants](#mutants)) |
| `measures: PATH` | What a benchmark or a load test measured, from the report of its tool (Criterion, `go test -bench`, hyperfine, pytest-benchmark, Google Benchmark, JMH, BenchmarkDotNet, Vitest, k6, Locust, autocannon) or from a list of your own, read even when a step before it failed, and compared with what the branch usually gives; `worse_by: 10` fails the job when a measure is worse by more than 10 % (see [Measures](#measures)) |
| `split: { files: PATTERNS, to: FILE }` | The share of this part (all of it, when the job is not `parallel`) of the files of the project that match (or `names: FILE`, of the lines of a file), by how long their tests usually take, those that failed lately first ([above](#parts-that-share-the-tests-out)) |
| `plugin: NAME` | A plugin (below), `NAME` or `NAME@1.2` for the versions it takes, with its inputs under `with:` |
| `federate: { peer: NAME }` | A pipeline run by another RUNIX, a peer (below), at the same commit: the step waits for it and passes when it passes; with `artifacts: [NAME]`, its artifacts come into the workspace |

```yaml
jobs:
  build:
    runner: macos
    steps:
      - checkout
      - run: swift build -c release
        name: build
      - run: swift test --xunit-output tests.xml
      - tests: tests.xml
      - run: cargo llvm-cov --lcov --output-path lcov.info
      - coverage: lcov.info
      - artifact:
          upload: .build/release
          name: app
          expire_in: 14d
```

In the report of `rythme verify` (Rythme 5 and later), each promise of the code
(`requires`, `ensures`, `invariant`, `where`) is a test: it passes when it is proved, or
true for every case Rythme tried; it fails when it is broken, with the call that breaks it
(`false with less(0)`). Neither proved nor tried, it is skipped, and its report says why: it
is only checked while the program runs. A division by zero or an index out of range that
Rythme finds is a failed test too. Such a step fails by itself when a promise is broken.

A pipeline that stops before the release when a credential leaked into the history, or
a dependency has a critical vulnerability:

```yaml
jobs:
  vulnerabilities:
    runner: linux
    steps:
      - checkout
      - run: runix leaks --history && runix vulns --fail-on critical
  release:
    runner: linux
    depends_on: [vulnerabilities]
    steps:
      - checkout
      - run: ./release.sh
```

An SBOM of each build, kept with it:

```yaml
jobs:
  sbom:
    runner: linux
    steps:
      - checkout
      - run: mkdir -p sbom && runix sbom --output sbom/bom.cdx.json && runix sbom --format spdx --output sbom/bom.spdx.json
      - artifact:
          upload: sbom
          name: sbom
```

### The history of the project

`git describe --tags`, `git log`, `git diff origin/main` answer in a job as in the
project: its checkout gives it every branch and every tag of the repository (on a server,
its branches are `origin/NAME`), on the machine as in a container. It is a repository of the job's own:
what the job commits, tags or removes there is in no other, and goes with it. Neither the
configuration of the project nor its hooks come with it, nor the credentials that cloned
it: a job that pushes, or fetches from a private repository, needs some of its own
([`secrets`](#variables)).

On a server the job is at the commit of its pipeline and on no branch: `$RUNIX_BRANCH` says
which one it is for. `runix pipeline run` has the history of the folder it runs in when it
is the top of a repository; in a folder further down, the job has the files alone.

An image built from the workspace (`COPY . .`) takes the history too, unless its
`.dockerignore` names `.git`.

### Analysis of the code

The code itself is analysed by the tool of your choice, in a step, and `sarif:` reads its
report.

```yaml
jobs:
  analysis:
    runner: linux
    container: semgrep/semgrep
    steps:
      - checkout
      - run: semgrep scan --config auto --sarif --sarif-output found.sarif
      - sarif: found.sarif
        fail_on: high
```

RUNIX has its own scanners for what is around the code: `runix iac` (Dockerfiles,
Kubernetes, Compose, Terraform), `runix apple` (Xcode projects, read on Linux too),
`runix scripts`, `runix leaks` (secrets) and `runix dast` (an application that runs). `--sarif FILE` gives their findings the same place, beside
those of the other tools:

```yaml
jobs:
  scan:
    runner: linux
    steps:
      - checkout
      - run: runix iac --sarif found/iac.sarif --fail-on never
      - run: runix leaks --sarif found/leaks.sarif || true
      - sarif: found/iac.sarif
        fail_on: high
      - sarif: found/leaks.sarif
        fail_on: low
```

A finding is as serious as its score says (`security-severity`, from 0 to 10: `critical`
from 9, `high` from 7, `medium` from 4, `low` below); without a score, as its level does
(`error`: `high`, `warning`: `medium`, `note`: `low`). What the code or the tool accepts
(`suppressions`: a `# nosec`, a `nosemgrep`, when the tool tells it) is counted apart and
fails nothing. A report that cannot be read, or whose tool says it did not finish, fails
the step.

The log of the job has the 20 most serious. The job keeps the 500 most serious, and how
many there were: on its page in the web interface, in `GET /api/v1/pipelines/{id}`
(`findings`), and with

```sh
runix pipeline findings 42 --severity medium --server http://127.0.0.1:7878
```

The comment of a pull request says those the branch it targets does not have (the same rule,
file and message at another line is the same finding). A server can refuse to publish a
release whose code has too serious a finding ([`--block-findings`](operations.md#release-policies)).

### Mutants

A covered line is not a tested one. A mutation tool makes a small change to the code (a
mutant: `>` made `>=`, a function made to answer 0), runs the tests, and starts again with
another: a mutant that no test notices is a bug that none would. RUNIX does not make them,
the tool of your choice does, and `mutants:` reads its report:

```yaml
jobs:
  mutants:
    runner: linux
    steps:
      - checkout
      - run: cargo mutants || test $? -eq 2    # 2: some were not noticed
      - mutants: mutants.out/outcomes.json
        at_least: 80
```

| Tool | Its report |
|---|---|
| cargo-mutants (Rust) | `mutants.out/outcomes.json` |
| StrykerJS, Stryker.NET, Stryker4s | the `json` reporter: `reports/mutation/mutation.json` |
| PIT (Java, Kotlin) | the `XML` output format: `target/pit-reports/mutations.xml` |

A mutant that makes the tests time out is noticed. One in code that no test runs is not, and
it is said. Those that do not compile, or that the code asks to ignore, are counted apart
and change nothing to the share. Without any mutant (a change of the documentation),
`at_least` fails nothing; a report that cannot be read fails the step, as does one whose
tests failed before any mutant.

The log of the job has the first 20 that were not noticed, each with its file, its line and
what was changed. The job keeps 500 of them, and how many there were: on its page in the web
interface, in `GET /api/v1/pipelines/{id}` (`mutants`), in the comment of a pull request
(those that the branch it targets does not have), and with

```sh
runix pipeline mutants 42 --server http://127.0.0.1:7878
```

### Measures

How long a benchmark takes, how many requests a load test gets answered, how big a binary
is: `measures:` reads the report of the tool that measured it, and compares each measure
with what it usually is.

```yaml
jobs:
  bench:
    runner: linux
    steps:
      - checkout
      - run: cargo bench -- --output-format bencher > bench.txt
      - measures: bench.txt
        worse_by: 10
```

| Tool | Its report |
|---|---|
| Criterion, `cargo bench` | what `cargo bench -- --output-format bencher` writes |
| Go | what `go test -bench .` writes; with `-benchmem`, the memory and the allocations too |
| hyperfine | `--export-json FILE` |
| pytest-benchmark | `--benchmark-json FILE` |
| Google Benchmark | `--benchmark_out=FILE --benchmark_out_format=json` |
| JMH | `-rf json -rff FILE` |
| BenchmarkDotNet | `--exporters json`: `BenchmarkDotNet.Artifacts/results/…-report-full-compressed.json`; with `[MemoryDiagnoser]`, the memory allocated too |
| Vitest | `vitest bench --run --reporter=json --outputFile=FILE` since Vitest 5, `vitest bench --run --outputJson FILE` before |
| k6 | `--summary-export FILE`: the median and the 95th percentile of the durations, the requests a second, the share that failed |
| Locust | `--headless --json --json-file NAME` (it writes `NAME.json`): the same, for each request |
| autocannon | what `autocannon --json URL` writes: the same, the 97.5th percentile in place of the 95th |
| anything else | a list your script writes: `[{ "name": "binary", "value": 4096, "unit": "B" }]`, with `"better": "higher"` when more is better |

What a measure usually is: its median over the last five runs of the same job on the
branch that a pull request targets, or on its own branch otherwise. One odd run counts for
nothing, and a change that is kept becomes what is usual after a few runs. The first run
has nothing to be compared with, nor has `runix run` on your machine: `worse_by` then fails
nothing. A measure that was 0 and is not any more (an allocation where there was none) is
worse whatever the threshold.

Two different machines do not give the same durations: keep these jobs to one kind of
machine, that runs one job at a time (what an agent does unless told otherwise), with a tag
of its own (`runix agent run --tags bench`, and `runner: { labels: [bench] }`). A benchmark
run several times (`-count`, `--benchmark_repetitions`) is read as the median of
its runs.

The log of the job has the first 20 measures, the worst first. The job keeps 1,000: they
are on its page in the web interface, in `GET /api/v1/pipelines/{id}` (`measures`), in the
comment of a pull request (those that changed by 5 % or more), and with

```sh
runix pipeline measures 42 --server http://127.0.0.1:7878
```

A job that becomes 2 % slower at each commit is never 10 % slower than its last five runs.
How each measure changed over the runs of a branch is on the page `/measures` of the web
interface, a line for each, the worst change first, and in a terminal:

```sh
runix measures --branch main --name BenchmarkSum --server http://127.0.0.1:7878
```

### After a failure

A failed step stops its job: the steps after it do not run, except the reports of
the tests, of the coverage, of the analysis, of the mutants and of the measures (`tests:`, `coverage:`, `sarif:`, `mutants:`, `measures:`), and the `run` steps whose `when:` says so. `when: failure` runs only once
a step failed (to print a log, keep what explains the failure), `when: always` whether
they passed or not (to clean up, stop what was started). The job still fails at its
first failure, with its exit code, whatever fails after it; a job out of time runs
nothing more, and its log says so. Each step is given `RUNIX_JOB_STATUS`: `success`
while every step before it passed, `failure` once one failed.

```yaml
jobs:
  test:
    runner: linux
    steps:
      - checkout
      - run: docker compose up -d
      - run: cargo test
      - run: docker compose logs
        when: failure
      - run: docker compose down
        when: always
      - run: echo "the tests ended with $RUNIX_JOB_STATUS"
        when: always
```

A job that failed keeps only the artifacts that tell why: those whose step says
`when: failure` (kept only then) or `when: always`; the others, kept before the failure
or not, are not. On a server, they are sent and kept as those of a job that passed
(signed, expiring, in the archive of the pipeline), and the log of the job says so; the
server takes from a failed job only the artifacts its plan keeps after a failure, and
those [its scripts asked for](#artifacts-a-script-keeps). An artifact that cannot be kept after the failure is said in
the log; the job still fails at its first failure.

```yaml
jobs:
  test:
    runner: linux
    steps:
      - checkout
      - run: cargo test -- --nocapture > test-output.txt
      - artifact: { upload: target/debug/deps, name: binaries }
      - artifact: { upload: test-output.txt, name: test-output, when: failure }
```

### Artifacts a script keeps

A script sometimes knows better than its workflow what it made: the name of a version, a
trace only a failure leaves. It has it kept as an artifact of the job by itself:

```yaml
jobs:
  archive:
    runner: macos
    steps:
      - checkout
      - run: |
          xcodebuild archive -scheme App -archivePath build/App.xcarchive
          runix artifact upload build/App.xcarchive
          runix artifact upload --name symbols build/dSYMs
```

`runix artifact upload` takes files and folders of the workspace, each an artifact with its
name (`--name` gives another). It writes a line `NAME=PATH` in the file `$RUNIX_ARTIFACTS`,
the path from the workspace, which a script can do itself where there is no command `runix`,
as in a container: `echo "app=build/app" >> "$RUNIX_ARTIFACTS"`. The files are kept when the
step ends, whether it passed or not: what a step that failed kept stays, to tell why. A path
that does not exist, or out of the workspace, fails the step; an artifact kept again under
the same name replaces the first. They are then artifacts like the others (downloaded,
signed, expired after the retention of the server). A job that depends on this one
[downloads](#from-one-job-to-another) only those a step `artifact:` names.

### Levels of the lines of a log

Each line a step writes has a level, read from the line: `error`, `warning`, `info` or
`debug`. A step says it with a command at the start of a line, `::error::…`,
`::warning::…` (`::warning file=src/a.rs,line=3::…` too), `::notice::…` (info) or
`::debug::…`; otherwise the tools say it the way they do: a first word `error:`,
`error[E0308]:`, `fatal:`, `warning:`, `[warn]`, `debug:`, or in capitals `ERROR`, `WARN`,
`INFO`, `DEBUG`, `TRACE`, also after a timestamp. Any other line is `info`, on stdout or
stderr. A line that is a JSON object, as a program that writes structured logs prints it
(`tracing`, pino, logrus, zap, structlog…), has the level of its `level`, `severity` or
`lvl` field, and is shown as its message (`msg`, `message` or `event`) then its fields. The page of a job marks the errors and warnings, counts them and narrows its log
to them; the API and `runix job follow --level warning` keep only those lines.

A line that a program writes over itself (the progress bar of `curl` or `pip`) is in the
log as it was last, as a terminal shows it in the end.

The log of a pipeline is the lines of all its jobs in the order they were written, each
after the job that wrote it (`build    out | …`): `runix pipeline logs 12`, the API, or
the page of the pipeline, to save; `--level`, `--timestamps` and `--json` (each entry
with its `job`) as for a job.

```yaml
jobs:
  build:
    runner: linux
    steps:
      - checkout
      - run: |
          cargo build
          test -z "$(git status --porcelain)" || echo "::warning::the build changed tracked files"
```

### Plugins

A plugin is a step that a project, or a machine, provides: a folder named after it,
with its manifest, `plugin.yml`, and what its command needs (scripts or programs, in any
language).

```yaml
name: greet
version: 1.2.0
description: Says hello
run: sh "$RUNIX_PLUGIN_DIR/greet.sh"
inputs:
  who:
    description: Whom to greet
    required: true
  punctuation:
    default: "!"
```

A step names it, and the versions it takes as Cargo writes them (`greet@1.2` takes
1.2.0 and later 1.x, `greet@=1.2.0` only that one):

```yaml
jobs:
  hello:
    runner: linux
    steps:
      - checkout
      - plugin: greet@1.2
        with:
          who: Ada
```

It is looked for in the project, in `.runix/plugins/NAME` (checked out with the
project), then on the machine that runs the job, in the folders of `RUNIX_PLUGIN_PATH`
(separated as `PATH` is; `runix agent install` keeps it): the first whose version the
step takes. Its command runs as a `run` step does, by the shell, in the working
directory of the job, with the environment of the job, each input as
`RUNIX_INPUT_NAME` (given, or its default) and the folder of the plugin as
`RUNIX_PLUGIN_DIR`; its exit code is that of the step. A plugin that is not found, an
input it does not declare or a required input not given fail the step before anything
runs. In a container (`container:`), only a plugin of the project is there. `runix
plugin list` shows the plugins a job run here would find; `runix plugin check DIR`
checks a manifest.

#### Sharing a plugin

`runix plugin push .runix/plugins/greet` puts a plugin on a server, in one file, at the
version its manifest says: that version is never replaced, a change is a new version. It
needs the `release` permission, as any package does (it is the generic package
`plugin-greet` of the server). Another project takes it with `runix plugin add greet@1.2`:
the newest version its requirement takes, checked against its SHA-256, in
`.runix/plugins/greet`, to commit. The jobs then run the plugin of their commit: a new
version changes nothing until it is added, reviewed and committed, and a server that is
away stops no job. A plugin already in the project that differs is replaced only with
`--force`. A plugin that is shared holds files and folders, no link.

### Federation

A `federate` step runs a pipeline on another RUNIX, a *peer*: one of another team,
another site, or with machines this one does not have. It submits a workflow file of
the project (`.runix/pipeline.yml` unless it names another, checked out first) to the
peer, for the same repository at the same commit, tells the jobs of that pipeline as
they end, with the machine that ran each, and passes when it passes; when it fails, is
cancelled or waits for an approval there, the step fails. When the job is cancelled or
runs out of time, the pipeline of the peer is cancelled too.

With `artifacts`, the artifacts that pipeline kept come into the workspace of the job
once it passed, for the steps after it: each in a folder of its name, its files at
their paths in it, each checked against the SHA-256 the peer kept. An artifact it did
not keep, or that several of its jobs kept, fails the step, and the log says which.

```yaml
jobs:
  hardware:
    runner: linux
    steps:
      - checkout
      - federate:
          peer: lab-eu
          workflow: ci/hardware.yml
          branch: main
          event: release
          artifacts: [firmware]
      - run: ./flash.sh firmware/firmware.bin
```

The peers are declared where the job comes from, not in the workflow:
`runix server --peers peers.yml`, or `runix pipeline run --peers peers.yml` on this
machine (see [operations](operations.md#federation)). Each has a token of the peer, whose
role there decides what it may do, and the repositories whose jobs may use it; a job
of another repository, or of a fork, is given no access, and the step fails. The token
is masked in the log.

## Machines that are not there

On one computer, RUNIX LAB stands in for the machines you do not have: a job marked
`execution: simulated` goes only to a simulated machine (`runix simulator run`), whose
log says on every line that it is simulated, and the pipeline is then *hybrid*, never
passed.

```yaml
jobs:
  ios:
    machine:
      os: macos
      execution: simulated
      pool: mac-native
    steps:
      - checkout
      - run: xcodebuild -scheme App -sdk iphonesimulator build
```

After a `checkout`, a simulated Mac fetches the project and reads it, as `runix apple`
does, without running anything of it: `xcodebuild` and `swift` are then answered from it.
A project, a workspace, a scheme or an `-exportOptionsPlist` that is not there fails the
job with the exit code of the real tool, as do a file missing from a target that is
built, a scheme with nothing to test, an archive without a team or a profile to sign it,
an export method Xcode does not know; the number of tests said is the one written in the
sources. The log goes through each of them: inspection of the project, dependencies,
configuration, build, tests, signing, export. What a command before may have made
(`pod install`, a script) is not refused but told, `xcodegen generate` is known, and a
project that cannot be fetched within a minute is said not to be checked. Nothing is
compiled nor signed: a pass there says that nothing visible stops the build, no more.

## Monorepos

RUNIX reads the Cargo, npm, Go, uv and Dart workspaces, the Maven reactor, the Gradle build
and the solution of .NET of the project: `runix affected --since main` lists the packages a
change touches, directly or through what depends on them, and
`runix pipeline run --since main` runs only the jobs whose `packages` are touched (when
in doubt, every job runs). On the server, a push received by the webhook does the same
with the files it changes, and a pull request with the files it changes since it left
the branch it targets.

```yaml
jobs:
  api:
    runner: linux
    packages: [runix-api]
    steps:
      - checkout
      - run: cargo test -p runix-api
```

In a Go workspace, the packages are the modules its `go.work` uses (`use ./api`, or a
`use ( … )` block), each named by its module path, and a module depends on those of the
workspace its `go.mod` requires; a change to `go.work` or `go.work.sum` runs every job,
one to the `go.mod` or `go.sum` of a module only what it touches.

```yaml
jobs:
  api:
    runner: linux
    packages: [example.com/acme/api]
    steps:
      - checkout
      - run: go test ./api/...
```

In a Maven reactor, the packages are the `<modules>` of its `pom.xml`, at every level
(a module that aggregates others included), each named by its `artifactId`; a module
depends on the modules of the reactor among its `<dependencies>` (not those it only
manages) and on its `<parent>`, so a change to a parent touches every module that
inherits from it, as `mvn -pl :core -amd` would build again. A change to the root
`pom.xml` or to `.mvn/` runs every job.

```yaml
jobs:
  api:
    runner: linux
    packages: [api]
    steps:
      - checkout
      - run: mvn -B -pl :api -am verify
```

In a Python workspace of uv, the packages are the members of `[tool.uv.workspace]`
(`members` and `exclude`, with the root when it is a project itself), each named by its
project name as Python packaging compares them (`Acme_Core` is `acme-core`); a member
depends on the members among its `dependencies`, its extras
(`[project.optional-dependencies]`) and its `[dependency-groups]`. A change to the root
`pyproject.toml`, to `uv.lock` or to a `.python-version` runs every job.

```yaml
jobs:
  api:
    runner: linux
    packages: [acme-api]
    steps:
      - checkout
      - run: uv run --package acme-api pytest packages/api
```

In a Gradle build, the packages are the projects that `settings.gradle` (or
`settings.gradle.kts`) includes, each named by its path without its first `:`
(`include(":libs:core")` is `libs:core`). A project depends on those its script names
(`project(":core")`, `projects.libs.core`, a task `:core:jar`), on its parent when that one
has a script, and on those that a script of no project or the sources of `buildSrc` and
`build-logic` name. A change to the scripts of the root, to the settings, to
`gradle.properties`, `gradle/`, `buildSrc/` or `build-logic/` runs every job, and so does a
build that cannot be read for sure: names that a script computes, a `projectDir`.

In a repository with a solution of .NET at its root (`.sln`, `.slnx`), the packages are its
projects (`.csproj`, `.fsproj`, `.vbproj`), each named as its file (`Acme.Api`); a project
depends on those of its `ProjectReference`, and on those whose files it takes
(`<Compile Include="..\Core\*.cs" />`). A change to the solution, to `global.json`, to
`nuget.config` or to a `Directory.*.props` or `.targets` runs every job.

In a workspace of Dart, the packages are the members of the `workspace:` of its
`pubspec.yaml`, each depending on the members among its `dependencies`, its
`dev_dependencies` and its `dependency_overrides`. A change to the root `pubspec.yaml` or
to `pubspec.lock` runs every job.

```yaml
jobs:
  api:
    runner: linux
    packages: ["libs:api"]
    steps:
      - checkout
      - run: ./gradlew :libs:api:check
```
