//! `split:`: the share of a part of a `parallel:` job, written in a file of its workspace.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use globset::{GlobBuilder, GlobSetBuilder};
use runix_tests::TestCase;
use runix_workflow::shards::{self, Times};
use runix_workflow::{Plan, PlannedJob};

use crate::docker::Container;
use crate::{Options, Output, Report, copied_out, inside, load, safe_relative};

/// How long the tests of the runs of a job (the latest first) usually take, for its
/// `split:` steps: by name too when one shares out `names`.
pub fn usual(runs: &[Vec<TestCase>], names: bool) -> Times {
    let [suites, tests, failed] = runix_tests::times(runs.iter().map(Vec::as_slice));
    let tests = if names { tests } else { BTreeMap::new() };
    let times = Times {
        suites,
        tests,
        failed,
        cut: false,
    };
    times.longest()
}

/// The jobs of a plan that share their tests out, by name, and whether it is by `names`.
pub fn sharing(plan: &Plan) -> BTreeMap<&str, bool> {
    let splits = |j: &PlannedJob| j.splits();
    (plan.jobs.iter())
        .filter_map(|j| Some((j.job.as_str(), splits(j)?)))
        .collect()
}

/// How long the tests of each job that shares them out usually take, by the runs of this
/// project. A run that takes up another shares them out as that one did: its parts that
/// passed do not run again, and nothing of the others may go with them.
pub(crate) fn local(plan: &Plan, options: &Options) -> BTreeMap<String, Times> {
    let sharing = sharing(plan);
    if sharing.is_empty() {
        return BTreeMap::new();
    }
    let mut first = options.retry.as_ref().map(|r| r.run);
    let mut taken_up = options.retry.as_ref().and_then(|r| r.retry_of);
    while let Some(run) = taken_up.filter(|run| first.is_some_and(|first| *run < first)) {
        first = Some(run);
        taken_up = load(&options.project, run).ok().and_then(|r| r.retry_of);
    }
    let mut runs: Vec<Report> = crate::history(&options.project);
    runs.retain(|r| r.pipeline == plan.name && first.is_none_or(|first| r.run < first));
    let of = |job: &str| {
        let part = format!("{job} (");
        let mine = |id: &str| id == job || id.starts_with(&part);
        let tests = |r: &Report| {
            let jobs = r.jobs.iter().filter(|j| mine(&j.id));
            jobs.flat_map(|j| j.tests.iter().cloned()).collect()
        };
        runs.iter().map(tests).collect::<Vec<Vec<TestCase>>>()
    };
    (sharing.into_iter())
        .map(|(job, names)| (job.to_owned(), usual(&of(job), names)))
        .collect()
}

/// `90 ms`, `3.2 s`, `12 min 5 s`.
fn took(ms: u64) -> String {
    match ms {
        0..1000 => format!("{ms} ms"),
        1000..60_000 => format!("{}.{} s", ms / 1000, ms % 1000 / 100),
        _ => format!("{} min {} s", ms / 60_000, ms % 60_000 / 1000),
    }
}

/// What a `split:` step is about: the patterns of the files it shares out, or the file that
/// lists what it does; and where its share goes.
pub(crate) struct Asked<'a> {
    pub files: &'a [String],
    pub names: Option<&'a str>,
    pub to: &'a str,
}

/// Where it works: the workspace, whether it is read without following a link out of it,
/// and the container the job runs in.
pub(crate) struct Place<'a> {
    pub workdir: &'a Path,
    pub held: bool,
    pub container: Option<&'a Container>,
    pub deadline: Option<Instant>,
}

/// Writes the share of `job`; says what it is. `project`: the files its checkout brought.
pub(crate) fn step(
    job: &PlannedJob,
    asked: &Asked<'_>,
    project: Option<&[PathBuf]>,
    place: &Place<'_>,
    output: &Output,
) -> Result<String, String> {
    let (part, parts) = job.shard.unwrap_or((1, 1));
    let to = safe_relative(asked.to)?;
    let items = match asked.names {
        Some(names) => listed(names, place)?,
        None => matching(asked.files, project)?,
    };
    let share = shards::share(&items, &job.times, part, parts)?;
    let mut text = share.items.join("\n");
    text.push('\n');
    match place.container {
        None => write(place.workdir, to, &text)?,
        Some(container) => {
            let stage = place.workdir.join(".runix-in");
            let _ = fs::remove_dir_all(&stage);
            fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
            let put = write(&stage, to, &text)
                .and_then(|()| container.copy_in(&stage, place.deadline, output));
            let _ = fs::remove_dir_all(&stage);
            put?;
        }
    }
    let many = share.items.len();
    let what = if asked.names.is_some() {
        "line"
    } else {
        "file"
    };
    let s = if many == 1 { "" } else { "s" };
    let mut said = match (job.shard, share.known) {
        (None, 0) => format!("split: {many} {what}{s}"),
        (None, _) => format!(
            "split: {many} {what}{s}, {} as they usually take",
            took(share.all)
        ),
        (_, 0) => format!(
            "split: {many} {what}{s} for part {part} of {parts}, as many as the others: how long they take is not known yet"
        ),
        _ => format!(
            "split: {many} {what}{s} for part {part} of {parts}, {} of {} as they usually take",
            took(share.time),
            took(share.all)
        ),
    };
    if share.first > 0 {
        said.push_str("; first, ");
        said.push_str(&share.items[..share.first.min(3)].join(", "));
        said.push_str(if share.first > 3 { "…" } else { "" });
        said.push_str(": failed lately, or new");
    }
    Ok(said)
}

fn write(base: &Path, to: &Path, text: &str) -> Result<(), String> {
    let place = inside::place(base, to).map_err(|e| e.to_string())?;
    fs::write(&place, text).map_err(|e| format!("{}: {e}", to.display()))
}

/// The lines of a file of the workspace.
fn listed(names: &str, place: &Place<'_>) -> Result<Vec<String>, String> {
    let relative = safe_relative(names)?;
    let text = match place.container {
        Some(container) => {
            let base = place.workdir.join(".runix-reports");
            copied_out(container, names, &base, relative)?;
            inside::text(&base, relative, place.held)?
        }
        None => inside::text(place.workdir, relative, place.held)?,
    };
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let lines: Vec<String> = lines.map(str::to_owned).collect();
    if lines.is_empty() {
        return Err(format!("`{names}` lists nothing"));
    }
    Ok(lines)
}

/// The files of the project that match, by their path with `/`, in order.
fn matching(patterns: &[String], project: Option<&[PathBuf]>) -> Result<Vec<String>, String> {
    let project = project.ok_or("no file of the project is here: `checkout` goes before it")?;
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = GlobBuilder::new(pattern.strip_prefix("./").unwrap_or(pattern))
            .literal_separator(true)
            .build();
        set.add(glob.map_err(|e| e.to_string())?);
    }
    let set = set.build().map_err(|e| e.to_string())?;
    let path = |file: &PathBuf| {
        let parts = file.components().map(|c| c.as_os_str().to_string_lossy());
        parts.collect::<Vec<_>>().join("/")
    };
    let mut files: Vec<String> = (project.iter().map(path))
        .filter(|path| set.is_match(path))
        .collect();
    files.sort_unstable();
    if files.is_empty() {
        return Err(format!(
            "no file of the project matches {}",
            patterns.join(", ")
        ));
    }
    if let Some(file) = files.iter().find(|f| f.contains(['\n', '\r'])) {
        return Err(format!("{file:?}: a file cannot be listed by such a name"));
    }
    Ok(files)
}
