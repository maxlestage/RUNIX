# Architecture

One command, `runix`, holds every part: the server, the agent of a machine, and the command
line. What each crate does in detail is in the table of the [README](../README.md#the-platform).

```text
 forge ──webhook──▶ ┌────────── runix server ──────────┐ ◀── runix (command line)
 (GitHub, GitLab…)  │ API · scheduler · web interface  │ ◀── browser, scripts, other servers
      ◀──statuses── │ registries · notifications       │
                    └──┬──────────────┬────────────────┘
                       │              │         ▲
                  PostgreSQL   files, or an     │ HTTP: the agent speaks first
                  (its state)  S3 bucket        │
                                       ┌────────┴────────┐
                                       │  runix agent    │ on each machine
                                       │  executor       │ Linux, macOS, Windows
                                       │  sandbox · cache│
                                       └─────────────────┘
```

## The life of a pipeline

1. **It is asked for**: by the webhook of a forge, a schedule, the API, another pipeline or a
   person. The server reads the workflow at that commit; `runix-workflow` checks it whole and
   makes its plan: every job, the matrices written out, in the stages of a graph without
   cycles. A workflow that says something it cannot do is refused, never half obeyed.
2. **It is kept**: with a database, the pipeline and each change of its jobs are written
   before whoever asked is answered.
3. **Its jobs are placed**: `runix-scheduler` knows what each machine is and has left. A job
   goes to one that can run it; one that no machine can run says why.
4. **An agent takes a job**: it asks the server, which never calls it, so a machine behind a
   firewall opens no port. It says what it runs at every heartbeat; one that is not heard
   from any more loses its jobs, which run again elsewhere when their `retry` allows it.
5. **It runs it**: `runix-executor` makes a new folder, gets the project at its commit, then
   the toolchains, the caches and the services, and runs the steps, on the machine under
   the limits of `runix-sandbox` or in a container. Its lines go to the server as they come,
   the secrets hidden before they leave the machine.
6. **Its files are kept**: each content once, under its SHA-256, checked when it is received
   and each time it is read.
7. **Its end is told**: to the forge (status, comment), to the channels, to the pipelines that
   wait for it.

## Where things are

| What | Where |
|---|---|
| Pipelines, jobs, logs, agents, tokens, secrets (encrypted), releases, deployments, audit | PostgreSQL; in memory only without `--database` |
| Artifacts, packages, layers of images, caches shared by the agents | the folder of the server (`--data`), or an S3 bucket, with its replicas |
| The keys of the secrets and of the signatures | the environment, or a file of the folder of the server that only its owner reads |
| The credential of an agent, results not delivered yet, its caches and toolchains | the folder of the agent (`--work`) and its toolchains folder |
| Local runs | `.runix/runs/` in the project |

A server that is killed starts again where it was: what it had answered is kept, a request
sent again with the same `Idempotency-Key` is not done twice, the agents go on with their
jobs meanwhile and deliver their results when it is back. Several nodes may share one
database: one leads, another takes over ([a cluster](operations.md#a-cluster-of-nodes)).

## Whom it trusts

- **The code of a job is hostile by default**: it gets the secrets its workflow names and no
  other, its own folder, the limits of its `resources`. `--isolate` keeps it apart from the
  machine; a container, from the other jobs; a [kernel of its
  own](operations.md#a-kernel-of-their-own-for-its-containers), from that of the machine.
- **A pull request from a fork is code from outside**: never a secret, and approval,
  isolation or no network as the server decides, whatever its workflow says.
- **An agent proves who it is** with a secret of its own, renewed, and a certificate where the
  server asks for one. It is given the jobs that it may run, and what they need.
- **A person or a script has a token**, with a role and the projects it may see
  ([roles](operations.md#roles-and-tokens)); every action is in the audit.

## What it does not do

- It never calls a job passed that did not run: simulated, skipped, reused or unavailable
  are said as such, everywhere.
- It guesses nothing in silence: what it cannot know for sure (what a change touches, a
  lockfile it does not read), it says, and does the larger work.
- It needs no assistant, no simulated machine and no other service to work: PostgreSQL, a
  bucket, Docker and a forge are each used when they are given.
