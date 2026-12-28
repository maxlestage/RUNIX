# Provenance

Whoever receives a file built by RUNIX can check, on their own machine, without a server,
a network or an account, that it was built from a given repository, for a given tag, by a
given server, with the workflow of that commit. The server signs one statement for each
pipeline that passes and keeps an artifact. There is nothing to write in the workflow.

## Check a file

```sh
runix verify ./app --provenance provenance.sigstore.json --key runix.pem --source https://github.com/acme/app --tag v1.2.0
```

Every file given (or found in a folder given) must be in the provenance. `--source` is
always asked; `--tag`, `--branch`, `--commit` and `--builder` when they matter to you.
Exit code 0 when everything holds, 5 when something is refused (each reason is said), 1
when something cannot be read. `--json` gives the whole statement.

The same with [cosign](https://github.com/sigstore/cosign), which knows nothing of RUNIX:

```sh
cosign verify-blob-attestation ./app --bundle provenance.sigstore.json --key runix.pem --type slsaprovenance1 --insecure-ignore-tlog=true
```

`--insecure-ignore-tlog=true` is needed because RUNIX writes to no public log: nobody
outside sees what a server signed. **Whoever steals the key can sign with a date of the
past.**

## Get the provenance and the key

```sh
runix release key --pem --server https://ci.example.org > runix.pem
runix artifacts provenance --pipeline 12 --output provenance.sigstore.json --server https://ci.example.org
```

- `/registry/releases/VERSION/provenance.sigstore.json` (the bundle above) and
  `provenance.intoto.jsonl` (the DSSE envelope alone) are beside the files of a release,
  **only when the workflow is that of the commit** (see below). A release keeps the
  statement its pipeline had when it was made, even if one of its jobs runs again.
- `GET /api/v1/signing-key.pem` gives the key to anybody, without a token.

**The key must reach whoever checks by another way than the server that gives the file**:
a page of your own site, a repository, a message. A server that gives both the file and the
key proves nothing about itself.

## What the server verified, and what it did not

The `origin` of the workflow is in the statement, signed:

| `origin` | what the server saw |
|---|---|
| `commit` | it read the workflow at the commit by itself, it is the one that ran, and a branch or a tag of the repository is at that commit |
| `unreferenced` | the same, but no branch or tag is at that commit: anybody who opens a pull request can put such a commit in a repository. A commit that was the tip of a branch and no longer is falls here too: push a tag |
| `caller` | another text than that of the commit: whoever submitted the pipeline wrote it |
| `unresolved` | the repository could not be read, or not in time |

`runix verify` accepts `commit` only; `--allow-origin caller` (or another one) accepts that
one as well. For the three others the identity of the builder ends with `/unverified`, and
no provenance is served beside the files of a release: cosign checks the key and the file,
and would not see the difference.

The branch or the tag (`source.ref`) is written only when the repository, or a webhook the
forge signed, confirms that it is at that commit. What a caller merely declares is in
`internalParameters.declared`.

A pipeline runs at the commit its branch was at when it was submitted, for all its jobs.

| | `runix verify` | cosign |
|---|---|---|
| the signature, with your key | yes | yes |
| the file, by its SHA-256 | yes | yes |
| the repository, the tag, the commit | yes | no |
| the server that built it | with `--builder` | no |
| the origin of the workflow | yes | no |

The verifier of SLSA (`slsa-verifier`), GitHub and npmjs.com only take what GitHub or
Google Cloud Build sign without a key: they do not check this one.

## What is in it

<a id="v1"></a>An in-toto statement (`https://in-toto.io/Statement/v1`) with the predicate
`https://slsa.dev/provenance/v1`:

- `subject`: the files of the jobs that passed, `ARTIFACT/PATH` (or `JOB/ARTIFACT/PATH`
  when two have the same name). The files kept by a job that failed though it was allowed
  to, and those a person attached to a release, are not there.
- `externalParameters`: `source` (`repository`, and `ref` once verified), `workflow`
  (`path`, `sha256`, `origin`), `event`, `approved` (the manual jobs a person approved),
  `parameters` (the values of the parameters of the workflow, when it has some).
- `internalParameters`: `jobs` (`id`, `result`, `tools`, and `federated` for a job in which
  files of another RUNIX entered), `declared`, `replay_of` for a replay, and
  `reported_by_agent`: the fields the machine reports by itself, that the server cannot
  check.
- `resolvedDependencies`: the repository and its commit; then the toolchains RUNIX installed
  for the jobs (the address of each archive and its SHA-256) and the images of their
  containers and services (`pkg:docker/NAME@sha256:…`), as the machines report them.
- `runDetails`: `builder.id`, the address of the pipeline, when it began and ended.

`builder.id` is `--builder-id` of the server, or else its `--public-url`, or else the
SHA-256 of its key. Set `--builder-id` once and keep it: whoever compares it must not see
it change with the address of the server.

A file whose name holds a line break or another control character is not kept: its job
fails and says why.

## How far it goes

In the terms of [SLSA](https://slsa.dev/spec/v1.1/levels), every pipeline whose provenance
is handed over with its files meets Build L1. RUNIX never says a level by itself: L2
depends on how you run it (the agents on machines of their own, not a workstation, and no
job able to read the `signing.key` of the server, so no agent running as the user of the
server on its machine without `--isolate`). L3 is not met: the isolation of the jobs is
optional, and folders stay from one job to the next.

## When the key changes, or is stolen

Put another key in the place of `signing.key` (or `RUNIX_SIGNING_KEY`) and start the
server again. It keeps the public key it had, in `signing-keys.pub` beside it (in the
backups too): what it signed still holds.

```sh
runix release key --all --server https://ci.example.org
runix release key --trust-former HEX --server https://ci.example.org
runix release key --distrust HEX --server https://ci.example.org
```

`--trust-former` adds a key the server had before it kept them. `--distrust` is for a key
that was stolen: nothing it signed holds any more on this server, whatever its date, and
publishing the releases again (`runix release unpublish`, then `publish`) signs them with
the new key (with `--require-signed-artifacts`, their pipelines have to run again first).
The server cannot take back a key others keep: tell them.

A release is deployed only when its signature holds, looked at when the deployment starts,
even hours after it was asked for: a release changed in the database is refused, and opens
an incident. Going back to a version signed with a key the server does not know is let
through, and said. The signature protects the commit, which is what a deployment runs: not
the files its commands may fetch elsewhere.

A pipeline that ran before the server signed any has no provenance, and never gets one.
