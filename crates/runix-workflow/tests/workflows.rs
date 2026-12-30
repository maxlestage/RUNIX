//! The workflows of the RUNIX specification, and the mistakes the checks must catch.

use runix_workflow::{Context, Error, Execution, Skip, parse, plan};

/// The first example of the specification: three jobs in a chain, a condition.
const PIPELINE: &str = r#"version: 1
project: my-project
pipeline:
  name: main
  trigger:
    push:
      branches: [main]
    pull_request: true
  concurrency:
    group: main
    limit: 4
  jobs:
    lint:
      runner: linux
      steps:
        - run: cargo fmt --check
        - run: cargo clippy -- -D warnings
    tests:
      runner: linux
      depends_on: [lint]
      steps:
        - run: cargo test --all
    release:
      runner: linux
      depends_on: [tests]
      if: branch == "main"
      steps:
        - run: cargo build --release
        - artifact:
            upload: target/release
            name: release-build
"#;

/// The matrix of the specification: six jobs.
const MATRIX: &str = r#"jobs:
  test:
    matrix:
      os: [linux, macos, windows]
      rust: [stable, beta]
    runner:
      os: "${{ matrix.os }}"
    steps:
      - run: cargo test
"#;

/// The hybrid pipeline of RUNIX LAB: real Linux, simulated macOS.
const HYBRID: &str = r#"version: "1"
name: Cross Platform Simulation
jobs:
  linux:
    machine:
      os: linux
      execution: real
    steps:
      - checkout
      - run: cargo test
  macos:
    machine:
      os: macos
      execution: simulated
    steps:
      - checkout
      - run: swift test
  release:
    needs:
      - linux
      - macos
    machine:
      os: linux
      execution: real
    steps:
      - run: runix release simulate
"#;

/// The iOS pipeline of the Mac Native Runner.
const IOS: &str = r#"version: "1"
name: iOS Application
jobs:
  checks:
    machine:
      os: linux
      execution: real
    steps:
      - checkout
      - run: cargo test
      - run: cargo clippy
  ios_build:
    needs: [checks]
    machine:
      os: macos
      execution: real
      pool: mac-native
    steps:
      - checkout
      - run: xcodebuild -version
      - run: xcodebuild build
        with:
          destination: "generic/platform=iOS"
  ios_tests:
    needs: [ios_build]
    machine:
      os: macos
      execution: real
      pool: mac-native
    steps:
      - run: xcodebuild test
        with:
          destination: "platform=iOS Simulator,name=iPhone 17"
  archive:
    needs: [ios_tests]
    machine:
      os: macos
      execution: real
      pool: mac-native
    steps:
      - run: xcodebuild archive
      - run: runix artifact upload
"#;

fn on_branch(branch: &str) -> Context {
    Context {
        branch: Some(branch.into()),
        event: Some("push".into()),
        ..Context::default()
    }
}

fn problems(source: &str) -> Vec<String> {
    match parse(source) {
        Ok(_) => panic!("the workflow should be refused:\n{source}"),
        Err(e) => e.problems(),
    }
}

