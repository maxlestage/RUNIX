//! Submits a commit to a RUNIX server, waits for its end, and says how it went:
//!
//! ```sh
//! RUNIX_TOKEN=… cargo run -p runix-sdk --example build -- https://ci.example.org \
//!     https://git.example.org/acme/app.git COMMIT .runix/pipeline.yml
//! ```

use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(server), Some(repository), Some(commit), Some(workflow)) =
        (args.next(), args.next(), args.next(), args.next())
    else {
        return Err("SERVER REPOSITORY COMMIT WORKFLOW".into());
    };
    let runix = runix_sdk::Client::new(&server, &std::env::var("RUNIX_TOKEN")?);
    let id = runix.submit(
        &runix_sdk::Pipeline::of(repository, commit).workflow(std::fs::read_to_string(workflow)?),
    )?;
    let mut said = String::new();
    let done = runix.watch(id, Duration::from_secs(3600), |view| {
        let over = |j: &&runix_sdk::JobView| matches!(j.state, runix_sdk::JobState::Done(_));
        let now = format!(
            "#{id}: {} of {} jobs done",
            view.jobs.iter().filter(over).count(),
            view.jobs.len()
        );
        if now != said {
            println!("{now}");
            said = now;
        }
    })?;
    if done.outcome == Some(runix_sdk::Outcome::Passed) {
        println!("#{id} passed");
        return Ok(());
    }
    print!("{}", runix.pipeline_log(id)?);
    Err(format!("#{id} did not pass").into())
}
