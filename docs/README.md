# RUNIX documentation

RUNIX is a CI/CD platform written in Rust: a server that keeps the queue of the
pipelines, agents on the machines that run the jobs for real, and a command line,
`runix`, for both. Everything here is what the code in this repository does today;
the examples are checked by its tests (`cargo test`): every workflow below is read by
the workflow parser, every `runix` command line by the command line parser, and every
route of the API table is asked of a real server.

| Page | What it covers |
|---|---|
| [Workflows](workflow.md) | The `.runix/pipeline.yml` format: jobs, dependencies, conditions, matrices, machines, containers, resources, retries, cache, secrets, artifacts, test reports, plugins, monorepo packages |
| [Command line](cli.md) | Every `runix` command, with examples |
| [API](api.md) | Every route of the server, who may call it |
| [Operations](operations.md) | Running a server: database, files, upgrades, agents, cluster, observability, Cargo, npm, Python, RubyGems, Maven, generic, release and container registries, limits and audit, recovery, RUNIX LAB |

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