#[test]
fn reads_the_first_example_and_plans_it_in_three_stages() {
    let workflow = parse(PIPELINE).unwrap();
    assert_eq!(workflow.name, "main");
    assert_eq!(workflow.project.as_deref(), Some("my-project"));
    assert_eq!(workflow.concurrency.as_ref().unwrap().limit, 4);
    let main = plan(&workflow, &on_branch("main"));
    assert_eq!(main.stages, vec![vec![0], vec![1], vec![2]]);
    assert_eq!(main.runnable(), 3);
    assert_eq!(
        main.jobs[2].steps,
        [
            "cargo build --release",
            "artifact upload target/release as release-build"
        ]
    );
    // On another branch, the release is skipped, and says why.
    let dev = plan(&workflow, &on_branch("dev"));
    assert_eq!(dev.runnable(), 2);
    assert_eq!(
        dev.jobs[2].skip,
        Some(Skip::Condition(r#"branch == "main""#.into()))
    );
}

#[test]
fn a_job_signs_on_a_mac_with_secrets_its_steps_do_not_get() {
    let source = "jobs:
  release:
    runner: macos
    secrets: [TOKEN]
    signing: { certificate: CERTIFICATE, password: PASSWORD, profiles: [PROFILE] }
    steps: [checkout]
";
    let plan = plan(&parse(source).unwrap(), &Context::default());
    let job = &plan.jobs[0];
    // Asked of the server as the others are, and told apart.
    assert_eq!(job.secrets, ["TOKEN", "CERTIFICATE", "PASSWORD", "PROFILE"]);
    let signing = job.signing.as_ref().unwrap();
    assert_eq!(signing.certificate, "CERTIFICATE");
    for (from, to, why) in [
        (
            "runner: macos",
            "runner: linux",
            "signing: only a job on a Mac signs for Apple",
        ),
        (
            "[TOKEN]",
            "[TOKEN, PROFILE]",
            "signing: `PROFILE` is in its `secrets` too",
        ),
        (
            "[PROFILE]",
            "[PASSWORD]",
            "signing: a secret is named twice",
        ),
        (
            "password: PASSWORD",
            "password: hunter2",
            "secret `hunter2`: a name in capitals",
        ),
        (
            "[TOKEN]",
            "[TOKEN]\n    env: { PROFILE: x }",
            "`PROFILE` is both a variable and a secret",
        ),
        (
            "[TOKEN]",
            "[TOKEN]\n    reproducible: true",
            "reproducible: a job with secrets",
        ),
    ] {
        let said = problems(&source.replace(from, to));
        assert!(said.iter().any(|p| p.contains(why)), "{why}: {said:?}");
    }
}

#[test]
fn expands_a_matrix_into_one_job_per_combination() {
    let workflow = parse(MATRIX).unwrap();
    let plan = plan(&workflow, &Context::default());
    assert_eq!(plan.jobs.len(), 6);
    assert_eq!(plan.stages.len(), 1);
    let ids: Vec<&str> = plan.jobs.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(ids[0], "test (linux, stable)");
    assert_eq!(ids[5], "test (windows, beta)");
    assert_eq!(plan.jobs[2].target, "macos");
    assert_eq!(plan.jobs[2].matrix["rust"], "stable");
}

#[test]
fn a_job_waits_for_every_job_of_a_matrix() {
    let source = format!(
        "{MATRIX}  report:\n    runner: linux\n    needs: [test]\n    steps:\n      - run: echo done\n"
    );
    let plan = plan(&parse(&source).unwrap(), &Context::default());
    assert_eq!(plan.jobs.len(), 7);
    assert_eq!(plan.jobs[6].needs, vec![0, 1, 2, 3, 4, 5]);
    assert_eq!(plan.jobs[6].stage, 1);
}

#[test]
fn keeps_simulated_and_real_jobs_apart() {
    let plan = plan(&parse(HYBRID).unwrap(), &Context::default());
    let executions: Vec<Execution> = plan.jobs.iter().map(|j| j.execution).collect();
    assert_eq!(
        executions,
        [Execution::Real, Execution::Simulated, Execution::Real]
    );
    assert_eq!(plan.stages, vec![vec![0, 1], vec![2]]);
    assert_eq!(plan.name, "Cross Platform Simulation");
}

#[test]
fn places_the_ios_jobs_on_the_mac_pool() {
    let plan = plan(&parse(IOS).unwrap(), &Context::default());
    assert_eq!(plan.stages.len(), 4);
    assert_eq!(plan.jobs[0].target, "linux");
    assert_eq!(plan.jobs[1].target, "macos · mac-native");
    assert!(plan.jobs.iter().all(|j| j.execution == Execution::Real));
}

#[test]
fn a_skipped_job_skips_what_depends_on_it() {
    let source = r#"jobs:
  build:
    runner: linux
    if: tag
    steps:
      - run: cargo build
  publish:
    runner: linux
    needs: [build]
    steps:
      - run: cargo publish
"#;
    let plan = plan(&parse(source).unwrap(), &on_branch("main"));
    assert_eq!(plan.jobs[1].skip, Some(Skip::Dependency("build".into())));
}

#[test]
fn finds_a_cycle_and_names_it() {
    let found = problems(
        r#"jobs:
  a: { runner: linux, needs: [c], steps: [checkout] }
  b: { runner: linux, needs: [a], steps: [checkout] }
  c: { runner: linux, needs: [b], steps: [checkout] }
"#,
    );
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("a → c → b → a"), "{found:?}");
}

/// A workflow anyone may write is read by a server for everyone: a long chain of jobs
/// takes no more of its stack than a short one.
#[test]
fn a_long_chain_of_jobs_is_read_on_a_small_stack() {
    let most = 6000;
    let chain = |last: &str| {
        let mut source = "jobs:\n".to_owned();
        for i in 0..most {
            let needs = if i + 1 < most {
                format!("j{}", i + 1)
            } else {
                last.to_owned()
            };
            source +=
                &format!("  j{i}: {{ runner: linux, needs: [{needs}], steps: [checkout] }}\n");
        }
        source
    };
    let (open, closed) = (chain(""), chain("j0"));
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            assert_eq!(parse(&open).unwrap().jobs.len(), most);
            let found = problems(&closed);
            assert!(
                found[0].contains("j0 → j1 → ") && found[0].ends_with("j5999 → j0"),
                "{found:?}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn reports_every_problem_at_once() {
    let found = problems(
        r#"version: 2
jobs:
  build:
    runner: linux
    machine: { os: linux }
    needs: [build, missing]
    if: brnch == "main"
    timeout: 30
    resources:
      cpu: 0
      memory: 8 apples
    retry:
      max: 50
    steps:
      - chekout
      - rnu: cargo test
      - run: echo ${{ matrix.os }}
  empty:
    runner: linux
"#,
    );
    let expected = [
        "version 2 is not supported",
        "job `build`: use `runner:` or `machine:`, not both",
        "job `build`: step 1: unknown action `chekout`",
        "job `build`: step 2: `rnu` is not a step",
        "job `build`: it depends on itself",
        "job `build`: it depends on `missing`, which does not exist",
        "job `build`: if: unknown variable `brnch`",
        "job `build`: `matrix.os` is used, but the job has no matrix",
        "job `build`: timeout: `30` is not a duration",
        "job `build`: resources: cpu must be at least 1",
        "job `build`: resources: memory: `8 apples` is not a size",
        "job `build`: retry: max must be between 1 and 10",
        "job `empty`: it has no step",
    ];
    for text in expected {
        assert!(
            found.iter().any(|p| p.contains(text)),
            "missing {text:?} in {found:#?}"
        );
    }
    assert_eq!(found.len(), expected.len(), "{found:#?}");
}

#[test]
fn refuses_a_misspelled_field_and_a_wrong_execution() {
    let Err(Error::Syntax(message)) =
        parse("jobs:\n  a:\n    runner: linux\n    dependson: [b]\n    steps: [checkout]\n")
    else {
        panic!("a misspelled field must be refused");
    };
    assert!(message.contains("dependson"), "{message}");
    let Err(Error::Syntax(message)) =
        parse("jobs:\n  a:\n    machine: { os: macos, execution: maybe }\n    steps: [checkout]\n")
    else {
        panic!("an unknown execution must be refused");
    };
    assert!(message.contains("maybe"), "{message}");
}

#[test]
fn checks_the_axes_used_by_a_matrix_job() {
    let found = problems(
        "jobs:\n  t:\n    matrix: { os: [linux], rust: [] }\n    runner: \"${{ matrix.arch }}\"\n    steps: [checkout]\n",
    );
    assert!(
        found.iter().any(|p| p.contains("axis `rust` has no value")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|p| p.contains("`matrix.arch` is not an axis")),
        "{found:?}"
    );
}

#[test]
fn an_empty_file_has_no_job() {
    assert_eq!(problems(""), vec!["the workflow has no job".to_owned()]);
}

#[test]
fn a_container_job_runs_linux_in_the_image_given() {
    let plan = plan(
        &parse("jobs:\n  t:\n    matrix: { v: ['1.95', '1.100'] }\n    runner: linux\n    container: rust:${{ matrix.v }}\n    steps: [{ run: cargo test }]\n").unwrap(),
        &Context::default(),
    );
    assert_eq!(plan.jobs[0].container.as_deref(), Some("rust:1.95"));
    assert_eq!(plan.jobs[1].container.as_deref(), Some("rust:1.100"));
    let found = problems(
        "jobs:\n  ios:\n    machine: { os: macos }\n    container: { image: 'my image' }\n    steps: [checkout]\n",
    );
    assert!(
        found
            .iter()
            .any(|p| p.contains("`my image` is not an image name")),
        "{found:?}"
    );
    assert!(
        found
            .iter()
            .any(|p| p.contains("a container runs Linux, not macos")),
        "{found:?}"
    );
}

#[test]
fn a_pipeline_has_a_priority_normal_by_default() {
    use runix_workflow::Priority;
    let high = "pipeline:\n  priority: high\n  jobs:\n    build:\n      runner: linux\n      steps:\n        - run: make\n";
    let workflow = parse(high).unwrap();
    assert_eq!(workflow.priority, Priority::High);
    assert_eq!(
        plan(&workflow, &Context::default()).priority,
        Priority::High
    );
    assert_eq!(parse(PIPELINE).unwrap().priority, Priority::Normal);
    let flat = "jobs:\n  build:\n    runner: linux\n    steps:\n      - run: make\n";
    assert_eq!(parse(flat).unwrap().priority, Priority::Normal);
    assert!(Priority::High > Priority::Normal && Priority::Normal > Priority::Low);
    // Only the three words.
    let urgent = high.replace("high", "urgent");
    let refused = problems(&urgent).join("\n");
    assert!(refused.contains("urgent"), "{refused}");
    // A plan written before priorities were read again: normal.
    let mut old: serde_json::Value =
        serde_json::to_value(plan(&workflow, &Context::default())).unwrap();
    old.as_object_mut().unwrap().remove("priority");
    let read: runix_workflow::Plan = serde_json::from_value(old).unwrap();
    assert_eq!(read.priority, Priority::Normal);
}

#[test]
fn a_plugin_step_names_a_plugin_and_its_inputs() {
    let workflow = parse(
        r#"jobs:
  notify:
    runner: linux
    matrix:
      channel: [builds, releases]
    steps:
      - plugin: slack-notify@1.2
        name: Tell the team
        with:
          channel: ${{ matrix.channel }}
          urgent: true
"#,
    )
    .unwrap();
    let plan = plan(&workflow, &Context::default());
    assert_eq!(plan.jobs.len(), 2);
    assert_eq!(plan.jobs[0].steps, ["plugin slack-notify@1.2"]);
    assert_eq!(
        plan.jobs[1].actions,
        [runix_workflow::Action::Plugin {
            plugin: "slack-notify@1.2".into(),
            with: [
                ("channel".to_owned(), "releases".to_owned()),
                ("urgent".to_owned(), "true".to_owned())
            ]
            .into_iter()
            .collect(),
        }]
    );

    let found = problems(
        "jobs:\n  a:\n    runner: linux\n    steps:\n      - plugin: Slack\n      - plugin: greet@one\n      - plugin: greet\n        shell: zsh\n",
    );
    assert!(
        found[0].contains("step 1: plugin: `Slack` is not a name of a plugin"),
        "{found:#?}"
    );
    assert!(
        found[1].contains("step 2: plugin: `one` is not a version requirement"),
        "{found:#?}"
    );
    assert!(
        found[2].contains(
            "step 3: `plugin`, `shell` is not a step: `plugin` is written `plugin: NAME@VERSION`, with"
        ),
        "{found:#?}"
    );
    assert_eq!(found.len(), 3, "{found:#?}");
}

#[test]
fn a_federate_step_names_a_peer_and_a_workflow_of_the_project() {
    let workflow = parse(
        r#"jobs:
  release:
    runner: linux
    matrix:
      region: [eu, us]
    steps:
      - checkout
      - federate: { peer: "${{ matrix.region }}" }
      - federate:
          peer: lab-2
          workflow: ci/hardware.yml
          branch: main
          event: release
          artifacts: [firmware, "logs-${{ matrix.region }}"]
"#,
    )
    .unwrap();
    let plan = plan(&workflow, &Context::default());
    assert_eq!(plan.jobs.len(), 2);
    assert_eq!(
        plan.jobs[1].steps,
        [
            "checkout",
            "federate .runix/pipeline.yml to us",
            "federate ci/hardware.yml to lab-2"
        ]
    );
    assert_eq!(
        plan.jobs[0].actions[1..],
        [
            runix_workflow::Action::Federate {
                peer: "eu".into(),
                workflow: runix_workflow::FEDERATED_WORKFLOW.into(),
                branch: None,
                event: None,
                artifacts: Vec::new(),
            },
            runix_workflow::Action::Federate {
                peer: "lab-2".into(),
                workflow: "ci/hardware.yml".into(),
                branch: Some("main".into()),
                event: Some("release".into()),
                artifacts: vec!["firmware".into(), "logs-eu".into()],
            }
        ]
    );

    let found = problems(
        "jobs:\n  a:\n    runner: linux\n    steps:\n      - federate: { peer: EU }\n      - federate: { peer: eu, workflow: ../other/ci.yml }\n      - federate: { peer: eu, workflow: /etc/ci.yml }\n      - federate: { peer: eu, shell: zsh }\n      - federate: { peer: eu, artifacts: [../up, a, a] }\n",
    );
    assert!(
        found[0].contains("step 1: federate: `EU` is not the name of a peer"),
        "{found:#?}"
    );
    assert!(
        found[1].contains(
            "step 2: federate: the workflow is a file of the project, not `../other/ci.yml`"
        ),
        "{found:#?}"
    );
    assert!(
        found[2]
            .contains("step 3: federate: the workflow is a file of the project, not `/etc/ci.yml`"),
        "{found:#?}"
    );
    assert!(
        found[3].contains("step 4: `federate` is not a step"),
        "{found:#?}"
    );
    assert!(
        found[4].contains(
            "step 5: federate: artifacts: `../up` is not the name of an artifact (it is the folder it comes into)"
        ),
        "{found:#?}"
    );
    assert!(
        found[5].contains("step 5: federate: artifacts: a name is given twice"),
        "{found:#?}"
    );
    assert_eq!(found.len(), 6, "{found:#?}");
}

/// The matrix of Travis CI and more: combinations removed, added, allowed to fail.
const FULL_MATRIX: &str = r#"jobs:
  test:
    runner: "${{ matrix.os }}"
    matrix:
      os: [linux, macos]
      rust: [stable, beta, nightly]
      exclude:
        - { os: macos, rust: beta }
      include:
        - { os: linux, rust: "1.85", msrv: true }
        - { os: linux, rust: stable }
      allow_failures:
        - { rust: nightly }
    steps:
      - run: rustup default ${{ matrix.rust }} && cargo test
  lint:
    runner: linux
    allow_failure: true
    steps:
      - run: cargo clippy
  report:
    runner: linux
    needs: [test, lint]
    steps:
      - run: echo done
"#;

#[test]
fn a_matrix_with_combinations_removed_added_and_allowed_to_fail() {
    let plan = plan(&parse(FULL_MATRIX).unwrap(), &Context::default());
    let ids: Vec<&str> = plan.jobs.iter().map(|j| j.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "test (linux, stable)",
            "test (linux, beta)",
            "test (linux, nightly)",
            "test (macos, stable)",
            "test (macos, nightly)",
            "test (linux, 1.85, true)",
            "lint",
            "report",
        ]
    );
    let allowed: Vec<&str> = plan
        .jobs
        .iter()
        .filter(|j| j.allow_failure)
        .map(|j| j.id.as_str())
        .collect();
    assert_eq!(
        allowed,
        ["test (linux, nightly)", "test (macos, nightly)", "lint"]
    );
    assert_eq!(plan.jobs[5].matrix["msrv"], "true");
    assert_eq!(plan.jobs[5].steps[0], "rustup default 1.85 && cargo test");
    assert_eq!(plan.jobs[7].needs, vec![0, 1, 2, 3, 4, 5, 6]);
}

#[test]
fn a_matrix_of_included_combinations_only() {
    let plan = plan(
        &parse("jobs:\n  t:\n    runner: linux\n    matrix:\n      include:\n        - { node: 22 }\n        - { node: 24, experimental: true }\n      allow_failures: [{ experimental: true }]\n    steps: [{ run: \"echo ${{ matrix.node }}\" }]\n").unwrap(),
        &Context::default(),
    );
    let ids: Vec<(&str, bool)> = plan
        .jobs
        .iter()
        .map(|j| (j.id.as_str(), j.allow_failure))
        .collect();
    assert_eq!(ids, [("t (22)", false), ("t (24, true)", true)]);
}

#[test]
fn checks_what_a_matrix_removes_adds_and_allows() {
    let found = problems(
        "jobs:\n  t:\n    runner: linux\n    matrix:\n      os: [linux]\n      exclude: [{ os: windows }, { arch: arm64 }]\n      include: [{}]\n      allow_failures: [{ os: macos }]\n    steps: [checkout]\n",
    );
    for expected in [
        "matrix exclude { os: windows } matches no combination",
        "matrix exclude { arch: arm64 }: `arch` is not an axis of the matrix",
        "matrix include: an empty combination",
        "matrix allow_failures { os: macos } matches no combination",
    ] {
        assert!(
            found.iter().any(|p| p.contains(expected)),
            "{expected}: {found:?}"
        );
    }
    let Err(Error::Syntax(message)) = parse(
        "jobs:\n  t:\n    runner: linux\n    matrix:\n      include: [linux]\n    steps: [checkout]\n",
    ) else {
        panic!("an include of values must be refused");
    };
    assert!(
        message.contains("matrix `include` is a list of combinations"),
        "{message}"
    );
    // The full matrix above is right as it is.
    parse(FULL_MATRIX).unwrap();
}

#[test]
fn fast_finish_under_pipeline_or_at_the_top() {
    let job = "    a:\n      runner: linux\n      steps: [checkout]\n";
    let under = parse(&format!("pipeline:\n  fast_finish: true\n  jobs:\n{job}")).unwrap();
    assert!(plan(&under, &Context::default()).fast_finish);
    let top = parse("fast_finish: true\njobs:\n  a:\n    runner: linux\n    steps: [checkout]\n")
        .unwrap();
    assert!(plan(&top, &Context::default()).fast_finish);
    let without = parse(&format!("pipeline:\n  jobs:\n{job}")).unwrap();
    assert!(!plan(&without, &Context::default()).fast_finish);
}

#[test]
fn toolchains_are_declared_by_language_and_follow_the_matrix() {
    let workflow = parse(
        r#"jobs:
  web:
    runner: linux
    matrix:
      node: [20, "22"]
    toolchains:
      node: ${{ matrix.node }}
      go: "1.23"
    steps:
      - run: node --version && go version
"#,
    )
    .unwrap();
    let plan = plan(&workflow, &Context::default());
    let asked: Vec<Vec<(String, String)>> = plan
        .jobs
        .iter()
        .map(|j| j.toolchains.clone().into_iter().collect())
        .collect();
    assert_eq!(
        asked,
        [
            vec![("node".into(), "20".into()), ("go".into(), "1.23".into())],
            vec![("node".into(), "22".into()), ("go".into(), "1.23".into())],
        ]
    );
    let found = problems(
        r#"jobs:
  a:
    runner: linux
    toolchains: { cobol: 85, node: true }
    steps: [{ run: "true" }]
  b:
    runner: linux
    container: node:22
    toolchains: { node: "22" }
    steps: [{ run: "true" }]
"#,
    );
    for said in [
        "toolchains: no `cobol`: RUNIX installs node, go, rust, python, java, rythme, dotnet, bun, deno, dart, flutter",
        "toolchains: `node` wants a version",
        "toolchains: a container brings its own tools",
    ] {
        assert!(found.iter().any(|p| p.contains(said)), "{said}: {found:?}");
    }
}

#[test]
fn a_job_names_its_shell_and_it_must_fit_its_machine() {
    let workflow = parse(
        r#"jobs:
  win:
    runner: windows
    shell: cmd
    steps: [{ run: "echo %PATH%" }]
  any:
    runner: linux
    steps: [{ run: "true" }]
"#,
    )
    .unwrap();
    let planned = plan(&workflow, &Context::default());
    assert_eq!(planned.jobs[0].shell.as_deref(), Some("cmd"));
    assert_eq!(planned.jobs[1].shell, None);
    let found = problems(
        r#"jobs:
  a:
    runner: linux
    shell: fish
    steps: [{ run: "true" }]
  b:
    runner: linux
    container: alpine:3.21
    shell: pwsh
    steps: [{ run: "true" }]
  c:
    runner: macos
    shell: powershell
    steps: [{ run: "true" }]
  d:
    runner: windows
    shell: bash
    steps: [{ run: "true" }]
"#,
    );
    for said in [
        "shell: no `fish`: the steps run in sh, bash, pwsh, powershell, cmd",
        "shell: a container runs `sh` or `bash`, not `pwsh`",
        "shell: `powershell` is a shell of Windows, not of macos",
    ] {
        assert!(found.iter().any(|p| p.contains(said)), "{said}: {found:?}");
    }
    assert_eq!(found.len(), 3, "{found:?}");
}

#[test]
fn a_restricted_network_names_the_hosts_it_may_reach() {
    let workflow = parse(
        "jobs:\n  fetch:\n    runner: linux\n    resources:\n      network: restricted\n      hosts:\n        allow: [github.com, \"*.crates.io\", 10.0.0.7]\n        deny: [gist.github.com]\n    steps:\n      - run: cargo fetch\n",
    )
    .unwrap();
    let hosts = workflow.jobs["fetch"]
        .resources
        .as_ref()
        .unwrap()
        .hosts
        .clone()
        .unwrap();
    assert_eq!(hosts.allow, ["github.com", "*.crates.io", "10.0.0.7"]);
    assert_eq!(hosts.deny, ["gist.github.com"]);

    let found = problems(
        "jobs:\n  a:\n    runner: linux\n    resources:\n      network: full\n      hosts:\n        allow: [\"https://github.com\", \"github.com:https\", \"*.10.0.0.7\"]\n    steps:\n      - run: \"true\"\n",
    );
    for text in [
        "job `a`: resources: hosts: only with `network: restricted`",
        "job `a`: resources: hosts: `https://github.com` is not a host",
        "job `a`: resources: hosts: `github.com:https`: a port is a number",
        "job `a`: resources: hosts: `*.10.0.0.7`: an address has no hosts under it",
    ] {
        assert!(
            found.iter().any(|p| p.contains(text)),
            "missing {text:?} in {found:#?}"
        );
    }
    let found = problems(
        "jobs:\n  a:\n    runner: linux\n    resources:\n      network: restricted\n      hosts:\n        allowed: [github.com]\n    steps:\n      - run: \"true\"\n",
    );
    assert!(found.iter().any(|p| p.contains("allowed")), "{found:#?}");
}

#[test]
fn a_step_that_lacks_a_key_is_told_how_it_is_written() {
    let found = problems(
        "jobs:\n  a:\n    runner: linux\n    steps:\n      - artifact: { upload: out }\n      - tests: { path: junit.xml }\n",
    );
    assert!(
        found[0].contains(
            "step 1: `artifact` is not a step: `artifact` is written `artifact: { upload: FILE_OR_FOLDER, name: NAME }`"
        ),
        "{found:#?}"
    );
    assert!(
        found[1].contains("step 2: `tests` is not a step: `tests` is written `tests: REPORT`"),
        "{found:#?}"
    );
    assert_eq!(found.len(), 2, "{found:#?}");
}

/// A small file that asks for more than a machine holds is refused at once, and says why.
#[test]
fn a_workflow_beyond_the_limits_is_refused_before_it_is_made() {
    let job = "    runner: linux\n    steps: [checkout]\n";
    let cells = (0..256)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let axes = |count: usize, values: &str| -> String {
        (0..count)
            .map(|i| format!("      a{i}: {values}\n"))
            .collect()
    };
    let long = "x".repeat(900_000);
    let many =
        |count: usize, one: &dyn Fn(usize) -> String| -> String { (0..count).map(one).collect() };
    let matrices = |count: usize, needs: &dyn Fn(usize) -> String| {
        let jobs = many(count, &|i| {
            format!(
                "  j{i}:\n    needs: [{}]\n    matrix: {{ v: [{cells}] }}\n{job}",
                needs(i)
            )
        });
        format!("jobs:\n{jobs}")
    };
    let extending = |template: &str, count: usize| {
        let jobs = many(count, &|i| format!("  b{i}: {{ extends: t }}\n"));
        format!("templates:\n  t: {{ {template} }}\njobs:\n{jobs}")
    };
    let holds = "hold more than 64 MB";
    for (what, text, why) in [
        (
            "an empty axis after forty",
            format!(
                "jobs:\n  a:\n    matrix:\n{}      z: []\n{job}",
                axes(40, "[1, 2]")
            ),
            "matrix axis `z` has no value",
        ),
        (
            "more combinations than can be counted",
            format!("jobs:\n  a:\n    matrix:\n{}{job}", axes(64, "[1, 2]")),
            "jobs, more than 256",
        ),
        (
            "axes",
            format!("jobs:\n  a:\n    matrix:\n{}{job}", axes(20_000, "[1]")),
            "the matrix has 20000 names, more than 64",
        ),
        (
            "included combinations",
            format!(
                "jobs:\n  a:\n    matrix:\n      include:\n{}{job}",
                many(20_000, &|i| format!("        - {{ v: {i} }}\n"))
            ),
            "the matrix lists 20000 combinations",
        ),
        (
            "a long text in each job of a matrix",
            format!(
                "jobs:\n  a:\n    matrix: {{ v: [{cells}] }}\n    env: {{ A: '{long}' }}\n{job}"
            ),
            holds,
        ),
        (
            "a long value in many places",
            format!(
                "jobs:\n  a:\n    runner: linux\n    matrix: {{ v: ['{long}'] }}\n    steps: [{{ run: '{}' }}]\n",
                "${{ matrix.v }} ".repeat(50_000)
            ),
            holds,
        ),
        (
            "the variables of the workflow in each job",
            format!(
                "env: {{ A: '{long}' }}\njobs:\n{}",
                many(1_000, &|i| format!(
                    "  j{i}: {{ runner: linux, steps: [checkout] }}\n"
                ))
            ),
            holds,
        ),
        (
            "a long template in each job",
            extending(
                &format!("runner: linux, steps: [{{ run: '{long}' }}]"),
                1_000,
            ),
            holds,
        ),
        (
            "a matrix in each job, from a template",
            extending(
                &format!("runner: linux, steps: [checkout], matrix: {{ v: [{cells}] }}"),
                100,
            ),
            "the workflow makes more than 20000 jobs",
        ),
        (
            "templates one from the next",
            format!(
                "templates:\n{}  t30000: {{ runner: linux }}\njobs:\n  a: {{ extends: t0, steps: [checkout] }}\n",
                many(30_000, &|i| format!("  t{i}: {{ extends: t{} }}\n", i + 1))
            ),
            "more than 50 templates that extend one another",
        ),
        (
            "matrices",
            matrices(79, &|_| String::new()),
            "the workflow makes more than 20000 jobs",
        ),
        (
            "matrices one after the other",
            matrices(17, &|i| {
                if i == 0 {
                    String::new()
                } else {
                    format!("j{}", i - 1)
                }
            }),
            "1048576 dependencies, more than 1000000",
        ),
    ] {
        match runix_workflow::parse(&text) {
            Err(e) => assert!(
                e.to_string().contains(why),
                "{what}: {}",
                &e.to_string()[..200.min(e.to_string().len())]
            ),
            Ok(_) => panic!("{what}: taken"),
        }
    }

    // At the limits, it is made: every job, each after those it needs.
    let text = matrices(16, &|i| {
        if i == 0 {
            String::new()
        } else {
            format!("j{}", i - 1)
        }
    });
    let plan = runix_workflow::plan(&runix_workflow::parse(&text).unwrap(), &Default::default());
    assert_eq!((plan.jobs.len(), plan.stages.len()), (4_096, 16));
    let plan = runix_workflow::plan(
        &runix_workflow::parse(&matrices(78, &|_| String::new())).unwrap(),
        &Default::default(),
    );
    assert_eq!((plan.jobs.len(), plan.stages.len()), (19_968, 1));
}

/// The order of the file does not matter: the same stages, and the same jobs left out.
#[test]
fn a_plan_does_not_depend_on_the_order_of_the_jobs() {
    let one = |id: usize, needs: &[usize], extra: &str| {
        let needs: Vec<String> = needs.iter().map(|n| format!("j{n}")).collect();
        format!(
            "  j{id}: {{ runner: linux, steps: [checkout], needs: [{}]{extra} }}\n",
            needs.join(", ")
        )
    };
    let jobs = [
        one(0, &[], ""),
        one(1, &[0], ", matrix: { v: [a, b] }"),
        one(2, &[0], ", if: 'false'"),
        one(3, &[1], ""),
        one(4, &[1, 2], ""),
        one(5, &[3, 4], ", matrix: { v: [a, b, c] }"),
        one(6, &[3], ""),
    ];
    let seen = |order: &mut dyn Iterator<Item = &String>| {
        let text: String = std::iter::once("jobs:\n")
            .chain(order.map(String::as_str))
            .collect();
        let plan =
            runix_workflow::plan(&runix_workflow::parse(&text).unwrap(), &Default::default());
        let order = plan.in_order();
        assert_eq!(order.len(), plan.jobs.len());
        for (at, &i) in order.iter().enumerate() {
            assert!(plan.jobs[i].needs.iter().all(|n| order[..at].contains(n)));
        }
        let mut jobs: Vec<String> = plan
            .jobs
            .iter()
            .map(|j| format!("{} {} {:?} {}", j.id, j.stage, j.skip, j.needs.len()))
            .collect();
        jobs.sort();
        jobs
    };
    let written = seen(&mut jobs.iter());
    assert_eq!(written, seen(&mut jobs.iter().rev()));
    assert_eq!(
        written,
        [
            "j0 0 None 0",
            "j1 (a) 1 None 1",
            "j1 (b) 1 None 1",
            "j2 1 Some(Condition(\"false\")) 1",
            "j3 2 None 2",
            "j4 2 Some(Dependency(\"j2\")) 3",
            "j5 (a) 3 Some(Dependency(\"j4\")) 2",
            "j5 (b) 3 Some(Dependency(\"j4\")) 2",
            "j5 (c) 3 Some(Dependency(\"j4\")) 2",
            "j6 3 None 1",
        ]
    );
}

#[test]
fn what_is_written_in_another_shape_is_told_with_the_right_one() {
    let job = |inside: &str| format!("jobs:\n  a:\n    {inside}\n");
    for (written, told) in [
        (
            job("runner: [linux]\n    steps: [checkout]"),
            "runner: takes a system",
        ),
        (
            job("runner: linux\n    steps: [[checkout]]"),
            "a step is `checkout`, or",
        ),
        (
            job("runner: linux\n    matrix: { rust: stable }\n    steps: [checkout]"),
            "an axis of a matrix takes a list",
        ),
        (
            job("runner: linux\n    matrix: { db: { image: postgres } }\n    steps: [checkout]"),
            "an axis of a matrix takes a list",
        ),
        (
            job("runner: linux\n    container: [rust]\n    steps: [checkout]"),
            "container: takes an image",
        ),
        (
            format!(
                "parameters: {{ to: {{ default: [a] }} }}\n{}",
                job("runner: linux\n    steps: [checkout]")
            ),
            "",
        ),
    ] {
        let found = problems(&written).join("\n");
        assert!(found.contains(told), "{written}: {found}");
        assert!(!found.contains("untagged"), "{written}: {found}");
    }
}

#[test]
fn a_job_says_when_it_runs_after_the_others() {
    let of = |job: &str| {
        let text = format!(
            "jobs:\n  a: {{ runner: linux, if: tag, steps: [run: x] }}\n  b: {{ runner: linux, {job}, steps: [run: x] }}\n"
        );
        parse(&text)
    };
    for (job, why) in [
        (
            "depends_on: a, when: never",
            "when: `never` is not success, failure, always",
        ),
        ("when: failure", "when: failure: it depends on no job"),
        ("when: always", "when: always: it depends on no job"),
    ] {
        let e = of(job).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    }
    // One that the condition of another leaves out goes with it, unless it runs anyway.
    let left = |job: &str| {
        plan(&of(job).unwrap(), &Context::default()).jobs[1]
            .skip
            .clone()
    };
    let gone = Some(Skip::Dependency("a".into()));
    assert_eq!(left("depends_on: a"), gone);
    assert_eq!(left("depends_on: a, when: success"), gone);
    assert_eq!(left("depends_on: a, when: failure"), None);
    assert_eq!(left("depends_on: a, when: always"), None);
    let e = parse("defaults: { when: always }\njobs:\n  a: { runner: linux, steps: [run: x] }\n")
        .unwrap_err()
        .to_string();
    assert!(e.contains("`when` is that of a job"), "{e}");
}

/// Between quotes, as other tools write them, a number and a yes are what they are.
#[test]
fn numbers_and_booleans_between_quotes() {
    let text = |two: &str, yes: &str| {
        format!(
            "version: 1\njobs:\n  a:\n    runner: linux-arm64\n    parallel: {two}\n    allow_failure: {yes}\n    steps:\n      - run: echo hi\n"
        )
    };
    let read = |text: &str| format!("{:?}", runix_workflow::parse(text).unwrap());
    assert_eq!(read(&text("\"2\"", "'true'")), read(&text("2", "true")));
    assert!(runix_workflow::parse(&text("\"two\"", "true")).is_err());
}
