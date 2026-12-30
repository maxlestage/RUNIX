# Working on RUNIX

RUNIX is written in Rust, one crate per component, in `crates/`
([architecture](docs/architecture.md)); its presentation website is the package at the root.
The tools of the project itself (`tools/`) are in Python, with its standard library alone.

## To begin

The latest stable Rust, and the target of the website in the browser:

```sh
rustup update stable
rustup target add wasm32-unknown-unknown
cargo build -p runix-cli
target/debug/runix --help
```

Most tests need nothing else. Those of the containers, of the database and of the services
use Docker when it runs, and say that they did not run without it.

## Before a change is proposed

```sh
python3 tools/check.py              # everything the CI checks on Linux
python3 tools/check.py --changed    # the crates changed since origin/dev, and those that use them
```

- **A defect comes with a test that fails without its fix.** The tests run the real program,
  with real tools, wherever that is possible: a pretended one proves little.
- **What is said is true.** A message says what happened and what to do; a job that did not
  run is never said to have passed.
- **The documentation follows the code**: every command, every route and every workflow of
  `docs/` is checked by the tests. A new route goes in `docs/api.md`, a new command in
  `docs/cli.md`; the three READMEs (English, French, Spanish) say the same.
- **What it depends on is alive**: the newest stable version of a crate that is maintained, and
  none for what a few lines do.
- Nothing may skip, disable or remove a test to make the checks pass.

## Where it goes

Commits go to the branch `dev`. When the CI is green, it merges `dev` into `master`.

## A version

A version is a tag of `master`, `v` then the version of `crates/runix-cli/Cargo.toml`. Make it
on the page of the releases of the project, or with Git:

```sh
git tag v0.1.0 origin/master && git push origin v0.1.0
```

`.github/workflows/release.yml` then builds `runix` for Linux, macOS and Windows, on x86-64 and
on ARM64, each on such a machine, runs it there, and puts the six programs, their
`SHA256SUMS` and what they are made of (`runix.cdx.json`, a CycloneDX SBOM `runix sbom`
writes) on the page of the version, with a signed attestation of the commit and of the
workflow that built them; the images go to `ghcr.io` (`runix`, and
`runix-agent`, with a compiler). A tag that is not the version of the program publishes
nothing, nor does a version with a program missing. Started by hand (Actions, Release), the
same workflow publishes nothing: what it built is on the page of its run.
