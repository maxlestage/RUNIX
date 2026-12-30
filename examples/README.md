# Examples

Small projects, each with the workflow that builds and tests it. `cargo test -p runix-cli
--test examples` runs them for real, as `runix pipeline run` does in their folder.

| Example | What it shows |
|---|---|
| [`rust`](rust/.runix/pipeline.yml) | Lint and tests side by side, then a program built once, kept as an artifact and tried by another job |
| [`node`](node/.runix/pipeline.yml) | A matrix of versions of Node.js that RUNIX installs, the report of the tests and the coverage |
| [`python`](python/.runix/pipeline.yml) | A version of Python that RUNIX installs, pytest, the report of the tests and the coverage |
| [`swift`](swift/.runix/pipeline.yml) | Swift on Linux, that RUNIX installs: the tests and the coverage of a package an application for iPhone uses, without a Mac |
| [`docker`](docker/.runix/pipeline.yml) | A job in a container beside a PostgreSQL of its own, an image built and tried, what is cleaned whatever happens |
| [`monorepo`](monorepo/.runix/pipeline.yml) | A workspace of which only what a change touches is tested |

To start from one, copy its folder out of this repository, then:

```sh
git init && git add . && git commit -m "First commit"
runix validate
runix pipeline run
```
