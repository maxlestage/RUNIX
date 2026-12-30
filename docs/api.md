# API

The server speaks JSON over HTTP. A person or a tool sends a token of the server
(`Authorization: Bearer TOKEN`); an agent registers with that token, then sends the
secret the server gave it. The web interface signs in with the token, or with an
identity provider (OpenID Connect), and keeps a session in an `HttpOnly`,
`SameSite=Strict` cookie; it ends with the token it was opened with, or after 12 hours, and a server that starts
again on its database keeps it (one opened with an identity provider, as long as the
settings of that provider are the same). On its pages, the
session counts first: an `Authorization` header the browser sends for a proxy in front of
the server changes nothing.

Each token has a role, and each route asks for a permission; a token whose role does
not give it is refused (403, saying which permission is missing). A request without
credentials, or with a token the server does not know, is refused before it reaches
what it asked for, whatever the route: 401 on the API and `/metrics`, the page to sign
in for the web interface; only a registry answers it itself, to ask its client for its
credentials. A test asks every operation of the OpenAPI document that needs
credentials without any, and with a token unknown, and holds each to that. The tokens the server
starts with are owner tokens; the others are named tokens (`/api/v1/tokens`):

- `owner`: everything; makes and revokes tokens of any role;
- `admin`: everything; makes and revokes tokens of the roles below;
- `maintainer`: `read`, `run`, `approve`, `deploy`, `release`, `debug`;
- `developer`: `read`, `run`;
- `viewer`: `read`;
- `runner-admin`: `read`, `runners` (registers, sets, pauses, resumes and revokes agents, and keeps the runner groups);
- `security-admin`: `read`, `audit`, `secrets`, `policies` (the security policies);
- `runner`: no permission; it registers agents, and nothing else.

Every `GET` needs `read` (the audit trail: `audit`; the tokens: `admin`; an agent, its log and the runner groups: `runners`); starting,
replaying, cancelling, pausing and resuming pipelines need `run`, and so does having a
failed job explained, a pipeline or a release summed up, or a workflow written (something goes to the model of the server); approving or cancelling
a deployment, `approve`; environments and deployments, `deploy`; releases, `release`;
setting and removing secrets, `secrets`; registering an agent, `runners` or the role `runner`; debugging a
job and typing in its shell, `debug`; anything else
that changes something (the tokens, the faults of the lab, collecting artifacts),
`admin`. Publishing, yanking and unyanking a crate, publishing an npm package or
changing its dist-tags, uploading a Python distribution, pushing a gem, pushing a NuGet package (or hiding one), deploying to the Maven repository, putting a file of a generic package, attaching a file to the draft of a release, and pushing or deleting an image, need `release`. The web interface is held to the role of the token it was signed in with.

Every request of the API that changes something (`POST`, `PUT`, `PATCH`, `DELETE`, with
a token) takes an `Idempotency-Key` header, 1 to 255 visible ASCII characters: the same
request sent again by the same token with the same key (after an answer lost to the
network) gets the answer it got, with `Idempotent-Replayed: true`, and is not done a
second time, even sent twice at once: a pipeline submitted or replayed, a release
deployed, an agent revoked happen once. The same key with another request (another
method, path or body) is refused (422). Only an answer that succeeded is kept: a
request refused changed nothing, and is tried again. Answers are kept a day, in
PostgreSQL over a restart, up to 1 MiB (a larger request is refused with its key, 413);
beyond 10 000 keys or 64 MiB, the oldest of that token go. A client that goes away
before its answer changes nothing: the request is done to its end, and its answer waits
for the same key. The key is written in PostgreSQL before the request is done: when that
cannot be, nothing is done (503 with `Retry-After`). A server stopped in the middle of
a request, once started again and sent the same one with the same key:
- a pipeline (submitted, replayed, debugged) or a deployment (`deploy`, `rollback`): the
  key is written with it, all or nothing, so the server knows. It is there, and the same
  key gets the answer that was lost; or it is not, and the request is done;
- a request that changes nothing more when it is done twice (every `PUT` and `DELETE`,
  pause, resume, lock, cancel, approve, publish…): it is done. Refused then, because it was
  done the first time or for any other reason, its answer ends with `this request was begun
  before the server stopped: it may have been done then`;
- a job retried, or lines typed in the shell of a job: the server does not know whether it
  was done, and says so (409); it is for the caller to look before sending it again with a
  new key.

The key of an answer larger than 1 MiB, which is not kept, is as that of a request whose
answer was lost. An answer given
again is in the audit trail as `ACTION.replayed` (`pipeline.create.replayed`), on the
same object. A simulation and an explanation change nothing: they are done again, and
nothing of them is kept.
Where the answer is a secret shown once (a new token, an invitation) or the request
holds one (a secret set), the server keeps neither and refuses the key (400); removing
a secret takes one.

A token limited to projects (`projects`) holds its role only for the pipelines whose
repository is one of them: `GET /api/v1/pipelines` lists theirs alone, a pipeline of
another project is refused (403), `POST /api/v1/pipelines` takes a source of its
projects only, `/api/v1/secrets` lists, sets and removes the secrets of its projects only
(as its role allows), `/api/v1/caches` lists and forgets the folders of its projects only,
`/api/v1/organisations` lists the organisations it reaches whole (`acme/*`), and every route that belongs to all projects is refused to it. It registers only an agent
reserved to projects it covers. With `runners`, it lists, reads, sets, pauses, resumes and
revokes the agents reserved to projects it covers, and keeps the runner groups reserved to
them: an agent or a group of others, or shared, is not there for it (404), and it opens
none to others (403).

Every client address has a budget of requests and is locked out after repeated failed
authentications (429 with `Retry-After`); every action is written to the audit trail
(see [operations](operations.md)). In a cluster, a node on standby answers 503 to
everything but `/api/v1/nodes`.

## What does not change

What starts with `/api/v1` is kept: a program written against it today works with the
servers to come. A route there is not removed, nor asks for credentials of another kind;
a field of an answer is not removed, nor takes another type. What may come at any time: a
new route, a new field in an answer, a new optional field in a request, a new value where
an answer names a state or a kind. So a client ignores the fields it does not know, and
does not stop on a value it does not know. A change that cannot be made this way would be
`/api/v2`, next to the first.

[`api-v1.json`](api-v1.json) holds what is promised: the routes, and the shape of the
answers of the `GET` that answer JSON (`any`: a value the server that wrote the file had
none of, about which nothing is promised yet; `varies`: a value of more than one shape, as
the detail of a state; a name that ends with `?`: a field that may
be absent). A test asks a real server, that ran real pipelines, released and deployed, for
each of them, and fails when one is gone or has another type. The routes the agents use
are in it too: agents and server need not be updated together. The pages of the web
interface, the metrics and the text of the messages are not part of it.

## From a Rust program

The crate [`runix-sdk`](../crates/runix-sdk) is a client of this API, with the types the
server itself uses:

```toml
[dependencies]
runix-sdk = { git = "https://github.com/maxlestage/RUNIX" }
```

```rust
use std::time::Duration;

let runix = runix_sdk::Client::new("https://ci.example.org", &token);
let id = runix.submit(
    &runix_sdk::Pipeline::of("https://git.example.org/acme/app.git", commit)
        .workflow(std::fs::read_to_string(".runix/pipeline.yml")?)
        .branch("main"),
)?;
let done = runix.wait(id, Duration::from_secs(3600))?;
if done.outcome != Some(runix_sdk::Outcome::Passed) {
    print!("{}", runix.pipeline_log(id)?);
}
runix.download(id, "build", "app", "out")?;
```

It submits, simulates, follows, cancels, pauses, replays, approves and retries; it reads
the logs, and fetches artifacts, each file checked against its SHA-256 before it takes its
name; it deploys a release and waits for it. `get` and `send` reach the rest of the routes
below. A server that restarts is asked again for a minute (`patience`), and what changes
something is sent with an `Idempotency-Key`: done once. It takes the authority of the
server and the certificate of the client from `RUNIX_TLS_CA`, `RUNIX_TLS_CERT` and
`RUNIX_TLS_KEY`, as the command does. An example to run is in
`crates/runix-sdk/examples/build.rs`.

## Routes

In `/api/v1/pipelines/{pipeline}/jobs/{job}/…`, `{job}` is the id of the job in the workflow
(`build`), or its place in the `jobs` of the pipeline, from 0; a number is always a place.

