# Operations

## The server

`runix server` serves the API, the web interface and the queue. Its token comes from
`RUNIX_TOKEN` (16 characters or more).

```sh
runix server --listen 0.0.0.0:7878 --database postgres://runix@localhost/runix --data /var/lib/runix
```

- **Database** (`--database`, or `RUNIX_DATABASE_URL`): PostgreSQL keeps the agents
  (and their secrets, as SHA-256), the pipelines, their jobs and logs (the log of a job
  that ended is kept compressed, gzip, in one row: often a tenth of its size or less
  (while it runs, a row for the lines that came at once);
  the lines of a later attempt join it), the secrets
  (encrypted), the releases, the environments and their journal, the nodes of a
  cluster and the audit trail. Its schema is brought up to date when the server starts
  (migrations in `crates/runix-db/migrations`). A server that restarts on its database
  carries on where it was. Without a database, the state is in memory and lost when the
  server stops.
- **Files** (`--data`): the artifacts, stored once by SHA-256 under `artifacts/`, and the
  key of the secrets, `secrets.key`, created on the first start. Keep it: without it,
  the secrets cannot be decrypted, nor the folders the jobs keep (each repository's are
  encrypted under a key derived from it; a new key only means their jobs start without
  them). And the key the releases are signed with,
  `signing.key` (or `RUNIX_SIGNING_KEY`), created on the first start too: a new key
  makes new signatures, and the public key it had stays in `signing-keys.pub`, so that
  what it signed still holds ([a key changed or stolen](provenance.md#when-the-key-changes-or-is-stolen)).
  And `folders.json`: the archives of the folders jobs keep (`cache: cargo`, or
  `cache: { directories }`), shared between the machines, the three newest of each job
  and branch; their pieces, and the list of them for each, are in the store with the
  artifacts, and are not collected while an archive has them.
- **Retention of the folders kept**: an archive of folders no job asked for or kept for
  `--cache-retention` (30 days by default; `never` keeps them) is forgotten. With
  `--cache-quota 5GB`, the archives of a repository take at most that much (a piece
  several archives have counts once): beyond, the one unused the longest goes first, and the
  log of the job whose archive pushed it out says which (`the server forgot the folders
  of test on branch main (key 3f2a…, 41.2 MB), unused the longest, to keep … under its
  cache quota of 5.0 GB`); an archive larger than the quota by itself is refused (413),
  and the job says it was not sent. Their pieces no other archive has then go with the next
  collection.
- **Retention of the artifacts**: an artifact expires after the `expire_in:` of its
  step, or `--artifact-retention` (30 days by default; `never` keeps them); with
  `--artifact-quota 50GB`, the oldest expire first beyond the quota. The artifacts of a
  release are kept as long as the release. Every ten minutes (or `runix artifacts
  collect`), the server expires what is due, writes it in the log of the job, and
  deletes the files no artifact references any more, except those received or asked
  about in the last hour (an agent may be about to report them), and those half received
  that nothing was written to for an hour (the server was killed as they came).
- **Retention of the pipelines and of their logs**: they are kept forever, unless
  `--pipeline-retention 365d` and `--log-retention 90d` say how long after the end of the
  pipeline (a day or more). Past the second, the lines of the logs go and one says so; the
  time each step took, the results of the tests and the rest stay. Past the first, the pipeline goes, with all it holds: its page
  says that it is not kept any more, and its number is never given again. What still
  serves stays, however old: the pipeline of a release; the one that deployed what an
  environment runs, and the last that tried; the last of each branch and of each
  workflow, and the last that passed (where a webhook tells of the branches, those of a
  branch deleted go like the others); one that waits for an approval, unless another came
  after it on its branch; one that has artifacts (`--artifact-retention`,
  `expire_in:`); one that another kept replays. The histories (`runix measures`, the costs,
  the reports) cover the pipelines kept. The caches and the usual durations of the jobs have a life
  of their own. It is done with the collection of the artifacts, every ten minutes, a few at
  a time; the disk PostgreSQL gets back is reused by it (`VACUUM FULL` gives it back to the
  system).
- **Agents** are lost after `--offline-after` seconds without a request (30 by default);
  their jobs go back to the queue when their `retry` allows it (`runner_lost`), or fail.
  Stopping an agent (`runix agent stop`, its machine shut down, `docker stop`, Ctrl-C) ends
  it in the middle of its jobs: they are asked to end (`SIGTERM`, 10 seconds: see
  [Stopped](workflow.md#stopped)), then given back so at once (`agent mac-mini was
  stopped`). Told again meanwhile, it does not wait for them. On Windows it tells the server
  nothing. To lose none, `runix agent pause` it first, and stop it once `runix agent list`
  says it runs none. `docker stop` waits 10 seconds only: `docker stop --time 30` for an
  agent in a container.
- **Orphan jobs**: each heartbeat lists the jobs the agent runs, and those that ended
  whose result the server does not have yet. A job given to an agent that three
  heartbeats in a row leave out (it restarted, or lost it, while it still answers) is an
  orphan: it goes back to the queue as above, or ends unavailable (`agent box no longer
  runs it (it restarted, or lost it)`), and the log of the agent says so. One the agent
  never received (the server was killed as it gave it) goes back to the queue as soon as
  the agent asks for a job again, whatever its `retry`.
- **Results on their way**: an agent delivers the results of its jobs (the files of
  their artifacts first) while it goes on saying it is alive, taking jobs and running
  them, up to four at a time. A file takes the time it takes: only a transfer where
  nothing passes for a minute is given up, then tried again. Once the server has the
  whole of a file, or a result, it is waited for a minute, and a second more for each
  5 MB of files it goes through before it answers (it copies them to its bucket, reads
  them again): a node whose machine died does not keep a small result from the next one.
  When the delivery of a result fails while the server answers everything else, it is
  tried ten times, less and less often (over some minutes); the others do not wait for
  it. Then a job whose files do not pass has no artifacts, and fails if it had passed; its
  log says why (`artifacts not sent, tried 10 times: …`), at once when the disk of the
  server is full, of which nothing half received stays there; a result the server never takes
  is set aside in the `queue`
  folder of an agent that keeps its identity, delivered at its next start, and the
  server gives the job back as an orphan. A result the server refuses as it is (4xx) is
  dropped at once; the log of the agent says each of these. A result larger than the server
  takes (128 MB: some half a million tests, or names of files), or than a proxy before it
  does (413), goes without what its reports hold, then without its artifacts, and the job
  fails for these if it had passed; its log says so (`reports not kept …`). A proxy that
  takes small requests only (nginx: 1 MB unless `client_max_body_size` says more) is to be
  told to take larger ones.
- **A link that cuts**: a file goes on from where it was cut, both ways. The server keeps
  what came of an artifact of 1 MB or more (for an hour), and its
  agent sends the rest; an agent that downloads one, `runix artifacts download` and `runix
  package pull` ask for the rest, as anything that downloads by HTTP may (`Range:
  bytes=N-`, `curl -C -`), for every file the server gives: artifacts, packages, layers of
  images, deliverables. As long as more of it comes each time, however little, it gets
  there.
- **An agent out of touch** (its network cut, its machine asleep) for longer than
  `--offline-after`: the server sees it by itself, whether or not anybody asks it for
  anything, and tells the channels that asked for it; it gives its jobs back, and those with `retry: { on:
  [runner_lost] }` run again elsewhere. Back in touch, the agent learns that they are no
  longer expected of it and stops them (`the server gave it to another agent, or forgot
  it: stopping it here`); given one of them again, it ends its first attempt before it
  starts the next.
- **A database out of reach**: what cannot be written is not said to be done. The server
  answers 503 (`the database does not answer`): an agent keeps the lines and the result it
  reports and sends them again, no job is handed out, and what someone asked (an approval,
  a pause, a token revoked, a release published, an image pushed) is as it was: ask again.
  The time the server waited for its database is not counted
  as a silence of the agents. No file is deleted by a collection that could not write what
  it expired.
- **A server killed** as it gave a job, before its agent had it: the job goes back to the
  queue whatever its `retry` (three times at most), as nobody ran it. What depended on a
  job that failed just before is decided when the server starts again.
- **Who waits** (`pipeline submit --wait`, `pipeline replay --wait`, `deploy --wait`) asks
  a server that does not answer again for 5 minutes, then ends with exit code 4: how the
  pipeline ends is not known there, which is not a failure (1).
- **What a job writes**: a line is kept up to 256 kB, and says how long it was beyond; what
  the server refuses of a log is dropped, said by the agent, and stops neither the job nor
  the agent.
- **What a killed agent leaves**: an agent stopped without warning (killed, its machine
  cut) leaves the processes its jobs started, their containers and their folders. The
  next agent of the same user that starts on the machine cleans them before it runs
  anything, and says so (`cleaned what an agent stopped here left: 2 process(es) of jobs,
  1 container(s), 2 folder(s)`): their workspaces, the source and the logs of each in the
  folder of the agent, the folder of an ephemeral agent. So a job the server gives again
  does not run beside its own first run, nor does the clone of its source, and the SSH key
  of a clone cut short does not stay.
  - A name proves nothing: while a job runs, a marker on the disk
    (`runix-jobs-UID/` in the temporary folder, readable by its user only) says which
    process runs it (its number, when it started, the boot of the machine, the namespace
    its number is counted in) and what it has there. That process also holds a lock on
    it, which ends with it: so the agent of a container started again in place (a pod of
    `runix kubernetes`, `docker restart`), or replaced by another one that has the same
    temporary folder, is known to be gone too. Only what the marker of a process that is
    gone lists is removed; a process is stopped when it is of the attempt of such a
    marker (`RUNIX_ATTEMPT`), runs as its user and is counted in the same namespace.
  - So what a job that ended left running on purpose (a daemon, a service it deployed)
    is not stopped, a working folder kept with `--keep` stays (that of a run interrupted
    or killed too), and nothing else named `runix-…` in the temporary folder is touched. A job that asks for `resources` or
    runs with `--isolate` still leaves nothing running when it ends.
  - The containers and the networks of the jobs have the same identity as a label
    (`runix.owner`), with that of the machine (its `machine-id` and its name): agents
    that share the Docker daemon of another machine, or run in containers beside each
    other, never remove those of the others. What an agent in a container left there is
    cleaned with its marker (above); replaced by a container that has a temporary folder
    of its own, its marker is lost with the first: remove its containers by hand
    (`docker ps --filter label=runix.owner`).
  - An agent started with `--keep` leaves the working folders it finds, for good. Agents
    with different temporary folders (`TMPDIR`) do not see the markers of each other.
  - With `--isolate`, there is no process left to clean: those of a job end at once with
    their agent. On Linux and macOS (the processes of native jobs: Linux only); on
    Windows the Job Object of a job ends its processes, whatever ends the agent; nothing
    removes there the working folders a killed agent left in the temporary folder.
- **The secrets of the agents** are renewed every `--renew-agent-credentials` (24h by
  default; `never`): each agent asks for a new one between two jobs, keeps it, then uses
  it; the server keeps only their SHA-256 and refuses the one before as soon as the new
  one is used (until then, both are accepted: a renewal whose answer was lost locks no
  agent out, a restart of the server neither). A revoked agent is refused with either.
  `GET /api/v1/agents` says when each renewed its secret last (`renewed_at`).
- **HTTPS and mutual TLS**: `runix server --tls-cert server.pem --tls-key server.key`
  serves HTTPS itself (TLS 1.2 and 1.3, rustls); `--agent-ca agents-ca.pem` then
  requires of every request of the protocol of the agents (registering, renewing,
  leaving, heartbeats, jobs, artifacts) a client certificate signed by that authority:
  without one, 403 (`an agent presents a certificate signed by the authority of the
  agents of this server (mutual TLS)`), whatever secret or token it holds; one of
  another authority fails the handshake. An agent that registers with a certificate is
  bound to it (its SHA-256, kept in PostgreSQL; `certificate` in `GET /api/v1/agents`):
  its secret with another certificate, even of the same authority, is refused (`the agent
  … is bound to the certificate it registered with`); with a new certificate, it
  registers again. People and tools need no certificate: their token is their
  credential. An agent (and the `runix` command) trusts the authority of
  the server named by `RUNIX_TLS_CA`, and presents `RUNIX_TLS_CERT` with its key
  `RUNIX_TLS_KEY` (PEM files):

  ```sh
  RUNIX_TLS_CA=ca.pem RUNIX_TLS_CERT=agent.pem RUNIX_TLS_KEY=agent.key \
    runix runner run --server https://ci.example.org:7878
  ```
- **Ephemeral agents** (`runix runner run --ephemeral`) take one job, then leave: the
  server forgets them as agents (the jobs they ran keep their name) and refuses their
  secret, saying they left, after a restart too (PostgreSQL keeps it).
- **Organisations and their quotas**: an organisation is the owner of the projects of
  its pipelines (`acme` for `https://github.com/acme/api.git`). `--quota acme=4` lets
  acme run 4 jobs at once at most, on all the machines together, `--quota '*=8'` every
  organisation without a quota of its own (repeatable). Beyond it, its ready jobs wait
  and say why (`the quota of the organisation acme: 4 jobs at once, 4 running`), and go
  as soon as one of its jobs ends; the jobs of the other organisations are not held by
  it. A simulated job uses no machine: it takes no place in a quota. `runix org list` (`GET /api/v1/organisations`) says each organisation, its
  projects, its pipelines, its jobs running, those held by its quota, and its quota.
  `runix org quota acme 6` (`PUT /api/v1/organisations/acme/quota`, admin) changes it
  while the server runs, `runix org quota '*' 8` that of every other organisation, and
  `runix org quota acme --none` removes it (acme then has that of `*`, if any): the jobs
  it held go at once if it rises. A quota changed so is kept in PostgreSQL and wins over
  the `--quota` flags when the server starts again, a quota removed included.
- **Git webhooks** (`--webhook-secret`, or `RUNIX_WEBHOOK_SECRET`): point the forge at
  `/api/v1/hooks/git`; a push signed with that secret starts the pipeline of the
  repository when its trigger accepts it, and so does a pull request opened or updated
  (`pull_request:`), at its head commit, from the repository it comes from. A pull
  request from a fork is code from outside: no secret is ever given to its jobs (a job
  that asks for one does not run), with `--approve-forks` its pipeline waits, none of
  its jobs run, until someone with the `approve` permission approves it (`runix
  pipeline approve ID`; resuming it is refused; its replays wait again), with
  `--isolate-forks` its jobs run only in a
  container (`container:`), the others not at all, and with `--fork-network none` its
  jobs have no network, whatever their workflow says, or with `--fork-network
  restricted --fork-hosts github.com,*.crates.io` they reach only those hosts (through
  the proxy of the job, see [workflows](workflow.md#network)), not those their workflow
  names: a fork writes its workflow as it likes. Their log says so (`policy: network:
  none, for a pull request from a fork (the policy of this server)`). GitLab sends the secret itself
  (its *secret token*, `X-Gitlab-Token`) rather than a signature: its push, tag push
  and merge request events are taken the same way, a merge request when it is opened,
  reopened or updated with new commits (an edit of its title runs nothing), from
  another project a fork; closed or merged, its previews go. GitLab shows a merge request
  the statuses of the project it comes from: those of a fork go there when `--forge-token`
  may write in that fork (at least as a developer), to the target project otherwise, where
  the comment alone is seen on the merge request. GitLab tells up to 20
  commits of a push, and not whether it was forced: beyond 20, every job of a monorepo
  runs. Bitbucket Cloud signs with the same secret (`X-Hub-Signature`, HMAC-SHA256):
  its pushes (each branch or tag of a push on its own), and its pull requests created or
  updated (run), merged or declined (their previews go). It names no files: the server
  fetches the commits before and after a push and compares them, so `paths:` and the
  packages of a monorepo work the same; a new branch, compared with nothing, starts a
  pipeline only when its trigger has no `paths:`. A pull request gives its commit
  abbreviated: the server finds the whole one. A forge that fails for a moment when the
  server reads the repository (a 502, a connection cut) is asked again, for some forty
  seconds. A delivery sent again (the forge had no answer in time, or someone asked it to)
  starts nothing a second time: its answer is `200` with the pipeline it started the first
  time (`"received": "before"`). GitHub, Gitea and Forgejo name their deliveries
  (`X-GitHub-Delivery`), GitLab too (`webhook-id`, or `Idempotency-Key`, from 17.4);
  Bitbucket counts its attempts (`X-Attempt-Number`), told apart by what they hold. To run
  a commit once more, replay its pipeline (`runix pipeline replay`). The merge queue of
  GitHub needs its `push` events and nothing else: see [workflows](workflow.md). For
  `release: true`, tick the releases among the events the forge tells (`Releases`, the
  *Releases events* of GitLab; Bitbucket has none): one published while the server was
  stopped, that the forge does not deliver again, starts nothing; start it by hand, at its
  tag (`manual: true`).
- **A server on a private network**: a forge may refuse to send its webhooks to a private
  or local address, and says so in the deliveries of the webhook, or in its own log.
  Gitea allows it in its `app.ini`, `[egress.scopes.webhook.allow.runix]` with `CIDRS =
  10.1.2.3/32` (before its version 29, as Forgejo, `[webhook]` with `ALLOWED_HOST_LIST =
  private`); GitLab, in *Admin, Settings, Network, Outbound requests*, by adding the
  address to those its webhooks may reach.
- **Another system starts a pipeline** (`webhook: true` in the trigger of its workflow):
  the same address and the same secret, with `X-Runix-Event: start` and a JSON body: the
  repository, the branch or the tag (`ref`; the default branch otherwise) and the values
  of the [parameters](workflow.md#parameters). `X-Runix-Delivery` names the request: sent
  again with the same one, it gets the pipeline it started, and no other. A person, or a
  script with a token of its own, uses `runix pipeline start`.

  ```sh
  body='{"repository":"https://git.example.org/acme/app.git","ref":"main","parameters":{"version":"1.2.0"}}'
  signature=$(printf %s "$body" | openssl dgst -sha256 -hmac "$RUNIX_WEBHOOK_SECRET" -r | cut -d' ' -f1)
  curl --data "$body" -H 'Content-Type: application/json' -H 'X-Runix-Event: start' -H 'X-Runix-Delivery: order-4711' -H "X-Hub-Signature-256: sha256=$signature" https://ci.example.org/api/v1/hooks/git
  ```
- **Pushes made while the server was stopped**: a forge does not always deliver later what
  it could not (GitHub never does). With a database, the server keeps where the branches
  and the tags of a repository were when its webhook last told of a push; when it starts,
  it asks each repository where they are now (`git ls-remote`, with its Git credentials),
  again 15 seconds later so that a webhook on its way comes first, and takes each one that
  moved as the push it was: its trigger, its `paths:` (a new branch is compared with the
  default one) and `[skip ci]` hold, one pipeline at the commit it is at now, 20 at most
  for a repository. A repository that does not answer then is asked again for forty
  minutes. A branch that is no more is taken as its deletion (`branch_deleted:`). The audit
  trail says each one (`missed push`, `missed deletion`), and its webhook, come after all,
  gets that pipeline, not another one. While it runs, the server looks every hour whether
  something moved without a word from the webhook (removed, or the repository renamed): it
  then forgets that repository until its webhook tells of a push again.
- **Pull requests changed while the server was stopped**: the same, with a token of the
  forge that may read them (`--forge-token`), as Git does not tell them. The server keeps
  the open pull (or merge) requests from the first one its webhook tells; when it starts,
  it asks the forge for those open now, twice as well. One opened or updated meanwhile runs
  as its webhook would have it (the rules for a fork included; `missed pull request` in the
  audit trail), one closed or merged loses its previews. Without that token, a new push to
  a pull request, or a redelivery by the forge, runs it.
- **Status checks**: with a token of the forge allowed to set commit statuses
  (`RUNIX_FORGE_TOKEN`, or `--forge-token`), a pipeline started by a webhook reports
  `pending` on its commit when it is created, then `success`, `failure` (naming the
  jobs that failed) or `error` (cancelled) when it ends, in the context `runix/NAME`,
  linked to the pipeline (`--public-url`); a pull request shows it. GitHub gives the
  address in its payloads; Gitea and Forgejo take the same request on their API.
  GitLab gets them on its API v4 (`/api/v4/projects/ID/statuses/SHA`, the address of
  the instance found from the web address of the project), in its own words
  (`failed`, `canceled`) and named `runix/NAME`, with a token allowed to use the API
  (`api` scope). Bitbucket Cloud gets them on its API 2.0
  (`/2.0/repositories/WORKSPACE/REPO/commit/SHA/statuses/build`, from the address the
  webhook gives): `INPROGRESS`, `SUCCESSFUL`, `FAILED`, `STOPPED`, keyed `runix/NAME`,
  with an access token allowed to write to the repository and its pull requests, and
  `--public-url`
  (it wants a link). The statuses go out in the order they were made. A forge that does
  not answer, or answers 429 or 5xx, is asked again (after 1 s, 2 s, up to 30 s apart) for
  five minutes, then every five minutes for a day; what another forge is sent meanwhile
  does not wait for it. With a database, the server keeps what the forge has not taken yet
  of the end of a pipeline, its status and its comment: stopped or killed meanwhile, it
  tells it when it starts again, unless a later pipeline of the same name did. The comment
  of a preview is kept the same way.
- **Pull request comment**: with the same token, the pipeline of a pull request writes
  one comment on it when it ends, replaced (not repeated) when the pull request is
  updated: its result and how long it took, each job with its duration, its tests and
  its coverage, the failed tests with their message, the artifacts kept (job, files,
  size), its changes against the branch it targets (its commits, its files with the
  lines added and removed, the first ten named), and what the scans found (credentials
  in the logs and the artifacts). It also
  compares it with the last pipeline of the same name that ended on the branch the pull
  request targets, for the same repository: the jobs failing here that passed there
  (and the reverse), the new jobs and those no longer there, the tests failing here
  only (the first five), how many failed there and no longer here, the duration
  against that one, the coverage of each job against its own there, and what the analysis
  of the code finds here and not there. When the
  branch has no pipeline that ended, it says so. When the server has release policies
  (`--require-sbom`, `--block-vulnerabilities`, `--block-leaks`,
  `--require-signed-artifacts`, the licences, `--min-tests`, `--min-coverage`,
  `--block-findings`), the
  comment ends with its decision of compliance: whether a release of this pipeline
  would be published, with every reason it would not (not only the first, as a refused
  release says), and its security report: the SBOM found among its artifacts and, under
  `--block-vulnerabilities`, the known vulnerabilities of its packages by severity, asked
  of OSV when the comment goes out.
  On GitLab, it is a note of the merge request; on Bitbucket, a comment of the pull
  request.
- **Status badges**: `/badge.svg?branch=main` is an SVG image of the last pipeline of
  `main` that ended, for a README: `passing`, `failing`, `cancelled`, `waiting` (for an
  approval), `simulated`, or `unknown` while none ended. A pipeline still running does
  not change it, nor do those of pull requests. `pipeline=NAME` counts the pipelines of
  that name only, `label=TEXT` replaces `build` on its left. It is never cached (an
  image a forge kept would go on saying an old result). It is read with a token that
  may read, in its address (`&token=`) since an image sends no header: better a
  `viewer` token (`runix token create`), which can read and nothing else, limited to the
  project (`--projects`): it then counts the pipelines of that project only. With `--public-badges`, the
  badges are served to everybody, without a token; the rest of the server is not.
- **Preview environments**: an environment set with `--preview-url` and
  `--preview-destroy` (`runix env set`) deploys every pull request whose pipeline
  passes to its own environment, at its head commit, and tells it its address in a
  comment of its own; a pull request closed (merged or not) has its preview destroyed,
  and so does one older than `--preview-expires`. A fork is never deployed. Destroying
  is held back neither by an approval nor by a lock; deploying is.

### As a service

```sh
RUNIX_TOKEN=… RUNIX_DATABASE_URL=postgres://runix@db/runix runix server install --listen 0.0.0.0:7878 --start -- --artifact-retention 7d
runix server start
runix server stop
runix server status
runix server uninstall
```

`runix server install` makes the server a service of its machine, started with it and
again whenever it stops: on Linux, a unit of systemd of the user
(`~/.config/systemd/user/runix-server.service`; with `--system`, as root, one of the
system), on a Mac a LaunchAgent (`~/Library/LaunchAgents/org.runix.server.plist`, its
output in `~/Library/Logs/runix-server.log`), on Windows a service of its manager, under
an account of its own ([as for an agent](#a-windows-machine); its folder is
`C:\ProgramData\RUNIX\server`). It runs this `runix` with `--listen`, its
folder (`--data`; by default `~/.local/share/runix`, `~/Library/Application
Support/RUNIX` on a Mac, `/var/lib/runix` with `--system`, created readable by its owner
only) and the other options of `runix server` given after `--`, checked first. Its
secrets are never on its command line: `RUNIX_TOKEN` and, when they are set where it is
installed, `RUNIX_DATABASE_URL`, `RUNIX_WEBHOOK_SECRET`, `RUNIX_FORGE_TOKEN`,
`RUNIX_SECRETS_KEY`, `RUNIX_SIGNING_KEY`, `RUNIX_ASSISTANT_KEY`, `VAULT_ADDR` and
`VAULT_TOKEN` (a HashiCorp Vault the secrets set with `--from-vault` are read from, and those set with `--dynamic-from-vault` issued by; its token may read those paths and revoke leases, `sys/leases/revoke`) go in `~/.config/runix/server.env` (Linux)
or in the property list (macOS), readable by its owner only, with the proxies and
the authorities of the shell, as for an agent; `--database`, `--token`
and the like are refused after `--`. `runix server start` starts the service installed
(`systemctl start`, or `launchctl bootstrap`), `runix server stop` stops it, still
installed (`systemctl stop`, or `launchctl bootout`). `runix server status` says it is
installed, the state its manager gives it (`active`, `inactive`, `failed`; on a Mac,
`running` or not loaded), the address it is reached at, then asks the server itself,
with the token of the service, for its health and its alerts, as `runix status` does;
it fails when no server is installed, the server cannot be reached or a service is
down. `runix server uninstall` stops it and removes the service; its folder and its
database stay.

### In a container

```sh
docker build --tag runix .
docker volume create runix-data
docker run --detach --name runix --publish 7878:7878 \
  --env RUNIX_TOKEN --env RUNIX_DATABASE_URL --volume runix-data:/var/lib/runix runix
docker run --detach --env RUNIX_TOKEN runix agent run --server http://ci.example.org:7878
```

The `Dockerfile` of the repository builds `runix` from its sources (`--build-arg
BINARY=prebuilt` takes a `runix` built already, alone in the context) into an image of
Debian with Git, the certificates and what the toolchains of [`toolchains:`](workflow.md#toolchains)
need (all but Rust), run as a user of its own (`runix`, 10001). For agents whose jobs compile,
Rust included, `docker build --target agent --tag runix-agent .` is the same with a C and C++
compiler, `make` and `pkg-config`; an image `FROM` it holds what else yours need. By
default it runs the server on `0.0.0.0:7878` with its folder in `/var/lib/runix`, a
volume: keep it (it holds the keys of the secrets and of the signatures). Any command
of `runix` runs in it, `agent run` among others. Each version published has both images built,
for x86-64 and ARM64: `ghcr.io/maxlestage/runix` and `ghcr.io/maxlestage/runix-agent`. The secrets come from the environment
(`RUNIX_TOKEN`, `RUNIX_DATABASE_URL`…), never from the command line.

### On Kubernetes

```sh
runix kubernetes manifests --image registry.example.org/runix:0.1.0 --agents 3 > runix.yaml
kubectl apply -f runix.yaml
kubectl create secret generic runix --namespace runix --from-literal=token="$RUNIX_TOKEN"
```

`runix kubernetes manifests` writes the manifests of a server and its agents, in the
namespace `runix` (`--namespace`), with the image built from the `Dockerfile` (with its
tag: an image without one, or `latest`, is refused; `--agent-image` for that of the agents,
when their jobs need a compiler or another tool):

- the server: one replica, replaced by stopping it first (never two on one data
  folder), its folder on a `PersistentVolumeClaim` of `--storage` (10Gi), ready and
  alive while `/health` answers, behind the service `runix` on port 7878. With
  `--database-secret NAME`, its state is in the PostgreSQL database whose address is the
  key `url` of that secret;
- the agents: `--agents` replicas (2), each named after its pod, joining the server at
  `http://runix.NAMESPACE.svc:7878`, running `--capacity` jobs at once (1) within
  `--agent-cpu` (2) and `--agent-memory` (4Gi), their work in a volume of the pod.
  They run the jobs of a Linux machine without Docker (no `container:` nor `services:`).
  An agent that starts before the server waits for it (as any agent whose only server
  does not answer: it tries again, less and less often, every 30 s at most);
- the token: the key `token` of the secret `runix` (`--secret`), made apart, never
  written in the manifests.

Every container runs as the user of the image (10001), without privilege escalation
nor capabilities, with the default seccomp profile, on a read-only root filesystem
(its folders are volumes), within limits, and without the token of the Kubernetes API:
`runix iac` finds nothing to say about the manifests. The CI applies them to a real
cluster (kind) and runs a pipeline on its agents.

## Diagnosis

```sh
runix doctor --server http://ci.example.org:7878 --database postgres://runix@db/runix
```

`runix doctor` says what is right and what is wrong, and only reads: this machine (its
system, CPUs, memory, the disk free where the jobs run, Git, Docker, the tools an agent
would announce), the workflow of the project here, a server (it answers, how fast, its
clock against this one, the token, its version against this command's, each of its
services) and a database (PostgreSQL, its version, the migrations of RUNIX on it, without
applying any). Exit code 1 on a problem; `--json` for a tool.

## Backups

```sh
runix backup --database postgres://runix@db/runix --data /var/lib/runix --output /backups/runix-2026-12-02
runix restore --check --input /backups/runix-2026-12-02
runix restore --database postgres://runix@new-db/runix --data /var/lib/runix --input /backups/runix-2026-12-02
```

A backup is a folder: every table of the database, row by row in JSON, read as one
snapshot (the server may keep running), with the migrations it had; and the files of
the server, its artifacts, the crates, packages and images of its registries and the keys of the secrets and of the releases (keep the
backup as safe as they are). A restore goes into an empty database, brought to the
schema of this version of RUNIX first (the backup of an older one restores into it, the
tables added since stay empty), and into a folder without other keys; the sequences go
on after the rows restored. Restored, the server carries on: the same pipelines, logs,
artifacts, secrets, signed releases and audit trail.

A backup carries the SHA-256 of each of its files (`SHA256SUMS`, as `sha256sum -c`
reads it). `runix restore --check` checks one without a database and restores nothing:
each file against its SHA-256 (missing, damaged, or added after the backup), each table
against the rows its manifest announces, each artifact file against the SHA-256 it is
named after; it says what it holds, or each problem, and fails. A restore checks the
backup first and writes nothing from one that is not sound. A backup made before
RUNIX wrote `SHA256SUMS` is still restored: its tables and artifact files are checked,
and it says its files cannot be. One that had it and lost it is not whole, and is
refused: its manifest says it had it, or its name is one the server gives its own
backups, which always had it.

```sh
runix server --backup-dir /mnt/backups --backup-every 24h --backup-keep 7
```

With `--backup-dir`, a server on a database backs itself up while it runs: every
`--backup-every` (24h by default), into a folder named after its time
(`runix-20261222T030000Z`). A backup is written aside, checked as `runix restore
--check` does, then given its name: a folder of that name is always whole, even when
the server is killed during a backup (what it left half written goes a day later) or
while it deletes one (it is renamed `.deleting-…` first, and what is left of it goes with
the next backup). The `--backup-keep` newest are kept (7 by default); the older ones go
only once a new one is there, and a folder of any other name is never touched. A server
started again counts from its last backup; one dated in the future (the clock was wrong)
is not counted, and is left for you to delete. In a cluster, the leader makes them: give every node the same
folder.

Each one is a full copy, keys included: the folder is made readable by its owner only,
and a backup that would fill its disk is not begun. Put it on another disk, or copy it
elsewhere: on the disk of the server, it goes with it. With `--bucket`, `--data` is only
the cache of the buckets: a file it lacks, or has damaged, is taken for the backup from
the bucket or from a replica of it, so a backup may hold much more than `--data`, and its
disk needs the room. A file listed there that no copy can give is left out, and the log
of the server names it, as it names a bucket that did not answer: what only that one has
is not in the backup. A package of the registries is taken as the bucket has it: what
it must be is in the database, and it is checked when it is served. `runix backup` and
`runix server upgrade` do the same when they are given the `--bucket` and the
`--bucket-replica` of the server, with their keys in the same variables; without them,
only what `--data` holds is in the backup. When a backup fails, the log of the
server says why, `GET /api/v1/alerts` (and `runix status`) raises `backup-failed`, and
it is tried again within 15 minutes; the alert goes with the next one that succeeds.
Whatever the reason, `backup-late` is raised when the newest backup is older than
`--backup-every` and a margin (as long again, an hour at most, and half an hour), or when
there is still none that long after the server started.

## Upgrades

```sh
runix server upgrade --database postgres://runix@db/runix --check
runix server upgrade --database postgres://runix@db/runix --data /var/lib/runix --backup /backups/runix-before-upgrade
```

A new version of RUNIX brings migrations of the database. `runix server upgrade`, run
with the new version, says how many the database has and which ones it lacks (with
`--check`, only that); then backs the server up (the database and the files, as
`runix backup` does: `--backup DIR`, or `--no-backup` to go without) and applies them.
It refuses a database a later RUNIX wrote (this version is too old for it), and a
database a RUNIX server is connected to (its connections are named `runix-server` in
PostgreSQL): stop every server, every node of a cluster, then upgrade, then start the
new version. If a migration fails, the backup restores the database as it was
(`runix restore`, with the version that made it, or a later one). A server started on an
older database applies the missing migrations itself; the upgrade does it beforehand,
after a backup.

A [cluster](#a-cluster-of-nodes) can also be upgraded node by node, without a pause of its
service longer than a change of leader: back it up while it runs (`runix backup`), then
stop, replace and start each node in its turn, those on standby first, the leader last.
The first new node applies the migrations beside the older leader, which goes on; when
that one stops, a new node leads, and the jobs that were running go on to their end. Do not
leave it half done: an older node started again after that refuses the database, as a later
RUNIX wrote it. The agents may be upgraded before or after. This holds because every
migration from the 63rd on only adds to the database; from a version that has fewer
(`--check` says how many), stop every node first.

The role `runner` is unknown to a RUNIX that came before it: that one does not start on a
database with a token, an invitation or a team of this role. Going back to it takes the
backup made before the upgrade. Its agents and the new ones work with either server: an
older server makes a new agent of a machine that registers again, as it always did, and
refuses the code of an invitation given to register one.

## Agents

```sh
runix agent status
runix agent run --server http://ci.example.org:7878 --capacity 2
```

An agent detects what its machine is (system, architecture, CPUs, memory, disk, tools
such as Git, Docker, Xcode, Swift, the simulators of a Mac) and sends it when it
registers: the scheduler only gives it the jobs it can run, and says why a job waits.
`--organisations acme,other` reserves it to those organisations (the owners of the
projects, `acme` for `acme/api`): it takes their jobs only, and keeps that over a restart
of the server. The other agents are shared: they take every job, and the jobs of other
organisations are placed among them alone; one no shared machine can take waits and says
how many are reserved (`1 machine is reserved to others`), never which nor to whom.
`--projects acme/api` reserves it to
projects (the path of their repository, `acme/api` for
`https://github.com/acme/api.git`), or to groups of projects (`acme/mobile/*`: every
project under `acme/mobile/`, however deep, not `acme/mobile` itself nor
`acme/mobile-web/app`), as well, or instead: with both, it takes the jobs of
the organisations and of the projects named, and those of no other; kept over a restart too. A project is named by its
path alone, not by its forge: a machine reserved to `acme` also takes the jobs of
`https://gitlab.com/acme/…`, on a server that runs those too. `GET /api/v1/agents`
(`organisations`, `projects`) and the web interface say what each agent is reserved to.

`--tags gpu,eu-west` (on `agent run`, `register` and `install`) gives it tags: what no
detection tells, a region, a kind of hardware, a network it reaches. Each is letters, digits, `.`, `_`, `-` or
`:`, 64 at most; the server refuses any other. A job whose `runner: { labels: [gpu] }`
names tags is only given to a machine that has them all; the others say why it is not
theirs (`linux-01: no tag gpu (it has none)`), and `runix pipeline inspect --here` says
it of this machine. A machine with tags still takes the jobs that name none.
`runix agent list` and `GET /api/v1/agents` (`tags`) say the tags of each agent; when
they change, the agent registers again, as the agent it is.

`--job-cpus 2 --job-memory 4GB --job-disk 20GB` (same commands) say the most a job gets
of the machine: one that names no limit has these, whatever its workflow leaves out, and
each of its services the same CPUs and memory; one that asks for more in its `resources`
goes to another machine, this one saying why (`linux-01: a job gets 4 GB of memory at most
there, this one asks for 8 GB`). More CPUs than Docker has count as all it has, for a
container and a service. The disk of a service is not limited: only that of its job is.
Without these options, a job that limits nothing may use all the machine has: set them
where the workflows are not all yours. They leave its processes as they are: 16,384 at
once for a job on the machine that sets no `resources` itself.

An agent with a free place has one request open on the server, which answers it as soon as
there is a job for the agent, or after 20 seconds without one, and it asks again: a job
does not wait for an agent that is idle. That is one more connection an agent on the
server (count two, with that of its heartbeats, against its limit of open files: the
server takes by itself all that the machine allows it, its hard limit, 524,288 at most;
`ulimit -Hn` says it, `LimitNOFILE` in a unit of systemd or `--ulimit nofile` of Docker
changes it). A proxy in front of the server must let a request say
nothing for that long; when one cuts two in a row sooner, the agent says so and its
requests wait half as long as they could for an hour. An agent or a server older than this
asks, or is asked, every second.

What a server did for years does not slow what it does now: the pipelines that are over are
neither looked at nor written again when an agent or a person asks for something, whatever
their number, and a server that starts, or takes over from another, reads them from
PostgreSQL 200 at a time. They stay in its memory, but for the logs of the jobs that ended:
those are in the database, compressed, read when someone asks for them and let go once
nobody did for five minutes (without a database, they stay in memory, compressed). A server
of an earlier version that is upgraded reads them all one last time, when it starts. The
tests and the coverage of a job are compressed too once nobody read them for five minutes,
but for their totals and the tests that failed.

An agent starts a job once the server knows that it has it: one whose network is lost just
as it is given a job does not run it beside another agent. The lines of a job that prints
faster than they are sent keep neither the other jobs of the agent nor its cancellation
waiting; above 500,000 lines not sent yet (a server away for long, a command that prints
without end), the job is slowed rather than its lines filling the memory of the machine. They
go up to 10,000 at a time, and the database keeps each lot as one compressed row: jobs that
print 100,000 lines each neither wait long for them nor make the others wait.

`--capacity` is the most jobs an agent runs at once. Within it, a job that asks for
`resources` is given only what is free: what each running job asked for is held until it
ends (or the limit of `--job-cpus`, `--job-memory` and `--job-disk` when it asked for
nothing, and that limit again for each of its services), and a job that asks for more
than the rest waits, saying for what (`linux-01: 2 of 8 CPUs free, the job asks for 4`).
Give a machine as many places as it can run small jobs: the large ones count for what they
are. A machine that runs nothing always has room for a job it can run. A job that asks for
nothing, where there is no `--job-` limit, holds nothing but its place: such jobs share
all the machine has. GPUs are counted, not chosen: Docker gives a container as many as it
asks for, not always others than those of another job. A job that has waited five minutes
for room is not left behind smaller ones for ever: the machine that can run it and has the
fewest jobs takes none that comes after it (of the same priority or a lower one) until it
has room, those saying why they wait (`linux-01: left to empty itself for pipeline 12,
which waited longer for room`). They wait for room as well: after five minutes, each goes
before those that began to wait after it. Every place taken, or the quota of its
organisation reached for a while, does not start a wait again; a server that starts again
does. What is held is worked out from the jobs that run, so a restart or another
node changes nothing of it. `runix agent list` says it (`2/4 running · 4 of 8 CPUs, 8 GB of
16 GB reserved`), as do the web interface, `GET /api/v1/agents` (`reserved`) and `/metrics`
(`runix_agent_resource`).

The agent says the limits in force as it starts (`a job gets 2 CPUs, 4GB of memory at
most`). Those given to `runix agent register` are kept with its identity (`agent.json`):
`runix agent run`, resumed without a token, holds its jobs to each of them its own command
line leaves out, and says so (`as this machine was registered`); its name and `--capacity`
are kept the same way. With a token, only those
of its command line count: one left out is lifted, for the next times too. When they
change, the agent registers again, as for its tags.

A token with the `runners` permission (owner, admin, runner-admin) manages them:
`runix agent list` says each agent, online or for how long it is not, paused, reserved, its
jobs, what they hold of its machine, and what that machine uses (memory, load, the disk it
works on: measured by the agent and sent with each heartbeat; in a container, the memory
is what the container is given);
`runix agent show mac-mini` (`GET /api/v1/agents/{agent}`) gives its history: the jobs
it ran, the newest first (the last 100: pipeline, job, how it ended, how long it ran,
the attempt), and what they add up to (`2 job(s): 1 passed, 1 failed, 0 other, 0
running · ran 4.2s`); a job counts for the agent that ran its last attempt;
`runix agent pause mac-mini` (by its name, or its id `agent-3`) takes no new job for it
and lets it finish those it runs, the jobs waiting saying so (`mac-mini: paused`), until
`runix agent resume mac-mini`; `runix agent revoke agent-3` refuses it from then on (it
is told `the agent … is revoked`, and stops, instead of registering again), and the jobs
it ran go back to the queue, whatever their retry. Paused and revoked stay so over a
restart of the server, and the audit trail keeps each of these actions: who did it, and to
which agent.

A machine that looks compromised, or broken, is put aside at once:
`runix agent quarantine mac-mini --reason "an unknown process"`. The jobs it runs are
stopped and go back to the queue, whatever their retry; nothing it says of them counts any
more; and it takes no other, over its restarts and those of the server, until
`runix agent resume mac-mini`. It stays registered, so that `runix agent show` and
`runix agent logs` tell what it ran, and the jobs that only it could run say why they wait.
What it sent before stays: `runix cache list` names the machine that kept each folder, for
`runix cache delete`; a pipeline it took part in is replayed with `runix pipeline replay`.

#### What a machine becomes while its agent runs

- **Its tools.** The agent looks at Docker again every 30 seconds at most (as often as
  `--offline-after` when that is shorter), and at all its tools every 10 minutes, between
  two jobs. What changed goes to the server with the next heartbeat, and is in the log of
  the agent (`docker: gone: Docker does not answer here`): the jobs in a container then go
  to other machines, or wait and say so, and come back with Docker. A tool is said to be
  gone at its second miss in a row. A machine without Git is given no job (`box: git is not
  installed: it cannot clone the repository`): the agent says so when it starts, and it is seen
  within 30 seconds once installed. `runix agent show` lists the tools. The tags, the
  reservations and the system of a machine are only taken from its registration.
- **Its disk.** A machine with less than 500 MB free on the disk of its working folder
  takes no new job, and the jobs waiting say so (`mac-mini: its disk is nearly full (80 MB
  free of 50 GB)`), until there is room. Before that, below 2 GB (or a tenth of a small
  disk), the agent removes what no job has used for a day: its log says what.
  What fills it slowly is what the jobs share, that the agent looks after once a day: the
  toolchains (those no job asked for in 90 days are removed, `runix toolchains prune`
  removes sooner), the images it pulled for the containers of the jobs and their services
  (after 30 days, `RUNIX_IMAGES_UNUSED`: another duration, or `never`; those a container
  uses, or that came otherwise, stay), the caches of the projects it has had no job of for
  90 days. It does not look after what the jobs build themselves with Docker (`docker
  builder prune --force --filter until=720h`, in a timer of the machine, removes what no
  build has used for 30 days), nor what the programs of the jobs leave in the temporary
  folder of the machine (Swift leaves empty folders there), unless its jobs are
  kept apart (`--isolate`): theirs goes with them.
- **Its clock.** One wrong by more than 30 seconds is said (`runix agent list`, the page of
  the agent, the alert `agent-clock-wrong`), never refused; the lines of the log of the
  agent are then dated by the clock of the server.
- **A server that starts again** finds each machine as it left it: one that was offline
  stays so until it is heard from, and one that was online goes on with the same period.

#### Machines set from the server

```sh
runix agent set mac-mini --tags gpu,eu-west --capacity 1 --server http://127.0.0.1:7878
runix agent group set macs --organisations acme --server http://127.0.0.1:7878
runix agent set mac-mini --group macs --server http://127.0.0.1:7878
runix agent group pause macs --server http://127.0.0.1:7878
runix agent group list --server http://127.0.0.1:7878
runix agent set mac-mini --reset tags,group --server http://127.0.0.1:7878
```

The same tokens change, from the server and without a shell on the machine, the tags of
an agent, the organisations and projects it is reserved to, its group and how many jobs it
runs at once (`PUT /api/v1/agents/{agent}`). It holds at once, for the jobs that wait too,
whatever the version of the agent; a job already running ends where it is. The server
keeps it apart from what the machine registered: an agent that registers again, its
machine or its command line changed, keeps it, as does a server that restarts (PostgreSQL),
and `--reset` gives a setting back to what the machine registered last. The capacity is
only lowered from here: more jobs at once than its machine offers is refused, and is
changed on the machine.

A runner group is a name for machines reserved and paused together; a machine is in one at
most. The machines of `macs`, reserved to acme, take the jobs of acme only. A machine
reserved by itself too takes only the jobs both accept: a group never opens a machine that
its owner reserved. Its name is also a pool: `machine: { os: macos, pool: macs }` in a
workflow asks for one of its machines (so a group cannot have the name of a [pool the
agents detect](workflow.md#architectures-and-pools)). Paused, its machines finish what they
run and take no new job, the jobs waiting saying so (`mac-mini: its group macs is paused`);
resumed, they take jobs again, but those paused by themselves. A group is removed once no
machine is in it. The audit trail keeps who changed which machine and which group, and the
log of each agent what changed.

```sh
runix server --runner-capabilities docker,git --min-agent-version 0.2.0
```

Runners that do not comply are blocked: with `--runner-capabilities`, a real machine is
given jobs only when it has each of those capabilities, as its agent detects them
(`runix agent status` names them); with `--min-agent-version`, only when its agent is at
least that version (each agent says its own, `runix-agent` among its capabilities; one
that does not say it does not comply). The others stay registered and finish what they
run, but take no new job: `runix agent list` says why (`not compliant: no docker, agent
0.1.9, older than 0.2.0`), the jobs waiting too (`old-box: not compliant (…)`), and the
log of the agent notes when it stops or starts complying again. Both change while the
server runs (`runix policy set --runner-capabilities none --min-agent-version off`), and
the runners are held to them at once. A simulated machine of RUNIX LAB runs no real job:
it is not held to them.

```sh
runix server --offline-jobs 'test*,lint'
```

Jobs kept off the network: the jobs whose ids match one of these patterns (`*` for any
characters, `build (*)` for every job of a matrix) get no network at all, from any
pipeline, whatever their workflow asks (`resources.network: full` included), held to it
by the sandbox of the job as `network: none` is (see [workflows](workflow.md#network)).
Their log says so (``policy: network: none, for the jobs `test*` (the policy of this
server)``). Changed while the server runs (`runix policy set --offline-jobs none`), it
holds for the pipelines created after.

`runix agent logs mac-mini` (or its page, from the agents of the home page) gives its
own log, the last 500 lines while the server runs: what the agent said, sent with its
heartbeats (registered, each job it took and how it ended, a server it could not reach,
a job cancelled), and what the server noted about it (registered, offline, back online,
paused, resumed), each line dated, with `--level` and `--json` as for a job.
A job that runs on the machine itself (not in a container) and declares `resources` is
held to them by the sandbox, on Linux: a cgroup of its own, made under the cgroup of
the agent (cgroup v2, where the agent's group hands down the controllers `memory`,
`cpu` and `pids`, as a systemd service with `Delegate=yes` does; or cgroup v1),
which every command of the job joins before it starts. In cgroup v2, a group with
processes of its own hands down no controller: where a process cannot join the group
made under the agent's, an agent run as root makes it under `/sys/fs/cgroup/runix`
instead (a group that holds no process, as Docker does with its own); the sandbox
checks that a process joins the group before the job starts; a network namespace of its own
for `network: none` (a user namespace first, where the agent is not root and the system
allows one); every process it leaves running stopped at its end; and, where the agent
is root, a seccomp filter on each of its commands (and what they start) that refuses,
with `EPERM`, the system calls that reach beyond the job: `mount` and the other calls of
mounts, `unshare`, `setns`, a `clone` into a new namespace (`clone3` answers `ENOSYS`, so
that the C library uses `clone`), kernel modules, `kexec`, `reboot`, the swap, the clock,
the keyrings, `bpf`, `perf_event_open`, the memory of other processes
(`process_vm_readv`), `userfaultfd`, the kernel log, opening by handle, `pivot_root`, the
I/O ports, and any call of another architecture (32-bit calls on x86-64). It is set
without `no_new_privs`, so `sudo` still works; an agent that is not root sets none, and
the log says so. What the system
does not allow is said in the log of the job (`sandbox: not enforced: …`), and the job
runs anyway; `runix agent status` says what this machine can hold a job to. On a Mac,
`network: none` runs every command of the job under a Seatbelt profile
(`/usr/bin/sandbox-exec`) that refuses the network but the loopback and Unix sockets;
each command starts a process group of its own, and the groups still alive at the end of
the job are stopped, as on Linux where no cgroup can be made. There too, a watcher reads
the processes of these groups every 100 ms: beyond the memory of the job (their
resident memory together) or its processes, they are all stopped, and the log says so
(`sandbox: killed for lack of memory …`, `sandbox: stopped for too many processes …`);
beyond the time of CPU their CPUs allow since the last reading, they are paused
(`SIGSTOP`) until it is made up, then resumed (`SIGCONT`). It is after the fact, where a
cgroup refuses before. A limit of `disk`, on Linux as on a
Mac, is the size of the workspace of the job, measured every second (the blocks its
files take): beyond it, what the job runs is stopped (`sandbox: stopped for lack of
disk …`); what it writes elsewhere is not counted. What the system does not
allow is said in the log.

Between the compatible machines that have room, those under strain come last: a load over
one minute of at least twice their CPUs, or less memory available than the job asks for,
as their agent measured them with its last heartbeat (a measure older than
`--offline-after` says nothing; Windows keeps no load: its agent makes one as the others
do, of the CPUs that work and the programs that wait for one). It only orders them: when all
are under strain, or none says, the rest decides alone, and an idle machine is never
refused a job for it. A machine that already runs a job is refused one that asks for more
memory than it has available (`linux-01: 2 GB of memory available now, the job asks for
8 GB`). In a container, the load is that of the whole machine of the container. The log of
the job says when it decided: `placed on mac-b, the least loaded: load 0.4 on 8 CPUs (mac-a
holds its cache, but is at load 30.1 on 8 CPUs)`.

Then, a job with `cache` goes first to a machine that holds its cache: an agent keeps
the cache of each repository from one job to the next (in `cache/` of its work folder,
out of the fresh clone of each job), and
the server remembers, for 30 days, which machine kept the result of a job; the result
is reused there when the steps and the inputs did not change (`reused from #N`). A
result that had artifacts is not reused by an agent, as they were in the clone. The
cache is shared, too: when such a job passes on a real agent, without artifacts and out
of a fork, the agent sends its result to the server, which keeps it in the database for
30 days (10 000 at most), for each repository, job, system and architecture. Another
agent of the same system and architecture that never ran the job receives it with the
job and reuses it, if its steps and inputs are unchanged, without running it (the log
says `shared cache: the server has the result of run #N of this job, on a machine like
this one`, then `cache hit`); otherwise it runs it and says what changed. The server
keeps what the cache of each job decided (reused, from which run and from which
machine, or what invalidated it), which `runix cache` reports over a period. Then,
a job goes to the machine where it passed the fastest: the server keeps the last 5
times of each job (repository, pipeline, job) on each machine, in the database, and
takes their median. It never waits for such a machine while it is busy, nor once it
asks for no job any more: stopped as it waited for one, it is passed over after 3 seconds,
well before it is taken to be offline (`mac-mini: asks for no job any more (stopped, or
cut off from the server)`). A job no
machine has run yet goes to the one that runs the fewest jobs for its capacity. The log
of the job says why:
`placed on mac-mini, which holds its cache: its result may be reused`, or `placed on
mac-mini, where it passed in 42.0 s (the median of its last runs; timed on 2
machines)`.

Among the jobs of a pipeline that are ready, those that failed the most in their last
10 runs on real machines are handed out first, so that a failure is known sooner; then
the order of the plan. Nothing is skipped for it. The log says it: `handed out first
among the ready jobs: it failed 2 of its last 5 runs`.

Each job gets a fresh clone of its source, made again when the forge fails for a moment
(the log says `asked again in 1 s`; after five new tries, or three when nobody answers,
the job fails) or falls silent (two minutes without a byte, unless the Git of the machine
has its own `http.lowSpeedTime` or `core.sshCommand`), with the plugins of the project in it (`.runix/plugins`); the plugins of the machine are those of the folders of
`RUNIX_PLUGIN_PATH` in the environment of the agent (see
[workflows](workflow.md#plugins)). While the server does not answer, the agent keeps running its jobs and keeps their lines and
results, then delivers them, once, when the server is back. An agent that keeps its
identity also keeps each result the server does not have yet in `queue/` of its working
folder, with its lines and its artifacts: stopped while the server is away, it delivers
them when it starts again, and forgets them once the server has them, or has given the
job to another agent after `--offline-after`.

Nothing is done twice by a request sent again: every request of the API that changes
something takes an `Idempotency-Key`, and the server answers one it has seen with the
answer it gave (`Idempotent-Replayed: true`), refuses the key for another request
(422), and keeps the answers that succeeded a day, in PostgreSQL over a restart (see
[the API](api.md); not where a secret is given or taken). `runix pipeline submit`
sends a key of its own and, when the server cannot be reached, sends the same request
again after 1 s, then 2 s, with that key. A client that goes away before its answer
stops nothing: what it asked is done to its end. A server killed as it takes a pipeline
or a deployment writes it whole, with that key, or not at all: started again, it answers
with what it made, or makes it. A deployment is never there without its pipeline, nor its
pipeline without it: none deploys that the journal does not know. A request that changes
nothing more when it is done twice (a pause, a quota, a team removed, an approval) is done
again. Only for a job retried and for lines typed in the shell of a job does it not know: it
answers the same key with 409 rather than do it twice; look at what is there before sending
it again with a new key.

What a job run on the machine itself (not in a container) can reach of its agent: it
runs as the user of the agent, and reads the files that user reads. It is never given
the variables of RUNIX of the agent (`RUNIX_TOKEN` first: a job has `RUNIX_JOB`,
`RUNIX_WORKSPACE` and the like, those the executor sets); the agent wipes its token
from its own environment as it starts, and, on Linux, no other process of its user may
read its memory, its environment or its open files (`/proc/PID/…` refuses), nor trace
it. What stays within the reach of such a job are the files of that user: the identity
of the agent (`agent.json` in its working folder), the file of the token of an
installed service, the workspaces of the other jobs of the machine.

`runix agent run --isolate` (and `agent install --isolate`), on Linux, keeps its jobs
apart from all that. Each command of a job that runs on the machine itself starts in
namespaces of its own (mounts, processes, and a user namespace when the agent is not
root), made by the program of the agent run again as its launcher:

- the whole machine is read-only for it, but for its workspace;
- what is there of others is empty for it, and its own to write in for as long as the
  job lasts: the folder of the agent (its identity, the results it has not delivered,
  the sources and logs of its other jobs), the home of its user (its keys, its tokens,
  the configuration of its tools), `/etc/runix`, the key of the agent (`RUNIX_TLS_KEY`),
  the temporary folders, `/run`, the data of Docker, containerd, LXD, Incus and libvirt,
  and every socket something listens on at a path of the machine when the job starts
  (Docker, LXD, systemd, the agents of keys, a database: each of them may be a way out. A
  job reaches a database through the network, or declares it in `services:`);
- its toolchains (`toolchains:`) are its own to change: what it writes in them (`npm
  install -g`, Flutter that keeps its cache there) is seen by it alone, and goes with it;
- its other tools are still there, read-only: the folders of the `PATH` of the agent, the
  plugins of the machine, `~/.rustup`. A tool that keeps the rest of
  itself somewhere else in the home (`pipx`) is not: install it for the machine. As they
  are read-only, what installs in them fails (`cargo install`, `rustup component add`,
  a toolchain named by `rust-toolchain.toml` that is not there): install it beforehand,
  use `toolchains:`, or say where in the job (`CARGO_INSTALL_ROOT`);
- its `/dev` holds the usual devices only (and `kvm` or the graphics cards when there
  are some): neither the disks nor the terminal the agent was started from;
- it sees its own processes only, in a `/proc` of its own: not those of the machine,
  through which (`/proc/PID/root`) the files hidden could be reached;
- it has no privilege, even when its agent is root: no capability (as root, only those
  to give its own files to another user, as `tar` or `cp -a` do), none to gain (`sudo`
  does nothing), and a seccomp filter that refuses mounts and namespaces;
- of the environment of its agent it gets `PATH`, `LANG`, the proxies and the like,
  nothing else: `AWS_SECRET_ACCESS_KEY` set for the agent is not given to its jobs.

What it leaves in its home and in `/tmp` is there from one step to the next, and goes
with the job. **What a step leaves running ends with that step**: a server a later step
needs is started in the same `run`, or declared in `services:`. A job that sets no
`resources` is held to 16,384 processes and threads at once.

RUNIX itself, which reads its artifacts, its reports, its kept folders and its plugins,
and checks out into its workspace, follows no link that leads out of it, for a job kept
apart as for a job in a container: the step fails and says so. It reads them once
nothing of the command before is left running.

Its log says `kept apart (namespaces of its own)`. On a Mac, [Seatbelt](#on-a-mac) does it.
Where the machine cannot (Windows, a kernel before 5.12, namespaces forbidden), the agent says why and
does not start, and a job never runs unprotected on an agent that promised it. A job in
a container (`container:`) is apart by its container, which has few of the privileges of
root and reaches no other job (see [workflows](workflow.md#what-a-container-may-do)).

What a job kept apart still shares with the machine: what its user may read outside of
its home (as root: everything root owns outside, `/etc/shadow` included, though it changes
nothing), the network (what listens on its loopback, a server of another job included,
and the abstract sockets of Linux, which have no path to hide: `network: none` or
`restricted` cuts both), and the kernel. For code that is not trusted at
all, also run the agent as a user of its own that is not root, and keep the pipelines of
forks apart (`--isolate-forks`).

A job with `network: restricted` reaches only the hosts it names, and nothing inside:
an address of a private network, of the loopback, link-local (the metadata of a cloud,
`169.254.169.254`) is refused, even when a name it allows resolves to it. The agent, not
the workflow, decides which networks inside its jobs may reach: `RUNIX_INTERNAL_NETWORKS`
in its environment, addresses and networks separated by commas (`10.1.2.0/24,
10.0.0.7`), for an internal registry or mirror (see [workflows](workflow.md#network)).

### On a Mac

macOS has no namespaces: with `--isolate`, each command of a job runs under a profile of
Seatbelt (`sandbox-exec`), the sandbox of the system, which holds whatever it starts:

- it does not see the home of the user (their keys, their documents, `~/Library/Keychains`),
  the folder of the agent, nor what was in the temporary folders before it. The folders of
  the `PATH`, `~/.rustup` and the toolchains of RUNIX are still read there;
- it changes nothing of the machine (`/opt/homebrew`, `/usr/local`, `/Applications`): `brew
  install` fails, install beforehand or use `toolchains:`, which it only reads (`npm install
  -g` fails too);
- it has a `HOME`, a `TMPDIR`, a temporary folder and one of caches of the system of its own
  (those `mktemp`, `xcrun` and Xcode use), removed with it, and writes in `/tmp`: what it
  leaves there is seen by the jobs that run at the same time, not by the next ones. Once no job runs, what came in
  `/tmp` and `/var/tmp` meanwhile and nothing uses is moved to a folder `runix-left-…`
  there, removed three days later: the next job finds these names free. It cannot be told
  from what someone at this Mac put there during a job, which is moved too: give the agent a
  Mac, or a user, of its own;
- `~/Library/Developer` is the only folder of the user it reads (the profiles, the support of
  the devices): Xcode looks there whatever `HOME` says. It writes nothing in it: the
  `xcodebuild` and the `swift` its `PATH` starts with call the real ones, told to keep what
  they build, and their caches, in the home of the job;
- it starts nothing outside of its profile, through `launchctl`, `open` or Apple events,
  and `sudo` does nothing; it neither signals the processes of others nor reads their
  arguments (`ps` does not run). What a step leaves running ends with that step;
- it opens none of the sockets of the machine (Docker, the agents of keys), and reads
  neither the clipboard nor the preferences of the applications;
- the simulators are closed to it: what runs in a simulator runs as the user, out of the
  profile. A Mac that tests the iOS apps of people you know opens them again:

```sh
runix agent run --server https://ci.example.org --isolate --simulators
```

`signing:` works as elsewhere: the job signs with its certificate, and reaches no other
keychain ([workflows](workflow.md#signing-for-apple)).

macOS runs no sandbox inside another: a tool that starts its own is to be told not to.
These two commands tell theirs; one called by its whole path (`/usr/bin/xcodebuild`,
`xcrun swift`) needs `-derivedDataPath`, `--disable-sandbox` and the like in the job itself.
What the job still shares with the Mac is what every program of its user does: the network,
the services of the system, the temporary folders by their whole path, and what is outside of
the home and anybody may read. For code that is not trusted at all, give the agent a user of
its own besides.

### A kernel of their own for its containers

The containers of Docker share the kernel of the machine: a flaw of that kernel is a way
out of them. For the jobs of people you do not know, `--container-runtime NAME` (of
`agent run` and `agent install`) has the containers of the jobs of this agent, services
included, run by another runtime of its Docker:

- `runsc`, [gVisor](https://gvisor.dev/): a kernel written for that, in a program, answers
  the job; that of the machine sees little of it. RUNIX is tested with it: artifacts,
  services, limits;
- one that starts each container in a virtual machine, such as
  [Kata Containers](https://katacontainers.io/) (`io.containerd.kata.v2`), on a machine
  with `/dev/kvm`. RUNIX has not been tried with it.

gVisor keeps to itself what a container writes unless told to share it, and RUNIX would
find no artifact there. So, in `/etc/docker/daemon.json`, then Docker restarted:

```json
{
  "runtimes": {
    "runsc": {
      "path": "/usr/local/bin/runsc",
      "runtimeArgs": ["--overlay2=none", "--file-access=shared"]
    }
  }
}
```

```sh
runix agent run --server https://ci.example.org --container-runtime runsc --isolate --tags strong
```

A job asks for such a machine by its tag (`runner: [linux, strong]`). The agent says why and does not
start when its Docker has no such runtime, or has gVisor without these options; a runtime of
containerd (`io.containerd.…`) is not among those Docker lists, and a job fails where it is
missing. Never is the usual one taken in its place. The log of the job names it:
`container … started from alpine:3 by runsc`.

There, a job of `network: restricted` reaches nothing, not even the hosts it names, and its
log says so: the proxy to them listens on the loopback of the container, which is then in a
kernel of its own.

This is about containers: a job without `container:` still runs on the machine itself,
which `--isolate` keeps it apart from. Name the runtime here even when it is the default one
of your Docker: the resolver Docker gives the containers of a network does not answer a
kernel that is not that of the machine, and it is on seeing this option that RUNIX names the
services to the job itself and gives it the resolvers of the machine.

### A profile of AppArmor for its containers

Where the kernel of a Linux machine has [AppArmor](https://apparmor.net/) (Ubuntu, Debian),
Docker holds each container by its profile `docker-default`. With `--container-apparmor
PROFILE` (of `agent run` and `agent install`), the containers of the jobs of this agent,
services included, are held by yours instead, written for what your jobs do:

```sh
sudo apparmor_parser --replace /etc/apparmor.d/ci-jobs
runix agent run --server https://ci.example.org --container-apparmor ci-jobs
```

The agent says why and does not start where its Docker has no AppArmor, and `unconfined` is
refused. Which profiles are loaded, only root may read: a job whose profile is not there
fails, with what Docker says of it, rather than run under another. The log of the job names
it: `container … started from alpine:3 under the AppArmor profile ci-jobs`. This is about
containers; a job on the machine itself is kept apart from it by `--isolate`.

### A machine in one command

A new machine needs neither Rust nor a copy of `runix`: its server gives it. On any
machine, with a token that may invite, the code for one machine; then, on the new one:

```sh
runix invite create --role runner --expires 1h --server https://ci.example.org
curl -fsSL https://ci.example.org/install | RUNIX_TOKEN=rnxi_… sh
```

On Windows, in PowerShell opened as administrator:

```powershell
$env:RUNIX_TOKEN = 'rnxi_…'; irm https://ci.example.org/install.ps1 | iex
```

The machine needs Git, to clone what its jobs build (without it, none comes there). The
script (`sh`, on Linux and macOS; it needs `curl` or `wget`) takes the `runix` of the
server for the system and the processor of the machine, checks it against the SHA-256 the
server gave, runs it once, puts it in `~/.local/bin` (`/usr/local/bin` for root; elsewhere
with `RUNIX_INSTALL_DIR`), then does `runix agent install --start`, described below
(`--system` too for root on Linux). What is after `sh -s --` goes to it: `| RUNIX_TOKEN=…
sh -s -- --capacity 2 --tags gpu`. Without `RUNIX_TOKEN` it only puts the command there.
Run again after an upgrade of the server, it puts the new `runix` in the place of the
former: `runix agent stop`, then `runix agent start`, and the agent runs it. The SHA-256
comes from the server too: it is its `https://` that says the server is yours. With an
authority of your own, `curl --cacert ca.pem … | RUNIX_TLS_CA=ca.pem sh`.

That of Windows does the same with its `runix.exe`, in `C:\Program Files\RUNIX`
(`%LOCALAPPDATA%\Programs\RUNIX` for who is no administrator and only wants the command).
Its options are given so: `& ([scriptblock]::Create((irm https://…/install.ps1)))
--capacity 2 --tags gpu`.

A server has the program it runs itself. For machines of another system or processor, put
theirs in the folder `programs` of its data (`--data`), named as the system and the
processor are: `runix-linux-aarch64`, `runix-macos-aarch64`, `runix-macos-x86_64`,
`runix-windows-x86_64.exe`, `runix-windows-aarch64.exe`. The script says which there are
when it has none for the machine; a Windows on ARM takes that of x86-64 when there is no
other, and its jobs are then given the toolchains of x86-64.

Each version published on the page of the project (Releases) has these files, ready, with
their `SHA256SUMS`, and `gh attestation verify runix-linux-x86_64 --repo maxlestage/RUNIX`
says which commit and which workflow made one: copy there those of your machines. To start without a server, take the
one of your computer, let it run (`chmod +x runix-macos-aarch64`) and name it `runix` in a
folder of the `PATH`; a Mac asks nothing of a program taken with `curl`.

A program built on a Linux needs at least the glibc of that Linux (one built on Ubuntu 24.04
does not start on Ubuntu 22.04, Debian 12 or RHEL 9), and Alpine has none. One built so runs
on every Linux of its processor, Alpine included (with the packages `musl-tools` and `cmake`
of Debian and Ubuntu); the image of RUNIX already gives such a one to the machines that join
its server:

```text
rustup target add x86_64-unknown-linux-musl
cargo build --release -p runix-cli --target x86_64-unknown-linux-musl
cp target/x86_64-unknown-linux-musl/release/runix DATA/programs/runix-linux-x86_64
```

What is in `programs` for the system of the server is given rather than its own program:
build it again when the server is upgraded (`RUNIX_PROGRAMS` names a second folder of
programs, as the image does with its own). A server runs better from the usual program: this
one answers about a quarter fewer requests a second, and takes more memory; an agent sees no
difference. On an Alpine, the toolchains RUNIX installs that need
glibc (all but Go and Rythme) are refused, which the job says: such a job has an image with
`container:`.

No token is asked for these
addresses: a machine that joins has none, and what is given is the program, nothing the
server holds.

### The service of an agent

```sh
RUNIX_TOKEN=… runix agent install --server https://ci.example.org --capacity 2 --start
runix agent stop
runix agent start
runix agent uninstall
```

`runix agent install` makes the agent a service of its machine, started with it and
again whenever it stops: on Linux, a unit of systemd of the user
(`~/.config/systemd/user/runix-agent.service`; with `--system`, as root, one of the
system in `/etc/systemd/system`), on a Mac a LaunchAgent of launchd
(`~/Library/LaunchAgents/org.runix.agent.plist`, its output in
`~/Library/Logs/runix-agent.log`), in the session of the user, where Xcode and the
simulators are. The service runs this `runix` with the options given, and the `PATH` of
the shell it was installed from (and its `RUNIX_PLUGIN_PATH` and
`RUNIX_INTERNAL_NETWORKS`), so it finds the same tools and plugins. What that shell has of
the network goes with it too: its proxies (`HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`,
`NO_PROXY`, in capitals or not), `RUNIX_TLS_CA`, `RUNIX_TLS_CERT` and `RUNIX_TLS_KEY`, and
the authorities its tools trust (`SSL_CERT_FILE`, `GIT_SSL_CAINFO`, `CURL_CA_BUNDLE`…);
installed again, it has those of the shell then. The command says which it kept, never
what they hold, and refuses a TLS file it cannot read. Its working folder,
where its identity is, is `--work`, or one that lasts: `~/.local/state/runix/agent` on
Linux (`$XDG_STATE_HOME/runix/agent` when that is set), `/var/lib/runix-agent` with
`--system`, `~/.runix/agent` on a Mac, readable by its owner only; an identity left by this
user in the folder an agent has when it is given none (`runix-agent` in the temporary
folder) is moved there. Its name is written too, `--name` or the one the machine has then,
as that of a Mac may change with its network.

A machine registered already (`runix agent register`) is installed without any token, and
none is kept with its service; with the code of an invitation (see [Roles and
tokens](#roles-and-tokens)), it is registered as it is installed, and neither is one kept.
Otherwise the token it is given is kept, never on its
command line: in `~/.config/runix/agent.env` (Linux) or in the property list (macOS),
readable by its owner only. With it, the machine registers again by itself when it changes,
or when a server without a database started again and forgot its agents; without it, it
stays as it was registered (another name, capacity, tag or reservation given then reaches
its server only with a token or a code: the command says so), and such a server refuses it
until it registers again. Without `--start`, it says how to start it (`systemctl
--user enable` then `restart` of `runix-agent.service`, `launchctl bootstrap gui/UID …`); a user
service of Linux runs when the user is logged in, or always after `loginctl
enable-linger`. `runix agent start` and `runix agent stop` start and stop the service
installed (`systemctl start`/`stop`, or `launchctl bootstrap`/`bootout`), which stays
installed and starts again with its machine; what its manager refuses is said, and the
command fails. `runix agent uninstall` stops it and removes its files; its working folder
stays, with its identity: installed again, it is the same agent.

### A Windows machine

`runix agent install`, in a terminal opened as administrator, makes the agent a service of
Windows, `runix-agent`: started with the machine, nobody logged in, and again when it
stops. `runix agent start`, `stop` and `uninstall` are those of an administrator too.

- **Its account** is its own: `NT SERVICE\runix-agent`, which Windows makes with the
  service, without a password. It is no administrator, and its jobs, which run under it,
  read nothing of the users of the machine. The tools they need are installed for the
  machine, not for a user (Rust in `C:\Users\me\.cargo` is out of its reach); the
  service keeps the `PATH` of the terminal it was installed from. To give it a folder:
  `icacls D:\sdk /grant "NT SERVICE\runix-agent:(OI)(CI)RX"`.
- **Its folder** is `C:\ProgramData\RUNIX\agent`, which only the administrators, the system
  and that account open: `work` (its identity, the jobs), `service.json` (what it runs, its
  environment, and its token when one is kept) and `log\agent.log` (what it says; past
  10 MB, it is set aside as `agent.log.1` when the agent starts). A folder given with
  `--work` is opened to the account, and keeps the access it has: made there if it is not.
- **Stopped**, everything it started stops with it, as when its machine stops.
- **Its jobs have no screen**: what needs a desktop (the tests of a graphical interface) needs
  an agent run in the session of a user, `runix agent run`.

### Your own Mac

A Mac of yours becomes a machine of the server in two commands. On any machine, with a token
that may invite (owner, admin), a code for one machine:

```sh
runix invite create --role runner --expires 1h --server https://ci.example.org
```

Then on the Mac, with that code, in a terminal opened from its screen (or, without `runix`
on it yet, [in one command](#a-machine-in-one-command)):

```sh
RUNIX_TOKEN=rnxi_… runix agent install --server https://ci.example.org --name mac-mini --start
runix agent status
```

It is listed (`runix agent list`) and takes the jobs whose `runner` is `macos`; with Xcode, the
pool `mac-native` too. No token is left on it: only its own credential, in `~/.runix/agent`.

- **It stays the same agent**: after a restart, an update of macOS or of Xcode, another
  name or capacity (installed again), it is the one it was, with its history, paused if it
  was. Revoked, it stays out.
- **Its user is logged in**: a LaunchAgent runs in the session of its user, where Xcode, the
  simulators and the keychain are, and only while that session is open. For a Mac that
  starts alone, have its user logged in automatically (System Settings, Users & Groups; not
  offered while FileVault is on). Through SSH, `runix agent install --start` and `runix agent
  start` work while that user is logged in at the screen; otherwise launchd refuses, and the
  command says so.
- **Its sleep**: while its jobs run, the agent holds the Mac awake (`caffeinate -i`, which
  ends with them). It does not keep a laptop whose lid is closed from sleeping, nor wake up
  a Mac that sleeps: without a job, it sleeps as its settings say, its agent is offline, and
  the jobs wait for it. One that serves others is set never to sleep (`sudo pmset -a sleep
  0`).
- **Its architecture**: `arm64` on Apple silicon, `x86_64` on Intel (`runix agent list`). A
  job that needs one says so: `machine: { architecture: arm64 }`.
- **Its Xcode** is the one selected on it (`xcode-select -p`). Open it once after each
  update, or run `sudo xcodebuild -runFirstLaunch`: until its licence is accepted, it
  builds nothing.
- **Its jobs run as its user**: they read what that user reads, unless the agent keeps them
  [apart](#on-a-mac) (`agent install --isolate`): neither your files nor your keychains are
  then seen. On a Mac that is also yours, do it, and reserve it (`--projects acme/app`).

### Behind a firewall

An agent only opens connections, to the address of its server (`--server`): it listens on
no port, and nothing has to be opened towards its machine. Its jobs open those their
workflow needs: the repository, the registries.

Where the way out is a proxy, the agent takes the first set of `ALL_PROXY`, `HTTPS_PROXY`
and `HTTP_PROXY` (or in small letters), for `http://` and `https://` addresses alike:

```sh
export HTTPS_PROXY=http://proxy.example.org:3128
export NO_PROXY=localhost,127.0.0.1,.internal.example.org
RUNIX_TOKEN=rnxi_… runix agent install --server https://ci.example.org --start
```

- `http://` and `https://` proxies (with `USER:PASSWORD@` when they ask for it) and SOCKS
  ones (`socks4://`, `socks5://`, and `socks4a://` or `socks5h://`, where the proxy resolves
  the names: for a machine that resolves none of outside). The proxy must let `CONNECT`
  through to the port of the server.
- `NO_PROXY` holds what is reached without it: names (`git.example.org`), what is under a
  name (`.example.org` or `*.example.org`), or `*` for everything; separated by commas,
  without spaces. A network (`10.0.0.0/8`) is not understood there by the agent: write the
  addresses.
- The service keeps these variables as they are in the shell it is installed from:
  changed, install it again.
- A proxy that reads what goes through it presents certificates of its own: name its
  authority with `RUNIX_TLS_CA` (PEM), for the agent and every `runix` command, and with
  `SSL_CERT_FILE` or `GIT_SSL_CAINFO` for the tools of the jobs. Mutual TLS (`--agent-ca`)
  does not go through such a proxy, nor through one that ends TLS in front of the server:
  the certificate of the agent must reach `runix server` itself.
- An `http://` address that is not of the machine itself is warned about: the credential of
  the agent, the secrets and the results of its jobs would go in the clear.

### Behind a reverse proxy

A proxy in front of the server (for its certificate, its name, a port of 443) hands
everything over to it, and has to let through what a page of the web does not need: large
files, requests that wait, a WebSocket. Each of these does, over HTTPS, tested with an
agent, artifacts, packages, `runix events` and the web interface.

nginx (its default is 1 MB a request, no WebSocket, and answers written whole on its disk
first):

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}
server {
    listen 443 ssl;
    server_name ci.example.org;
    ssl_certificate     /etc/ssl/ci.pem;
    ssl_certificate_key /etc/ssl/ci.key;
    client_max_body_size 0;
    location / {
        proxy_pass http://127.0.0.1:7878;
        proxy_http_version 1.1;
        proxy_request_buffering off;
        proxy_buffering off;
        proxy_read_timeout 1h;
        proxy_send_timeout 1h;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
    }
}
```

HAProxy:

```haproxy
defaults
    mode http
    timeout connect 5s
    timeout client 2m
    timeout server 2m
    timeout tunnel 1h
frontend ci
    bind :443 ssl crt /etc/ssl/ci-and-key.pem
    option forwardfor
    http-request set-header X-Forwarded-Proto https
    default_backend runix
backend runix
    server runix 127.0.0.1:7878
```

Caddy needs nothing more:

```caddyfile
ci.example.org {
    reverse_proxy 127.0.0.1:7878
}
```

Apache (2.4.47 or later, with `mod_ssl`, `mod_headers` and `mod_proxy_http`):

```apache
<VirtualHost *:443>
    ServerName ci.example.org
    SSLEngine on
    SSLCertificateFile /etc/ssl/ci.pem
    SSLCertificateKeyFile /etc/ssl/ci.key
    LimitRequestBody 0
    ProxyPreserveHost On
    ProxyTimeout 3600
    RequestHeader set X-Forwarded-Proto https
    AllowEncodedSlashes NoDecode
    ProxyPass / http://127.0.0.1:7878/ upgrade=websocket nocanon
</VirtualHost>
```

The server is told which proxies it has, by address or network:

```sh
runix server --listen 127.0.0.1:7878 --trusted-proxies 127.0.0.1
```

Who asks is then the last address of `X-Forwarded-For` that is none of these proxies, for
the [limits of each address and the audit trail](#limits-and-audit). Without it, everybody
behind the proxy has its address: one of them who gives twenty wrong tokens locks all the
others out for a minute. The header is believed from these proxies only, and what a client
writes in it itself never is.

An error of the proxy itself is told as such (`413 Request Entity Too Large (said by a
proxy before the server: …)`). With certificates you make yourself, that of the proxy (or
of `--tls-cert`) must not be one of an authority, as `openssl req -x509` alone makes it:
add `-addext basicConstraints=critical,CA:FALSE` and `-addext subjectAltName=DNS:ci.example.org`,
or the agents refuse it (`CaUsedAsEndEntity`).

### Certificates of your own authority

Where a company signs its machines itself, RUNIX trusts them with the bundle that
`SSL_CERT_FILE` names (PEM, as many certificates as needed), as curl and OpenSSL do:

```sh
sudo cp acme-ca.crt /usr/local/share/ca-certificates/ && sudo update-ca-certificates
export SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
runix server --listen 0.0.0.0:7878
```

- The server trusts it for whatever it asks: the forge, the identity provider, the vaults,
  the bucket, the channels of notifications (a mail server by `smtps://` included), the
  collector of its traces, the assistant. Agents and commands trust it for the server
  (`RUNIX_TLS_CA`, when it is set, is for the server alone and wins), another server, the
  downloads of the toolchains, the registries and the advisories.
- It replaces the public authorities: a bundle of your authority alone no longer trusts
  `github.com`. The bundle of the system, as above, holds both.
- One that cannot be read, or that holds no certificate, is said when the server starts and
  by `runix doctor`, and the public authorities are trusted instead.
- Git, which clones the repositories, reads the authorities of the system, or
  `GIT_SSL_CAINFO`; PostgreSQL's is in its address:
  `postgres://runix@db/runix?sslmode=verify-full&sslrootcert=/etc/ssl/acme-ca.pem`.
- A mail server that starts in the clear then turns to TLS (port 587) is
  `smtp://user:password@smtp.example.org:587?tls=required`.

## A cluster of nodes

```sh
runix server --database postgres://runix@db/runix --node a --advertise http://10.0.0.1:7878
runix server --database postgres://runix@db/runix --node b --advertise http://10.0.0.2:7878
runix agent run --server http://10.0.0.1:7878,http://10.0.0.2:7878
```

The node that holds an advisory lock of PostgreSQL leads and serves; the others stand by
(503, saying which node leads) and try to take the lock every half second. When the
leader dies, its connection closes, PostgreSQL releases the lock, and a standby takes
it, loads the state from the database and serves: within seconds, and the jobs that were
running end at their first attempt. A leader whose lock connection stops answering
stops serving: what it still had open (events, logs followed) ends, and it writes, backs
up and deletes nothing more; the node that takes over waits until the other said it
stopped, three seconds at most. One node serves at a time (active/passive). Every node, on standby too,
answers `GET /api/v1/nodes` (who leads, who is there): a `viewer` token is enough to
watch them. The nodes share their
`--data` folder (the artifacts, the files of the registries and the keys), or only the
keys when those files are kept in a bucket; every node is given the same `--bucket` and
the same `--bucket-replica`, in the same order, with their keys.

## Object storage

```sh
export RUNIX_BUCKET_ACCESS_KEY=… RUNIX_BUCKET_SECRET_KEY=…
runix server --bucket https://s3.eu-west-3.amazonaws.com/runix-artifacts --bucket-region eu-west-3
```

With `--bucket`, every artifact file, every deliverable of a release and every file of
the registries (Cargo, npm, Python, RubyGems, NuGet, Maven, generic, containers) is also kept in a
bucket of an S3-compatible object store (Amazon S3, RustFS, SeaweedFS, MinIO, Ceph,
Garage…), addressed by path (`https://HOST[:PORT][/PREFIX]/BUCKET`), its requests signed
with AWS Signature V4. The server checks at start that the bucket exists and that the
keys may use it, and does not start otherwise. A file is in the bucket before the server
says it received it; when it cannot be sent there, it is not kept at all, and the agent
sends it again. `--data/artifacts` is then a cache: a file missing there, or damaged, is
fetched again from the bucket and checked against its SHA-256 on the way; a copy damaged
in the bucket is never served, and a sound one takes its place when there is one (below).
An agent does not send a file the bucket already has, whichever node received it. The collection of files nothing references deletes them
from the bucket too, and `GET /api/v1/health` says whether the bucket answers.

### Replicas

```sh
export RUNIX_BUCKET_ACCESS_KEY=… RUNIX_BUCKET_SECRET_KEY=…
export RUNIX_BUCKET_REPLICA_1_ACCESS_KEY=… RUNIX_BUCKET_REPLICA_1_SECRET_KEY=…
runix server --bucket https://s3.eu-west-3.amazonaws.com/runix-artifacts --bucket-region eu-west-3 --bucket-replica https://s3.example.org/runix-artifacts --bucket-replica-region us-east-1
```

One bucket is one place to lose. `--bucket-replica` (repeatable) names another one, best
in another store, that gets a copy of every file: the artifacts, the deliverables, the
files of the registries, the pieces of the folders the jobs keep and their lists. Each
has its own keys, numbered in the order of the options
(`RUNIX_BUCKET_REPLICA_1_ACCESS_KEY` and `RUNIX_BUCKET_REPLICA_1_SECRET_KEY`, then
`RUNIX_BUCKET_REPLICA_2_…`), and its region: `--bucket-replica-region`, once for all of
them or once for each, `us-east-1` by default. The server, its metrics and its commands
call the places `folder`, `bucket`, `replica-1`, `replica-2`…

- **Receiving.** A file is received once the bucket has it; the replicas are sent it
  right after. While the bucket does not answer, a file is received once a replica has
  it. When no place takes it, it is refused, as without a replica. A file received an
  instant before the bucket is lost for good may be in no replica yet: it is still in
  `--data`.
- **Reading.** From `--data`, else from the bucket, else from a replica: whichever has a
  copy whose digest is right. A place that did not answer the last time is asked last,
  until it answers again. One that hangs is given fifteen seconds to begin its answer
  (a minute or more to take a file) the first time. Then, until it is back, one request at
  a time looks whether it is (five seconds at most, a second apart), and the others go on
  without it at once: to the next place, or to say (503) that it does not answer.
- **Catching up.** A place that did not answer is tried again after a second, then less
  often, every thirty seconds at least. Once it answers, the server lists what each place
  holds, compares it with what it uses, and sends each one what it lacks: from `--data`,
  or from another place. The files a place refuses are tried again and hold no other
  back; `GET /api/v1/health` says why. It does the same when it starts, and every ten
  minutes. Nothing
  depends on what was noted before: a server killed while a replica is behind, or another
  node that takes the lead, sends it the same files. This holds for the bucket as for the
  replicas, and for a new replica, empty, given to a server that has files already.
- **Deleting.** From every place. Only what the server uses is ever sent, so a file
  deleted while a replica was down does not come back from it: the next collection deletes
  it there once the replica answers. The collection waits for the bucket (what it holds is
  not known otherwise), not for the replicas.
- **Starting.** The server does not start when one of the places says it has no such
  bucket or refuses the keys, nor when none answers. When only some do not answer, it
  says so and starts.

A copy damaged or missing in any place is put back from a sound one, checked against its
digest as it is sent: a damaged copy never replaces another. This happens when the file
is read and the copies asked before are not sound, with `runix artifacts check --repair`,
and in the background (below). A copy its place can no longer read is damaged too: a
store whose disk damaged an object answers that it failed, or stops in the middle, rather
than give another content (RustFS says 503). While no other copy is sound, it is asked
twice more, over five seconds, before it is taken for lost.

### Checking and repairing

`runix artifacts check` (an admin) reconciles the store with the database: each file the
pipelines, the releases, the registries and the kept folders reference is read again in
every place and checked against its digest. Those that have no sound copy left are named
with what uses them (`#12 build/dist: bin/app`, `release 1.0.0: dist/app`, `generic
tools@1.0.0/tool.bin`); a copy missing or damaged of a file that has a sound one is named
with its place, as is a place that does not answer; and it fails. A file `--data` merely
lacks, when there is a bucket, is no problem: it is a cache. It also says how many files
nothing references, which the next collection deletes. `--json` for a tool. It reads the
whole store, so it takes as long as that takes: the command waits for the answer, and the
server does it once at a time (a second one is refused with 409 meanwhile; it goes on when
who asked for it is gone).

`runix artifacts check --repair` puts back each of those copies from a sound one, says
which, and fails only for what is left: the files no copy can give back, a place that does
not answer. The folders the jobs keep can be made again: when no copy of one of their
files is sound, the archives that need it are forgotten, its damaged copies deleted, and
the next job sends it again (the job that finds out does its work and sends it itself).

The server does the same by itself, slowly, so that a damaged copy is found while a sound
one is left: every `--store-check-every` (30 days by default, `0` for never), it reads
every copy of every file, `--store-check-rate` bytes a second at most (`10MB` by default;
a small file counts for 64 kB), and repairs what it can. Its log says each copy it put
back. The copies in a place that does not answer then are left for the next time. It goes
on where it was after a restart (`store-check.json` in `--data`). At 10 MB a
second, 30 days are enough for 25 TB, copies counted: raise the rate beyond. Reading a
bucket may be billed by its provider.

A file in use that has no sound copy left raises the alert `files-lost`, which names it
and what uses it, until a sound copy is found again (put back by hand in `--data`, or in a
replica that comes back: it is looked for every ten minutes) or nothing uses it any more.

The packages of those registries are kept as `registry/cargo/NAME/VERSION.crate`,
`registry/npm/NAME/FILE.tgz`, `registry/pypi/FILE`, `registry/rubygems/FILE.gem` and `registry/nuget/FILE.nupkg`: a
package missing from `--data/registry`, or that no longer has there the digest recorded
when it was published (the checksum of the Cargo index, the npm integrity, the SHA-256 of
a Python file, a gem or a NuGet package), is fetched again from the bucket or a replica of it, and refused
when no copy there has it either. The files of the Maven and generic registries
(`registry/maven/PATH`, `registry/generic/PACKAGE/VERSION/FILE`), served as a stream,
are checked against their SHA-256 the first time they are served and whenever their size
or time of change differ, fetched from the bucket when `--data/registry` lacks them or
holds them damaged, and kept and served only once their SHA-256 is the one recorded
(without a bucket, a damaged copy is refused). The blobs and manifests of the container registry
(`registry/oci/blobs/sha256/HEX`) go the same way, checked against their digest; only the
uploads under way stay on the node that receives them.

`/metrics` counts the requests made to the bucket, by operation (`check`, `create`,
`head`, `get`, `put`, `delete`, `list`) and result (`ok`, `missing` when the object is not
there, `error`), in `runix_object_storage_requests_total`, and the bytes sent to it and
received from it in `runix_object_storage_bytes_total{direction="sent"|"received"}`.
`runix_object_storage_up` says whether it answered the last time, and
`runix_object_storage_files_behind` how many files it is known to lack. With a replica,
each of these series says its place (`place="bucket"`, `place="replica-1"`).
`runix_store_copies_checked_total` and `runix_store_copies_repaired_total` count, by
place, the copies read and those put back since the server started; `runix_store_files_lost`
the files in use that have no sound copy left; `runix_store_check_files`,
`runix_store_check_running` and `runix_store_check_completed_timestamp_seconds` say where
the background check is, and when it last read everything.

`GET /api/v1/health` has a check for each: `object storage`, `object storage replica 1`…,
with how many files it is behind; a replica down makes the health `degraded` (503) and
raises the alert `object-storage-replica-1-unhealthy`, a `warning`, as the server goes on
without it; for the bucket, `object-storage-unhealthy` is `critical`.

## Observability

```sh
runix status --server http://127.0.0.1:7878
```

- `GET /metrics` (with a token), in the Prometheus text format: the HTTP requests by
  route, method and status with a histogram of their durations; the agents online and
  offline, real and simulated, their running jobs and capacity, what the machine of each
  has and what its running jobs hold of it (`runix_agent_resource`, by `resource`: `cpus`,
  `memory`, `disk`, `gpus`, and `kind`: `total` as it registered, but for the disk, and
  `reserved`); the jobs by state, the
  pipelines by outcome; how long the jobs ran on their machine, by result and real or
  simulated (`runix_job_duration_seconds`), and the pipelines took, from the queueing
  of their first job to the end of their last, by outcome
  (`runix_pipeline_duration_seconds`): histograms from a second to an hour, from the
  times kept with each job, so a restart loses none; the placements of the scheduler and the time the jobs waited in
  the queue; the uploads of artifacts by result; the deployments; the faults of the lab;
  the jobs ready and how long the oldest has waited (`runix_queue_ready_jobs`,
  `runix_queue_oldest_wait_seconds`); the cache (`runix_cache_jobs` by result: reused
  on its machine, reused from another machine through the shared cache, or missed;
  `runix_cache_saved_seconds`, `runix_cache_shared_entries`); what each registry holds
  (`runix_registry_entries`: cargo, maven, npm, oci, pypi, rubygems, nuget, generic); the
  deliveries of the forges by forge and answer (`runix_webhook_deliveries_total`); with
  `--bucket`, the requests to the bucket by operation and result and the bytes exchanged
  with it (`runix_object_storage_requests_total`, `runix_object_storage_bytes_total`), by
  place with its replicas; the copies of the files checked, repaired and lost (see
  [Object storage](#object-storage)); the
  real jobs running and the quota of each organisation (`runix_organisation_running_jobs`,
  `runix_organisation_quota`); the agents paused; what the server process uses (the
  standard `process_cpu_seconds_total`, `process_resident_memory_bytes`,
  `process_virtual_memory_bytes`, `process_start_time_seconds`, and on Linux
  `process_open_fds`, `process_threads`) and its machine (`runix_system_cpus`,
  `runix_system_memory_bytes` total and available, `runix_system_load` over 1, 5 and
  15 minutes, `runix_data_disk_bytes`: the disk of `--data`, its size
  and what can still be written); what the machine of each agent uses, measured by the
  agent on its machine and sent with each heartbeat (`runix_agent_memory_bytes`,
  `runix_agent_disk_bytes` of the disk it works on, `runix_agent_load`).
- `GET /api/v1/health` checks every service for real: PostgreSQL answers a query, the
  artifact store writes a file and reads it back, the disk of `--data` has room (down
  below 1 % or 100 MB free, whichever is larger), the key of the secrets opens, the
  agents online (and paused); the queue (down when jobs are ready and no machine takes
  any: none online, or all paused), the scheduler (every ready job placed again, timed),
  the cache (what it reused and missed, the results shared), the registries (what each
  holds), the webhooks (enabled or not, the last delivery and its answer; down when the
  server could not handle it); 503 when a service is down.
- `GET /api/v1/alerts`: a service down, a file in use with no sound copy left (`files-lost`), the last automatic backup failed or too old, jobs waiting with no agent online, jobs no
  online machine can run, the disk of an agent online nearly full (`agent-disk-full`:
  below 1 % or 500 MB free), its clock wrong (`agent-clock-wrong`), most of the last pipelines failed, faults in force.
  What the server finds wrong all along, and the rules of one's own: see
  [Alerts](#alerts).
- `runix status` shows both, and exits with 1 when a service is down or an alert is
  critical.
- **Logs**: the server writes its log on the standard error, as text or, with
  `--log-format json`, one JSON object a line (`timestamp` in UTC, `level`, `target`,
  `message` and the fields), for a collector to read. Every request is in it by its
  route, never its path (which may hold a code or a name): `method`, `route`, `status`,
  `millis`, at `info`; the traffic of the agents about their jobs and the calls of the
  monitoring (`/metrics`, `/api/v1/health`) at `debug`; a request the server failed at
  `error`. The publications of the registries and releases, the cluster changing
  leader and the expiry of artifacts are at `info`, what could not be sent (a status
  to a forge, a trace) at `warn`, what could not be written to the database at
  `error`. `--log-level` (or `RUNIX_LOG`) says what is kept: a level, or directives
  (`info,runix::http=warn`). The server also keeps its last 1000 events, as they
  were kept: `runix server logs` (`--level warning`, `--timestamps`, `--json`), the
  page of the server linked from the home page, or `GET /api/v1/system/log`, for an
  admin, with no access to the machine. `--log-file server.log` writes it in a file
  instead of the standard error: once it holds `--log-rotate` (100 MB) it becomes
  `server.log.1`, the one before `server.log.2`…, and beyond `--log-keep` (9) the oldest
  is deleted. An event is never cut between two files.
- **Traces**: with `--otlp-endpoint http://collector:4318` (or the standard
  `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` / `OTEL_EXPORTER_OTLP_ENDPOINT`), each pipeline
  that ends is sent to an OpenTelemetry collector over OTLP/HTTP (JSON): one trace, its
  root span the pipeline (`service.name` `runix`, its id, repository, revision, branch,
  outcome) and a child span per job, from when it was queued to its end (its result,
  agent, attempts, time in the queue, real or simulated); failures have the error
  status. `runix_traces_total` counts what was sent and what failed.

```sh
runix server --otlp-endpoint http://localhost:4318
```

### Alerts

```sh
runix alerts --server http://127.0.0.1:7878
runix alerts --all --server http://127.0.0.1:7878
runix alerts --acknowledge 12 --note "adding a machine" --server http://127.0.0.1:7878
```

The server looks at what is wrong every 30 seconds, though nobody asks it anything. What
lasts for a minute is raised: numbered, written in its log, told to the channels
(`alert`, below), shown on the page `/alerts` and by `runix alerts`, with since when. It
is over once it was gone for a minute, and the channels are told how long it lasted. The
last 500 are kept, over a restart too with a database. `--acknowledge` (or the button of
the page) says who is on it; it takes the `deploy` permission, as an incident does.
`runix alerts` exits with 1 while one that is not over is critical.

The rules built in are those of `GET /api/v1/alerts` above. `alerts:` in the file of
`--notify` sets the times, leaves some of them out, and adds rules on anything `/metrics`
gives:

```yaml
alerts:
  every: 30s
  for: 1m
  ignore: [lab-faults]
  rules:
    - name: queue-slow
      metric: runix_queue_oldest_wait_seconds
      above: 600
      for: 5m
      severity: critical
      summary: the jobs wait for more than ten minutes
    - name: agent-memory-low
      metric: runix_agent_memory_bytes
      labels: { kind: available }
      below: 1000000000
    - name: hooks-refused
      metric: runix_webhook_deliveries_total
      labels: { status: "401" }
      rises: 10
      within: 10m
```

A rule has a metric, the labels its series must have, and one of `above`, `below`, or
`rises` (by more than that) `within` a time. Each series is looked at on its own (an
agent low on memory is not hidden by the others), and the alert names those that are
wrong, with their values. `severity` is `critical`, `warning` (the default) or `info`: an
`info` alert is kept and shown, not told to the channels. A rule on a metric the server
does not give is an alert itself (`rule-without-metric`), so that a wrong name is not
taken for all being well.

## Notifications

`runix server --notify notify.yml` sends what matters where people already are:

```yaml
stuck_after: 10m
slow_after: 1h
slower_than_usual: 3
channels:
  - kind: slack
    url: https://hooks.slack.com/services/T000/B000/XXXX
    branches: [main, "release/*"]
  - kind: discord
    url: https://discord.com/api/webhooks/1/abc
    events: [failed]
    pipelines: [main]
  - kind: teams
    url: https://example.webhook.office.com/workflows/abc
    events: [deployment]
    environments: [production]
  - kind: matrix
    url: https://matrix.example.org
    room: "!abc:example.org"
    token: "access token of the account that writes"
  - kind: email
    url: smtps://ci%40example.org:password@smtp.example.org
    from: RUNIX <ci@example.org>
    to: [team@example.org]
    events: [failed, stuck]
  - kind: slack
    url: https://hooks.slack.com/services/T000/B000/YYYY
    digest: weekly
  - kind: webhook
    url: https://example.org/runix-events
    events: [failed, passed, cancelled, approval, deployment, security, stuck, slow, runner, quota, incident, alert]
  - kind: plugin
    plugin: pager@1
    events: [failed, stuck]
    with:
      team: infra
```

The server keeps the last 200 events it noticed, whether or not it has channels: the
page `/notifications` of the web interface and `GET /api/v1/notifications` show them,
the newest first (a token limited to some projects sees those of their pipelines only).

Events: `failed`, `passed`, `cancelled` (a pipeline that ended), `approval` (a job waits
for one), `deployment` (a deployment succeeded or failed, rollbacks included),
`security` (a credential found in a log or an artifact; a package of a published release
declared malicious or vulnerable since), `stuck` (a job no online
machine can run, for `stuck_after`, 10 minutes by default), `slow` (a job that runs for
`slow_after`, an hour by default, or for `slower_than_usual` times, 3 by default, what it
usually takes and a minute more: the median of its last runs that passed, once there are
three; 0 for never), both checked even when nobody asks anything,
`runner` (an agent went offline, not heard from for `--offline-after`, with when it was
last heard from and how long it had been online; or came back, with how long it was
away; a link to its page), `quota` (a pipeline whose jobs wait for the quota of its
organisation, told once for the pipeline with the jobs held; such a job is not
`stuck`), `incident` (an incident of an environment: opened by a failed deployment,
with its reason; acknowledged, then resolved, each with who and the note given), `alert`
(an [alert](#alerts) raised, acknowledged or over; not those told as `security` or
`stuck` already); all
but `passed`, `cancelled` and `quota` when a channel does not say. A channel with `digest: daily` (or
`weekly`) gets instead, once a day or a week, a summary of the period: the pipelines
that ended (passed, failed, cancelled, and which failed), the deployments, the jobs
that wait for an approval. Each kind
gets its format (Slack and Discord messages, a Teams Adaptive Card for a Workflows
webhook, a Matrix message, an email over SMTP or SMTPS, a JSON document for a webhook),
with a link to the pipeline (`--public-url`), each event once, in the order they
happened, whatever the other channels do. A pipeline whose job is run again by hand, or
approved, after it ended tells how it ends then too. What a channel does not take because it cannot
be reached or is down (408, 429, a 5xx, a passing refusal of the mail server) is sent
again, after a second, then two, a minute at the most (or what its `Retry-After` says),
for an hour; what it refuses otherwise is lost, and written in the log of the server.
`/metrics` counts them (`runix_notifications_total` by channel, `sent`, `lost` and
`again`; `runix_notifications_waiting`). With a database, those on their way when the
server stops, or is killed, go when it starts again, unless they are more than a day old
(a webhook gets the same `webhook-id`: one that was taken just before may come twice);
the digests keep their day, and the page its last events. Without one, they are lost.

### On a phone, or a computer

Whoever signs in to the web interface can be told by their browser, the page closed or
not: on the page `/notifications`, "Notify this device", ticking what it is told of (the
events above). A message shows the title and the text of the event; touching it opens
its page, where a job is approved, after signing in if need be. The pages command too what
the role of their reader allows: a pipeline is paused, resumed or cancelled, a version
deployed, an environment rolled back or locked (`/environments`), an incident taken, then
resolved. The interface installs
as an application (the menu of the browser, "Install" or "Add to Home screen"); on an
iPhone or an iPad that comes first, the browser takes no notifications otherwise.

- The server has to be reached over HTTPS (or on `localhost`): browsers refuse otherwise.
- A device is told what its owner may see, as long as they may: those of their projects
  for a token limited to some, nothing more once the token is revoked or expired, once
  signed out on that device, or 30 days after it was last on that page for someone who
  signed in with an identity provider. The page shows one's devices, and forgets one that
  was lost (20 a person at the most).
- The messages go through the push service of the browser (Google, Mozilla, Apple or
  Microsoft: the server needs to reach `fcm.googleapis.com`, `*.push.services.mozilla.com`,
  `*.push.apple.com` or `*.notify.windows.com` over HTTPS), encrypted for the browser
  alone (RFC 8291): the service knows when, and whether it is urgent, not what nor of
  which pipeline. No other address is ever called. A
  service of one's own is named in `notify.yml`, with `push_services: ["https://push.example.org"]`.

- What a service that is down does not take is sent again for an hour; a browser that is
  no more is forgotten. `/metrics` counts them (`runix_devices`,
  `runix_device_messages_total`, `runix_device_messages_waiting`). The devices are in the
  database; a message on its way when the server stops is lost, the page has the event.
- The server signs with a key made from `signing.key` (in `--data`): replaced, the devices
  are asked again, each at the next visit of its page.

A webhook may send a document of its own, for a tool that expects its own words, with
the headers it wants, signed:

```yaml
channels:
  - kind: webhook
    url: https://tickets.example.org/api/issues
    events: [failed, incident]
    headers:
      Authorization: Bearer abc
    secret: whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw
    body:
      summary: "CI: {{title}}"
      description: "{{text}}"
      link: "{{link}}"
      labels: [ci]
```

In the texts of `body`, `{{event}}`, `{{title}}`, `{{text}}`, `{{link}}`,
`{{pipeline}}`, `{{branch}}` and `{{environment}}` are what the notification says; a text
that is one of them alone is `null` when there is none. A `body` that is a text is sent
as `text/plain`. Each webhook has the headers `webhook-id`, the same when it is sent
again, and `webhook-timestamp`; with a `secret` (`echo whsec_$(openssl rand -base64 32)`
makes one), `webhook-signature` too, as [Standard
Webhooks](https://www.standardwebhooks.com) has it: its libraries check it.

A channel of kind `plugin` sends them where RUNIX has no channel of its own: it runs a
[plugin](workflow.md#plugins) of the machine of the server, found in the folders of
`RUNIX_PLUGIN_PATH` when the server starts (it does not start without it, nor with an
input the plugin does not take). Its command runs in its folder with the notification
as JSON on its standard input (the document of a webhook) and as `RUNIX_EVENT`,
`RUNIX_TITLE`, `RUNIX_TEXT`, `RUNIX_LINK`, `RUNIX_PIPELINE`, `RUNIX_BRANCH` and
`RUNIX_ENVIRONMENT`, its inputs as `RUNIX_INPUT_*`; it has 30 seconds, and a plugin
that fails (its last line of error is logged) stops no other channel.

## Private repositories

`runix server --git-credentials git.yml` opens the private repositories over HTTPS or
SSH:

```yaml
credentials:
  - url: https://git.example.org/acme/
    username: x-access-token
    token_env: RUNIX_GIT_ACME_TOKEN
  - url: git@git.example.org:team/        # or ssh://git@git.example.org/team/
    ssh_key_env: RUNIX_GIT_TEAM_KEY       # a private key: a deploy key of the forge
    known_hosts_env: RUNIX_GIT_HOSTS      # the keys of the hosts (ssh-keyscan HOST)
```

Each credential opens the repositories whose address starts with its `url` (the
longest that matches), with a username and a token read from the variable it names
when the server starts (it does not start without it): GitHub takes `x-access-token`
and a token, GitLab `oauth2`, Bitbucket `x-token-auth`, Gitea and Forgejo the name of
the user. The server reads the workflow of such a repository with it, and gives it to
each job of its pipelines for its clone, never to a pull request from a fork: the server
then fetches the commit itself and gives its jobs the source, without the credential. A
fork it cannot read (somebody else's, private) is read in the repository the pull request
targets, where GitHub, GitLab, Gitea and Forgejo keep its commit: a credential for that one
is enough, and its jobs then get that commit, the branch it targets and no other. The files
such a repository keeps in Git LFS stay pointers. Git gets
it as an HTTP header for that `url` only, through its environment: it is never on a
command line, nor written in the clone, and it is masked in the logs. Over SSH
(`git@host:…`, `ssh://…`), a credential is a private key, a deploy key the forge gives
read access with, and the keys of the hosts it may be given to, as `known_hosts` lists
them: for as long as Git runs, both are written in a folder of their own, readable by
its user alone, then removed, and `ssh` uses that key only, with those hosts only
(`StrictHostKeyChecking=yes`): a host whose key is not among them is refused (`Host key
verification failed`), never trusted on first sight. The lines of the key are masked in
the logs. A key may be given on one line, its line breaks written `\n`. Repositories
over SSH that no credential covers are opened by the SSH keys of the server and of the
agents, as Git always does. `runix server install -- --git-credentials
/etc/runix/git.yml` takes the path from `/`, and keeps the tokens and keys with the
other secrets of the service.

## Submodules and Git LFS

The jobs of a repository have its submodules, and theirs, each at the commit it names;
the log of the job says which. One of the same host written over SSH
(`git@git.example.org:acme/lib.git`) in a repository cloned over HTTPS is asked for over
HTTPS too, with the credential of the repository when its `url` covers it: no credential
but that one is ever used for a submodule. One that cannot be fetched fails the job; one
its repository marks `update = none` in `.gitmodules` is left empty, as Git does.

The address of a submodule is chosen by whoever writes the repository. A pull request
from a fork gets those of the host of its repository alone, and only what anyone may read
there: Git is not told what the user of the agent has of their own (configuration,
helpers of credentials, `.netrc`). With any other, its job fails, and the other host is
never asked.

The files a repository keeps in Git LFS are fetched when the agent's machine has
`git-lfs` (`git lfs install` need not have been run there). Without it, the jobs get their
pointers, and their log warns.

## Federation

`runix server --peers peers.yml` declares the other RUNIX that the `federate` steps of
its pipelines may run pipelines on (see [workflows](workflow.md#federation)):

```yaml
peers:
  - name: lab-eu
    url: https://ci-eu.example.org
    token_env: RUNIX_PEER_LAB_EU_TOKEN
    repositories: ["https://git.example.org/acme/*"]
```

Each peer has a name (lowercase letters, digits and `-`), its address, the variable its
token is read from when the server starts (a token created on the peer, `runix token
create`, whose role there is all it may do: `developer` to run pipelines) and the
patterns of the repositories whose jobs may use it (`*` for any part). A server that
lacks a token does not start. A job gets the address and the token of a peer only when
one of its steps names it and its repository is one the peer is declared for, never for
a fork; the token is masked in its log. `runix server install -- --peers
/etc/runix/peers.yml` takes the path from `/`, and keeps the tokens of the peers with the
other secrets of the service.

## The assistant (optional)

RUNIX never needs a model to work. A server can be given one to explain why a job
failed, to sum up a pipeline, a pull request or a release, and to write workflows: a
local model server, or a provider, through the chat completions protocol
they speak (`POST {url}/chat/completions`).

```sh
runix server --assistant-url http://127.0.0.1:11434/v1 --assistant-model qwen2.5-coder
RUNIX_ASSISTANT_KEY=… runix server --assistant-url https://models.example.org/v1 --assistant-model m
runix server --assistant-url http://127.0.0.1:11434/v1 --assistant-model qwen2.5-coder --assistant-about failures,pipelines,releases,workflows
runix job explain 12 test --server https://ci.example.org
```

Asking needs the `run` permission: it sends something to the model of the server, and
has it work. The pages of a failed job, of a pipeline that ended and of a release have a
button for it, that says what is sent.

What it may be asked about is the policy of the server (`--assistant-about`), and nothing
of the rest is ever sent to it: `failures` alone unless it is told otherwise, then
`pipelines`, `releases` and `workflows`.

**Why a job failed** (`failures`). It is sent the pipeline, the job, where it runs, its failed step and the last 60 lines of its log (`--assistant-lines`), with the
values of the secrets given to the job masked; the whole log only with
`--assistant-full-logs`. It never gets a secret, an artifact or another job. Only a
job that failed or ran out of time is explained.

**A pipeline, a pull request** (`pipelines`), once it ended. It is sent what the comment
of a pull request says (the jobs, how long they took, the failed tests, the coverage, what
it changes, what the analyses found), why each job that did not pass did not and in how
many of the last runs it failed, what its caches did, and the advice of `runix advise`;
the values of the secrets of its jobs masked, and never a line of a log.

**A release** (`releases`). It is sent its notes, the names and sizes of its files, how
many packages it is made of and their known vulnerabilities, against the release before it.

`--sent` prints what the model was sent, whole:

```sh
runix pipeline summary 12 --sent --server https://ci.example.org
runix release summary 1.2.0 --server https://ci.example.org
```

**A workflow** (`workflows`), new or changed. It is sent what is asked, the workflow to
change if there is one, and the keys RUNIX reads. The server reads what it writes as any
workflow, sends it its problems back, asks three times at most, and gives only one that is
valid. Nothing is started, nor written in the repository: the command prints it, to be read
first.

```sh
runix pipeline write "test on stable and beta, then keep the binary" --server https://ci.example.org > pipeline.yml
runix pipeline write "add a job that checks the format" --from .runix/pipeline.yml --server https://ci.example.org
```

"Write a workflow", in the web interface, does the same without a terminal: what it wrote
is there to be copied, or changed again.

Without an assistant the server says so (404), a subject left out of its policy is refused
(403), and an assistant that refuses or does not answer is reported (502). A summary is
what a model says: it may be wrong, and what RUNIX decides never depends on it.

## Credentials in the logs and the artifacts

A line of a job's log that holds the credential of a known service (the rules of
`runix leaks`) is kept with it replaced by `[redacted: RULE]`, followed by a line that
says so; `GET /api/v1/alerts` raises `secrets-in-logs` with the jobs concerned: such a
credential is to be revoked. (The secrets a job was given are masked anyway.) The text
files of an artifact (up to 5 MB each) are checked when it is received: what is found is
kept with the artifact (`PATH:LINE RULE` and the first characters, never the
credential), said in the log, and raised by the `secrets-in-artifacts` alert. So is where
such a file holds a secret its job was given (from 8 characters), in any of the forms
masked in a log.

## Release policies

```sh
runix server --require-sbom --block-vulnerabilities critical --block-leaks
```

A release finds its SBOM among the files of its pipeline's artifacts (the first JSON
file that is a CycloneDX or SPDX document: `runix sbom` writes one), and its signature
covers it. When there are several, the policies judge them all. With `--require-sbom`, a
release without one is not published, nor one whose SBOM lists nothing without saying
which lockfiles it was made from (`runix sbom` says it). With
`--block-vulnerabilities LEVEL` (`critical`, `high`, `medium`, `low`), its packages are
checked against OSV when it is published, and a known vulnerability at or above that
level stops it, named in the refusal; a package known to be malicious stops it at any
level, and a vulnerability nobody rated at `low`. When OSV cannot be asked, nothing is
published (`--osv` sets the API); the comment of a pull request says how many packages it
does not cover. With `--block-leaks`, a release whose files hold a credential
is not published.

None of these policies is on by default: until one is asked for, a release is published
whatever its packages are, malicious ones included.

```sh
runix release show 1.2.0 --server http://127.0.0.1:7878
runix release list --package pkg:npm/chalk@5.6.1 --server http://127.0.0.1:7878
runix server --block-vulnerabilities critical --recheck-every 12h
```

An SBOM says what a job wrote. When a release is made, the server also reads the
lockfiles of its commit itself, in the repository, as Git objects: nothing is checked out,
a link is not followed, and at most 500 lockfiles of 32 MB (128 MB together) are read
within a minute. `runix release show` and the page of the release say how many packages they lock,
the lockfiles that were not read, how many packages have no checksum, and those that are
not in the SBOM. A malicious package found there stops the release under
`--block-vulnerabilities`, even when its SBOM does not name it; a vulnerability found only
there does not, since a repository may hold several applications. A release without an SBOM
is given one (`attached/sbom.cdx.json`) when at least one lockfile was read and none was
left out. When the repository cannot be read, the release is made all the same and says so.

A package may be declared malicious after a release was published. Under
`--block-vulnerabilities`, the releases that run in an environment, and those published
for less than 90 days, are checked against OSV again every day (`--recheck-every`; in a
cluster, by the leader). What the policy refuses is told once to the channels that take `security`,
with the environments where the release runs. A release that holds a malicious package
is not deployed any more; going back to it is let through, said in the reason of the
deployment, and opens an incident. When OSV does not answer, its last answer stays, with
its date, shown as old after two days. `runix release list --package` names the releases that hold a
package, at one version or at any, and where they run.

```sh
runix policy except GHSA-xvch-5gv4-984h --until 2027-01-31 --reason "not reachable" --server http://127.0.0.1:7878
runix policy except GHSA-xvch-5gv4-984h --remove --server http://127.0.0.1:7878
```

An exception accepts one vulnerability until a day, included (UTC): the policy lets it
through until then and stops it again the day after. The release still shows it. A
malicious package is accepted by its `MAL-` id only. `runix vulns --except ID=DATE` does
the same in a pipeline.

```sh
runix server --allow-licenses MIT,Apache-2.0,BSD-3-Clause --deny-licenses GPL-3.0-only,AGPL-3.0-only
```

The licences of its packages are those its SBOM declares (`runix sbom --licenses` writes
them: a CycloneDX `expression`, `id` or `name`, an SPDX `licenseDeclared`). With
`--allow-licenses`, each package needs one of them (one side of an `OR` is enough, every
side of an `AND`), and a package without a licence is refused; with `--deny-licenses`,
none may be one of those. The release is not published, and each package refused is
named with its licence (`pkg:npm/gpl-thing@1.0.0 (GPL-3.0-only: not allowed)`). Either
list needs an SBOM, as `--require-sbom` does. They take SPDX ids, never expressions.

```sh
runix server --min-tests 25 --min-coverage 80
```

The thresholds of the tests: with `--min-tests N`, the jobs of its pipeline reported at
least N passing tests (`tests:` steps; skipped and failed ones do not count); with
`--min-coverage PERCENT`, they covered that share of their lines, all their reports
together (`coverage:` steps; a line counts once, and is covered when a job covered it), and
a pipeline without a coverage report is refused. The
refusal says how many tests passed, or how many lines were covered (`pipeline #12
covered 70.0% of its lines (7 of 10), below the 80% required`).

```sh
runix server --block-findings high
```

With `--block-findings LEVEL` (`critical`, `high`, `medium`, `low`), the analysis of its code
(the [`sarif:` steps](workflow.md#analysis-of-the-code) of its pipeline) found nothing at that
level or above, and a pipeline without any analysis is refused. The refusal names the first
five (`pipeline #12 has 2 findings in its code at or above medium: high no-eval
(src/run.py:4), medium shell`).

These policies (the licences and the thresholds too, `0` to turn one off; those of the runners), `--require-signed-artifacts`, `--isolate-forks`, `--approve-forks` and `--public-badges`
change while the server runs, at once:

```sh
runix policy list --server http://127.0.0.1:7878
runix policy set --require-sbom on --block-vulnerabilities high --server http://127.0.0.1:7878
runix policy set --block-vulnerabilities off --public-badges on --server http://127.0.0.1:7878
runix policy set --allow-licenses MIT,Apache-2.0 --deny-licenses none --server http://127.0.0.1:7878
```

Any token reads them (`GET /api/v1/policies`); changing them (`PUT /api/v1/policies`)
needs the `policies` permission (owner, admin, security-admin), and those not named stay
as they are; a value a policy cannot hold changes none. A policy changed is kept in
PostgreSQL and wins over the options of the server when it starts again; the audit trail
keeps each change, who made it and what changed (`policy.set`, `policies
block_vulnerabilities=high, public_badges=true`).

## Signed artifacts

```sh
runix server --require-signed-artifacts
runix artifacts verify --pipeline 12 --job build --artifact dist --key server.pub dist/app --server http://127.0.0.1:7878
```

The server signs every artifact it receives, with the key it signs the releases with
(Ed25519, `runix release key`): the repository, the commit, the pipeline and the job it
comes from, its name, when it was received, and each of its files with its SHA-256 and
its size; what an agent says of a signature is never taken. `runix artifacts verify`
checks that signature against a key you keep, and that the files given are files of the
artifact, byte for byte (exit code 1 otherwise). With `--require-signed-artifacts`, an
artifact is served, and a release that holds it published, only when its signature still
holds: one kept before signatures, or changed in the database since, is refused (409),
and the refusal says which.

## Artifacts compressed on their way

The files of the artifacts travel compressed when that makes them smaller: an agent
sends a file as gzip when it is 1 KiB at least and the gzip of its first 64 KiB is a
tenth smaller at least (a log, a report, a bundle of text), and as it is otherwise (an
image, an archive, a binary already compressed). The server inflates it as it arrives,
checks its SHA-256 and the largest size it takes on what it inflates to, and keeps it
as it is. The log of the job says what went: the files the server did not have yet,
their size, and the bytes sent when fewer (`… new, … sent compressed`). A download is compressed the same
way for a client that takes gzip (`Accept-Encoding`); its `X-Checksum-Sha256` is that
of the file.

## Other hashes of the artifacts

```sh
runix server --artifact-hashes sha512,blake3
```

Beside its SHA-256, each file of an artifact gets the hashes the policy names: `sha512`,
`sha3-256`, `blake3`. The server computes them from the bytes it holds, when the job
ends (never what the agent says), and the log of the job says so. They are given with
each file (`hashes` in the API, `runix artifacts list --json`), in the headers of its
download (`X-Checksum-Sha512`, `X-Checksum-Sha3-256`, `X-Checksum-Blake3`) and in the
archives of the pipeline (`SHA512SUMS`, `SHA3-256SUMS`, `B3SUMS`, as `sha512sum`,
`sha3sum -a 256` and `b3sum` read them). `runix artifacts download` and `runix artifacts
archive` check every file against them too. The signature of an artifact still covers
its SHA-256; the option is set when the server starts.

## Roles and tokens

The tokens given to `runix server` (`--token`, `RUNIX_TOKEN`) are owner tokens. For
everyone and everything else, make a named token with the role it needs: `owner`,
`admin`, `maintainer`, `developer`, `viewer`, `runner-admin` (registers and
manages agents), `security-admin` (the audit trail, the secrets and the security
policies) or `runner` (registers agents, and nothing else, not even reading); see [the API](api.md) for what each
may do. An owner makes tokens of any role, an admin of the roles below admin. A token is
shown once, kept as its SHA-256 only (in PostgreSQL when there is one, so it outlives a
restart), and refused once revoked or expired. What was opened with it ends with it: its
web sessions at once, a stream of events or a log followed within seconds.

A token can be limited to projects, the paths of their repositories as the sources of
their pipelines name them (`https://github.com/acme/app.git` and
`git@github.com:acme/app` are `acme/app`): `--projects acme/app,acme/*` (`owner/*` for
every repository of an owner). Its role then holds only for the pipelines of these
projects: it lists them alone, reads, cancels, replays or debugs them as its role allows,
submits pipelines of these projects only, and in the web interface sees theirs only. Of
the secrets, it lists those of its projects, and sets or removes them if its role allows
(`security-admin --projects 'acme/*'` keeps the secrets of acme alone). What belongs to
every project (environments, releases, registries, tokens, the audit trail…) is
refused to it whatever its role (403, naming its projects). With the role
`runner-admin` or `runner`, it registers only agents reserved to its projects (`runix agent run
--projects acme/app`, some of its projects or all): another would take the jobs of
everybody, with their code and their secrets.

An organisation so manages its own machines: `runix token create acme-machines --role
runner-admin --projects 'acme/*'` makes a token that lists the machines reserved to acme,
reads their log, sets them, puts them in its own groups, pauses, resumes and revokes them,
from the command line and the web interface. The machines and the groups of others, and the
shared machines, are not there for it, and it can neither open a machine of its own to
others nor take it out of its reservation. `runix org list` tells it of its organisation
alone, with its machines and its quota.

The page `/organisations` of the web interface shows the organisations, what runs for each
out of its quota, its projects and its machines. There an owner or an admin changes the
quota, sees who reaches the projects of the organisation, with which role and until when,
revokes a token (for every project it had, elsewhere too), and invites someone to some of
its projects: the code is shown once. What each may give or revoke is what the command
line lets them, and it is written in the audit trail the same way.

A replay is held to the role of whoever asks for it: the manual jobs approved in the
original run again when they may `approve`, and wait for an approval otherwise.

To give someone a token without ever holding it, invite them: `runix invite create --role
developer --projects 'acme/*'` prints a code (`rnxi_…`), to hand over, that lasts 7 days
(`--expires`); the person invited runs `runix invite accept --name alice` with the code in
`RUNIX_INVITATION`, without any token, and gets a named token of that role and those
projects, made by whoever invited them, shown to them alone. A code is taken once; the
server keeps its SHA-256 only (in PostgreSQL when there is one), and a code that is
unknown, taken, revoked or expired is a failed authentication (401, counted with the
others). An admin invites to the roles below its own, as it makes tokens; `runix invite
list` says which invitations are open, taken (and by which token) or revoked, and `runix
invite revoke ID` closes one.

A machine is enrolled the same way: `runix invite create --role runner --expires 1h`, then,
on that machine, `RUNIX_TOKEN=rnxi_… runix agent install --server … --start` (or `runix agent
register`). The code registers one agent, once, which is the one it is taken by, and gives
nothing else; no token is ever on the machine. When the answer is lost on its way, the code
may be used up all the same: make another one. (`runix invite accept` makes a named token
of the role `runner` of it instead, which registers as many machines as wanted.)

A team is a role and its projects that its members take: `runix team set backend --role
developer --projects 'acme/api'`, then `runix token create alice --team backend` (or
`runix invite create --team backend`), a token with no role nor projects of its own. When
the team changes (`runix team set backend --role maintainer --projects 'acme/*'`), all its
members change at once, and their web sessions end so that none keeps the role it had;
when it is removed (`runix team delete backend`), their tokens are refused from then on.
Who changes or removes a team must be able to give the role it had and the one it gets,
as for a token. `runix team list` says the members of each team.

A project is made from its repository: `runix project create
https://github.com/acme/app.git` (an owner or an admin), named by the path of the
repository, `acme/app`, the name that tokens, teams and secrets are restricted to.
Whatever the address of the repository (`git@github.com:acme/app`), it is made once. It
is then in its organisation (`runix org list`) before its first pipeline, and `runix
project list` says the pipelines of each one; a token limited to some projects sees
theirs only, and makes or removes no other. `runix project delete acme/app` removes it,
not its pipelines. The projects are kept in PostgreSQL, and each one made or removed is in
the audit trail (`project.create`, `project.delete`).

### Debugging a job

`runix job debug 12 test --server …` runs the job `test` of pipeline 12 again, as
Travis CI's debug mode does: alone, in a new pipeline at the same commit, on a machine
that can run it, with its environment, its secrets, its container and its services. Its
`checkout` steps done, a shell opens in its workspace instead of its other steps, each
of which is written in `$RUNIX_STEPS` (`sh $RUNIX_STEPS/2.sh` runs step 2). What is
typed goes to the server, which hands it to the agent of the job, one command a line (a
line that is not a whole command is said, and the shell stays open); what the shell
prints is the log of the job, secrets masked, and comes back to the terminal. Ctrl-D (the
end of the input), `exit`, or the end of its time (`--time`, 30 minutes when not said,
2 hours at most) ends it; its result is that of the last command. Only the roles with
the `debug` permission may (owner, admin, maintainer): the shell sees what the job
sees. The audit trail says who opened it and who typed in it, never what. The pipeline
of a debugged job reports no status to the forge and does not change the badge of its
branch.

```sh
runix token create ci-bot --role developer --expires 90d --server http://127.0.0.1:7878
runix token create build-machines --role runner-admin --server http://127.0.0.1:7878
runix token create acme-ci --role developer --projects 'acme/*' --server http://127.0.0.1:7878
runix invite create --role developer --projects 'acme/*' --expires 3d --server http://127.0.0.1:7878
runix token create enrol --role runner --projects 'acme/*' --server http://127.0.0.1:7878
runix invite create --role runner --expires 1h --server http://127.0.0.1:7878
runix team set backend --role developer --projects 'acme/api' --server http://127.0.0.1:7878
runix token create alice --team backend --server http://127.0.0.1:7878
runix invite accept "$RUNIX_INVITATION" --name alice --server http://127.0.0.1:7878
runix token list --server http://127.0.0.1:7878
runix token revoke ci-bot --server http://127.0.0.1:7878
```

## Cargo registry

The server is a Cargo registry, as Cargo's documentation specifies one (the sparse
index, publishing, downloading, yanking, searching), checked by the tests with the
official `cargo` client. Every request needs a token, which Cargo sends; publishing and
yanking need the `release` permission. A version is never replaced nor deleted, only
yanked; the `.crate` files are kept in `DATA/registry/cargo` (and in the backups), their
index in PostgreSQL when there is one.

In `.cargo/config.toml` (of a project, or of the user):

```toml
[registries.runix]
index = "sparse+https://ci.example.org/registry/cargo/index/"
credential-provider = "cargo:token"
```

The token goes in `CARGO_REGISTRIES_RUNIX_TOKEN` (or `cargo login --registry runix`),
then:

```sh
cargo publish --registry runix
cargo yank --registry runix hello-runix@0.1.1
cargo search --registry runix hello
```

A project depends on a crate of the registry with
`hello-runix = { version = "0.1", registry = "runix" }`.

## npm registry

The server is an npm registry, checked by the tests with the official `npm` client:
`npm publish`, `npm install`, `npm view`, `npm dist-tag`, `npm search`, `npm whoami`.
Publishing and changing dist-tags need `release`; a version is never replaced nor
unpublished; a tarball is refused unless its `package.json` is the package and version
it is published as, and its SHA-512 the `integrity` it came with. The tarballs are kept
in `DATA/registry/npm` (and in the backups), the packages in PostgreSQL when there is
one.

In `.npmrc` (of a project, or of the user), for every package, or for one scope only
(`@team:registry=…`):

```ini
registry=https://ci.example.org/registry/npm/
//ci.example.org/registry/npm/:_authToken=${RUNIX_TOKEN}
```

```sh
npm publish
npm install @team/app
npm dist-tag add @team/app@1.4.0 stable
```

## Python package index

The server is a Python package index, checked by the tests with the official clients:
`twine upload` publishes, `pip install` installs (the simple repository API, PEP 503).
The token is the password of HTTP Basic, with any user (`__token__`, as on PyPI).
Uploading needs `release`. Wheels (`.whl`) and source distributions (`.tar.gz`) are
taken, each refused unless its metadata (`METADATA` in a wheel, `PKG-INFO` in a source
distribution) is the project and version it is uploaded as and its SHA-256 the one it
came with; a file is never replaced (`twine upload --skip-existing` knows the answer).
The files are kept in `DATA/registry/pypi` (and in the backups), what is known of them
in PostgreSQL when there is one.

```sh
twine upload --repository-url https://ci.example.org/registry/pypi/legacy/ \
  -u __token__ -p "$RUNIX_TOKEN" dist/*
pip install --index-url "https://__token__:$RUNIX_TOKEN@ci.example.org/registry/pypi/simple/" app
```

In `pip.conf`, `index-url = https://__token__:TOKEN@ci.example.org/registry/pypi/simple/`;
in `~/.pypirc`, a repository with that `repository` (`…/legacy/`), `username = __token__`
and the token as `password`.

## RubyGems repository

The server is a RubyGems repository, checked by the tests with the official clients:
`gem push` publishes, `gem install` and Bundler install from it (the compact index,
dependencies resolved from it). The token is the API key of `gem push`
(`GEM_HOST_API_KEY`), and the password of the source's URL, with any user. Pushing needs
`release`. A gem is read from its specification (`metadata.gz`): its name, version,
platform and dependencies; a version is never replaced. The gems are kept in
`DATA/registry/rubygems` (and in the backups), what is known of them in PostgreSQL when
there is one.

```sh
GEM_HOST_API_KEY="$RUNIX_TOKEN" gem push --host https://ci.example.org/registry/rubygems app-1.0.0.gem
gem install app --clear-sources --source "https://token:$RUNIX_TOKEN@ci.example.org/registry/rubygems/"
```

In a `Gemfile`, `source "https://ci.example.org/registry/rubygems/"`, with the token given
to Bundler by host: `bundle config set --global ci.example.org token:TOKEN`.

## NuGet feed

The server is a NuGet feed (the protocol V3), checked by the tests with the official client:
`dotnet nuget push` publishes; `dotnet add package`, `dotnet restore`, `dotnet package
search` and `dotnet tool install` read it. The token is the API key of the push, and the
password of the source, with any user. Pushing needs `release`. A package is read from its
`.nuspec`; a version is never replaced. `dotnet nuget delete` hides a version from the
searches, as on nuget.org: whoever has asked for that version still gets it. The packages
are kept in `DATA/registry/nuget` (and in the backups), what is known of them in PostgreSQL
when there is one.

In the `nuget.config` of the project, without any token:

```xml
<configuration>
  <packageSources>
    <add key="runix" value="https://ci.example.org/registry/nuget/index.json" />
  </packageSources>
  <packageSourceCredentials>
    <runix>
      <add key="Username" value="token" />
      <add key="ClearTextPassword" value="%RUNIX_TOKEN%" />
    </runix>
  </packageSourceCredentials>
</configuration>
```

```sh
dotnet nuget push app.1.0.0.nupkg --source runix --api-key "$RUNIX_TOKEN"
dotnet add package App
```

A server reached without TLS needs `allowInsecureConnections="true"` on its source.

## Maven repository

The server is a Maven repository, checked by the tests with the official `mvn` client:
`mvn deploy` publishes, a project resolves its dependencies from it (version ranges
included, through `maven-metadata.xml`). The token is the password of HTTP Basic, with
any user. Deploying needs `release`. A file of an artifact is never replaced (the same
bytes again are taken, as a deploy retried); its name must be the artifact and version
of its folder; a checksum put is checked against its file, and every checksum (`.md5`,
`.sha1`, `.sha256`, `.sha512`) is served from the file itself; the metadata is replaced
at every deploy. The files are kept in `DATA/registry/maven` (and in the backups), what
is known of them in PostgreSQL when there is one.

In `settings.xml`:

```xml
<servers>
  <server><id>runix</id><username>__token__</username><password>${env.RUNIX_TOKEN}</password></server>
</servers>
```

In the `pom.xml` of a project, the repository to resolve from, and to deploy to:

```xml
<repositories>
  <repository><id>runix</id><url>https://ci.example.org/registry/maven/</url></repository>
</repositories>
<distributionManagement>
  <repository><id>runix</id><url>https://ci.example.org/registry/maven/</url></repository>
</distributionManagement>
```

```sh
mvn deploy
```

## Releases and their deliverables

Every published release is served at addresses that do not move:
`/registry/releases/VERSION/ARTIFACT/PATH` for the files of its pipeline's artifacts,
`/registry/releases/VERSION/attached/FILE` for those attached to its draft, and
`SHA256SUMS` beside them, with the [provenance](provenance.md) anybody checks offline
(`provenance.sigstore.json`, `provenance.intoto.jsonl`: `runix verify`, cosign); `latest`
instead of a version is the newest published. A
release made from a pipeline of a Git tag (a tag pushed, through the webhook) carries the
tag, and it is signed with it. Files are attached to a draft only (`release`
permission), never replaced; one that is a program is said so with `X-Executable: true`,
and a deployment given the files of its release may run it. A published release never
changes, an unpublished one is no longer served. The files are kept with the artifacts, as long as their release.

```sh
curl --fail -H "Authorization: Bearer $RUNIX_TOKEN" --upload-file NOTES.pdf \
  https://ci.example.org/registry/releases/2.0.0/NOTES.pdf
curl --fail -H "Authorization: Bearer $RUNIX_TOKEN" -O \
  https://ci.example.org/registry/releases/latest/dist/app
curl --fail -H "Authorization: Bearer $RUNIX_TOKEN" -O \
  https://ci.example.org/registry/releases/latest/SHA256SUMS
```

## Helm charts

The container registry (below) takes the charts of Helm, checked by the tests with the
official `helm` client: `helm push` publishes (`release`), `helm install`, `helm pull`,
`helm template` and the dependencies of a chart read it by its `oci://` address.

```sh
helm registry login ci.example.org -u token --password-stdin <<< "$RUNIX_TOKEN"
helm push app-1.0.0.tgz oci://ci.example.org/charts
helm install app oci://ci.example.org/charts/app --version 1.0.0
```

The same charts are in a classic repository, for `helm repo add` and the tools that read no
other: those of `oci://ci.example.org/charts` are at
`https://ci.example.org/registry/helm/charts`, with their provenance when they were pushed
with one. Nothing is kept twice, and a chart is there as soon as it is pushed.

```sh
helm repo add acme https://ci.example.org/registry/helm/charts --username token --password-stdin <<< "$RUNIX_TOKEN"
helm search repo acme/
```

## Generic packages

Any file, under a package and a version: binaries, archives, installers, reports. Put
with `curl --upload-file` or `runix package push`, fetched with `curl -O` or `runix
package pull` (which checks the SHA-256). The token as `Authorization: Bearer`, or as
the password of HTTP Basic. Putting a file needs `release`; a file is never replaced
(409) nor removed, its SHA-256 is computed as it arrives, checked against
`X-Checksum-Sha256` when the client gives one, and sent back with every download. The
files are kept in `DATA/registry/generic` (and in the backups), what is known of them
in PostgreSQL when there is one.

```sh
curl --fail -H "Authorization: Bearer $RUNIX_TOKEN" --upload-file dist/tool \
  https://ci.example.org/registry/generic/tools/1.4.0/tool
curl --fail -H "Authorization: Bearer $RUNIX_TOKEN" -O \
  https://ci.example.org/registry/generic/tools/1.4.0/tool
```

## Container registry

The server is a container registry, as the OCI Distribution Specification defines one
(under `/v2/`), checked by the tests with the official `docker` client: `docker login`,
`docker push`, `docker pull`. Docker's manifests and OCI's are taken, images and indexes;
a blob is checked against its digest and kept once, whatever repository it was pushed
to; a manifest is refused when a blob it needs was never pushed. Log in with a token as
the password (the user name is not looked at): pulling needs `read`, pushing and
deleting `release`. The blobs and manifests are kept in `DATA/registry/oci` (and in the
backups), the repositories and their tags in PostgreSQL when there is one.

```sh
docker login ci.example.org -u ci --password-stdin < token.txt
docker push ci.example.org/team/app:1.4.0
docker pull ci.example.org/team/app:1.4.0
```

Docker sends credentials only over HTTPS, except to `127.0.0.1` and to the registries it
is told are insecure (`insecure-registries` in `daemon.json`).

## Limits and audit

- Behind a proxy, the address of a client is its own only when the server knows the proxy
  (`--trusted-proxies`: see [behind a reverse proxy](#behind-a-reverse-proxy)).
- Every client address has a budget of requests (`--rate-limit`, 200 per second by
  default, twice as many at once): beyond, 429 with `Retry-After`, which agents wait out.
  An agent has a budget of its own, as large, once its secret was accepted: the machines
  of an office or of a cloud often reach the server from one address.
- An address whose authentications fail 20 times in a minute (`--auth-failures`) gets
  429 until the minute ends, wherever the credential was given: the `Authorization`
  header, `token=` in the address of a badge, the form to sign in, the registration of an
  agent, an invitation, the token or the signature of a webhook (a request without
  credentials, answered 401 so that its client sends them, is not a failure). In a
  cluster, `/api/v1/nodes` counts with the rest, on each node. The same credential refused
  again in that minute counts once (a machine whose token was revoked does not lock out the
  others behind its address); a signature counts each time, as it is of its body.
- Every action (POST, PUT, PATCH, DELETE, except the traffic of the agents about their
  jobs) is written to the audit trail, refusals included: when, who (`token:NAME` for a
  named token, a fingerprint for a token the server started with, never the token;
  `invitation:ID` for a machine registered with its code, `web` or `web:NAME`, `webhook` or
  `anonymous`), from which address, the route, the path,
  what it was and on what (`secret.set` on `secret DEPLOY_KEY`, `token.revoke` on
  `token ci-bot`, `pipeline.cancel` on `pipeline 12`…), through what it came (`origin`:
  `api`, `cli` when the `runix` command sent it, `web`, `webhook`, `agent`, `cron` for what
  the server starts of itself, a schedule or a push it missed), the project
  it is about (`project`: that of its pipeline, or the project made or removed) and the
  answer; in PostgreSQL when
  there is one. Of the traffic of the agents, what they did is kept too, by
  `agent:NAME`: `job.start` (the job it took, and which attempt), `job.finish` (its
  result) and `artifact.publish` (each artifact kept: its files and bytes); their
  heartbeats and the lines of their logs are not. A registration (`agent.register`) names
  the agent it made, or the one that came back, and by which token or code. A request answered again by its
  `Idempotency-Key` is kept as `ACTION.replayed` (`pipeline.create.replayed`): it was not
  done a second time.
- A change of the workflow of a repository is kept as `workflow.change`, by whoever
  submitted it or as `webhook`: the server keeps the SHA-256 of the text of the workflow
  each pipeline was made of (submitted, or read from its commit), and when it is not the
  one of the last pipeline of the same workflow name and repository, the entry says so,
  with both digests (`workflow main of https://…/app.git: changed since pipeline 41
  (3f2a… → 9c01…), in pipeline 42`). A replay, a debugged job or a deployment is not a
  change.
- The addresses are kept as they are (`--audit-addresses full`), by their network only
  (`masked`: `203.0.113.0/24`, `2001:db8:1::/48`) or not at all (`none`).
- The actions are kept forever, or as long as `--audit-retention` says (`365d`): older
  ones are removed when the artifacts are collected (every 10 minutes), and the collection says
  how many (`audit_removed`).
- The trail is narrowed by time (`--since`, `--until`: a date, a UTC time or how long
  ago), by actor, by action and by project (`--project acme/app`), and exported, the oldest first, as CSV or JSON Lines
  (`GET /api/v1/audit?format=csv`); reading it needs the `audit` permission.
- Every answer says `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY` and
  `Referrer-Policy: no-referrer`.

```sh
runix server --audit-retention 365d --audit-addresses masked
runix audit --server http://127.0.0.1:7878 --limit 20
runix audit --server http://127.0.0.1:7878 --since 7d --action token.revoke
runix audit --server http://127.0.0.1:7878 --project acme/app
runix audit --server http://127.0.0.1:7878 --since 2026-11-01 --until 2026-12-01 --format csv
```

## RUNIX LAB

A whole CI infrastructure on one computer: a server, real Linux agents, simulated
machines that take only the jobs marked `execution: simulated`, faults with real effects,
and benchmarks of the real code.

```sh
runix lab start
runix lab status
runix lab scenario run all
runix lab stop
```

`runix lab start` leaves them in the background, and prints the address of the server and
where its token is. Without a word more, it starts the lab that was stopped, as it was.

- **Its size**: `--mode tiny` (2 machines), `developer` (6, the first time), `standard`
  (16), `large` (50), `stress` (120), or `custom`; `--machine KIND=COUNT` adds to it, or
  makes it up. `linux` is a real agent, as many as this computer can hold; `macos`,
  `macos-pro`, `macos-intel`, `linux-arm64` and `linux-tiny` to `linux-heavy` are
  simulated, as is a machine profile file; `this` is this computer itself, whatever it is.
  `runix lab scale linux --count 6` changes it while the lab runs: a machine taken away
  ends its job first.
- **Its Linux machines** are agents of this computer, or, with `--docker`, containers, a
  new one for each job, held to `--cpus` and `--memory`: of `runix-linux-base`, built the
  first time, or of another of [the images](#the-linux-images)
  (`--docker runix-linux-heavy`), or of yours, with `runix`. On a Mac or on Windows, only
  containers are real Linux machines.
- **Its state** is in memory, or in the PostgreSQL of `--database`. A machine, or the
  server, that ends by itself is started again; `runix lab status` says how many times,
  and ends with exit code 1 when the lab is stopped or lacks a machine. When what holds
  the lab is killed, everything it started ends with it.
- **Its folder** is `~/.local/state/runix/lab` (`~/.runix/lab` on a Mac,
  `%LOCALAPPDATA%\RUNIX\lab` on Windows), or the one of `--dir`: several labs live side
  by side, each on its `--listen` (port 0: a free one, kept). `runix lab reset` forgets the
  pipelines, `runix lab destroy` removes everything the lab made.

### The Linux images

`runix images list` names fourteen images, each a machine ready for one kind of job:

| Image | What it holds |
|---|---|
| `runix-linux-base` | System tools, a shell, Git, what tells why something fails (`strace`, `dig`, `jq`…) |
| `runix-linux-rust` | Rust, Cargo, rustfmt, Clippy, a C compiler |
| `runix-linux-node` | Node.js, npm, pnpm, Yarn |
| `runix-linux-python` | Python, pip, uv, Poetry, pytest, Ruff |
| `runix-linux-go` | Go, a C compiler for cgo |
| `runix-linux-java` | Java (Temurin), Maven, Gradle |
| `runix-linux-cpp` | C, C++, CMake, Ninja, ccache, gdb |
| `runix-linux-dotnet` | The .NET SDK |
| `runix-linux-swift` | Swift for Linux, SwiftPM |
| `runix-linux-docker` | The commands of Docker, Buildx and Compose; the Docker is the one given to it |
| `runix-linux-security` | The scanners of RUNIX, ShellCheck, OpenSSL |
| `runix-linux-test` | Chromium and Firefox without a screen, Xvfb, clients of PostgreSQL, MySQL, Redis and SQLite, bats, ab |
| `runix-linux-heavy` | Rust, Clang, lld, mold, ccache, CMake, Ninja, protoc |
| `runix-linux-minimal` | Git and `runix` alone |

`runix images build rust node` builds them with the Docker of this machine, each on the
official image of its tools (`--pull` takes it again): they are on no registry, so nobody
else decides what is in yours. `--prefix registry.example.org/ci/ --push` gives them to
your agents; `runix images dockerfile rust` prints the Dockerfile, to make one of yours. Their
user is not root (`runix`, 10001). A job runs in one by its name:

```yaml
jobs:
  build:
    runner: linux
    container: runix-linux-rust
    steps:
      - checkout
      - run: cargo test
```

They hold `runix`: this very program where it is one of Linux; elsewhere, or when it needs
a C library newer than theirs, the one of `--program` (a server gives it at
`/install/runix-linux-x86_64`). The proxies of this machine and its certificates
(`SSL_CERT_FILE`) serve what the build downloads, and are not kept in the images.

### Scenarios

`runix lab scenario run` plays what goes wrong in a CI infrastructure on the lab that
runs, with a project of its own, and checks what RUNIX must do of it; exit code 1 when it
does not. `runix lab scenario list` names them: a machine lost in the middle of a job, a
quarantine, half of the machines cut off, a network that loses one request in five, an API,
a storage or a database out of reach, every Mac missing, jobs that fail in every way, a
pipeline cancelled, 40 at once, the server killed. One the lab has no means for is
*skipped*, and says why (`server-lost` and `database-outage` need `--database`).

### Faults

Each is a command, easy to script and to replay, on the lab that runs here or, with
`--server`, on any server started with `--lab`. It lasts until `runix lab fault clear`, or
for `--duration 30s`.

| Fault | What happens |
|---|---|
| `machine offline NAME` | Its connections are cut: it is counted lost, and its jobs run elsewhere, or fail |
| `machine unhealthy NAME` | It gets no new job, and ends those it has |
| `machine quarantine NAME` | It gets no new job, and those it has go to another one |
| `machine crash NAME` | Killed, as when its power is cut, then started again (`--duration`: later); on the lab of this computer |
| `machine reboot NAME` | The same, down for 10 seconds |
| `network latency --ms 500` | Every answer of the server comes late |
| `network loss --percent 20` | That share of the requests ends in a cut connection, before the server saw it or after |
| `network partition NAME…` | These machines are offline, together |
| `job fail --job NAME --code 42` | The job ends with that exit code |
| `job timeout`, `job oom`, `job disk-full`, `job denied` | The job runs out of time, is killed as by a lack of memory, fills its disk, runs what it may not |
| `job offline --job NAME` | What the job downloads through a proxy is refused: the usual tools obey, a program that looks at no proxy does not |
| `storage disk-full` | New artifacts are refused |
| `storage unavailable`, `cache unavailable`, `registry unavailable` | The artifacts, the caches, the packages answer 503 |
| `database unavailable` | The server does not reach its PostgreSQL |
| `api failure --percent 30` | That share of the requests (all by default) is answered 503 |
| `scheduler stopped` | No machine gets a job; those that run go on |
| `server crash` | The server is killed, then started again; on the lab of this computer |

The parts can be started by hand as well, on several computers:

```sh
runix server --lab --listen 127.0.0.1:7878
runix simulator run --server http://127.0.0.1:7878 --profile mac-mini
runix lab fault machine offline mac-mini --server http://127.0.0.1:7878 --duration 30s
runix lab benchmark api
```

A benchmark report (count, duration, throughput, median, p95 and p99 latency, peak
memory and CPU, failures, saturation) is kept in `.runix/benchmarks/` and compared with
the previous one.
