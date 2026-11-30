//! Every workflow the site shows is a real RUNIX workflow: the parser of the platform
//! (`crates/runix-workflow`) reads and checks it, and plans it.

use runix_site::islands::WORKFLOWS;
use runix_site::server::{lab_content::HYBRID_PIPELINE, mac_content::WORKFLOW};
use runix_workflow::{Context, Execution, parse, plan};

#[test]
fn every_workflow_shown_on_the_site_is_valid() {
    let mut shown: Vec<(&str, &str)> = WORKFLOWS.to_vec();
    shown.push(("hybrid.yml", HYBRID_PIPELINE));
    shown.push(("ios.yml", WORKFLOW));
    for (file, source) in shown {
        let workflow = parse(source).unwrap_or_else(|e| panic!("{file}:\n{e}"));
        let plan = plan(&workflow, &Context::default());
        assert!(!plan.jobs.is_empty(), "{file}");
    }
}

#[test]
fn the_hybrid_pipeline_really_mixes_real_and_simulated_jobs() {
    let plan = plan(&parse(HYBRID_PIPELINE).unwrap(), &Context::default());
    assert!(
        plan.jobs
            .iter()
            .any(|j| j.execution == Execution::Simulated)
    );
    assert!(plan.jobs.iter().any(|j| j.execution == Execution::Real));
}

#[test]
fn the_matrix_sample_makes_six_jobs() {
    let (_, matrix) = WORKFLOWS[1];
    assert_eq!(
        plan(&parse(matrix).unwrap(), &Context::default())
            .jobs
            .len(),
        6
    );
}