| Method | Path | Who | What |
|---|---|---|---|
| `POST` | `/api/v1/agents/register` | registration token, or the code of an invitation | An agent joins: its name, capacity and profile (what the machine is and can run), and the organisations and projects it is reserved to if any (`organisations`; `projects`, the paths of their repositories, `acme/api`, or groups of them, `acme/mobile/*`: refused with 400 when one is neither), its tags in its profile (`tags`: refused with 400 when one is not letters, digits, `.`, `_`, `-` or `:`); it gets its id and secret. With `secret`, the one it has already, it registers again: the same agent (its id, paused or not, its history, its running jobs), as it is now, with a new secret, the one it gave accepted until it uses the new one; 403 when that agent is revoked. With a token limited to projects, 403 unless it is reserved to projects the token covers (and to no organisation, unless the token covers all of it). With the code of an invitation (`rnxi_…`), of the role `runner` or of one with the `runners` permission, the invitation is taken by the agent, once: 401 when it is unknown, taken, revoked or expired; a refusal leaves it open. 503 when the database does not keep it: nothing changed |
| `POST` | `/api/v1/agents/renew` | agent | The agent renews its secret (`--renew-agent-credentials`, every day by default): a new one, given once, and every how many seconds it renews it (`renew_every`); the one it used is still accepted until it uses the new one, then refused |
| `POST` | `/api/v1/agents/leave` | agent | The agent leaves by itself (`runix runner run --ephemeral`, once it ran its job): it is no longer an agent, and its secret is refused from then on, told why (`left once it ran its job`), over a restart too; `409` while it runs a job |
| `POST` | `/api/v1/agents/heartbeat` | agent | The agent is alive, with the jobs it runs (and those that ended whose result it has not delivered yet: a job given to it that three heartbeats in a row leave out is an orphan, given back), what its machine uses, the lines of its own log written since the last, what its clock says (`at`) and, when they changed, its tools (`tools`); the answer names those of them cancelled, which it stops, and may name a job it will most likely be given once those before it pass (`ahead`), whose folders it may read already. With `stopping`, the agent takes no other job: the request of it that waits for one is answered |
| `POST` | `/api/v1/agents/jobs/next` | agent | The next job this machine can run, if any (204 otherwise). With `{"wait": 20}`, the seconds the agent accepts to wait (none by default): answered at once when a job becomes ready for it, 204 after that time (25 s at most, and half of `--offline-after`), when the agent asks again on another connection, when it says it stops, and when the server stops or no longer leads. An agent that waits says in a heartbeat that it has the job before it starts it: until then, lost with its machine or its network, the job goes back to the queue whatever its `retry`. With `has`, the jobs it has when it asks: one given to it that is not among them, and of which it never said a word, never reached it (the server was killed as it answered) and goes back to the queue at once |
| `POST` | `/api/v1/agents/jobs/{pipeline}/{job}/lines` | agent | Lines of a job's log; `?attempt=A&from=N` numbers them, and a batch sent again is kept once |
| `POST` | `/api/v1/agents/jobs/{pipeline}/{job}/input` | agent | What was typed in the shell of a job run to be debugged since the agent last asked, and whether its input ended (`{"lines": [...], "end": false}`) |
| `GET` | `/api/v1/agents/jobs/{pipeline}/{job}/artifacts` | agent | The artifacts of earlier jobs the job downloads (`artifact: { download: NAME }`): for each, `job`, `name` and its `files` (`path`, `sha256`, `size`, `executable`), or why it is not given (`refused`) |
| `POST` | `/api/v1/agents/jobs/{pipeline}/{job}/artifacts/together` | agent | Small files of these artifacts in one answer, asked for by a list of SHA-256 |
| `GET` | `/api/v1/agents/jobs/{pipeline}/{job}/artifacts/{sha256}` | agent | One file of these artifacts; 404 for any other file |
| `GET` | `/api/v1/agents/jobs/{pipeline}/{job}/source` | agent | The repository of the job as a bundle of Git, fetched by the server, for a pull request from a fork of a repository it has a credential for, which its jobs never get; 404 for any other job |
| `POST` | `/api/v1/agents/jobs/{pipeline}/{job}/finish` | agent | The result of a job, with its artifacts and tests; sent again with its attempt, it is received once |
| `GET` | `/api/v1/agents/jobs/{pipeline}/{job}/folders` | agent | Of the folders the job keeps (`cache: cargo`, or `cache: { directories }`), the archive the server keeps for `?key=KEY` on this agent's system and architecture, or else the newest: of the branch of its pipeline, else of the branch a pull request targets or the default branch (`branch` says which); 404: none |
| `POST` | `/api/v1/agents/jobs/{pipeline}/{job}/folders` | agent | An archive of folders this agent kept once the job passed: `sha256` is the list of its pieces (`[{ name, sha256, size }]`, JSON), sent first as a blob, as each piece the server has not (409 when one is missing); kept for the branch of its pipeline; the pieces must be encrypted with the key of the repository the assignment gives (`folders_key`), or it is refused (400); refused for a pull request from a fork, and above `--cache-quota` (413). 204, or 200 with `forgotten`: the archives of the repository it pushed out of its quota |
| `GET` | `/api/v1/agents/jobs/{pipeline}/{job}/folders/{sha256}` | agent | The list of the pieces of an archive of folders that job may restore, or one of these pieces |
| `POST` | `/api/v1/agents/blobs/missing` | agent | Of these SHA-256, the files the server does not have |
| `POST` | `/api/v1/agents/blobs/together` | agent | Small files in one request: for each, a line `SHA-256 SIZE`, then its bytes; as they are, or the whole compressed (`Content-Encoding: gzip`). Each is kept only if its content has the SHA-256 it is given (422 otherwise, 400 for what is not a whole lot, 413 above 16 MB inflated). The agents send so their files of 64 kB at most, 900 kB and 1,000 files at a time |
| `GET` | `/api/v1/agents/blobs/{sha256}` | agent | How many bytes of that file came before this agent was cut as it sent them (a number, 0 for none): where it goes on from |
| `PUT` | `/api/v1/agents/blobs/{sha256}` | agent | A file, kept only if its content has that SHA-256; `?from=N`, its bytes from there on, after those of a request that was cut (409 when they are not kept any more: whole then); as it is, or compressed (`Content-Encoding: gzip`: inflated as it arrives, its SHA-256 and size limit checked on what it inflates to; 400 for a body that is not a whole gzip, 415 for another encoding). The agents send a file compressed when that makes it smaller |
| `POST` | `/api/v1/artifacts/collect` | token (admin) | Collect the artifacts now: what expired, the files deleted, the bytes freed, and how many old pipelines, logs and actions of the audit trail were removed (`pipelines_removed`, `logs_removed`, `audit_removed`) |
| `GET` | `/api/v1/artifacts/check` | token (admin) | The artifact store reconciled with the database: each file the pipelines, the releases, the registries and the kept folders reference, every copy of it (in the folder, the bucket, its replicas) read again and checked against its digest (`files`, `sound`: those with a sound copy); those whose every copy is `missing` or `damaged` (`unknown` when a place does not answer), with what uses them (`problems[].used_by`: `#12 build/dist: bin/app`); the copies missing or damaged of the others (`copies[]`: `key`, `place`, `state`, `repaired`); the places that did not answer (`silent`); the files nothing references (`unreferenced`, `unreferenced_bytes`). It answers once the whole store is read, however long that takes; 409 while another check runs |
| `POST` | `/api/v1/artifacts/repair` | token (admin) | The same check, and each copy missing or damaged is put back from a sound one (`copies[].repaired`); the archives of folders no copy can give back are forgotten (`forgotten`) |
| `GET` | `/api/v1/agents/{agent}` | token (runners) | An agent (its id or its name) and its history: the agent as `GET /api/v1/agents` lists it, `totals` (the jobs it ran: `jobs`, `passed`, `failed`, `other`, `running`, and `busy`, the milliseconds they ran) and `jobs`, the last 100 it ran, the newest first (pipeline, job, state, attempts, `started_at`, `ended_at`) |
| `PUT` | `/api/v1/agents/{agent}` | token (runners) | What the server changes of an agent (its id or its name), kept apart from what its machine registered, over its next registration and a restart of the server: `{"tags": ["gpu"], "organisations": ["acme"], "projects": ["acme/api"], "group": "macs", "capacity": 1}`. Only the fields it names change, an empty list is none, and `null` gives a field back to what the machine registered (`group`: out of its group). `400`: no field, a group that does not exist, a capacity of 0 or above that of the machine. The answer: the agent as `GET /api/v1/agents` lists it |
| `POST` | `/api/v1/agents/{agent}/pause` | token (runners) | The agent (its id or its name) takes no new job, and finishes those it runs |
| `POST` | `/api/v1/agents/{agent}/quarantine` | token (runners) | It is set aside at once: the jobs it runs are stopped and go back to the queue, whatever their retry, and it takes no other until it is resumed; `{"reason": "…"}` or nothing. The agent then says `quarantine`: `reason`, `by`, `since` (milliseconds since 1970) |
| `POST` | `/api/v1/agents/{agent}/resume` | token (runners) | It takes jobs again, paused or in quarantine |
| `GET` | `/api/v1/system/log` | token (admin) | The server's own log, the last 1000 events it kept at its `--log-level` (`LEVEL target: message key=value…`: each request, a status a forge refused, a node that took the lead, what the database refused); `?timestamps=`, `?level=`, `?format=jsonl` as for the log of a job |
| `GET` | `/api/v1/agents/{agent}/log` | token (runners) | The log of an agent, the last 500 lines: what it said (`  out | …`: registered, each job it took and how it ended, the server it could not reach) and what the server noted (`runix | …`: registered, offline, back online, paused, resumed); `?timestamps=`, `?level=`, `?format=jsonl` as for the log of a job |
| `DELETE` | `/api/v1/agents/{agent}` | token (runners) | Revoked: its secret is refused from then on (403, `the agent … is revoked`), and the jobs it ran go back to the queue |
| `GET` | `/api/v1/runner-groups` | token (runners) | The runner groups, by name: `name`, `organisations`, `projects`, `paused`, the names of its machines (`agents`), how many are `online`, their jobs `running` and their `capacity` |
| `PUT` | `/api/v1/runner-groups/{name}` | token (runners) | A group made (201) or changed (200): `{"organisations": ["acme"], "projects": ["acme/mobile/*"]}`, to whom its machines are reserved (both empty: to nobody); a machine reserved by itself too takes only the jobs both accept. Its name is a pool a job may ask for (`machine: { pool: NAME }`): that of a pool the agents detect is refused (400) |
| `POST` | `/api/v1/runner-groups/{name}/pause` | token (runners) | Its machines take no new job, and finish those they run |
| `POST` | `/api/v1/runner-groups/{name}/resume` | token (runners) | They take jobs again, but those paused by themselves |
| `DELETE` | `/api/v1/runner-groups/{name}` | token (runners) | Removed; `409` while machines are in it, which would be open to all |
| `GET` | `/api/v1/agents` | token | The agents, as the server gives them jobs (what it changed of them included): online or not, their profile, what their machine has (`cpus`, `memory` in bytes, `gpus`) and what their running jobs hold of it (`reserved`: `cpus`, `memory`, `disk`, `gpus`), their jobs, and the organisations and projects each is reserved to (`organisations`, `projects`; both empty when shared), its tags (`tags`), its runner group if any (`group`, and `group_paused` when it is paused), why it does not comply with the policies of the runners when it does not (`noncompliant`: it is given no job), and the periods it was online over the last 400 days (`presence`, `[from, to]` in milliseconds since 1970, the one going on ending now; kept in the database, an agent not heard from is online until it was last heard from), what its machine can run or why not (`capabilities`), and how many seconds its clock is ahead or behind when it is wrong by more than 30 (`clock`) |
| `POST` | `/api/v1/pipelines` | token | Submit a pipeline: the workflow, the source (repository, commit), branch, tag, event, the values of its parameters (`parameters`), approvals (the manual jobs approved in advance: 403 without the `approve` permission). `runix pipeline submit` sends an `Idempotency-Key` of its own (see above) |
| `GET` | `/api/v1/pipelines` | token | The pipelines, the oldest first, whether paused (`paused`); each job with its runner and when it was queued, could start, started and ended (milliseconds since 1970). Filtered by `?project=owner/name` (whatever the address of its repository), `branch=`, `name=`, `state=` (`running`, `paused`, `passed`, `failed`, `hybrid`, `waiting`, `cancelled`), `since=` (milliseconds since 1970: not those over before; one that still runs is always there); cut into pages by `page=` (from 1) and `per_page=` (30 by default, 100 at most), none without them: the whole list is then written a hundred at a time, each as it is by then, and nobody waits for it. How many the filters keep in `X-Total-Count`; the `first`, `prev`, `next` and `last` pages in a `Link` header, the filters kept. With `brief=true`, without what the reports of the jobs hold nor the files of their artifacts, as for one pipeline. 400 for a state, a time, a page or a size that is none. A token limited to projects: their pipelines only |
| `GET` | `/api/v1/artifacts` | token | The artifacts the jobs kept, the newest pipeline first: each with its pipeline (`pipeline`, `pipeline_name`), its job (`job`, where it is in the pipeline, and `job_id`), `repository`, `commit`, `branch`, and the artifact (name, files with their SHA-256 and size, when kept and when it expires, credentials found, signature). Filtered as the pipelines (`?project=`, `branch=`, `name=` of the pipeline, `state=`) and by `artifact=` (its name); cut into pages, counted and linked as the pipelines are; without `page=` nor `per_page=`, the whole list, written a hundred pipelines at a time, and nobody waits for it. A token limited to projects: their artifacts only |
| `GET` | `/api/v1/artifacts/latest/{name}` | token | The newest version of an artifact: the one the job that passed most recently kept, of the pipelines the token reaches, narrowed by `?project=`, `branch=` and `job=` (its id); as an entry of `/api/v1/artifacts`. 404 saying where it was looked for |
| `GET` | `/api/v1/artifacts/latest/{name}/{*path}` | token | A file of that newest version, at an address that does not change, served and checked as any file of an artifact; the pipeline, job and commit it comes from in `X-Runix-Pipeline`, `X-Runix-Job` and `X-Runix-Commit` |
| `POST` | `/api/v1/pipelines/start` | token (`run`) | Start the workflow a repository has at a branch or a tag (`{"repository": "https://git.example.org/acme/app.git", "ref": "main", "parameters": {"version": "1.2.0"}}`; its default branch without `ref`), when it has no `trigger:` or its trigger says `manual: true`; the answer is that of a submission. 422 saying why it does not start: its trigger, a parameter that is missing or refused, no such branch |
| `POST` | `/api/v1/pipelines/simulate` | token | Simulate a pipeline before it runs (the body of a submission): its plan, where each job would go, its usual times, what would stop it; nothing is queued |
| `GET` | `/api/v1/pipelines/{pipeline}` | token | A pipeline, its priority, its parameters (`parameters`), the pipeline whose end started it (`after`), its jobs and where each runs or why it waits; for each job that ran, what its steps consumed (`usage`: `cpu_ms`, `memory` in bytes, `disk` in bytes) and the toolchains it was given (`toolchains`: `language`, `wanted`, `version`, and `build`, `sha256`, `url`, `locked` when they are known) and the images of its container and services (`images`: `name`, `digest`, `locked`), and the variables it gave to the jobs that depend on it (`outputs`, by name); for a `reproducible:` job, its second build (`rebuilt`: `pipeline`, `agent`, `verdict`). With `?brief=true`, without what the reports of its jobs hold (`tests`, `coverage`, `findings`, `mutants`, `measures`) nor the `files` of their artifacts: to be asked again and again until it ends, whatever their size |
| `POST` | `/api/v1/pipelines/{pipeline}/replay` | token | Replay it at the same commit with the same plan; its manual jobs keep their approvals when the token may `approve`, and wait for one again otherwise. The body may ask for one job (`{"job": "build"}`), an agent (`"on": "builder-2"`) or another agent than the first time (`"elsewhere": true`) |
| `GET` | `/api/v1/pipelines/{pipeline}/provenance` | token | The [provenance](provenance.md) of what a pipeline that passed built, signed by the server: a DSSE envelope with an in-toto statement (SLSA v1), or with `?format=sigstore` a Sigstore bundle; 404 with the reason when there is none (it did not pass, kept no artifact, is a debug run…) |
| `GET` | `/api/v1/pipelines/{pipeline}/coverage` | token | The lines its jobs ran (`coverage:` steps), added up line by line: `percent`, `covered`, `lines`, and its `files`, those with the most lines that did not run first, each with `missed`, the lines that did not run, from one to another; no file without a report |
| `GET` | `/api/v1/pipelines/{pipeline}/compare` | token | A replay against its original, job by job (`identical`, `different`, `nothing_to_compare`, `not_comparable` or `pending`), with the machines of both; `reproducible` is null while a job is pending and when no file could be compared; an artifact that differs says where (its first line that differs, the entries of an archive that changed, or its first byte that differs), and `causes` why, when its files show it |
| `POST` | `/api/v1/pipelines/{pipeline}/cancel` | token | Cancel it: its jobs that had not ended end cancelled, the running ones are stopped by their agents |
| `POST` | `/api/v1/pipelines/{pipeline}/jobs/{job}/cancel` | token | Cancel one job; what depends on it does not run |
| `POST` | `/api/v1/pipelines/{pipeline}/jobs/{job}/retry` | token (`run`) | Run again a job that ended without passing (failed, out of time, cancelled, no machine for it): a new attempt, and the jobs left out because it did not pass are queued again (audited as `job.retry`), as those that ran because of how it ended (`when: failure`, `when: always`; 409 while one of them runs). A manual job waits for an approval again, unless who asks may `approve`. 409 for any other job |
| `POST` | `/api/v1/pipelines/{pipeline}/jobs/{job}/approve` | token (`approve`) | Approve a manual job that waits: it is queued, and so are the jobs left out because it waited; the approval is kept with the pipeline (audited as `job.approve`). 409 for a job that does not wait |
| `POST` | `/api/v1/pipelines/{pipeline}/pause` | token | Pause it: none of its jobs is handed out |
| `POST` | `/api/v1/pipelines/{pipeline}/resume` | token | Resume it; 409 for a pipeline of a fork that waits for an approval |
| `POST` | `/api/v1/pipelines/{pipeline}/approve` | token (`approve`) | A pipeline of a pull request from a fork that waits for an approval (`--approve-forks`, `held` in its view) runs (audited as `pipeline.approve`). 409 for a pipeline that does not wait |
| `GET` | `/api/v1/pipelines/{pipeline}/jobs/{job}/log` | token | The log of a job, as text; `?timestamps=true` puts before each line when it was written (`2026-12-06T08:40:01.123Z   out | …`): dated by the machine that ran the job for its own lines, by the server for those it adds, kept in PostgreSQL; `?level=error`, `warning`, `info` or `debug` keeps the lines of that level or worse (read from the line: `::error::`, `::warning::`, `::notice::`, `::debug::` at its start, or a first word such as `error:`, `error[E0308]:`, `warning:`, `[warn]`, `fatal:`, `ERROR`, `WARN`, `DEBUG`, also after a timestamp; any other line is `info`; a line that is a JSON object has the level its `level`, `severity` or `lvl` field says, a name or a number as pino writes it), 400 for another; `?format=jsonl` gives a JSON object a line (`application/x-ndjson`): its `number` in the whole log, `stream`, `at` (milliseconds), `level`, `text`, and for a line that is itself a JSON object its `message` (`msg`, `message` or `event`) and its other `fields`; `?follow=true` sends its lines so far, then each new one as it comes (looked for every 200 ms), and ends with the job. 503 when the database that has it cannot be read |
| `GET` | `/api/v1/pipelines/{pipeline}/log` | token | The log of a pipeline: the lines of all its jobs in the order they were written, each after its job (`build    out | …`); `?timestamps=`, `?level=` as for the log of a job, `?format=jsonl` with each entry's `job` (its `number` its own in the log of that job) |
| `GET` | `/api/v1/pipelines/{pipeline}/jobs/{job}/history` | token | The history of a job: its runs in the pipelines of the same name of the same repository (the job of the same id, wherever it is in each), newest first, 30 at most; each with its pipeline, its place there, its branch, how it ended, its attempts, its machine, its start and end |
| `GET` | `/api/v1/pipelines/{pipeline}/jobs/{job}/diagnosis` | token | Why a job did not pass, read from what the server knows of it (no assistant needed): a summary (`failed at step 2, exit code 127`), the step and its command, what its exit code most likely means (a command not found, named; killed, most often out of memory, with its limit and what it held; a segmentation fault…), what the job was not given (no `checkout` step before a file is missing, no network, a full disk), its time limit when it ran out of time, and the lines of its log that show it (12 at most), numbered as in the whole log. 409 for a job that did not end badly |
| `POST` | `/api/v1/pipelines/{pipeline}/jobs/{job}/debug` | token (`debug`) | Run the job again, alone, to be debugged (`{"time": "30m"}`, 2h at most): a new pipeline (201), whose job opens a shell once its checkouts are done |
| `POST` | `/api/v1/pipelines/{pipeline}/jobs/{job}/input` | token (`debug`) | Lines typed in the shell of a job run to be debugged (`{"lines": ["ls"], "end": false}`; `end`: its input ends); 409 for any other job, or once it ended |
| `POST` | `/api/v1/pipelines/{pipeline}/jobs/{job}/explain` | token (`run`) | Why a failed job failed, from the assistant of the server when it has one (404 otherwise): the explanation, the model, the lines of the log it was sent. 403 when the policy of the server leaves that out (`--assistant-about`) |
| `POST` | `/api/v1/pipelines/{pipeline}/summary` | token (`run`) | A pipeline that ended, or the pull request it ran for, summed up by the assistant of the server: `summary`, the `model`, and the facts it was `sent`, whole (its jobs, failed tests, changes, analysis, caches and the advice on its workflow, the secrets of its jobs masked; no line of a log). 404 without an assistant, 403 when it may not be asked about `pipelines` (`--assistant-about`), 409 for a pipeline that runs, 502 when the model refuses or does not answer |
| `POST` | `/api/v1/releases/{version}/summary` | token (`run`) | The same for a release, against the one before it of the same repository: its notes, its files, its packages and their known vulnerabilities; `releases` in `--assistant-about` |
| `POST` | `/api/v1/assistant/workflow` | token (`run`) | A workflow written by the assistant (`{"wish": "test on stable and beta"}`), or changed as asked (`current`, the text of the workflow): the `workflow`, the `model`, and in how many `tries`: what RUNIX does not read is sent back to the model with its problems, and the third time asked for again from the beginning (502 after that). Nothing is started nor kept. 422 for an empty wish, or a workflow that includes others; `workflows` in `--assistant-about` |
| `GET` | `/api/v1/pipelines/{pipeline}/archive` | token | The artifacts of a pipeline as one archive, streamed: `?format=zip` (by default), `tar` or `tar.gz`, `job=` (its id) and `name=` (of the artifact) to narrow it; each file at `JOB/ARTIFACT/PATH` and a `SHA256SUMS` beside them, as `sha256sum --check` reads it (with `--artifact-hashes`, `SHA512SUMS`, `SHA3-256SUMS` and `B3SUMS` too). Every file is checked against its SHA-256 before the archive starts (500, and no archive, when one is damaged); 404 when no artifact is left, 400 for another format, 409 under `--require-signed-artifacts` when the signature of one no longer holds |
| `GET` | `/api/v1/pipelines/{pipeline}/jobs/{job}/artifacts/{name}/{*path}` | token | A file of an artifact, checked against its SHA-256, given in `X-Checksum-Sha256` (of the file, whatever its encoding); compressed (`Content-Encoding: gzip`, `Vary: Accept-Encoding`) for a client that takes gzip when that makes it smaller (and with `--artifact-hashes`, its other hashes in `X-Checksum-Sha512`, `X-Checksum-Sha3-256`, `X-Checksum-Blake3`) (409 under `--require-signed-artifacts` when the signature of the artifact no longer holds) |
| `GET` | `/api/v1/tests` | token | The tests of the pipelines: `?runs=N&branch=…&runner=…&platform=…`; with `flakiness`, how each flaky test evolved (its `test`, the `commits` it was flaky on, the latest first, the `runs` of those commits that ran it and its `failures` there, its `last_failure` and the runs it `passed_since`); with `coverage`, that of the last pipeline with a coverage report against the one before (`before`, the points it lost as `dropped`, the files that fell as `[path, before, now]`); with `first`, the tests to run first, the most likely to reveal a regression (each with its `test`, `name`, the runs it `failed` in, whether it is `new`, its usual `duration` and its `score`); with `unneeded`, the tests possibly useless (each with its `test` and `why`: `{"kind": "skipped", "runs", "since"}` or `{"kind": "duplicate", "times"}`); with `estimate`, what the tests of the last pipeline would take on the next one, each at its usual duration (`total`, `low` and `high`, from the `runs` looked at, the `new` tests timed once); with `parallelism`, the shards the tests of the last pipeline would split into at their usual durations (`options` as `[shards, longest]`, the suggested `shards`, and the `split`, each shard with its `duration` and `tests`) |
| `GET` | `/api/v1/measures` | token | How what the jobs measured (`measures:` steps) changed over the runs of each branch, the worst change first: `?project=`, `&branch=`, `&job=`, `&name=` (a part of their name), `&runs=` (50 by default). Each with its `points` (the `run`, its `commit`, its `value`), its `first` and its `last` (the medians of its first and of its last five runs, or of half of them when they are fewer than ten) and how much `worse` it became, in percent (negative: better). Pull requests are not runs of a branch |
| `GET` | `/api/v1/caches` | token | The folders jobs keep (`cache: cargo`, or `cache: { directories }`) the server holds: repository, platform, job, branch, key, size, SHA-256, the machine that kept them, `kept_at` and `used_at`; `?repository=&branch=&job=` narrows the list |
| `DELETE` | `/api/v1/caches` | token (run) | Forgets the folders of a repository, `?repository=URL` (`&branch=`, `&job=` narrow it), as `travis cache --delete`: the next run of their jobs starts without them; their files go with the next collection. Answers `forgotten`, what it forgot |
| `GET` | `/api/v1/secrets` | token | The secrets, without their values |
| `PUT` | `/api/v1/secrets/{name}` | token | Set or replace a secret: repository (or `organisation`, for all its repositories, with a token that reaches `ORG/*`), branches, `jobs` (globs on their id: kept from the others), `pipelines` (globs on their name: kept from the other pipelines), value; or `environment`, for the deployments to it only (not with branches); `expires_in` (seconds) for a temporary one, given to no job once its time is up, then removed; `approval: true` for one given only to a manual job a person approved; `from: "vault:PATH#FIELD"` instead of a value, for one kept in the HashiCorp Vault of the server (`VAULT_ADDR`, `VAULT_TOKEN`), read there and again every 5 seconds (400 without a Vault, 502 when Vault does not give it); or `from: "vault-dynamic:PATH[#FIELD]"`, for a dynamic one, issued by Vault for each job under a lease revoked when it ends (each field as `NAME_FIELD`, or the one named as `NAME`) |
| `DELETE` | `/api/v1/secrets/{name}` | token | Remove a secret: `?repository=…` (or `?organisation=…`), and `&environment=…` for the one of an environment |
| `GET` | `/api/v1/releases` | token | The releases, the newest first; `?package=pkg:npm/chalk@5.6.1`: those that hold this package (without a version: at any). `dependencies` is what the server read in the lockfiles of the commit (`packages`, `read`, `unread`, `not_in_sbom`, `missing`, `unpinned`, or `failed`), `checked` what OSV said last (`at`, `findings`, each with `since`) |
| `POST` | `/api/v1/releases` | token | Make a release (a draft) from a pipeline that is done |
| `GET` | `/api/v1/releases/{version}` | token | A release: notes, files, checksums, provenance |
| `GET` | `/api/v1/releases/{version}/SHA256SUMS` | token | Its checksums, as `sha256sum` writes them |
| `GET` | `/api/v1/releases/{version}/lineage` | token | Its lineage: commit, pipeline, jobs and tests, artifacts and their signatures, SBOM, its signature, deployments, each link checked now (`holds`) |
| `GET` | `/api/v1/releases/{version}/compare/{other}` | token | The two releases compared, `{version}` before `{other}`: each side (commit, branch, pipeline, outcome, tests, SBOM packages, the environments it runs in now), the files added, removed or changed (SHA-256 and size before and after; the others counted), the jobs whose result or tests differ, the tools whose version differs; 404 if either is not there |
| `GET` | `/api/v1/signing-key.pem` | none | The same key as a PEM file, for `runix verify`, cosign and openssl |
| `GET` | `/api/v1/signing-keys` | token | The public keys the server knows: `current`, `former` (what they signed still holds), `distrusted` |
| `PUT` | `/api/v1/signing-keys/{key}` | token (`policies`) | `{"trusted": true}`: a key the server had before (hexadecimal), what it signed holds; `{"trusted": false}`: a stolen one, nothing it signed holds any more (409 for the one in use) |
| `GET` | `/api/v1/signing-key` | token | The public key the releases are signed with (Ed25519, in hexadecimal) |
| `POST` | `/api/v1/releases/{version}/publish` | token | Publish it |
| `POST` | `/api/v1/releases/{version}/unpublish` | token | Unpublish it |
| `GET` | `/api/v1/environments` | token | The environments and the version each runs |
| `GET` | `/api/v1/environments/{name}` | token | An environment and its journal |
| `PUT` | `/api/v1/environments/{name}` | token | Create an environment, or change how it deploys |
| `POST` | `/api/v1/environments/{name}/deploy` | token | Deploy a release there |
| `POST` | `/api/v1/environments/{name}/{action}` | token | `lock`, `unlock` or `rollback` |
| `GET` | `/api/v1/previews` | token | The preview environments of the pull requests: address, commit, state, when they expire |
| `GET` | `/api/v1/deployments/{id}` | token | A deployment |
| `POST` | `/api/v1/deployments/{id}/{action}` | token | `approve` or `cancel` a deployment that waits |
| `GET` | `/api/v1/incidents` | token | The incidents of the deployments, the latest first: a deployment that failed opens one on its environment (or adds to the one open there); its `timeline` (`at`, `what`, `by`) has the failure, the rollback that followed and how it ended, a deployment that brought the environment back; its `state`: `open`, `acknowledged`, `resolved` |
| `POST` | `/api/v1/incidents/{id}/{action}` | token | `acknowledge` (someone is on it) or `resolve` an incident, with `{"note": "…"}` or nothing; who did it is in its timeline |
| `POST` | `/api/v1/hooks/git` | webhook signature | A push or a pull request from the Git forge (HMAC-SHA256 with the webhook secret; from GitLab, the secret as `X-Gitlab-Token`, and its merge requests; from Bitbucket Cloud, `X-Hub-Signature` and `X-Event-Key`): starts the pipeline its trigger accepts; a fork's pull request never gets a secret; a pull request closed has its previews destroyed; a delivery sent again starts nothing twice (`200`, the pipeline of the first time). With `X-Runix-Event: start`, another system starts the workflow of a repository (the body of `/api/v1/pipelines/start`) when its trigger says `webhook: true` |
| `GET` | `/api/v1/lab/faults` | token | RUNIX LAB: the faults in force (only with `--lab`) |
| `POST` | `/api/v1/lab/faults` | token | Inject a fault: its `kind` (`machine-offline`, `machine-quarantine`, `network-loss`, `job-fail`, `storage-unavailable`, `api-failure`…), its `target` (an agent, a job), `ms`, `code`, `percent`, and `duration` (until cleared otherwise); 404 for an agent that is not there |
| `DELETE` | `/api/v1/lab/faults` | token | Clear every fault |
| `GET` | `/api/v1/health` | token | Every service checked: database, artifact store, disk, secrets, agents, queue, scheduler, cache, registry, webhooks (503 when one is down) |
| `GET` | `/api/v1/advice` | token | What would make the pipelines faster, what saves the most first (`?project=acme/app`, `?branch=main`), read from the last 100 runs of each workflow: `about` (`slower`, `order`, `matrix`, `cache`, `machines`), the job (`of`), what was `seen`, what to do (`then`), `saves_ms` at each run (`machine`: of machine time) and, for a job that got slower, the `pipeline` it began with |
| `GET` | `/api/v1/alerts` | token | What is wrong now, by the rules built in (`backup-failed` and `backup-late` among them) and those of `--notify`; once raised, with its number (`id`), `since` (milliseconds since 1970) and who `acknowledged` it; `?all=true`: the last 500 raised, the latest first, with `until` for those that are over |
| `POST` | `/api/v1/alerts/{id}/acknowledge` | token | Say who is on an alert, with `{"note": "…"}` or nothing; 409 when someone is already, or when it is over |
| `GET` | `/api/v1/audit` | token | The audit trail, the newest first, each action with `origin` (`api`, `cli`, `web`, `webhook`, `agent`, `cron`) and `project` (that of its pipeline, or the project made or removed): `?limit=N`, `since`, `until` (seconds since 1970), `actor`, `action`, `project` (whatever its case); `format=csv` or `jsonl`: an export, the oldest first |
| `GET` | `/api/v1/whoami` | token | The name, role and permissions of the token |
| `GET` | `/api/v1/openapi.json` | none | The API as an OpenAPI 3.1 document, made from this table: every route with its path parameters, what it does, who may call it (the schemes `token`, `agent`, `basic`, `raw`, `query`, `session`) and a tag; for Swagger UI, a client generator or another tool |
| `GET` | `/api/v1/events` | token | A WebSocket (`ws://`, `wss://`): what changes on the server as it happens, each change once, a text message of JSON with its `type`: `pipeline` (made, its progress: `done` jobs of `jobs`, or its `outcome` once every job is done; sent after the last events of its jobs), `job` (`state`, `detail`, `agent`, `attempts`, why it waits), `line` (with `?logs=true`: a line of a job's log, its `number` from 1, `stream`, `text`, `at`), `runner` (an agent: `online`, `paused`, `running`, `capacity`, and `machine`: the memory, load and disk its machine measured at its last heartbeat), `notification` (an event the server noticed from then on, as `/api/v1/notifications` says it: `at`, `event`, `title`, `text`, `path`…). At first the pipelines not done and the agents; `?pipeline=ID`: that pipeline only, all of it, its log so far, no notification (404 if there is none). A token limited to projects hears of their pipelines and what was noticed of them only (403 for another's), and of no agent. The server is looked at every 200 ms: a state shorter than that may not be seen. With `Accept: text/event-stream` and no WebSocket asked for, the same events as server-sent events: each a `data:` line of its JSON then an empty line, a comment every 15 s while nothing changes; neither asked for: refused. It lasts as long as its token: revoked or expired, the stream is closed within seconds (a WebSocket with the code 1008 and the reason) |
| `GET` | `/api/v1/schedules` | token | The schedules of `trigger: cron:` the server keeps, by repository and branch, from the workflow of the last push the webhook received: `repository`, `branch`, `cron` (the expressions), `after` (the pipelines whose end starts one, `trigger: pipeline:`), `commit`, `next` (the next minute one comes due, UTC), `last` (the last one), `pipeline` (what it started) or `skipped` (why none); `?repository=` (or its project). A token limited to projects sees theirs only. Kept in PostgreSQL when there is one |
| `GET` | `/api/v1/notifications` | token | The events the server noticed, the newest first (the last 200), whether or not it has channels: `at` (milliseconds since 1970), `event`, `title`, `text`, `path` (where to look on the server), `pipeline`, `branch`, `environment`; `?event=failed` keeps one kind (400 for one that is not). A token limited to some projects sees the events of their pipelines only (no deployment, no runner) |
| `GET` | `/api/v1/tokens` | token | The named tokens: name, role, maker, creation, expiry, revocation (never their values) |
| `POST` | `/api/v1/tokens` | token | Make one: `{ name, role, expires_in, projects }` (seconds; `projects`: `owner/name` or `owner/*`, every project when absent), or `{ name, team, expires_in }` for a member of a team; its value is in the answer, only there |
| `DELETE` | `/api/v1/tokens/{name}` | token | Revoke one: refused from then on; its web sessions end, and within seconds the streams of events and the logs followed that it opened |
| `GET` | `/api/v1/organisations` | token | The organisations (the owners of the projects of the pipelines): their projects, pipelines, jobs running, jobs held by their quota, quota (`runix server --quota`), and the names of the machines reserved to them or to projects of theirs (`agents`) |
| `GET` | `/api/v1/organisations/{name}/members` | token (admin) | Who reaches its projects: the tokens the server started with (`server`, `owner`), and each named token that works (neither revoked nor expired) whose projects, its own or its team's now, include some of the organisation's or are every project: `name`, `role`, `team`, `projects` (those of the organisation; none: every project), `expires_at`; never their values. 400 for a name that cannot be an organisation |
| `PUT` | `/api/v1/organisations/{name}/quota` | token (admin) | `{"jobs": 6}`: the most of its jobs that run at once (`*` for every organisation without one of its own), `{"jobs": null}` for none of its own; kept over a restart, ahead of `--quota`. Answers `{"organisation", "jobs"}`, the quota it has then (that of `*` when none of its own) |
| `GET` | `/api/v1/policies` | token | The security policies as they are now: `require_sbom`, `block_vulnerabilities` (a level, or null), `block_findings` (a level; left out when off), `block_leaks`, `require_signed_artifacts`, `isolate_forks`, `approve_forks`, `public_badges`, `allow_licenses` and `deny_licenses` (lists of SPDX ids, left out when empty), `min_tests` and `min_coverage` (a percentage; left out when off), `runner_capabilities` and `min_agent_version` (what a runner needs to be given jobs), `offline_jobs` (the patterns of the jobs that get no network), `exceptions` (the vulnerabilities accepted: `id`, `until`, `reason`; left out when empty) |
| `PUT` | `/api/v1/policies` | token (policies) | Changes those it names (`{"require_sbom": true, "block_vulnerabilities": "high", "block_findings": "high"}`, `"off"` for none; `{"allow_licenses": ["MIT", "Apache-2.0"], "deny_licenses": []}`, an empty list for none; `{"min_tests": 25, "min_coverage": 80}`, `0` for none; `{"runner_capabilities": ["docker"], "min_agent_version": "0.2.0"}`, `[]` and `"off"` for none, the runners held to them at once; `{"offline_jobs": ["test*"]}`, for the pipelines created after; `{"exceptions": [{"id": "GHSA-…", "until": "2027-01-31", "reason": "not reachable"}]}`, all of them, `[]` for none), all or none; kept over a restart, ahead of the options of the server; in the audit trail as `policy.set`, with what changed |
| `GET` | `/api/v1/teams` | token | The teams: name, role, projects, maker, and the tokens of their members that still work |
| `PUT` | `/api/v1/teams/{name}` | token | Make or change one: `{ role, projects }`; its members take them at once, and their web sessions end |
| `DELETE` | `/api/v1/teams/{name}` | token | Remove one: the tokens of its members are refused from then on |
| `GET` | `/api/v1/projects` | token | The projects the token reaches: name (the path of the repository), repository, description, maker, and their pipelines |
| `POST` | `/api/v1/projects` | token | Make one from its repository: `{ repository, description }`; `409` if it exists, `403` beyond the projects of the token |
| `DELETE` | `/api/v1/projects/{*name}` | token | Remove one (`acme/app`); its pipelines stay |
| `GET` | `/api/v1/invitations` | token | The invitations: id, role, projects, maker, expiry, who took them (the name of the token, or the id of the agent), revocation (never their codes) |
| `POST` | `/api/v1/invitations` | token | Invite: `{ role, projects, expires_in }` or `{ team, expires_in }` (seconds, 7 days when absent); its code is in the answer, only there |
| `DELETE` | `/api/v1/invitations/{id}` | token | Revoke one not taken yet |
| `POST` | `/api/v1/invitations/accept` | its code | Take one, once: `{ code, name }` (an agent that registers takes one too: its code is its `token`); a named token of its role and projects, its value in the answer, only there |
| `GET` | `/api/v1/nodes` | token | The nodes of a cluster, their role and address (served by any node, within the same limits per address; any token of the server, named or not; 403 for one limited to projects, as the nodes belong to every project) |
| `GET` | `/metrics` | token | The metrics, in the Prometheus text format |
| `GET` | `/registry/cargo/index/config.json` | token | The Cargo registry: where it downloads from and publishes to; `auth-required` |
| `GET` | `/registry/cargo/index/{*path}` | token | The index file of a crate (`he/ll/hello-runix`): one line of JSON per version, the oldest first |
| `PUT` | `/registry/cargo/api/v1/crates/new` | token | `cargo publish`: a new version, never one already published (409), checked against its `.crate` archive |
| `GET` | `/registry/cargo/api/v1/crates` | token | `cargo search`: `?q=TEXT&per_page=N`, the newest version of each crate |
| `GET` | `/registry/cargo/api/v1/crates/{name}/{version}/download` | token | The `.crate` file |
| `DELETE` | `/registry/cargo/api/v1/crates/{name}/{version}/yank` | token | `cargo yank`: new projects no longer pick it |
| `PUT` | `/registry/cargo/api/v1/crates/{name}/{version}/unyank` | token | `cargo yank --undo` |
| `GET` | `/registry/npm/{*rest}` | token | The npm registry: `NAME` (`@scope%2fname`: every version, the dist-tags, when each was published; the tarballs at this server), `NAME/-/FILE.tgz`, `-/package/NAME/dist-tags`, `-/whoami`, `-/ping`, `-/v1/search?text=&size=` |
| `PUT` | `/registry/npm/{*rest}` | token | `NAME`: `npm publish`, one new version, never one already published (409), checked against its tarball and its `integrity`; `-/package/NAME/dist-tags/TAG`: a dist-tag |
| `DELETE` | `/registry/npm/{*rest}` | token | `-/package/NAME/dist-tags/TAG`: a dist-tag removed (never `latest`); a version is never unpublished (403) |
| `GET` | `/registry/releases/` | token or web session | The published releases, the newest first: version, Git tag, repository, commit, signature, and each file (`name`, `sha256`, `size`, `url`, who attached it) |
| `GET` | `/registry/releases/{version}/{*file}` | token or web session | A file of a release (`ARTIFACT/PATH`, `attached/FILE`) or its `SHA256SUMS`, with `X-Checksum-Sha256`, or its [provenance](provenance.md) (`provenance.sigstore.json`, `provenance.intoto.jsonl`; 404 with the reason when its workflow is not that of the commit); `latest` for the newest published; a draft by its version; an unpublished release never (404) |
| `PUT` | `/registry/releases/{version}/{*file}` | token or web session | `FILE`: the body attached to the draft as `attached/FILE`, checked against `X-Checksum-Sha256` when given, a program with `X-Executable: true`; listed in its checksums and signed with it; never on a published release (409), never replaced (409) |
| `GET` | `/registry/maven/{*path}` | token (Basic, any user) | The Maven repository: a file (`GROUP/…/ARTIFACT/VERSION/FILE`), a `maven-metadata.xml`, or the checksum of either (`.md5`, `.sha1`, `.sha256`, `.sha512`), computed from the file |
| `PUT` | `/registry/maven/{*path}` | token (Basic, any user) | `mvn deploy`: a file of an artifact (its name `ARTIFACT-VERSION…`; never replaced, 409, unless the same bytes), its checksum (checked against it, 400), or the metadata (replaced) |
| `DELETE` | `/registry/maven/{*path}` | token (Basic, any user) | A file is never removed (403) |
| `GET` | `/registry/generic/` | token | Every generic package: its versions, their files (`file`, `sha256`, `size`, `by`, `at`) |
| `GET` | `/registry/generic/{*rest}` | token | `PACKAGE`: its versions and their files; `PACKAGE/VERSION/FILE`: the file, with `X-Checksum-Sha256` (`HEAD`: only its headers) |
| `PUT` | `/registry/generic/{*rest}` | token | `PACKAGE/VERSION/FILE`: the body is the file (streamed, up to 1 GiB), checked against `X-Checksum-Sha256` when given; never replaced (409); 201 with what is kept of it |
| `DELETE` | `/registry/generic/{*rest}` | token | A file is never removed (403) |
| `GET` | `/registry/pypi/simple/` | token (Basic, any user) | The Python package index (PEP 503): a link to each project |
| `GET` | `/registry/pypi/simple/{project}/` | token (Basic, any user) | A link to each file of the project, with its SHA-256 and `data-requires-python`; a name not normalized is sent to its normalized page (301) |
| `GET` | `/registry/pypi/files/{filename}` | token (Basic, any user) | A wheel or a source distribution |
| `POST` | `/registry/pypi/legacy/` | token (Basic, any user) | `twine upload`: a wheel (`.whl`) or a source distribution (`.tar.gz`), checked against its metadata (`METADATA`, `PKG-INFO`) and its `sha256_digest`; a file is never replaced (400 `File already exists`) |
| `GET` | `/registry/rubygems/names` | token (raw, or Basic with any user) | The RubyGems compact index: the name of every gem |
| `GET` | `/registry/rubygems/versions` | token (raw, or Basic with any user) | Every gem, its versions and the MD5 of its `info` |
| `GET` | `/registry/rubygems/info/{name}` | token (raw, or Basic with any user) | A line per version of the gem: its runtime dependencies, the SHA-256 of its file, the Ruby and RubyGems it needs |
| `GET` | `/registry/rubygems/quick/Marshal.4.8/{file}` | token (raw, or Basic with any user) | `NAME-VERSION.gemspec.rz`: the specification of a version, marshalled and deflated, as `gem install` reads it |
| `GET` | `/registry/rubygems/gems/{file}` | token (raw, or Basic with any user) | `NAME-VERSION.gem`, with `X-Checksum-Sha256` |
| `POST` | `/registry/rubygems/api/v1/gems` | token (raw, as `gem push` sends its API key) | `gem push`: the body is the gem, read from its specification (`metadata.gz`); a version is never replaced (409) |
| `GET` | `/registry/helm/{*path}` | token (Basic with any user) | A classic Helm repository of the charts that `helm push` put in the container registry: `FOLDER/index.yaml` lists those of `oci://SERVER/FOLDER`, `FOLDER/NAME-VERSION.tgz` is one of them (`.prov`: its provenance) |
| `GET` | `/registry/nuget/index.json` | anyone | The service index of the NuGet feed (V3): where each of its parts is, and nothing else |
| `GET` | `/registry/nuget/v3-flatcontainer/{id}/index.json` | token (Basic with any user, or `X-NuGet-ApiKey`) | The versions of a package, those hidden too, as `dotnet restore` reads them |
| `GET` | `/registry/nuget/v3-flatcontainer/{id}/{version}/{file}` | token (Basic with any user, or `X-NuGet-ApiKey`) | `ID.VERSION.nupkg`, with `X-Checksum-Sha256`, or `ID.nuspec` |
| `GET` | `/registry/nuget/registration/{id}/{file}` | token (Basic with any user, or `X-NuGet-ApiKey`) | What is known of the versions of a package (`index.json`), or of one (`VERSION.json`): its dependencies, whether it is listed |
| `GET` | `/registry/nuget/query` | token (Basic with any user, or `X-NuGet-ApiKey`) | The packages that have the words of `?q=` in their name, their description or their tags (`skip`, `take`, `prerelease`, `packageType`) |
| `GET` | `/registry/nuget/autocomplete` | token (Basic with any user, or `X-NuGet-ApiKey`) | The names that `?q=` completes, or the versions of `?id=` |
| `PUT` | `/registry/nuget/package/` | token (`X-NuGet-ApiKey`, `release`) | `dotnet nuget push`: a form that holds the package, read from its `.nuspec`; a version is never replaced (409) |
| `DELETE` | `/registry/nuget/package/{id}/{version}` | token (`X-NuGet-ApiKey`, `release`) | `dotnet nuget delete`: hidden from the searches, still there for whoever has its version |
| `POST` | `/registry/nuget/package/{id}/{version}` | token (`X-NuGet-ApiKey`, `release`) | Shown again |
| `GET` | `/v2/` | token | The container registry (OCI Distribution): 200 with a token; 401 with `WWW-Authenticate: Basic` without one, so that `docker login` sends it |
| `GET` | `/v2/{*rest}` | token | `NAME/manifests/REFERENCE` (a tag or a digest; also `HEAD`), `NAME/blobs/DIGEST` (also `HEAD`), `NAME/tags/list` (`?n=&last=`), `_catalog`, `NAME/blobs/uploads/ID` (how much of an upload arrived) |
| `POST` | `/v2/{*rest}` | token | `NAME/blobs/uploads/`: an upload starts (202 and where to send it); with `?digest=`, the whole blob in one request; with `?mount=&from=`, a blob kept already |
| `PATCH` | `/v2/{*rest}` | token | `NAME/blobs/uploads/ID`: a piece of a blob |
| `PUT` | `/v2/{*rest}` | token | `NAME/blobs/uploads/ID?digest=`: the upload ends, checked against its digest; `NAME/manifests/REFERENCE`: a manifest (an image or an index, Docker's or OCI's), refused if a blob it needs was never pushed |
| `DELETE` | `/v2/{*rest}` | token | `NAME/manifests/TAG`: the tag; `NAME/manifests/DIGEST`: the manifest and its tags; `NAME/blobs/uploads/ID`: an upload given up |
| `GET` | `/health` | none | `ok`, for a load balancer |
| `GET` | `/install` | none | A script for `sh` that puts the `runix` command of this server on a Linux machine or a Mac, checked against its SHA-256, and makes it an agent when `RUNIX_TOKEN` is set ([operations](operations.md#a-machine-in-one-command)) |
| `GET` | `/install.ps1` | none | The same for the PowerShell of a Windows machine |
| `GET` | `/install/{program}` | none | The `runix` command for a system and a processor (`runix-linux-x86_64`, `runix-macos-aarch64`, `runix-windows-x86_64.exe`), with `X-Checksum-Sha256`: the one the server runs, and those put in the folder `programs` of its data; 404 for the others |
| `GET` | `/badge.svg` | token, or `token=` in the query (none with `--public-badges`) | The badge of a branch (`?branch=`, `pipeline=`, `label=`): an SVG image of its last pipeline that ended, among those the token reaches |
| `GET` | `/` | web session | The web interface: an overview (pipelines by state, success rate, mean time, agents, memory of their machines, alerts, latest deployments), the pipelines and the agents |
| `GET` | `/ui.css` | none | Its style sheet |
| `GET` | `/login` | none | The sign-in page; with an identity provider (`--oidc-issuer`), a link to sign in with it |
| `GET` | `/login/oidc` | none | To the identity provider (OpenID Connect, authorization code flow): a `state` bound to this browser by an `HttpOnly`, `SameSite=Lax` cookie, a `nonce`, PKCE (`S256`); 404 without a provider, 502 when it does not answer |
| `GET` | `/login/oidc/callback` | none (the provider's answer) | Back from the provider: once, in the browser that began it (400 otherwise), the code traded for an ID token (as a confidential client with `RUNIX_OIDC_CLIENT_SECRET`), which must be signed by a key of the provider (RSA, ECDSA, EdDSA; never a shared secret), of its issuer, for this client, not expired, with the nonce, naming an email the provider verified that `--oidc-allow` allows (403 with why otherwise); then a session of the `--oidc-role` role, named by that email |
| `GET` | `/login/github` | none | To GitHub (OAuth2, authorization code flow of an OAuth App): a `state` bound to this browser by an `HttpOnly`, `SameSite=Lax` cookie, PKCE (`S256`), the scopes `read:user user:email`; 404 without `--github-client-id` |
| `GET` | `/login/github/callback` | none (GitHub's answer) | Back from GitHub: once, in the browser that began it (400 otherwise), the code traded for an access token with the secret of the OAuth App, then `/user` and `/user/emails` asked with it (and nothing else; it is kept nowhere); a session of the `--github-role` role named `github:LOGIN` when `--github-allow` names the login, an address GitHub verified, or its domain (403 with why otherwise, or when GitHub refused) |
| `POST` | `/login` | none | Sign in with a token |
| `POST` | `/logout` | web session | Sign out |
| `GET` | `/system` | web session (admin) | The server's own log, its last 1000 events, each line dated and of its level, errors and warnings counted |
| `GET` | `/agents/{agent}` | web session (runners) | An agent and its log, each line dated and of its level |
| `POST` | `/agents/{agent}/pause` | web session (runners) | Pause it, then show it |
| `POST` | `/agents/{agent}/quarantine` | web session (runners) | Put it in quarantine, for the `reason` given, then show it |
| `POST` | `/agents/{agent}/resume` | web session (runners) | Resume it, then show it |
| `GET` | `/pipelines/{pipeline}/jobs/{job}` | web session | A job and its log: `?q=` searches it (any case), `?stream=out`, `err` or `runix` narrows it, `?level=error`, `warning` or `info` keeps its lines of that level or worse (each error and warning marked, how many of each counted; a line that is a JSON object shown as its message and its fields), `?page=` (500 lines each, the last by default); for a job that did not pass, its diagnosis (each line linked to its place in the log); what its steps consumed (CPU time, CPUs busy on average, peak memory, workspace); its variables and the names of its secrets; its history, when it ran before; on a server with a database, how much its log weighs and how small it is kept once the job ended |
| `GET` | `/pipelines/{pipeline}/log.txt` | web session | The log of a pipeline, all its jobs together as they wrote, as a file to save; `?timestamps=`, `?level=`, `?format=jsonl` |
| `GET` | `/pipelines/{pipeline}/jobs/{job}/log.txt` | web session | The whole log of a job, as a file to save; `?timestamps=true` with when each line was written, `?level=` only the lines of that level or worse, `?format=jsonl` as JSON Lines |
| `POST` | `/pipelines/{pipeline}/jobs/{job}/approve` | web session (`approve`) | Approve a manual job that waits, then show it |
| `POST` | `/pipelines/{pipeline}/jobs/{job}/retry` | web session (`run`) | Run a job that did not pass again, then show it |
| `GET` | `/pipelines/{pipeline}` | web session | A pipeline: the graph of its jobs (drawn by the server, in SVG; `?zoom=`: `25`, `50`, `75`, `100`, `150`, `200` or `300` percent, or `fit`, as wide as the page), then its jobs with what each waits for |
| `POST` | `/pipelines/{pipeline}/replay` | web session | Replay it |
| `GET` | `/pipelines/{pipeline}/cancel` | web session | Asks once more before it is cancelled |
| `POST` | `/pipelines/{pipeline}/cancel` | web session (`run`) | Cancel it, then show it |
| `POST` | `/pipelines/{pipeline}/pause` | web session (`run`) | No other job starts, then show it |
| `POST` | `/pipelines/{pipeline}/resume` | web session (`run`) | Its jobs start again, then show it |
| `POST` | `/pipelines/{pipeline}/approve` | web session (`approve`) | One of a pull request from a fork, that waits for it, runs; then show it |
| `GET` | `/pipelines/{pipeline}/jobs/{job}/cancel` | web session | Asks once more before a job is cancelled |
| `POST` | `/pipelines/{pipeline}/jobs/{job}/cancel` | web session (`run`) | Cancel a job, then show it |
| `POST` | `/pipelines/{pipeline}/jobs/{job}/explain` | web session (`run`) | Why it failed, asked of the assistant of the server when it has one: a page |
| `POST` | `/pipelines/{pipeline}/summary` | web session (`run`) | The pipeline summed up by the assistant: a page |
| `GET` | `/pipelines/{pipeline}/jobs/{job}/artifacts/{name}/{*path}` | web session | Download a file of an artifact |
| `GET` | `/tests` | web session | The tests |
| `GET` | `/measures` | web session | How what the jobs measured changed over the runs of each branch: a line for each measure |
| `GET` | `/start` | web session | Start a pipeline: its repository and its branch or tag, then (`?repository=…&ref=…`) a field for each parameter of the workflow it has there; what is wrong is said on the page (422), as for who may not `run` (403) |
| `POST` | `/start` | web session | Start it with these values (`parameter.NAME`), then show it; or the same page, with what is wrong and what was written |
| `GET` | `/write` | web session | Have the assistant of the server write a workflow: what it should do, and the workflow to change if there is one; the page says when the server has none (404) or may not be asked about them (403) |
| `POST` | `/write` | web session (`run`) | The same page with the workflow it wrote, that RUNIX reads, its jobs, and what to change next; nothing is started |
| `GET` | `/analytics` | web session | The pipelines of a period (`?since=7d`, `30d` by default, a year at most) day by day, drawn by the server in SVG (each day's figures in its tooltip): how many passed and failed, their median time, how long their jobs waited for a machine once they could start (median), the share of the cached jobs reused, the machine time of their jobs, split by what their steps did (each step timed from its dated `$ command` line to the next: downloading — a clone, a pull, dependencies fetched or installed —, building, testing, other, from its first command that says one), the resources their jobs consumed as their agents measured them (CPU time together, the most memory a job held, the largest workspace one left); for whoever sees every project, the runners: the share of the period they were online and the share of their capacity online (the time they were online times the jobs they run at once) their jobs used, day by day and runner by runner; then the same as a table. Then how often the team delivered: the releases made (and published) and the deployments (failed ones, rollbacks) day by day, with the share of deployments that failed and of rollbacks for a deployment. A token limited to some projects counts their pipelines only, and sees no delivery (it belongs to every project) |
| `GET` | `/advice` | web session | The advice: what would make the pipelines faster, what saves the most first |
| `GET` | `/organisations` | web session | The organisations: their projects, their jobs running out of their quota, those it holds |
| `GET` | `/organisations/{name}` | web session | An organisation: its projects and machines; with `admin`, its quota, who reaches it, and a form to invite someone |
| `POST` | `/organisations/{name}/quota` | web session (`admin`) | Change its quota (`jobs`; nothing: none of its own), then show it |
| `POST` | `/organisations/{name}/invite` | web session (`admin`) | Invite someone to some of its projects (`role`, `projects`); the code is on the page that answers, only there |
| `POST` | `/organisations/{name}/members/{token}/revoke` | web session (`admin`) | Revoke the token of someone who reaches it, for every project it had, then show it |
| `GET` | `/alerts` | web session | The alerts: what is wrong now, since when and who is on it, then those that are over |
| `POST` | `/alerts/{id}/acknowledge` | web session | Whoever is signed in is on that alert |
| `GET` | `/notifications` | web session | The same events, the newest first, a card each with its kind and a link to its pipeline, environment or runner; a pill a kind there is, with how many (`?event=failed`); whether this device is told, of what, and one's devices |
| `POST` | `/notifications/devices` | web session | What the script of that page sends: the subscription of the browser (`endpoint`, `keys`) and the `events` it is told of; `again`: only back on the page; `stop`: told no more. Answers `events` |
| `POST` | `/notifications/devices/forget` | web session | One of one's devices (`id`) is told no more |
| `GET` | `/device.js` | none | The script of that page |
| `GET` | `/worker.js` | none | What the browser runs when it is told something |
| `GET` | `/manifest.webmanifest` | none | What makes the interface an application of the phone |
| `GET` | `/icons/{name}` | none | Its icons (`icon-192.png`, `icon-512.png`, `icon-maskable-512.png`, `apple-touch-icon.png`) |
| `GET` | `/environments` | web session | The environments, the version each runs, their journal; for whoever deploys, the versions each takes now |
| `GET` | `/incidents/{id}` | web session | An incident: what happened, and who is on it |
| `POST` | `/incidents/{id}/{action}` | web session (`deploy`) | `acknowledge` or `resolve` it, with a `note` or not |
| `GET` | `/environments/{name}/deploy` | web session | Asks once more before the deployment of `?version=` |
| `POST` | `/environments/{name}/deploy` | web session (`deploy`) | Deploy that `version` there |
| `GET` | `/environments/{name}/{action}` | web session | `rollback`: asks once more, and says to which version |
| `POST` | `/environments/{name}/{action}` | web session (`deploy`) | `rollback`, `lock` or `unlock` |
| `POST` | `/deployments/{id}/{action}` | web session | Approve or cancel a deployment |
| `GET` | `/releases` | web session | The releases |
| `GET` | `/releases/{version}` | web session | A release |
| `GET` | `/releases/{version}/SHA256SUMS` | web session | Its checksums |
| `POST` | `/releases/{version}/{action}` | web session | Publish or unpublish it |
| `POST` | `/releases/{version}/summary` | web session (`run`) | The release summed up by the assistant: a page |
