# Command line

`runix` is one program for everything: the project on this machine, a server, an
agent, and the commands that talk to a server. The commands that talk to a server take
`--server URL` and read the token from `RUNIX_TOKEN` (`--token` works, but shows the
token in the list of processes). `runix COMMAND --help` describes every option.

`runix login` signs in once instead: the server checks the token (from `RUNIX_TOKEN`,
typed when asked and not shown, or read from the standard input), then the server and
its token are kept as a profile in `~/.config/runix/config.toml` (`$XDG_CONFIG_HOME`,
`%APPDATA%` on Windows, or the file named by `RUNIX_CONFIG`), readable by this user only.
The commands that talk to a server then need neither `--server` nor a token: they take
those of the current profile, or of the one `RUNIX_PROFILE` names for one command. A
profile's token is only ever sent to its own server; `--server`, `--token` and
`RUNIX_TOKEN` still come first.

```sh
runix login --server https://ci.example.org
runix login --server http://127.0.0.1:7878 --profile local
runix profile list
runix profile list --json
runix profile use local
runix profile use staging --here
runix logout
runix logout --profile local
```

A project can choose its own profile: `runix profile use NAME --here` writes it to the
project's `.runix/config.toml`, which holds only its name (never a token) and can be
committed. Its commands, from any of its folders, then use that profile whatever the
current one; `RUNIX_PROFILE` still comes first. `runix profile list` says what chose the
profile when it is not the current one, and a key the file does not know is reported, not
ignored.

```toml
# .runix/config.toml
profile = "staging"
```

`runix logout` forgets the profile here; its token works on the server until it is
revoked there (`runix token revoke`).

Tab completes the commands, their options and their values once the shell has the
script of `runix completion` (bash, zsh, fish, powershell or elvish):

```sh
source <(runix completion bash)                         # in ~/.bashrc
runix completion zsh > "${fpath[1]}/_runix"             # then restart zsh
runix completion fish > ~/.config/fish/completions/runix.fish
runix completion powershell | Out-String | Invoke-Expression   # in $PROFILE
```

## The project, on this machine

```sh
runix init
runix init --force --template python
runix validate
runix validate ci/pipeline.yml
runix pipeline inspect
runix pipeline inspect --branch main --event push --json
runix pipeline inspect --here
runix pipeline run
runix pipeline run --branch main --event push --approve deploy --jobs 4
runix pipeline run --since main
runix pipeline run ios
runix pipeline run --peers peers.yml
runix pipeline list
runix pipeline retry
runix pipeline retry --run 3
runix cache inspect
runix cache inspect --branch main --event push --json
runix toolchains
runix toolchains --json
runix toolchains prune --unused 30d --dry-run
runix toolchains prune --unused 30d
runix job logs test
runix job logs "test (linux, stable)" --run 3
runix job explain 12 test --server https://ci.example.org
runix pipeline summary 12 --server https://ci.example.org
runix pipeline write "test on stable and beta" --server https://ci.example.org
runix job debug 12 test --server https://ci.example.org --time 45m
runix job approve 12 deploy --server https://ci.example.org
runix job retry 12 test --server https://ci.example.org
runix job history 12 test --server https://ci.example.org
runix job follow 12 test --server https://ci.example.org --timestamps
runix job follow 12 test --server https://ci.example.org --level warning
runix job follow 12 test --server https://ci.example.org --json
runix pipeline logs 12 --server https://ci.example.org --level warning
runix job diagnose 12 test --server https://ci.example.org
runix tests
runix tests --runs 50
runix tests --first
runix affected --since main
runix affected --graph --json
runix agent status
runix agent status --json
runix doctor
runix doctor --server http://127.0.0.1:7878 --database postgres://runix@localhost/runix --json
runix sbom
runix sbom --format spdx --output sbom.spdx.json
runix sbom --licenses --output sbom.cdx.json
runix sbom --image registry.example.org/app:1.2 --output image.cdx.json
runix vulns
runix vulns --fail-on high --json
runix vulns --except GHSA-xvch-5gv4-984h=2027-01-31
runix vulns --image alpine:3.19.0
runix vulns --image app.tar --fail-on high
runix vulns --sbom bom.cdx.json --fail-on high
runix licenses
runix licenses --deny GPL-3.0-only,AGPL-3.0-only
runix licenses --allow MIT,Apache-2.0,ISC --json
runix licenses --image app.tar --deny AGPL-3.0-only,AGPL-3.0-or-later
runix licenses --allow MIT --known "pkg:pypi/packaging@24.0=Apache-2.0 OR BSD-2-Clause"
runix outdated
runix outdated --fail-on breaking --json
runix risky
runix risky --fail-on medium --json
runix leaks
runix leaks --history --json
runix lock
runix lock --update
runix lock --check
runix dast http://127.0.0.1:8080/
runix dast https://pr-12.preview.example.org/ --max-pages 200 --fail-on medium --ignore version-disclosed --json
runix iac
runix iac --fail-on critical --json
runix iac --sarif found/iac.sarif --fail-on never
runix apple
runix apple ios --fail-on medium --json
runix apple --allow signing --sarif found/apple.sarif
runix scripts
runix scripts --fail-on medium --json
runix plugin list
runix plugin list --json
runix plugin check .runix/plugins/greet
runix plugin push .runix/plugins/greet --server http://127.0.0.1:7878
runix plugin available --server http://127.0.0.1:7878
runix plugin add greet@1.2 --server http://127.0.0.1:7878
```

