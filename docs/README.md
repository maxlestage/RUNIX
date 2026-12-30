# RUNIX documentation

RUNIX is a CI/CD platform written in Rust: a server that keeps the queue of the
pipelines, agents on the machines that run the jobs for real, and a command line,
`runix`, for both. Everything here is what the code in this repository does today;
the examples are checked by its tests (`cargo test`): every workflow below is read by
the workflow parser, every `runix` command line by the command line parser, and every
route of the API table is asked of a real server.

| Page | What it covers |
|---|---|
| [Architecture](architecture.md) | The parts of RUNIX, the life of a pipeline, where everything is kept, whom it trusts |
| [Workflows](workflow.md) | The `.runix/pipeline.yml` format: jobs, dependencies, conditions, matrices, machines, containers, resources, retries, cache, secrets, artifacts, test reports, plugins, monorepo packages |
| [Command line](cli.md) | Every `runix` command, with examples |
| [API](api.md) | Every route of the server, who may call it, what is promised not to change, and the client for Rust programs |
| [Operations](operations.md) | Running a server: database, files, upgrades, agents, cluster, observability, Cargo, npm, Python, RubyGems, NuGet, Maven, generic, release and container registries, limits and audit, recovery, RUNIX LAB |
| [Examples](../examples/README.md) | Small projects in Rust, Node.js and Python, one with Docker and a monorepo, each with its workflow, run for real by the tests |

## Quick start, on one computer

Build the command line (Rust 1.95 or later):

```sh
cargo build --release -p runix-cli
```

Describe the pipeline of a project, check it, see its plan, and run it here:

```sh
runix init
runix validate
runix pipeline inspect
runix pipeline run
```

`runix init` writes the workflow of the kind of project its files say: Rust
(`Cargo.toml`), Node.js (`package.json`, with npm, pnpm, yarn or bun after its lockfile, and
its `lint`, `test` and `build` scripts), Go (`go.mod`), Python (`pyproject.toml`,
`requirements.txt`, `setup.py`, `Pipfile`: installed by uv, Poetry, pdm or Pipenv after its
lockfile, else by pip in a virtual environment; with pytest, and the extra or the group
that brings it, when the project uses it, else unittest), Java (`pom.xml`, `build.gradle`,
`settings.gradle`), .NET (a solution, a project or `global.json`), Deno (`deno.json`), Ruby
(`Gemfile`: RuboCop when it is there, then RSpec, the tests of Rails or those of Rake), PHP
(`composer.json`: its `lint` and `test` scripts, else Pest or PHPUnit; the key of an
application of Laravel made), Swift (`Package.swift`), Dart and Flutter (`pubspec.yaml`),
Elixir (`mix.exs`), C and C++ (`CMakeLists.txt`), Rythme (`rythme.toml`), or
steps to fill in when nothing says. It runs for the pushes to the default branch of the
repository (`main` when Git does not say). A project without a test has a step that says
so. The version of its language the project pins (`rust-toolchain.toml`,
`.nvmrc` or `.node-version`, the `go` line of `go.mod`, `.python-version`, the release
of a `pom.xml`, `.swift-version`, the SDK of `global.json` or the newest `net10.0` of the projects of .NET,
`.deno-version`, the `packageManager` or `.bun-version` of Bun, the oldest Rythme that a
`rythme.toml` asks for; else its line in `.tool-versions`) becomes the
`toolchains:` of its jobs; nothing pinned, or a language RUNIX does not install (Ruby, PHP,
Elixir, C and C++), the tools of the machine. What its tool downloads is kept
from one run to the next (`cache:`). `--template` chooses another kind, as `runix init` says
when it finds several.

Each job runs in its own working directory; the runs are kept in `.runix/runs/`:

```sh
runix pipeline list
runix job logs test
runix pipeline retry
```

With a server and an agent instead (the token, 16 characters or more, in
`RUNIX_TOKEN`):

```sh
runix server --listen 127.0.0.1:7878
runix agent run --server http://127.0.0.1:7878
runix pipeline submit --server http://127.0.0.1:7878 --wait
```

The web interface is at `http://127.0.0.1:7878/` (sign in with the token): it opens on an
overview of the pipelines, the agents, the alerts in force and the latest deployments.
