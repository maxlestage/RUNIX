//! `runix`: the command line tool of RUNIX.
//!
//! ```text
//! runix init                      create .runix/pipeline.yml
//! runix validate [FILE]           check a workflow
//! runix pipeline inspect [FILE]   the plan of a pipeline: its jobs, in stages
//! ```

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use runix_workflow::{Context, Execution, Plan, Skip, Workflow};

/// Where a project keeps its workflow.
const DEFAULT_FILE: &str = ".runix/pipeline.yml";

/// The workflow `runix init` writes: the first example of the RUNIX specification.
const STARTER: &str = r#"version: 1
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

#[derive(Parser)]
#[command(name = "runix", version, about = "RUNIX — BUILD. TEST. SHIP.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create a workflow to start from, in .runix/pipeline.yml.
    Init {
        /// Replace the file if it exists.
        #[arg(long)]
        force: bool,
    },
    /// Check a workflow: its format, its jobs, its dependencies.
    Validate {
        /// The workflow file.
        #[arg(default_value = DEFAULT_FILE)]
        file: PathBuf,
    },
    /// Pipelines.
    Pipeline {
        #[command(subcommand)]
        command: PipelineCommand,
    },
}

#[derive(Subcommand)]
enum PipelineCommand {
    /// Show the plan of a pipeline before it runs: its jobs, in stages, where they run,
    /// and the ones its conditions skip.
    Inspect {
        /// The workflow file.
        #[arg(default_value = DEFAULT_FILE)]
        file: PathBuf,
        /// The branch the pipeline runs for.
        #[arg(long)]
        branch: Option<String>,
        /// The tag the pipeline runs for.
        #[arg(long)]
        tag: Option<String>,
        /// What started it: push, pull_request, tag, cron, manual…
        #[arg(long)]
        event: Option<String>,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
}

/// Colours, only for a terminal, and never with NO_COLOR set.
struct Paint(bool);

impl Paint {
    fn new() -> Paint {
        Paint(std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none())
    }

    fn wrap(&self, code: &str, text: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn ok(&self, text: &str) -> String {
        self.wrap("32", text)
    }

    fn err(&self, text: &str) -> String {
        self.wrap("31", text)
    }

    fn dim(&self, text: &str) -> String {
        self.wrap("2", text)
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("{n} {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// Reads and checks a workflow, or prints why it cannot.
fn load(file: &Path, paint: &Paint) -> Result<Workflow, ExitCode> {
    let source = match std::fs::read_to_string(file) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("{} cannot read {}: {e}", paint.err("✗"), file.display());
            if file == Path::new(DEFAULT_FILE) {
                eprintln!("  create one with `runix init`");
            }
            return Err(ExitCode::FAILURE);
        }
    };
    runix_workflow::parse(&source).map_err(|e| {
        let problems = e.problems();
        eprintln!(
            "{} workflow invalid · {} · {}",
            paint.err("✗"),
            plural(problems.len(), "problem"),
            file.display()
        );
        for problem in problems {
            eprintln!("  - {problem}");
        }
        ExitCode::FAILURE
    })
}

fn init(force: bool, paint: &Paint) -> ExitCode {
    let path = Path::new(DEFAULT_FILE);
    if path.exists() && !force {
        eprintln!(
            "{} {DEFAULT_FILE} already exists (use --force to replace it)",
            paint.err("✗")
        );
        return ExitCode::FAILURE;
    }
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, STARTER));
    match written {
        Ok(()) => {
            println!("{} created {DEFAULT_FILE}", paint.ok("✓"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} cannot write {DEFAULT_FILE}: {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

fn validate(file: &Path, paint: &Paint) -> ExitCode {
    let Ok(workflow) = load(file, paint) else {
        return ExitCode::FAILURE;
    };
    // Every job, whatever the branch: the conditions do not change the graph.
    let plan = runix_workflow::plan(&workflow, &Context::default());
    println!(
        "{} workflow valid · {} · {} · DAG acyclic",
        paint.ok("✓"),
        plural(plan.jobs.len(), "job"),
        plural(plan.stages.len(), "stage")
    );
    ExitCode::SUCCESS
}

fn print_plan(plan: &Plan, paint: &Paint) {
    println!(
        "pipeline {} · {} · {} · {} to run",
        plan.name,
        plural(plan.jobs.len(), "job"),
        plural(plan.stages.len(), "stage"),
        plan.runnable()
    );
    let width = plan
        .jobs
        .iter()
        .map(|j| j.id.chars().count())
        .max()
        .unwrap_or(0);
    for (number, stage) in plan.stages.iter().enumerate() {
        println!("{}", paint.dim(&format!("stage {}", number + 1)));
        for &index in stage {
            let job = &plan.jobs[index];
            let mark = if job.skip.is_some() {
                paint.dim("○")
            } else {
                paint.ok("●")
            };
            let mut line = format!(
                "  {mark} {:<width$}  {} · {}",
                job.id, job.target, job.execution
            );
            if job.manual {
                line.push_str(" · manual approval");
            }
            match &job.skip {
                Some(Skip::Condition(condition)) => {
                    line.push_str(&paint.dim(&format!("  skipped: if {condition}")));
                }
                Some(Skip::Dependency(job)) => {
                    line.push_str(&paint.dim(&format!("  skipped: {job} will not run")));
                }
                None => {}
            }
            println!("{line}");
        }
    }
    let simulated = plan
        .jobs
        .iter()
        .filter(|j| j.skip.is_none() && j.execution == Execution::Simulated)
        .count();
    if simulated > 0 {
        println!(
            "{}",
            paint.dim(&format!(
                "{} simulated: their results will be marked as such",
                plural(simulated, "job")
            ))
        );
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let paint = Paint::new();
    match cli.command {
        Command::Init { force } => init(force, &paint),
        Command::Validate { file } => validate(&file, &paint),
        Command::Pipeline {
            command:
                PipelineCommand::Inspect {
                    file,
                    branch,
                    tag,
                    event,
                    json,
                },
        } => {
            let Ok(workflow) = load(&file, &paint) else {
                return ExitCode::FAILURE;
            };
            let plan = runix_workflow::plan(&workflow, &Context { branch, tag, event });
            if json {
                match serde_json::to_string_pretty(&plan) {
                    Ok(text) => println!("{text}"),
                    Err(e) => {
                        eprintln!("{} {e}", paint.err("✗"));
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                print_plan(&plan, &paint);
            }
            ExitCode::SUCCESS
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_starter_workflow_is_valid() {
        let workflow = runix_workflow::parse(STARTER).unwrap();
        assert_eq!(workflow.jobs.len(), 3);
    }

    #[test]
    fn the_command_line_is_well_formed() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