`runix plugin list` shows the plugins a job run here would find, in the order they are
looked for: those of the project (`.runix/plugins`), then those of this machine (the
folders of `RUNIX_PLUGIN_PATH`), each with its version, its folder and its inputs, and
those whose manifest is wrong (exit code 1). `runix plugin check DIR` checks the
manifest of a plugin (see [workflows](workflow.md#plugins)). `runix plugin push DIR` puts
a plugin on a server, `runix plugin available` lists those a server has, and `runix plugin
add NAME@VERSION` puts one in the project (see [sharing a
plugin](workflow.md#sharing-a-plugin)).

`runix sbom` writes the software bill of materials of the project, from the lockfiles at
its root (`Cargo.lock`, `package-lock.json`, `npm-shrinkwrap.json`, `pnpm-lock.yaml`,
`yarn.lock`, `bun.lock`, `deno.lock`, `uv.lock`, `poetry.lock`, `pdm.lock`, `pylock.toml`,
`Pipfile.lock`, `go.mod`, `Gemfile.lock`, `gems.locked`, `composer.lock`,
`packages.lock.json`, `gradle.lockfile`, `Package.resolved`, `pubspec.lock`, `mix.lock`,
`rythme.lock`, `Podfile.lock`, `conan.lock`, `Chart.lock`),
which it names, as it
names on the error output those it does not hold (in sub-folders, or of tools it does not
read): every third-party package, its exact version,
package URL, checksum and dependencies, as CycloneDX 1.6 (by default) or SPDX 2.3, in
JSON. With `--licenses`, the licence of each package too, looked up as `runix licenses`
does: its SPDX expression in CycloneDX (`licenses: [{expression}]`, or the
licence by its name when what the package writes is not an expression), its
`licenseDeclared` in SPDX (`NOASSERTION` for a package whose licence is not found).
`runix vulns` asks OSV (osv.dev, which gathers the RustSec, GitHub, npm and
other advisories) about the packages of all the lockfiles of the project, those of its
sub-folders included: each known vulnerability once (under all its
ids), its severity (from its CVSS vectors, v3 or v4, or its advisory) and the versions that fix
it; exit code 1 when one is at least as serious as `--fail-on` (`critical` by
default, or `high`, `medium`, `low`, `never`). A package known to be malicious (a `MAL-`
id, of the OpenSSF) is said first and fails at every level but `never`; a vulnerability
nobody rated fails at `low`; a crate said to be unmaintained is a notice, and fails at
none. What it cannot answer about is never passed over: a lockfile it does not read
(`Cartfile.resolved`, `stack.yaml.lock`, the binary `bun.lockb`…) is
named and fails too, unless `--allow-unread` is given, and the packages OSV does not cover
(of a kind it does not know, or without a version) are counted and named. An npm package
installed under another name is asked about by its own, and by the address it is
downloaded from. The packages whose lockfile holds no checksum, nor the commit they are
at, are counted and named too: what is downloaded under their name may change unseen.
The lockfiles read are those of Cargo, npm (version 2 and later), pnpm (8 and later), yarn
(1, and 2 to 4), Bun (1.2 and later), Deno (1.36 and later: the packages of npm, those
of JSR and the modules it takes from an address, of which a site that serves npm, such as
`esm.sh`, gives the package of npm; OSV does not cover the others), uv, Poetry (1 and 2), pdm 2, Pipenv, the standard
one of Python (`pylock.toml`, `pylock.NAME.toml`), Go, Bundler, Composer (the packages of
development included), NuGet (`packages.PROJECT.lock.json` too), Gradle, SwiftPM and Xcode,
Dart, Mix, Rythme, CocoaPods, Conan 2 and Helm (OSV has no advisories for the packages
of these last four, which are counted and named so): a `go.mod` of before Go 1.17, which names
only a part of its modules, counts as one that is not read. The lockfile of Gradle holds
no checksum: all its packages are counted as without one, as are the charts of Helm and
the pods of CocoaPods that are not at a commit. A package locked at a commit or
on a branch, without a version, is counted among those OSV does not cover. A version of a format that is
not known is an error that gives its number. RUNIX does not check that what is installed
is what the lockfile says: their tools do, asked for what is locked (`cargo --locked`,
`npm ci`, `pnpm install --frozen-lockfile`). With `--sbom FILE`, it reads the packages
of an SBOM in JSON, whatever wrote it (CycloneDX, or SPDX without the subject the
document describes), by their package URLs, so of any ecosystem OSV knows (npm, crates,
PyPI, Maven, Go…). With `--image`, it reads the packages
installed in a container image instead: an archive of `docker image save` (or an image
of the local Docker, which it saves first), its layers laid one over the other with
their whiteouts (compressed with gzip, zstd or not), then the package database of its
distribution: Alpine, Wolfi and Chainguard (`apk`), Debian or Ubuntu (`dpkg`, and the
`status.d` of distroless images), Red Hat (UBI), CentOS, Rocky, Alma, SUSE, openSUSE,
Azure Linux, openEuler, Mageia, Fedora and Amazon Linux (the three databases of RPM, or the
manifest of the distroless images of Azure Linux). They are asked of OSV in the
advisories of the release (`Alpine:v3.19`, `Debian:13`, `Rocky Linux:9`…), by the name
of their source, by their own or by both, as each distribution writes them, with the
versions of that release that fix them; an advisory about another stream of a module of
Red Hat (`nodejs:20` for `nodejs:18`) is left out. When it does not say how serious it
is, the CVE it is about does. OSV has no advisories for Fedora, Amazon Linux and
CentOS Stream: their packages are counted as not covered. An image of another
distribution is said not to be read, and fails unless `--allow-unread` is given.
What else was installed there is read too, and each flaw tells in which file: the packages
of npm (`node_modules`, and the application itself unless it is `private`), of Python
(`dist-info`, `egg-info`), of RubyGems, of Composer (`vendor/composer/installed.json`) and
of NuGet (`*.deps.json`, the runtime of .NET included), the modules a program of Go was
built from, with the version of Go itself, the crates of a program of Rust built with
`cargo auditable` (another says nothing of them), and the packages of Maven in the jars,
the wars and the jars these carry. A jar that does not say which one it is is looked for
by its SHA-1, and by nothing else, in deps.dev (`RUNIX_DEPS_DEV_URL`); one it does not know
is counted as not covered. What the distribution installed itself (its
`python3-requests`) is told by its own advisories only. An image that holds a program and
no distribution is read as well.
`runix sbom --image` writes the SBOM of all this, with the licences if `--licenses` is
given. The SBOM that Syft or Trivy wrote of an
image can be given to `--sbom`: the source they tell of each package is what is asked.
`runix licenses` gives the licence of every package of the lockfiles, as an SPDX
expression (`MIT OR Apache-2.0`, `(MIT OR Apache-2.0) AND Unicode-3.0`; the old
`MIT/Apache-2.0` of Cargo reads as an `OR`). It is read first on this machine, else in
the registry of the package:

| Packages | On this machine | Else |
|---|---|---|
| crates | the `Cargo.toml` of the crate as Cargo unpacked it (its registry, or the checkout of its Git repository) | crates.io (`--crates-io` or `RUNIX_CRATES_URL`), one request a second, as it asks of programs |
| npm, pnpm, yarn, Bun | `package-lock.json`, `node_modules` | the npm registry (`--npm-registry` or `RUNIX_NPM_REGISTRY`) |
| uv, Poetry, pdm, Pipenv, `pylock.toml` | the virtual environment (`.venv`, `venv` or `VIRTUAL_ENV`) | PyPI (`--pypi` or `RUNIX_PYPI_URL`), then the licence file of the sources it has |
| Go | the licence file of the module, in the module cache | deps.dev (`--deps-dev` or `RUNIX_DEPS_DEV_URL`) |
| Composer | `composer.lock` | |
| Bundler, Gradle, NuGet | | deps.dev |
| Dart | | the licence file of the package, on pub.dev |
| Mix | | hex.pm |
| CocoaPods | | trunk.cocoapods.org; for a pod taken from a Git repository, as SwiftPM |
| SwiftPM, `rythme.lock` | | the licence file at the commit locked, when the repository is on github.com |
| Deno | as npm | npm packages as npm; the licence file of the package on jsr.io, or on deno.land |

Those of Conan and of Helm are not looked up: they are told as unknown. Several licences
that a gem or a package of Hex names are taken as all applying, as nothing says that one
may be chosen. The exceptions of Swift and of LLVM to Apache 2.0 are told with it
(`Apache-2.0 WITH Swift-exception`).

A package that names no licence, or one that may be several (`BSD License` on PyPI), is
known by the text of its licence file, when it is word for word that of a common licence
(MIT, BSD, ISC, Apache, MPL, GPL…) and holds nothing more: a licence with a condition
added is told as unknown, never as the one it looks like. A package of another registry
than the public one is not asked of it, nor a Go module that is private (`GOPRIVATE`,
`GONOPROXY`), nor a gem of another source than rubygems.org, nor a pod of a repository of
descriptions of its own: their names do not leave the machine. The lockfiles of Gradle and
of NuGet do not say which repository a package is from: deps.dev is asked about all of
them.

With `--deny` (licences refused) or `--allow` (the only ones accepted, a package without
an SPDX licence then refused too), a package is refused when no way its expression allows
avoids the refused licences (one side of an `OR`, every side of an `AND`), and the exit
code is 1. `GPL-2.0` and `GPL-2.0+`, the old names, are taken as `GPL-2.0-only` and
`GPL-2.0-or-later`. The licence of a package that says none for sure can be given with
`--known`, once somebody read it: a package URL, with its version or for all of them, and
an SPDX expression. `runix sbom --licenses` takes the same options.

With `--image`, `runix licenses` gives those of the packages of a container image, as each
says it there: the package of Alpine, Red Hat, SUSE…, the `copyright` file of Debian and
Ubuntu (the licences of every part of its sources: all of them apply), `package.json`,
`METADATA`, the gemspec, `installed.json`; the modules of Go, the crates, the jars and the
packages of NuGet are asked as those of a lockfile are. The words of a distribution are put
in those of SPDX when they are the same for sure (`GPLv2+`, `ASL 2.0`, `Expat`); what SPDX
has no id for, or what could be two licences, keeps its name: `LicenseRef-Debian-public-domain`,
`LicenseRef-RPM-LGPLv2-or-later`, `LicenseRef-RPM-BSD`. `--deny` and `--allow` take these too.
A `copyright` of Debian written for people only gives none.
`runix licenses`, `vulns`, `outdated` and `risky` honour `SSL_CERT_FILE`, as curl does:
behind a proxy that inspects TLS, they trust the authorities of that bundle.

`runix outdated` gives the packages of the lockfiles behind their latest version, as
their clients find it: for a crate of crates.io, the latest version of its file in the
sparse index (`--crates-index` or `RUNIX_CRATES_INDEX`), yanked ones left out, as
`cargo info` gives it; for an npm package, the `latest` tag of the registry
(`--npm-registry` or `RUNIX_NPM_REGISTRY`), as `npm view` gives it; for one of Python, Go,
Ruby, Maven or NuGet, the version deps.dev gives as the latest (`--deps-dev` or
`RUNIX_DEPS_DEV_URL`); for one of PHP, Dart or Elixir, that of Packagist (`--packagist`,
`RUNIX_PACKAGIST_URL`), pub.dev (`--pub-dev`, `RUNIX_PUB_URL`) or hex.pm (`--hex`,
`RUNIX_HEX_URL`); for one of JSR or of CocoaPods, that of jsr.io (`--jsr`, `RUNIX_JSR_URL`)
or of trunk.cocoapods.org (`--cocoapods`, `RUNIX_COCOAPODS_URL`). A pre-release is
the latest only for a crate or an npm package already on one; a crate of a Git repository,
a local npm package, one of another registry than the public one, a private Go module and
the packages of SwiftPM, Rythme, Conan and Helm are not looked up, and said so. Each package behind says how far (`major`,
`minor`, `patch`: the first number that differs) and whether the update is breaking, out
of the range of a caret requirement (`^1.2.3`, the default of Cargo and npm: another
major, or another minor below 1.0.0). With `--fail-on any` (a package behind) or
`--fail-on breaking`, the exit code is then 1.
`runix risky` asks the same registries what makes the version in use a risk: high, a
version yanked from crates.io or from JSR (Cargo and Deno no longer resolve it) or a package, or a version of
it, its registry no longer has (deps.dev, which is no registry, may only be late: a
package it does not know is said, not taken as gone); medium, a version its registry marks
deprecated, with
the message of its authors, a package of PHP abandoned, one of Dart discontinued or
retracted, one of Elixir retired, one of
CocoaPods deprecated; low, an npm package that runs a script when installed
(`preinstall`, `install`, `postinstall`, or a native build). The exit code is 1 when a
risk is at `--fail-on` or above (`high` by default; `medium`, `low`, or `never`).
`runix leaks` looks for the credentials of
about fifty services, by the format each gives them and never by a guess: private keys;
clouds (AWS, Google, Azure, Alibaba, DigitalOcean, Heroku, Fly.io, Cloudflare); forges and
registries (GitHub, GitLab, npm, PyPI, crates.io, RubyGems, NuGet, Docker Hub, Hugging
Face); Vault, Terraform Cloud, Pulumi, Doppler, Databricks, PlanetScale; Slack, Discord,
Telegram, Twilio, SendGrid, Brevo, Mailchimp; Stripe, Shopify, Sentry, Grafana, Postman,
Linear, Notion, Airtable, OpenAI; and the tokens of RUNIX. It reads the files of the
project (up to 5 MiB each, texts only), and with `--history` every commit of
every branch, with the commit that added each one; it never shows them whole, ignores a
line marked `runix:allow`, and exits with 1 when it finds one. `runix dast URL` is the dynamic analysis of a running application, in a controlled
environment (a preview, a staging, a container of the pipeline): only that origin is
visited (same scheme, host and port), with `GET` requests, up to `--max-pages` (50).
Its links and redirects are followed; each answer is checked: no
Content-Security-Policy, no protection against framing, no `nosniff`, no HSTS over
HTTPS (medium or low), cookies without `HttpOnly`, `Secure` or `SameSite`, versions
given away by `Server` or `X-Powered-By`, CORS that answers any origin (high with
credentials), folders listed, error traces (Python, Rust, Java, PHP, SQL, .NET);
`/.git/config` and `/.env` served (high); and each parameter of the addresses found is
given quotes and a tag, reported when they come back unescaped (reflected XSS, high)
or break the application. A weakness seen on several pages is counted once. Exit code 1
at `--fail-on` (`high` by default); `--ignore RULE,…` leaves rules out.
`runix iac` checks the
infrastructure as code of the project: its Dockerfiles (`Dockerfile`, `Containerfile`,
`*.Dockerfile`), the Kubernetes workloads of its YAML files (Pod, Deployment,
StatefulSet, DaemonSet, ReplicaSet, Job, CronJob) and its Compose files. Critical: a
privileged container, the socket of Docker (or containerd) mounted; high: the image or
the container runs as root, the namespaces or the folders of the host, dangerous added
capabilities (`ALL`, `SYS_ADMIN`, `NET_ADMIN`…), a secret written in `ENV`, `ARG` or
`environment:`, a script from the network piped to a shell; medium: an image without a
tag or `latest`, `ADD` of a URL without `--checksum`, `sudo`, `chmod 777`, privilege
escalation allowed, nothing that keeps a pod from root; low: no limits of memory or CPU,
a writable root filesystem. And its Terraform and OpenTofu files (`*.tf`, `*.tofu`,
`*.tfvars`, and the same in JSON, `*.tf.json`). High: a port that administers a machine or holds data (SSH, RDP, Docker,
PostgreSQL, Redis…), or every port, open to the whole Internet (AWS, Google Cloud,
Azure), a storage or a database anyone reaches, a role anyone has, a policy of every
action on every resource, a secret written there (the default of a variable, `*.tfvars`,
what a store of secrets is given), a script from the network piped to a shell, a state
(`terraform.tfstate`) among the files of the project; medium: data kept or sent in clear,
an old TLS, a module of no version, a file that cannot be read. A variable, or a local,
is taken for its default, and for what `terraform.tfvars` gives; nothing is said of what is
only known once applied, nor of the modules it downloaded (`.terraform`). The
charts of Helm (a folder with a `Chart.yaml`) are looked at as `helm template` writes them
with their own `values.yaml`, by the `helm` of the machine: each finding is at its
template, and at the document of it; a chart that cannot be written (no `helm`, a
dependency to fetch with `helm dependency build`, a value it requires) is said, and why.
A patch of Kustomize, only a piece of an object, is not accused of what it leaves out, nor
an image without a tag when a `kustomization.yaml` gives it one. A file ignores a rule with a comment that names it
(`# runix:allow k8s-privileged`). Exit code 1 when a
finding is at least as serious as `--fail-on` (`high` by default).
`runix apple` reads the Apple projects of the folder, on any system and without Xcode: the
Xcode projects (`.xcodeproj`, their `.xcconfig` files and folders kept in step with the
disk), workspaces, schemes and test plans, the projects described for XcodeGen
(`project.yml`), the Swift packages (`Package.swift`, read and never run,
`Package.resolved`), `Podfile.lock`, and their `Info.plist`, entitlements, privacy
manifests, catalogs of images and translations. It says their targets (kind, minimum
version, identifier, Swift, signing), their schemes and their packages (all of it with
`--json`), then what is wrong, at its line. Critical: a project that cannot be read. High:
a file, an `Info.plist` or an entitlements file that is not there, two products of the
same name, an extension whose identifier or minimum version is not that of its
application, a version of Swift that Xcode does not know, a use of the camera, the
microphone, the position… with no sentence in `Info.plist` for the person, `UIWebView`,
a signing both automatic and by hand, a debugger let into what is published, a scheme that names a target, a configuration or a test plan the project does not have, a
package without its folder, a translation whose `%@` and `%d` are not those of the
others. Medium: a name that only the letter case of a Mac finds, a signing by hand
without its profile, connections in clear allowed everywhere, no icon, no
reason in the privacy manifest for what Apple asks one, a package on a branch or without
`Package.resolved`, a `Podfile` changed since its lock. Low: a file compiled twice, a
translation missing, a scheme that is not shared. These are checks of RUNIX, not those of
Xcode: only a Mac compiles, signs and tests. A file ignores a rule with a comment that
names it (`runix:allow cleartext`), what Git ignores is left out, and `--allow RULE` leaves
a rule out for the files Xcode writes itself. Exit code 1 when a finding is at least as
serious as `--fail-on` (`high` by default), or when there is no Apple project.
`runix scripts` checks the scripts of the project: its shell scripts (`*.sh`, `*.bash`,
or a `#!` of `sh`, `bash`, `dash`, `zsh`, `ksh`) and the `run:` steps of its workflows
(`.runix/`, and `.github/workflows/`), each finding at its line in the file.
Continuations (`\` at the end of a line) are joined and comments left out. High: a
download piped to an interpreter (`curl … | sudo bash`, `| python3`, `sh -c "$(curl …)"`,
`bash <(curl …)`), the checks of TLS turned off (`curl -k`, `wget
--no-check-certificate`, `http.sslVerify=false`, `GIT_SSL_NO_VERIFY`,
`NODE_TLS_REJECT_UNAUTHORIZED=0`, `strict-ssl false`, `pip --trusted-host`), `rm -r` of a
path made from a variable (`rm -rf "$DIR/"`, which an empty `DIR` makes `/`) unless it is
`${DIR:?}` or the script has `set -u`; medium: a download over plain HTTP (but from the
machine itself), `chmod 777` or `o+w`. A script, or a workflow, ignores a rule with a
comment that names it (`# runix:allow script-tls-off`). Exit code 1 when a finding is at
least as serious as `--fail-on` (`high` by default).

`pipeline run` exits with 0 when the pipeline passed (or is hybrid: real jobs passed,
simulated ones simulated), 1 when it failed, 3 when a job waits for an approval.
`pipeline inspect --here` says, job by job, whether this machine can run it and why
not. `pipeline inspect` also prints what each job with a `cache:` keeps from one run to
the next, and the lockfiles its key is made of.

## A server and its agents

```sh
runix server --listen 0.0.0.0:7878 --database postgres://runix@localhost/runix --data /var/lib/runix
runix server --database postgres://runix@db/runix --node a --advertise http://10.0.0.1:7878
runix server --oidc-issuer https://accounts.google.com --oidc-client-id runix-web --oidc-allow @acme.com --oidc-role developer --public-url https://ci.acme.com
runix agent run --server http://ci.example.org:7878 --capacity 2
runix agent run --server http://10.0.0.1:7878,http://10.0.0.2:7878 --name mac-mini
runix agent install --server https://ci.example.org --capacity 2 --start
runix agent install --server https://ci.example.org --name mac-mini --start
runix runner register --server https://ci.example.org --name mac-mini --capacity 2 --work /var/lib/runix-agent
runix runner run --server https://ci.example.org --name mac-mini --capacity 2 --work /var/lib/runix-agent
runix runner list --server https://ci.example.org
runix agent register --server http://ci.example.org:7878 --organisations acme --work /var/lib/runix-acme
runix agent run --server http://ci.example.org:7878 --organisations acme
runix agent run --server http://ci.example.org:7878 --projects acme/api
runix agent run --server http://ci.example.org:7878 --projects 'acme/mobile/*'
runix agent run --server http://ci.example.org:7878 --tags gpu,eu-west
runix agent run --server http://ci.example.org:7878 --isolate
runix agent run --server http://ci.example.org:7878 --container-runtime runsc --tags strong
runix agent run --server http://ci.example.org:7878 --container-apparmor ci-jobs
runix agent run --server http://ci.example.org:7878 --capacity 4 --job-cpus 2 --job-memory 4GB --job-disk 20GB
runix agent register --server http://ci.example.org:7878 --job-memory 4GB --work /var/lib/runix-agent
runix agent run --server http://ci.example.org:7878 --work /var/lib/runix-agent
runix agent list --server http://ci.example.org:7878
runix agent show mac-mini --server http://ci.example.org:7878
runix agent pause mac-mini --server http://ci.example.org:7878
runix agent quarantine mac-mini --reason "an unknown process" --server http://ci.example.org:7878
runix agent logs mac-mini --server http://ci.example.org:7878 --timestamps
runix agent resume mac-mini --server http://ci.example.org:7878
runix agent set mac-mini --tags gpu --organisations acme --capacity 1 --server http://ci.example.org:7878
runix agent set mac-mini --reset tags --server http://ci.example.org:7878
runix agent group set macs --organisations acme --server http://ci.example.org:7878
runix agent set mac-mini --group macs --server http://ci.example.org:7878
runix agent group list --server http://ci.example.org:7878
runix agent group pause macs --server http://ci.example.org:7878
runix agent group resume macs --server http://ci.example.org:7878
runix agent group delete macs --server http://ci.example.org:7878
runix agent revoke agent-3 --server http://ci.example.org:7878
runix agent stop
runix agent start
runix agent uninstall
runix kubernetes manifests --image runix:0.1.0 --agents 2 | kubectl apply -f -
runix simulator run --server http://127.0.0.1:7878 --profile mac-pro --failure-rate 0.1 --seed 7
runix status --server http://127.0.0.1:7878
runix alerts --server http://127.0.0.1:7878
runix advise --server http://127.0.0.1:7878
runix advise --server http://127.0.0.1:7878 --project acme/app --branch main --json
runix efficiency --server http://127.0.0.1:7878 --since 7d
runix efficiency --server http://127.0.0.1:7878 --since 2026-11-01 --rate linux=0.008 --rate macos=0.08
runix cache --server http://127.0.0.1:7878 --since 7d
runix cache explain 12 --server http://127.0.0.1:7878
runix cache list --server http://127.0.0.1:7878 --repository https://github.com/acme/app.git
runix cache delete --server http://127.0.0.1:7878 --repository https://github.com/acme/app.git --branch feature
runix analytics --server http://127.0.0.1:7878 --since 7d --against previous
runix analytics --server http://127.0.0.1:7878 --since 30d --branch main --against branch:develop --json
runix analytics --server http://127.0.0.1:7878 --since 30d --by runner
runix cache --server http://127.0.0.1:7878 --since 2026-11-01 --json
runix audit --server http://127.0.0.1:7878 --limit 20
runix audit --server http://127.0.0.1:7878 --since 7d --actor token:ci-bot
runix audit --server http://127.0.0.1:7878 --project acme/app
runix audit --server http://127.0.0.1:7878 --since 2026-11-01 --format csv
runix token create ci-bot --role developer --expires 90d --server http://127.0.0.1:7878
runix token create acme-ci --role developer --projects 'acme/*' --server http://127.0.0.1:7878
runix invite create --role developer --projects 'acme/*' --expires 3d --server http://127.0.0.1:7878
runix team set backend --role developer --projects 'acme/api' --server http://127.0.0.1:7878
runix team list --server http://127.0.0.1:7878
runix team delete backend --server http://127.0.0.1:7878
runix project create https://github.com/acme/app.git --description 'The app' --server http://127.0.0.1:7878
runix project list --json --server http://127.0.0.1:7878
runix project delete acme/app --server http://127.0.0.1:7878
runix token create alice --team backend --server http://127.0.0.1:7878
runix invite create --team backend --server http://127.0.0.1:7878
runix invite list --server http://127.0.0.1:7878
runix invite revoke 3f9a0c1d2e4b --server http://127.0.0.1:7878
runix invite accept "$RUNIX_INVITATION" --name alice --server http://127.0.0.1:7878
runix token list --server http://127.0.0.1:7878
runix token revoke ci-bot --server http://127.0.0.1:7878
runix token whoami --server http://127.0.0.1:7878
runix server --artifact-retention 7d --artifact-quota 50GB
runix server --cache-retention 14d --cache-quota 5GB
runix server --audit-retention 365d --audit-addresses masked
runix server --pipeline-retention 365d --log-retention 90d
runix server --listen 127.0.0.1:7878 --trusted-proxies 127.0.0.1,10.0.0.0/8
runix server --require-sbom --block-vulnerabilities critical --block-leaks
runix server --allow-licenses MIT,Apache-2.0,BSD-3-Clause --deny-licenses GPL-3.0-only
runix server --min-tests 25 --min-coverage 80
runix server --block-findings high
runix server --runner-capabilities docker,git --min-agent-version 0.2.0
runix server --offline-jobs 'test*,lint'
runix server --require-signed-artifacts
runix server --artifact-hashes sha512,blake3
runix server --isolate-forks
runix server --approve-forks
runix server --fork-network restricted --fork-hosts github.com,*.crates.io
runix server --quota acme=4 --quota '*=8'
runix org list --server http://127.0.0.1:7878
runix org members acme --server http://127.0.0.1:7878
runix policy list --server http://127.0.0.1:7878
runix policy set --require-sbom on --block-vulnerabilities high --server http://127.0.0.1:7878
runix policy set --allow-licenses MIT,Apache-2.0 --deny-licenses none --server http://127.0.0.1:7878
runix policy set --min-tests 0 --min-coverage 70 --server http://127.0.0.1:7878
runix policy set --block-findings medium --server http://127.0.0.1:7878
runix pipeline findings 42 --severity medium --server http://127.0.0.1:7878
runix pipeline coverage 42 --server http://127.0.0.1:7878
runix pipeline mutants 42 --server http://127.0.0.1:7878
runix pipeline measures 42 --server http://127.0.0.1:7878
runix measures --project acme/app --branch main --server http://127.0.0.1:7878
runix policy set --approve-forks off --server http://127.0.0.1:7878
runix policy set --runner-capabilities docker --min-agent-version off --server http://127.0.0.1:7878
runix policy set --offline-jobs none --server http://127.0.0.1:7878
runix policy except GHSA-xvch-5gv4-984h --until 2027-01-31 --reason "not reachable" --server http://127.0.0.1:7878
runix policy except GHSA-xvch-5gv4-984h --remove --server http://127.0.0.1:7878
runix org quota acme 6 --server http://127.0.0.1:7878
runix org quota acme --none --server http://127.0.0.1:7878
runix server --public-url https://ci.example.org
runix server --log-format json --log-level info,runix::http=warn
runix server --log-file /var/log/runix/server.log --log-rotate 100MB --log-keep 9
runix server logs --server http://ci.example.org:7878 --level warning
runix server --notify notify.yml
runix server --peers /etc/runix/peers.yml
runix server --git-credentials /etc/runix/git.yml
runix backup --database postgres://runix@db/runix --data /var/lib/runix --output /backups/runix-2026-12-02
runix server --database postgres://runix@db/runix --backup-dir /mnt/backups --backup-every 24h --backup-keep 7
runix restore --check --input /backups/runix-2026-12-02
runix restore --database postgres://runix@new-db/runix --data /var/lib/runix --input /backups/runix-2026-12-02
runix server upgrade --database postgres://runix@db/runix --check
runix server install --listen 0.0.0.0:7878 --start -- --artifact-retention 7d
runix server start
runix server stop
runix server status
runix server uninstall
runix server upgrade --database postgres://runix@db/runix --data /var/lib/runix --backup /backups/runix-before-upgrade
runix artifacts collect --server http://127.0.0.1:7878
runix artifacts check --server http://127.0.0.1:7878
runix artifacts check --repair --server http://127.0.0.1:7878
runix artifacts list --project acme/app --branch main --name dist --per-page 5 --server http://127.0.0.1:7878
runix artifacts verify --pipeline 12 --job build --artifact dist --key server.pub dist/app --server http://127.0.0.1:7878
runix artifacts download --pipeline 12 --job build --server http://127.0.0.1:7878
runix artifact download --pipeline 12 --job build --artifact dist --to downloads --json --server http://127.0.0.1:7878
runix artifacts archive --pipeline 12 --output release.tar.gz --server http://127.0.0.1:7878
runix artifacts upload dist --name app-1.2
runix artifacts download --latest --artifact dist --branch main --server http://127.0.0.1:7878
```

`runix runner` is another name of `runix agent`. `runix runner register` registers this
machine once, with a registration token (`RUNIX_TOKEN`): the agent it is and its
credential are kept in `agent.json` in its working folder (`--work`), readable by its
owner only, without the token. `runix agent run` with that folder then needs no token,
and every restart is the same agent: paused or not, its history, never a new one. An
agent that ran with a token keeps its identity the same way. When its name, capacity,
organisations, tags, certificate or machine change (an update of the system or of a tool
is enough), it registers again if it has the token, and is still the same agent, as it is
now; without the token it says so and stays as it was, until `runix agent register` with a
token, in the same folder and while it is stopped, updates it. Revoked, it stops and does not come back, whatever changes on its
machine: to make that machine a new agent on purpose, remove its `agent.json`. The server
cannot tell a machine whose `agent.json` is gone from another one: to keep it out, revoke
its token too (`runix token revoke`). One agent runs on a folder at a time (it holds
`agent.lock` there): another one is refused, and needs a folder of its own (`--work`);
`agent.json` is of one machine, not to be copied to another. It renews its secret
between two jobs as often as the server says (`runix server --renew-agent-credentials`,
24h by default, or `never`), and keeps the new one in `agent.json` before it uses it; the
one before is refused once the new one is used (the log of the agent says each renewal).
Over a server that serves HTTPS with a private authority (`runix server --tls-cert
--tls-key`), `RUNIX_TLS_CA` names that authority for the agent and the command; with
`--agent-ca`, an agent also presents its certificate, `RUNIX_TLS_CERT` and
`RUNIX_TLS_KEY` (mutual TLS), or is refused.
`runix agent set` changes from the server the tags, the organisations and projects a
machine is reserved to (`none` for none), its runner group and its capacity, without a
shell on it, and `--reset tags` (or `organisations`, `projects`, `group`, `capacity`) gives
one back to what the machine registered. `runix agent group` makes, lists, pauses, resumes
and removes the groups. See [machines set from the
server](operations.md#machines-set-from-the-server).
`runix runner run --ephemeral` (with the token) is an agent for one job: it registers,
takes one job, runs it in a folder of its own, reports it, removes that folder and leaves
the server, which no longer lists it and refuses its secret from then on; no identity is
kept. A fresh machine for each job, as from a pool of throwaway VMs or containers, runs
it and stops. See also [your own Mac](operations.md#your-own-mac) and [an agent behind a
firewall](operations.md#behind-a-firewall).

`runix artifacts list` lists the artifacts the jobs kept, the newest pipeline first: the
pipeline, the job, the artifact, its files and size, the project, the branch, the
commit, and whether the server signed it; narrowed by `--project`, `--branch`,
`--pipeline` (its name) and `--name` (of the artifact), a page at a time (`--page`,
`--per-page`), or as the server answers it (`--json`).

`runix artifact upload` is for the script of a step: it keeps files or folders of the
workspace as artifacts of the job ([Artifacts a script
keeps](workflow.md#artifacts-a-script-keeps)).

`runix artifacts download` (or `runix artifact download`) fetches the artifacts a job
kept, or the one `--artifact` names: each file goes to `DIR/ARTIFACT/PATH` (`--to`, the
current folder by default), written beside it first and moved into place only once its
SHA-256 is the one the server recorded when it received it. A path that would leave the
folder (`..`, a root) is refused, whatever the server says. `--json` lists each file
with its artifact, size, SHA-256 and where it went. `runix artifacts verify` then checks
the files against the signature of the server. With `--latest --artifact NAME` instead of
`--pipeline`, it fetches the newest version of that artifact, kept by the job that passed
most recently (of `--branch`, `--project`, `--job`), and says which pipeline, job and
commit it comes from.

`runix artifacts archive` downloads the artifacts of a whole pipeline as one archive
(narrowed by `--job` and `--artifact`): ZIP, TAR or TAR.GZ as the name of `--output` says
(`.zip`, `.tar`, `.tar.gz`, `.tgz`; `pipeline-ID-artifacts.zip` by default), each file at
`JOB/ARTIFACT/PATH` with a `SHA256SUMS` beside them. It is written beside its place
first, then every file in it is checked against `SHA256SUMS` (none missing, none more),
and against `SHA512SUMS`, `SHA3-256SUMS` and `B3SUMS` when the server's policy put them
there (`--artifact-hashes`), before it takes its place; a server that finds one of its files damaged sends none.

With `--oidc-issuer`, people sign in to the web interface with an identity provider
too (OpenID Connect): the server is its client `--oidc-client-id` (a confidential one
with `RUNIX_OIDC_CLIENT_SECRET`), the provider sends them back to
`PUBLIC_URL/login/oidc/callback`, and only the emails it verified that `--oidc-allow`
names (an address, or `@domain`; repeatable) get a session, of the role `--oidc-role`
(`viewer` by default). Tokens still sign in as before.

With `--bucket https://HOST[:PORT]/BUCKET` (and its keys in `RUNIX_BUCKET_ACCESS_KEY`
and `RUNIX_BUCKET_SECRET_KEY`; `--bucket-region`, `us-east-1` by default), the artifacts
are also kept in a bucket of an S3-compatible object store, and `--data` is their cache:
see [Object storage](operations.md#object-storage). The server does not start when the
bucket does not answer. `--bucket-replica URL` (repeatable; its keys in
`RUNIX_BUCKET_REPLICA_1_ACCESS_KEY` and `RUNIX_BUCKET_REPLICA_1_SECRET_KEY`, its region in
`--bucket-replica-region`) keeps every file in another bucket too: files are received and
read while one of them does not answer, and it is sent what it missed once it does.
`--store-check-every` (`30d`; `0` for never) reads every copy again in the background, at
`--store-check-rate` (`10MB` a second), and `runix artifacts check --repair` does it now:
both put back a copy damaged or missing from a sound one.

With `--github-client-id`, people sign in with GitHub too (OAuth2): the client ID of an
OAuth App whose callback is `PUBLIC_URL/login/github/callback`, its secret in
`RUNIX_GITHUB_CLIENT_SECRET`. Only the GitHub logins, the addresses GitHub verified, or
the verified addresses of a domain (`@acme.com`) that `--github-allow` names get a
session, of the role `--github-role` (`viewer` by default), named `github:LOGIN`. A
GitHub Enterprise Server: `--github-url https://github.acme.com` (its API at
`/api/v3`, or `--github-api-url`).

`runix org members ORGANISATION` (an admin token) lists who reaches the projects of an
organisation: the tokens the server started with, and each named token that works whose
projects, its own or those of its team now, include some of the organisation's or are
every project, with the role it holds there, its projects of the organisation (`every
project` otherwise), its team and when it expires; never the values of the tokens.

`runix kubernetes manifests` writes the manifests of a server and its agents for a
Kubernetes cluster (see [operations](operations.md#on-kubernetes)): the server on a
volume of its own behind the service `runix`, the agents named after their pods, the
token taken from a secret, every container without privileges on a read-only root.

See [operations](operations.md) for what the server keeps and how a cluster of nodes
fails over.

`runix efficiency` reads the pipelines of the server and reports, over the period
(`--since`, 7 days by default, and `--until`): the machine time the jobs used, by
runner and by machine; how long they waited for a machine once they could start
(queued, and the jobs they need done), with the median, the 90th percentile and the
job that waited the longest; and the capacity lost on jobs that failed, ran out of
time or were cancelled, and the jobs retried. Jobs of simulated machines are counted
apart. A cost is shown only with `--rate RUNNER=COST_PER_MINUTE`, matched to a runner
by its whole name (`macos · mac-native`) or its first word (`macos`): RUNIX knows no
price. `--json` gives the whole report. The times of the jobs are kept in the database
and survive a restart.

The page `/analytics` of the web interface draws the pipelines of the last 7, 30 or 90
days day by day: how many passed and failed, their median time, how long their jobs
waited for a machine once they could start, the share of the cached
jobs reused and the machine time of their jobs, split by what their steps did:
downloading (`git clone`, `docker pull`, `cargo fetch`, `npm ci`, `pip install`…),
building (`cargo build`, `make`, `npm run build`, `go build`…), testing (`cargo test`,
`pytest`, `npm test`, `make check`…) or something else, each step timed from its dated
`$ command` line in the log to the next one and judged by its first command that says
one; the resources the jobs consumed, as their agents measured them (their CPU time
together, the most memory a job held, the largest workspace one left); the runners,
how long each was online (the server keeps the periods, over a restart too) and how
much of its capacity online its jobs used; then the deliveries: the releases made
(and published), the deployments (the failed ones) and the rollbacks of each day.

`runix advise` says what would make the pipelines faster, read from the last 100 runs of
each workflow, what saves the most first (`/advice` in the web interface):

- a job that takes longer than it did, with the commit and the pipeline it began with: a
  quarter and five seconds more, at the median, from five runs before and three since;
- a job that waits for another in its `depends_on` for nothing: the other passed at each
  of its runs (twenty at least), neither of them keeps an artifact, has a secret or waits
  for a person, and the pipeline would end a tenth and five seconds sooner. RUNIX does
  not know what a script does: a job may deploy what the other one checks;
- the cells of a matrix that never failed alone, over twenty runs of which five failed;
- the dependencies a job downloads at each run, a fifth of its time at least, with the
  `cache:` that keeps them;
- the jobs that wait half a minute or more for a machine, by runner.

Too few runs to tell: nothing is said. The jobs of a simulator, and those taken from the
cache, are not counted. A pipeline that runs says how long it still has to go (`left_ms`,
in the list and on its page), from what its jobs usually take, as if they found a machine
at once; not before each of them passed three times.

`runix analytics` reads the pipelines, the releases and the journals of the
environments of the server and reports, over the period: the pipelines that ended
(passed, hybrid ones included; failed; cancelled), the share that passed, and how long
they took from their first job queued to their last job done (median, 90th percentile);
job by job, its runs, its failure rate (failed or out of time), the runs reused, and its
durations; and the deliveries: releases made and published, deployments that ended
(failed ones apart), rollbacks, by environment. The pipelines of deployments count as
deliveries, not as pipelines; previews are left out. `--branch` keeps the pipelines of
one branch; `--against previous` compares with the period before, of the same length,
and `--against branch:NAME` with another branch over the same period (the change of
the share that passed, in points, and of the median duration). `--by` compares groups
over the period instead: `branch`, `commit`, `project`, `organisation` (the pipelines
of each: how many, the share that passed, their median time; and their jobs), or
`environment` (the pipelines of its deployments and rollbacks, which the other groups
leave out), or `runner` (the agent that ran each job), `platform` (the system it ran
on) and `job` (the job of the workflow, by its name: their jobs only): the jobs that ran, their failure rate, how long they ran and how long they
waited for a machine once they could start (median). `--json` gives the report, or
`current` and `against`, or `report`, `by` and `groups`.

`runix cache inspect` reads the cache of the project here (`.runix/cache`) as the next
`runix pipeline run` would, by the same rules, and runs nothing: for each job that keeps
one, whether it would reuse an earlier result (the run, the time it saves, its input
files, when it expires) or run, and why (`new`, `steps`, `inputs` with the files that
changed, were added or removed, `expired`, `artifacts gone`); then the entries of jobs
the workflow no longer has. `--json` gives the same, each job with its `cause`.

`runix cache` reads the pipelines of the server and reports, over the period, how the
cache of each job that keeps one (`cache:` in its workflow) did: its runs, how many
reused an earlier result (and how many of those came from another machine, through the
shared cache), the machine time saved, the time its misses took, and its last decision.
Then what made the jobs run anyway, by cause (`new`: no earlier result on the machine;
`steps`: its commands, image or matrix changed; `inputs`: input files changed, were
added or removed; `expired`; `artifacts gone`; `unavailable`), and the input files that
invalidated the caches the most. For a job of 3 runs or more reused in fewer than half,
it says what keeps it from being reused: the file that changes the most, steps that are
not the same from one run to the next, machines that never ran it. Each job keeps the
decision of its cache in the database: the report survives a restart.

`runix cache explain 12` says what the cache decided for each job of a pipeline that keeps
one, and why: reused (the result of which run, from this machine or another one, and the
time that saved), or run (the same causes, with the input files that changed). `--json`
gives the same, each job with its `cause`.

`runix cache list` shows the folders jobs keep (`cache: cargo`, or `directories`) that
the server holds, by repository, branch and job: their key, size, the machine that kept
them and when a job last used them (`--repository`, `--branch`, `--job` narrow it;
`--json`).
`runix cache delete --repository URL` forgets those of a repository, of a branch with
`--branch`, of a job with `--job`, as `travis cache --delete`: the next run of their jobs
starts without them. It needs the `run` permission; a token limited to projects sees and
forgets those of its projects only.

## Pipelines on a server

```sh
runix pipeline submit --server http://127.0.0.1:7878 --wait
runix pipeline submit ci/pipeline.yml --server http://127.0.0.1:7878 --branch main --event push --approve all
runix pipeline start --repository https://git.example.org/acme/app.git --ref v1.2.0 --parameter target=production --server http://127.0.0.1:7878
runix pipeline simulate --server http://127.0.0.1:7878
runix pipeline simulate ci/pipeline.yml --server http://127.0.0.1:7878 --branch main --event push --json
runix pipeline replay 12 --server http://127.0.0.1:7878 --wait
runix pipeline replay 12 --job build --elsewhere --server http://127.0.0.1:7878 --wait
runix pipeline replay 12 --job build --on builder-2 --server http://127.0.0.1:7878 --wait
runix pipeline pause 12 --server http://127.0.0.1:7878
runix pipeline resume 12 --server http://127.0.0.1:7878
runix pipeline approve 12 --server http://127.0.0.1:7878
runix pipeline cancel 12 --server http://127.0.0.1:7878
runix pipeline cancel 12 --job test --server http://127.0.0.1:7878
runix tests --server http://127.0.0.1:7878 --branch main --platform macos
runix tests --server http://127.0.0.1:7878 --branch main --first
runix pipeline list --server http://127.0.0.1:7878 --project acme/app --branch main --state failed
runix pipeline list --server http://127.0.0.1:7878 --per-page 20 --page 2 --json
```

`pipeline list --server` lists the pipelines of the server, the oldest first, each with
its project, branch, state and jobs, then how many there are: narrowed by `--project`,
`--branch`, `--name` and `--state` (`running`, `paused`, `passed`, `failed`, `hybrid`,
`waiting`, `cancelled`; a pipeline of a fork that waits for its approval is listed as
such), a page at a time with `--page` and `--per-page` (30 by
default, 100 at most). Without `--server`, it lists the runs of this machine.

`pipeline approve` runs a pipeline of a pull request from a fork that waits for an
approval (a server started with `--approve-forks`): until then none of its jobs runs,
each says why, and `pipeline resume` is refused. It needs the `approve` permission
(owner, admin, maintainer), and the audit trail says who approved it
(`pipeline.approve`). A replay or a debug run of such a pipeline waits again.

### Live events

```sh
runix events --server http://127.0.0.1:7878
runix events --pipeline 12 --logs --server http://127.0.0.1:7878
runix events --json --server http://127.0.0.1:7878
```

`runix events` follows the server over a WebSocket as it changes: the pipelines made,
their progress (`running 1/3`: jobs done, of how many) and their outcome, each job
queued, running on its agent, then done, the agents online or not, paused, their load
and what their machine uses (memory, disk, load average), and what the server notices
(a pipeline failed or passed, an approval waits, a runner gone…); `--logs` adds the
lines of the logs as they are written.
It ends when its token is revoked or expires, or when the node of a cluster it follows
no longer leads, and says so.
With `--pipeline` it follows that one pipeline from its start (its log so far) and ends
with it: exit code 0 when it passed, 1 when it failed or was cancelled, 3 when it waits
for an approval. `--json` prints each event as the server sends it, a line of JSON each
([`GET /api/v1/events`](api.md)).

A paused pipeline hands out none of its jobs until it is resumed (those running go on).
A cancelled pipeline (or job) ends what had not ended as cancelled: a job that runs is
stopped on its machine (its agent learns it within a second, and stops its commands),
and what depends on a cancelled job does not run.

### Schedules

```sh
runix schedules --server http://127.0.0.1:7878
runix schedules --repository acme/app --json --server http://127.0.0.1:7878
```

`runix schedules` lists the schedules of `trigger: cron:` the server keeps, by
repository and branch (those of the workflow of the last push the webhook received):
their expressions, the next minute one comes due (UTC), and what the last one started
(its pipeline, or why none) ([`GET /api/v1/schedules`](api.md)); and the pipelines of other
repositories a branch waits for (`trigger: pipeline:`).

`runix lock` writes `.runix/lock.toml`, the exact version and the SHA-256 of each toolchain
of the workflow and the digest of each image, which its jobs then get on every machine
([Lock](workflow.md#lock)). What is locked already stays; `--update` moves everything to the
versions of the day, `--update node` or `--update postgres:17` only that one. The digest of
an image is asked of its registry by Docker, with its sign-ins. `--check` writes nothing:
exit code 1 when something of the workflow is not locked, or is locked for nothing:

```
$ runix lock
✓ node 22 → 22.12.0 · linux-arm64, linux-x86_64, macos-arm64, macos-x86_64
✓ postgres:17 → sha256:…
✓ wrote .runix/lock.toml: commit it
```

`pipeline simulate` plays the pipeline on the server as it is now, and runs nothing:
the plan the server would make of it (its stages, what its conditions skip, the jobs
that wait for an approval), the machine each job would go to among those registered
(by the scheduler of the server), how long it usually takes there and how its last
runs went, and the longest chain of jobs: about how long the whole would take, and its
machine time. Exit code 1 when something would stop it: a job no machine of the
server can run, a secret the server would not give to that repository and branch.
Machines offline and jobs never run on the server are said.

`pipeline replay` runs a pipeline again at the same commit with the same plan and
compares it with the original, job by job: the result, every artifact by its SHA-256,
the tools of the machine. The toolchains of its jobs are installed at the versions the
original was given (`node: "22"` that got 22.12.0 is replayed with 22.12.0, whatever is
newest by then); another version is said. The machine of each is named, and whether it is
the same one. A job that kept no file is never called reproducible: the same result says
nothing of what it built (`no file to compare`). One answered from the cache, or whose
files differ on another architecture, is `not comparable`; the replay itself takes nothing
from a cache. `--job` runs one job alone (its name, or its full id for a job of a matrix),
`--on` on that agent, `--elsewhere` on another agent than the first time when one can run
it. `reproducible: true` asks for this by itself (see [workflows](workflow.md#built-twice)). With `--wait`, the exit code is
0 when at least one job kept files and none differs, 1 when one differs, and 5 when no
file could be compared. The manual jobs approved in the original run
again when the token may `approve`; otherwise they wait for an approval. An artifact that differs says where, read
from the files the server keeps (each up to 16 MB): a text, its first line that differs
and how many do; an archive (tar, tar.gz, zip), the entries changed, new or gone, those
whose content is the same but not their date or mode (a build that stamps its time), and
where the first one changed differs; anything else, its sizes and its first byte that
differs:

```text
≠ build
    artifact dist/app.tar.gz: sha256 d4527f66723f → cbb1ccf52fdb · archive: 1 of 3 entries changed (./built.txt); ./built.txt: line 1 of 1: `built at 10:01` → `built at 10:02` (the only line that differs)
```

## Secrets

A secret is encrypted on the server (AES-256-GCM), given only to the jobs that name it
and whose repository (and branch, when given) it belongs to, and masked in their logs: the
value (each line of it when it has several, from 4 characters), and the same as programs
write it: in Base64, even within a longer text (`Authorization: Basic …`), in an address
(`%2F`), in a JSON string, quoted by a shell under `set -x`. So they are in what the reports
of a job say (the messages of its tests, of an analysis). One that a step encrypts,
cuts or writes backwards is no longer known to be one.
Its value is read from the standard input, never from the command line:

```sh
printf %s "$REGISTRY_TOKEN" | runix secret set REGISTRY_TOKEN --server http://127.0.0.1:7878 --repository https://example.org/app.git --branch main
printf %s "$PROD_DB_PASSWORD" | runix secret set DB_PASSWORD --server http://127.0.0.1:7878 --repository https://example.org/app.git --environment production
runix secret list --server http://127.0.0.1:7878
runix secret delete REGISTRY_TOKEN --server http://127.0.0.1:7878 --repository https://example.org/app.git
runix secret delete DB_PASSWORD --server http://127.0.0.1:7878 --repository https://example.org/app.git --environment production
printf %s "$ONE_OFF_TOKEN" | runix secret set ONE_OFF_TOKEN --server http://127.0.0.1:7878 --repository https://example.org/app.git --expires 24h
printf %s "$NPM_TOKEN" | runix secret set NPM_TOKEN --server http://127.0.0.1:7878 --organisation acme
runix secret delete NPM_TOKEN --server http://127.0.0.1:7878 --organisation acme
printf %s "$SIGNING_KEY" | runix secret set SIGNING_KEY --server http://127.0.0.1:7878 --repository https://example.org/app.git --job "release-*"
printf %s "$PUBLISH_TOKEN" | runix secret set PUBLISH_TOKEN --server http://127.0.0.1:7878 --repository https://example.org/app.git --approval
printf %s "$BENCH_KEY" | runix secret set BENCH_KEY --server http://127.0.0.1:7878 --repository https://example.org/app.git --pipeline nightly
runix secret set DB_PASSWORD --server http://127.0.0.1:7878 --repository https://example.org/app.git --from-vault secret/data/app#password
runix secret set DB --server http://127.0.0.1:7878 --repository https://example.org/app.git --dynamic-from-vault database/creds/ci
```

With `--from-vault PATH#FIELD`, a secret is kept in HashiCorp Vault (or a server of
the same API), the one the server was started with (`VAULT_ADDR`, `VAULT_TOKEN`): the
path of the Vault API after `/v1/` (`secret/data/app` for a KV version 2 engine, or a
version 1 one) and the field. The server reads the value there when it is set (refused
when it cannot), seals it like any other, and reads it again every 5 seconds: a value
rotated in Vault reaches the next jobs, and the old one is kept while Vault cannot be
reached. No value is read on the standard input. `runix secret list` says where each
one comes from. The place is sealed with it.

With `--dynamic-from-vault PATH[#FIELD]`, a secret is dynamic: nothing is kept, Vault
issues a new value for each job that asks for it (with the database engine, a user of
the database made for that job: `database/creds/ci`), under a lease the server revokes
once the job has ended (passed, failed, cancelled or given back), within 5 seconds: the
user is dropped. Without a field, each field of the answer is given as `NAME_FIELD`
(`DB_USERNAME`, `DB_PASSWORD`); with one, that field as `NAME`. The values are masked
in the log like any other. The server issues one when it is set, to see that it can,
and revokes it at once; a job it cannot issue one for ends unavailable. Vault not
answering, it is asked again every 30 seconds; the server stopped meanwhile, the next one
on its database revokes it (without a database, it ends at its time in Vault).

With `--pipeline` (a glob on the name of the pipelines, `pipeline: name:` in the
workflow, `main` when it names none; again for each), a secret is kept for those
pipelines: a job of another pipeline of the repository that names it does not run, and
says the secret is kept from its pipeline. The pipelines are sealed with it.

With `--approval`, a secret waits for a person: it is given only to a manual job
(`manual: true`) once someone with the `approve` permission approved it, on the
pipeline (`runix job approve`) or in advance when submitting it. A job that runs on
its own and names it does not run, and says why. A developer, who may run pipelines but
not approve, cannot approve a job in advance either (403). The approval is sealed with
the secret, so it cannot be lifted behind the server's back.

With `--job` (a glob on the id of the jobs, again for each), a secret is kept for those
jobs: another job that names it does not run, and says the secret is kept from it; it
is not given a wider secret of the same name instead. The jobs are sealed with it.

With `--organisation` instead of `--repository`, a secret belongs to an organisation
(`acme` for `github.com/acme/…`): it is given to the jobs that name it in every
repository of the organisation, after a secret of the same name of the repository
itself (and of its environment, for a deployment). The organisation is sealed with it.
Setting, listing or removing one needs a token that reaches the whole organisation: no
limit to projects, or `acme/*`.

With `--expires` (`30m`, `24h`, `7d`), a secret is temporary: once its time is up it is
given to no job (a job that names it does not run, and says the secret has expired),
and the server removes it within seconds. Its time is sealed with it, so it cannot be
lengthened behind the server's back. `runix secret list` says when each one expires.

With `--environment`, a secret belongs to an environment: it is given only to the jobs of
the deployments (and rollbacks) to it, whatever their branch, and never to another
pipeline, nor to a preview. The same name can be a secret of the repository and of each
environment: a deployment gets the one of its environment first, and the one of the
repository otherwise. The environment is sealed with it, so a secret moved to another
environment no longer opens. `runix env set ENV --secret NAME` (again for each) names
the secrets its deployments ask for.

## Releases and deployments

```sh
runix release create --server http://127.0.0.1:7878 --pipeline 12 --version 1.2.0
runix release publish 1.2.0 --server http://127.0.0.1:7878
runix release unpublish 1.2.0 --server http://127.0.0.1:7878
runix release list --server http://127.0.0.1:7878
runix release list --package pkg:npm/chalk@5.6.1 --server http://127.0.0.1:7878
runix release show 1.2.0 --server http://127.0.0.1:7878
runix release summary 1.2.0 --server http://127.0.0.1:7878
runix release key --server http://127.0.0.1:7878
runix release key --pem --server http://127.0.0.1:7878 > runix.pem
runix artifacts provenance --pipeline 12 --output app.sigstore.json --server http://127.0.0.1:7878
runix verify dist/app --provenance app.sigstore.json --key runix.pem --source https://github.com/acme/app
runix release verify 1.2.0 --key runix-release.pub dist/app --server http://127.0.0.1:7878
runix release lineage 1.2.0 --server http://127.0.0.1:7878
runix release lineage --file ./app --server http://127.0.0.1:7878
runix release compare 1.0.0 1.1.0 --server http://127.0.0.1:7878
runix release simulate --version 1.3.0 dist
runix env set staging --server http://127.0.0.1:7878 --deploy "./deploy.sh" --check "./check.sh" --strategy rolling --instances 3
runix env set production --server http://127.0.0.1:7878 --deploy "./deploy.sh" --verify "./migrations-dry-run.sh" --check "./check.sh"
runix env set api --server http://127.0.0.1:7878 --docker ghcr.io/acme/api --publish 8080:80 --instances 2 --auto-rollback
runix env set web --server http://127.0.0.1:7878 --deploy "./deploy.sh" --check "./check.sh" --ssh deploy@web-1.example.org --ssh deploy@web-2.example.org:2222 --ssh-key DEPLOY_KEY --ssh-known-hosts KNOWN_HOSTS
runix env set cluster --server http://127.0.0.1:7878 --kubernetes web --image ghcr.io/acme/web --namespace shop --container app --rollout-timeout 5m --kubeconfig KUBECONFIG_PROD --auto-rollback
runix env set api --server http://127.0.0.1:7878 --deploy "./install.sh" --service api@.service --user-service --instances 2 --auto-rollback
runix env set shop --server http://127.0.0.1:7878 --docker ghcr.io/acme/shop --publish 8080:80 --check "curl -fsS --max-time 5 http://localhost:8080/health" --check-timeout 2m
runix env set fleet --server http://127.0.0.1:7878 --deploy "./deploy.sh" --check "./check.sh" --strategy progressive --instances 10 --waves 10,50,100
runix env set production --server http://127.0.0.1:7878 --deploy "./deploy.sh" --after staging --window "mon-fri 09:00-17:00"
runix env incidents --server http://127.0.0.1:7878
runix env acknowledge 3 --note "looking at the health check" --server http://127.0.0.1:7878
runix env resolve 3 --note "a bad configuration in 2.0.0, fixed in 2.0.1" --server http://127.0.0.1:7878
runix env set production --server http://127.0.0.1:7878 --deploy "./deploy.sh" --strategy blue-green --switch "./switch.sh" --approval --published-only --auto-rollback
runix env set edge --server http://127.0.0.1:7878 --plugin deployer@1 --input region=eu-west --strategy blue-green --instances 2
runix env set production --server http://127.0.0.1:7878 --deploy "./deploy.sh" --secret DEPLOY_TOKEN --secret DB_PASSWORD
runix env set production --server http://127.0.0.1:7878 --files dist --deploy 'install -m 755 "$RUNIX_WITH_FILES/app/app" /srv/app/app' --published-only
runix env list --server http://127.0.0.1:7878
runix env show production --server http://127.0.0.1:7878
runix deploy 1.2.0 --to staging --server http://127.0.0.1:7878 --wait
runix deploy 1.2.0 --env production --server http://127.0.0.1:7878
runix env approve 4 --server http://127.0.0.1:7878
runix env cancel 4 --server http://127.0.0.1:7878
runix env rollback production --server http://127.0.0.1:7878
runix env lock production --server http://127.0.0.1:7878
runix env unlock production --server http://127.0.0.1:7878
runix env set preview --server http://127.0.0.1:7878 --deploy "./preview-up.sh" --check "./preview-check.sh" --preview-url "https://pr-{number}.preview.example.org" --preview-destroy "./preview-down.sh" --preview-expires 72h
runix env set preview --server http://127.0.0.1:7878 --deploy "./preview-up.sh" --preview-url "https://pr-{number}.preview.example.org" --preview-destroy "./preview-down.sh" --preview-service "db=postgres:16-alpine,port=5432,env=POSTGRES_PASSWORD=preview,ready=pg_isready -U postgres" --preview-service "cache=redis:7-alpine,port=6379"
runix env set preview --server http://127.0.0.1:7878 --deploy "./preview-up.sh" --preview-url "https://pr-{number}.preview.example.org" --preview-destroy "./preview-down.sh" --preview-tests "npx playwright test --reporter=junit" --preview-report results.xml
runix env previews --server http://127.0.0.1:7878
```

An environment set with `--preview-url` and `--preview-destroy` makes previews: each
pull request whose pipeline passes (the webhook of the forge, see `runix server
--webhook-secret`) is deployed to its own environment, `preview-pr-{number}`, at its
head commit, with its commands given `RUNIX_WITH_VERSION` (the commit),
`RUNIX_WITH_ENVIRONMENT`, `RUNIX_WITH_PULL_REQUEST` and `RUNIX_WITH_URL`. The pull
request is told its address in a comment (with `--forge-token`), replaced as it goes;
the preview is destroyed when the pull request is closed, merged or not, or once
`--preview-expires` has passed since it was deployed. The deployments of a pull request
run one after the other, in the order of its commits: its preview is that of the last one,
whichever is tested first, and one closed while it is tested or deployed leaves nothing
behind. A pull request from a fork is never deployed. `runix env previews` lists the previews there are, their addresses and
when they expire.

`--preview-service NAME=IMAGE[,port=N][,env=KEY=VALUE]…[,ready=COMMAND]` (again for
each) gives every preview a service of its own: a database, a cache, any image. Before
the preview is deployed, its container (`runix-preview-pr-{number}-NAME`, labelled
`runix.preview`) is started on the machine of the deployment, which needs Docker, unless
it already runs: a preview deployed again keeps it, and its data. Its `port` is
published on 127.0.0.1, at a port Docker chooses, and the deploy and check commands find
it at `RUNIX_PREVIEW_{NAME}_HOST` and `RUNIX_PREVIEW_{NAME}_PORT` (`NAME` in capitals,
`-` as `_`); `ready` runs in it until it succeeds, two minutes at most, or the preview
fails with the last lines of the service. When the preview is destroyed, its command
runs, then its services are removed, whatever that command said. Not with a plugin, nor
on Windows. `runix env show` lists them.

`--preview-tests COMMAND` tests every preview end to end: once it is deployed and
checked, the command runs against it on the same machine, with its address
(`RUNIX_WITH_URL`) and its services; `--preview-report PATH` names the JUnit XML report
(or folder of them) it writes, read even when the tests fail. The comment of the pull
request says whether they passed, how many tests ran and which failed (ten at most,
`suite::name`); `runix env previews` and `GET /api/v1/previews` say it too (`e2e`). A
preview whose tests fail stays deployed, for whoever wants to see why, and is destroyed
like any other.

A release is signed when it is published (Ed25519): the server signs its version,
repository, commit, pipeline, date of publication and the checksum of every file.
`runix release key` prints the public key; keep it, and `runix release verify` checks
a release against it, and that the files given are files of the release, byte for
byte (exit code 1 otherwise). The server must answer the version asked for, and a release
withdrawn since is refused; the repository is said, for you to check. A `signing.key` that
is there but cannot be read stops the signing: a server never makes another key in its
place. Once it is changed, what the former one signed still holds; `runix release key
--all` lists them, and `--distrust` is for one that was stolen
([provenance.md](provenance.md#when-the-key-changes-or-is-stolen)).

`runix verify` checks files against their [provenance](provenance.md), without a server or
a network: signed by this key, built from this repository, and for this tag, at this commit
or by this server when asked, by the workflow of the commit (exit code 5 when something is
refused). `runix artifacts provenance` gets it from a pipeline; it is also beside the files
of a release, and cosign checks it too.

`runix release lineage` traces a release link by link: its commit, its pipeline, each
job (its result, the machine and tools that ran it, its tests), each artifact (its
files as the job kept them, intact on the server, and the signature of the server over
them), its SBOM, its own signature, then each deployment of it (its pipeline ran the
commit of the release) and the environments it runs in now. Each link is checked
against what the server holds at that moment: `✓` it holds, `✗` it is broken (a file
changed on the disk of the server, a signature that no longer holds…), `·` it cannot
be checked (a draft is not signed yet, an artifact kept before signatures). Exit code
1 when a link is broken. `--file` starts from a file, wherever it was found: the
releases it is a file of, by its SHA-256, and their lineage.

`runix release compare FROM TO` compares two releases, the first before the second:
their commits, tests, SBOM packages and the environments each runs in now; the files
added (`+`), removed (`-`) or changed (`~`, with their SHA-256 and size before and
after; those the same are counted); the jobs whose result or tests differ; the tools
whose version differs. Run in a clone that has both commits, it lists the commits
between them too (50 at most). `--json` prints the answer of the server as it is.

A deployment that fails opens an incident on its environment, or adds to the one open
there: its timeline has the failure, the rollback that followed and how it ended, and a
deployment that brought the environment back. `runix env incidents` lists those not
resolved (`--all` for every one); `runix env acknowledge ID` says someone is on it,
`runix env resolve ID --note TEXT` resolves it. It is never closed by itself.

`--docker IMAGE` deploys with Docker instead of a command: each instance is a container
of the image at the version of the release, its tag (`ghcr.io/acme/api:1.2.0`), named
`runix-ENV-N` (`runix-ENV-SLOT-N` in blue/green), labelled `runix.environment` and
`runix.version`, run with `--restart unless-stopped` on the machine of the deployment,
the one before of the same name replaced. The image is there before anything is touched
(pulled when this machine does not have it): a version that has none leaves what runs as it
is. `--publish HOST:CONTAINER` (again for each) gives the first instance HOST, the next
HOST + 1…; in blue/green, where both colours run at once, those are the ports of green, and
blue has the ones after them (with 2 instances from 8080: green on 8080 and 8081, blue on
8082 and 8083). Unless `--check` says how, an instance is healthy when its container still
runs a second after it started and never restarted, and, when its image has a
`HEALTHCHECK`, once Docker says it is healthy; one that is not has its state and the end of
its log in the log of the deployment. `recreate` removes every container of the environment
first. An environment given fewer instances loses those beyond the last at its next
deployment. The image has no tag of its own.

`--ssh USER@HOST[:PORT]` (again for each, one server per instance, in order) deploys on
servers: the commands that deploy, check and stop (`--deploy`, `--check`, `--stop`, or
those of `--docker`) run there, through `ssh` from the machine of the deployment, with
`RUNIX_WITH_VERSION`, `RUNIX_WITH_ENVIRONMENT`, `RUNIX_WITH_INSTANCE` and
`RUNIX_WITH_SLOT` set there; `recreate` stops on every server, and `--verify` and
`--switch` stay on the machine of the deployment. The secrets stay there too: only those
values reach a server. `--ssh-key SECRET` names the secret that holds the private key
(written for the time of the command only, readable by its owner alone; else the keys of
the machine); `--ssh-known-hosts SECRET` the one that holds the `known_hosts` lines of
the servers, the only keys trusted (`StrictHostKeyChecking=yes`). Without it, a server is
trusted the first time it is met, then held to its key (`accept-new`). The number of
instances is that of the servers unless `--instances` says it.

`--kubernetes DEPLOYMENT --image IMAGE` deploys to Kubernetes: the Deployment (in
`--namespace`, `default` otherwise) takes the image at the version of the release, its
tag (`kubectl set image`, for `--container` or else every container), is annotated
`runix/version` and `kubernetes.io/change-cause`, then RUNIX waits for its rollout
(`kubectl rollout status`, `--rollout-timeout`, 5 minutes by default): a version whose
pods do not come up in time fails (its log then has the pods, why the newest one waits and
the end of its log), and with `--auto-rollback` the version before is put
back the same way. Kubernetes rolls the pods itself: the strategy is `rolling`, with one
instance. `--kubeconfig SECRET` names the secret that holds the kubeconfig of the cluster
(written for the time of the step only, readable by its owner alone; `--check` gets it
too), else the one of the machine of the deployment is used.

`--service UNIT` deploys a service of systemd: once `--deploy` put the version in place
(it gets `RUNIX_WITH_VERSION`), the unit is reloaded and restarted (`systemctl
daemon-reload`, `systemctl restart`), and only if that command succeeded; unless
`--check` says otherwise, an instance is healthy when its unit is still active a second
later, without systemd having started it again; else `systemctl status` says why in the log
of the deployment. A template, `api@.service`, is one unit per instance (`api@1.service`,
`api@2.service`…), which several instances on one machine need; `recreate` stops every
unit of the service first. `--user-service` takes a unit of the user (`systemctl
--user`) rather than one of the system, for which the user of the agent needs the right.
With `--ssh`, all of it happens on the servers.

Checks happen before and after: `--verify CMD` runs once at the commit of the release,
as the job `verify`, before any instance (it gets `RUNIX_WITH_VERSION` and
`RUNIX_WITH_ENVIRONMENT`); when it fails, the deployment fails with nothing deployed
(`verify failed at step 2 (exit code 1): nothing was deployed`), and so it neither rolls
back nor opens an incident. A rollback does not run it. `--check CMD` checks each
instance once it is deployed: its health. What was just started does not answer yet: the
check is tried again every two seconds until it passes, for `--check-timeout` at most (60s
by default for the containers of `--docker` and the units of `--service`; a check of what
`--deploy` deployed is made once, unless told how long). What it says the last time is in
the log. A command that may wait for ever is given a limit of its own (`curl -fsS
--max-time 5 http://localhost:8080/health`).

A deployment can be conditional: with `--after staging` (again for each), a version
goes to the environment only once it was deployed to staging with success; with
`--window "mon-fri 09:00-17:00"` (days, `daily`, or a list such as `sat,sun`, and
hours in UTC), it starts only within those hours, checked when it is asked for and
again when it is approved. A rollback is never held back by them. `runix env show`
says them.

An environment has one deployment at a time: another one, approved or asked for, and a
rollback, are refused while it runs (cancel its pipeline to stop it). `runix env rollback`
goes back to the version that succeeded there before the one it runs; after a deployment
that failed in its middle, to the one it began to replace, so that every instance runs the
same again. In blue/green, one that fails before the switch changed nothing: the version
before still serves, and `--auto-rollback` has nothing to do.

A deployment is a real pipeline at the commit of the release, cut by its strategy:
`rolling`, `recreate`, `blue-green`, `canary` or `progressive`. A progressive
deployment goes by waves that grow (`--waves 10,50,100`: the share of the instances
deployed once each wave is done; 25, 50, then 100 by default): the instances of a wave
run side by side, and a wave starts only once every instance of the one before is
deployed and checked, so a version that fails its check stops at the first wave. The deploy and check commands get
`RUNIX_WITH_VERSION`, `RUNIX_WITH_ENVIRONMENT`, `RUNIX_WITH_INSTANCE` and, in
blue/green, `RUNIX_WITH_SLOT`; and the secrets named by `--secret`, as environment
variables, masked in its log (a secret missing, and the job does not run).

With `--files FOLDER`, what is deployed is what was built and published, not a new build:
the files of the release come into that folder of the workspace, each as `ARTIFACT/PATH`
(`attached/FILE` for those attached to its draft), before the version is verified and
before each instance is deployed. Each is checked against the SHA-256 the release has, the
one its signature covers, and a program still runs. The commands find the folder in
`RUNIX_WITH_FILES`. With `--ssh`, it is sent to the server of the instance, in a temporary
folder that `RUNIX_WITH_FILES` names there, removed once the deploy command ended, whether
it succeeded or not (`tar` is needed there): the command copies what it keeps. `--check`,
`--stop` and `--switch` do not have them on the servers. A rollback takes the files of the
version it goes back to. A release without a file, or with two different files of the same
name (two jobs that keep the same artifact), is refused before anything starts. It is not
for `--docker` and `--kubernetes`, which deploy an image, nor for previews, which have no
release.

With `--plugin` instead of the commands, a [plugin](workflow.md#plugins) (of the
project, or of the machine that runs the deployment) does every step of the strategy:
it is given the input `action` (`deploy`, `check` after each deploy, `stop` for
`recreate`, `switch` for `blue-green`, `destroy` for a preview) and the values the
commands get, as inputs: `version`, `environment`, `instance`, `slot`, `files` with `--files`, and for a
preview `pull_request` and `url`, with those of `--input KEY=VALUE`. It declares the
inputs it is sent; it is refused beside a command.

## Generic packages

```sh
runix package push tools 1.4.0 dist/tool-linux dist/tool-macos --server http://127.0.0.1:7878
runix package pull tools 1.4.0 tool-linux --output bin/tool --server http://127.0.0.1:7878
runix package list --server http://127.0.0.1:7878
runix package list tools --json --server http://127.0.0.1:7878
```

`push` sends each file with its SHA-256, which the server checks; a file is never
replaced (exit code 1). `pull` writes the file only once its SHA-256 is the one the
server keeps. Putting a file needs the `release` permission.

## Updating runix

```sh
runix package push runix 0.2.0 dist/runix-linux-x86_64 dist/runix-macos-arm64 --server http://127.0.0.1:7878
runix update --check --server http://127.0.0.1:7878
runix update --server http://127.0.0.1:7878
```

A server is also where its machines get `runix`: its versions are the generic package
`runix`, one file per system, named `runix-OS-ARCH` (`linux`, `macos`, `windows`;
`x86_64`, `arm64`; `.exe` on Windows). `runix update` takes the newest version there that
has a file for this machine, when it is newer than this one (versions compared as
numbers, `1.10.0` after `1.9.0`; one that is not, such as `nightly`, is never taken).
The file is written beside the binary, checked against its SHA-256, given its
permissions, then put in its place; if it does not run (`--version`), the old one comes
back and the exit code is 1. `--check` only says whether a newer version is there.

## Machine-readable output

What a command reads it says as JSON with `--json`: `list`, `show`, `whoami` and
`previews` of every kind (tokens, teams, invitations, projects, organisations, policies,
agents, secrets, environments, releases), the runs of this machine (`runix pipeline list
--json`, each report whole), and the others that read (`status`, `doctor`, `analytics`,
`audit`…). From a server, it is its answer as it is, indented, so that `jq` or another
command reads it; the exit code says whether the server answered.

```sh
runix token list --json --server http://127.0.0.1:7878 | jq -r '.[] | select(.revoked_at == null) | .name'
runix org list --json --server http://127.0.0.1:7878 | jq '.[] | {name, held}'
runix pipeline list --json | jq '.[0].outcome'
runix env show production --json --server http://127.0.0.1:7878
runix release show 1.4.0 --json --server http://127.0.0.1:7878
```

## Interactive and non-interactive

On a terminal, what cannot be undone is asked first, no by default: `runix token
revoke`, `runix invite revoke`, `runix agent revoke`, `runix team delete`, `runix project
delete` and `runix secret delete`. An answer other than `y` or `yes` does nothing, and the
exit code is 1. `runix init` asks which kind of project it is when its files say
several. Without a terminal (a script, a pipe), in a CI (`CI`, GitHub Actions, GitLab
CI), or with `--yes` (`-y`), nothing is asked: the command does what it was told.

```sh
runix token revoke ci-bot --server http://127.0.0.1:7878
runix project delete acme/app --yes --server http://127.0.0.1:7878
```

## In a CI

Run by GitHub Actions (`GITHUB_ACTIONS=true`) or GitLab CI (`GITLAB_CI=true`),
`runix pipeline run` says which job begins (`▸ build`), then prints the log of each whole
once it ends, in a group of that CI that opens on its result (`::group::` on GitHub, a collapsed section on GitLab), so that
jobs run side by side do not mix their lines. On GitHub, a job that fails is an error
annotation of the run, one allowed to fail a warning, and the jobs, their results and
their durations are added to the summary of the step (`GITHUB_STEP_SUMMARY`). What a job
prints is never read as a command of GitHub: its lines are between `::stop-commands::`
and a token it cannot guess. Elsewhere, the output is the one of a terminal.

```sh
# a step of a GitHub Actions workflow
runix pipeline run --branch "$GITHUB_REF_NAME"
```

## Images

```sh
# the Linux images of RUNIX, one for each kind of job, built here on the official ones
runix images list
runix images build rust node
runix images build --all --prefix registry.example.org/ci/ --push
runix images dockerfile rust > Dockerfile
```

[What each holds](operations.md#the-linux-images), for the `container:` of a job and the
machines of a lab.

## RUNIX LAB

```sh
# a server and its machines, in the background, on this computer
runix lab start
runix lab start --mode custom --machine linux=4 --machine macos=2
runix lab start --docker runix-linux-rust --cpus 2 --memory 4g
runix lab status
runix lab inspect linux-01
runix lab scale linux --count 6
runix lab logs linux-01
runix lab stop
runix lab restart
runix lab reset --yes
runix lab destroy --yes

# what goes wrong, played, and what RUNIX does of it checked
runix lab scenario list
runix lab scenario run machine-lost api-outage
runix lab scenario run all --json

# one fault: on the lab that runs here, or on a server started with --lab
runix lab fault machine offline linux-02 --duration 30s
runix lab fault network loss --percent 20
runix lab fault job fail --job test --code 42
runix lab fault storage disk-full --server http://127.0.0.1:7878
runix lab fault list
runix lab fault clear

runix lab benchmark scheduler
runix lab benchmark pipeline --pipelines 100 --jobs 1000 --machines 50
```

[Operations](operations.md#runix-lab) says what each fault does. Faults are refused by a
server not started with `--lab`.
