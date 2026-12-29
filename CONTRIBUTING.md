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
