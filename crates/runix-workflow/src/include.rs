//! Workflows written in several files: `include:` at the top of one takes the templates and
//! the jobs of others, of its repository or of another.
//!
//! ```yaml
//! include:
//!   - ci/lint.yml
//!   - repository: https://git.example.org/acme/ci.git
//!     ref: v2
//!     file: rust.yml
//!
//! jobs:
//!   test:
//!     extends: rust      # a template of rust.yml
//!     steps: [checkout, { run: cargo test }]
//! ```
//!
//! A file included holds `templates:`, `jobs:`, `defaults:`, and may include others: those it names
//! without a repository are of its own. Nothing is declared twice.
//!
//! Whoever reads the workflow reads those files too ([`bundle`]) and puts them after it,
//! each under a line that names it: one text, that is sent, checked and hashed as a whole.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::Deserialize;

use crate::model::{Document, Job};
use crate::{Error, model};

/// What starts the line above an included file, in a [`bundle`].
const MARK: &str = "# --- runix include: ";

/// The most files a workflow is made of, and their most bytes, all together.
pub const MOST_FILES: usize = 50;
pub const MOST_BYTES: usize = 4 << 20;

/// `include: ci/lint.yml`, or a list of them.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "include: takes a file of the repository (ci/lint.yml), { repository: URL, ref: v1, file: PATH }, or a list of them"
)]
pub enum Includes {
    One(Written),
    More(Vec<Written>),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(
    untagged,
    expecting = "include: takes a file of the repository (ci/lint.yml), or { repository: URL, ref: v1, file: PATH }"
)]
pub enum Written {
    File(String),
    #[serde(deserialize_with = "model::keyed")]
    Of(Include),
}

/// A file to include.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Include {
    /// The repository it is in; the one of the file that includes it, when it says none.
    #[serde(default)]
    pub repository: Option<String>,
    /// A branch, a tag or a commit of that repository (`HEAD` when it says none).
    #[serde(default, rename = "ref")]
    pub reference: Option<String>,
    /// Its path, from the root of the repository.
    pub file: String,
}

impl Include {
    /// What names it: `ci/lint.yml`, or `rust.yml of URL at v2`.
    pub fn name(&self) -> String {
        match &self.repository {
            None => self.file.clone(),
            Some(repository) => {
                let at = self.reference.as_deref().unwrap_or("HEAD");
                format!("{} of {repository} at {at}", self.file)
            }
        }
    }

    /// Why it cannot be: nothing it holds is read by Git, or by the system, as anything
    /// but a path of the repository, an address and a reference.
    fn check(&self) -> Result<(), String> {
        let name = self.name();
        let plain = |text: &str| !text.is_empty() && !text.chars().any(char::is_control);
        let inside = !self.file.contains(['\\', ':'])
            && self
                .file
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".."));
        if !plain(&self.file) || !inside {
            return Err(format!(
                "include: `{}` is not a path of the repository, from its root",
                self.file
            ));
        }
        if let Some(repository) = &self.repository
            && (!plain(repository) || repository.starts_with('-') || repository.contains("::"))
        {
            return Err(format!(
                "include: `{repository}` is not the address of a repository"
            ));
        }
        match &self.reference {
            Some(_) if self.repository.is_none() => Err(format!(
                "include: {name}: `ref` goes with `repository` (a file of this repository is read at the commit of the pipeline)"
            )),
            Some(r)
                if !plain(r)
                    || r.starts_with('-')
                    || r.contains([':', ' ', '^', '~', '*', '?', '[', '\\']) =>
            {
                Err(format!(
                    "include: {name}: `{r}` is not a branch, a tag or a commit"
                ))
            }
            _ => Ok(()),
        }
    }
}

/// What a file includes, as it is found from `within` (the file it is, if it is one
/// included itself).
fn includes(document: &Document, within: Option<&Include>) -> Vec<Include> {
    let written = match &document.include {
        None => &[][..],
        Some(Includes::One(one)) => std::slice::from_ref(one),
        Some(Includes::More(more)) => more,
    };
    (written.iter())
        .map(|written| {
            let mut include = match written {
                Written::File(file) => Include {
                    repository: None,
                    reference: None,
                    file: file.trim().to_owned(),
                },
                Written::Of(include) => include.clone(),
            };
            if include.repository.is_none()
                && include.reference.is_none()
                && let Some(within) = within
            {
                include.repository.clone_from(&within.repository);
                include.reference.clone_from(&within.reference);
            }
            include
        })
        .collect()
}

fn read(text: &str) -> Result<Document, Error> {
    // `retries: "2"` is that number, as in the tools these files come from.
    let options = serde_saphyr::options! { coerce_quoted_scalars: true };
    serde_saphyr::from_str_with_options(text, options).map_err(|e| {
        // Without what it says to whoever calls it, not to whoever writes a workflow.
        let said = e
            .to_string()
            .replace(", set DuplicateKeyPolicy in Options if acceptable", "")
            .replace(
                "recursive references require weak recursion types",
                "an anchor cannot hold itself",
            );
        Error::Syntax(said)
    })
}

/// The files a workflow includes, those they include too, each once: `found` gives the
/// text of each.
fn all(
    document: &Document,
    found: &mut dyn FnMut(&Include) -> Result<String, String>,
) -> Result<Vec<(Include, String, Document)>, Error> {
    let mut files: Vec<(Include, String, Document)> = Vec::new();
    let mut waiting: std::collections::VecDeque<Include> = includes(document, None).into();
    let mut problems = Vec::new();
    let mut bytes = 0;
    while let Some(include) = waiting.pop_front() {
        if files.iter().any(|(known, ..)| *known == include) {
            continue;
        }
        if let Err(problem) = include.check() {
            problems.push(problem);
            continue;
        }
        if files.len() >= MOST_FILES {
            problems.push(format!("include: more than {MOST_FILES} files"));
            break;
        }
        let name = include.name();
        let text = match found(&include) {
            Ok(text) => text,
            Err(why) => {
                problems.push(format!("include: {name}: {why}"));
                continue;
            }
        };
        bytes += text.len();
        if bytes > MOST_BYTES {
            problems.push(format!(
                "include: more than {} MB of files",
                MOST_BYTES >> 20
            ));
            break;
        }
        match read(&text) {
            Ok(document) => {
                waiting.extend(includes(&document, Some(&include)));
                files.push((include, text, document));
            }
            Err(e) => problems.extend(e.problems().into_iter().map(|p| format!("{name}: {p}"))),
        }
    }
    if problems.is_empty() {
        Ok(files)
    } else {
        Err(Error::Invalid(problems))
    }
}

/// Whether a workflow includes files whose text does not come with it.
pub fn wanted(source: &str) -> bool {
    source.contains("include")
        && !bundled(source)
        && read(source).is_ok_and(|document| document.include.is_some())
}

fn bundled(source: &str) -> bool {
    source.lines().any(|line| line.starts_with(MARK))
}

/// The text of a workflow with those of the files it includes after it, that `found` reads:
/// what [`crate::parse`] reads. A workflow that includes none is given back as it is, and
/// so is one that is a bundle.
pub fn bundle(
    source: &str,
    found: &mut dyn FnMut(&Include) -> Result<String, String>,
) -> Result<String, Error> {
    // Read here to be read again by the parser: only when it may include something.
    if !source.contains("include") || bundled(source) {
        return Ok(source.to_owned());
    }
    let document = read(source)?;
    let files = all(&document, found)?;
    let mut whole = source.to_owned();
    for (include, text, _) in files {
        if bundled(&text) {
            return Err(Error::Invalid(vec![format!(
                "include: {}: it holds a line that starts with `{}`",
                include.name(),
                MARK.trim_end()
            )]));
        }
        if !whole.ends_with('\n') {
            whole.push('\n');
        }
        whole.push_str(MARK);
        whole.push_str(&include.name());
        whole.push('\n');
        whole.push_str(&text);
    }
    Ok(whole)
}

/// Files of other repositories, each fetched once into a folder of `dir`. `git` runs Git in
/// a folder with those arguments, to the repository at that address if any.
pub struct Elsewhere<G> {
    dir: PathBuf,
    git: G,
    fetched: Vec<(String, String)>,
}

impl<G: Fn(&Path, &[&str], Option<&str>) -> Result<String, String>> Elsewhere<G> {
    pub fn new(dir: PathBuf, git: G) -> Self {
        Elsewhere {
            dir,
            git,
            fetched: Vec::new(),
        }
    }

    /// The text of a file [`bundle`] asks for.
    pub fn read(&mut self, include: &Include) -> Result<String, String> {
        let repository = include.repository.as_deref().unwrap_or_default();
        let reference = include.reference.as_deref().unwrap_or("HEAD");
        let known = (self.fetched.iter()).position(|(r, at)| r == repository && at == reference);
        let n = known.unwrap_or(self.fetched.len());
        let dir = self.dir.join(n.to_string());
        if known.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            (self.git)(&dir, &["init", "--quiet"], None)?;
            let fetch = ["fetch", "--quiet", "--no-tags", "--depth", "1", "--"];
            let fetch = [&fetch[..], &[repository, reference]].concat();
            (self.git)(&dir, &fetch, Some(repository)).map_err(|e| e.trim().to_owned())?;
            self.fetched.push((repository.into(), reference.into()));
        }
        let named = format!("FETCH_HEAD:{}", include.file);
        (self.git)(&dir, &["show", &named], None).map_err(|_| "no such file there".into())
    }
}

/// The document of a workflow, with the templates and the jobs of the files it includes.
pub(crate) fn document(source: &str) -> Result<Document, Error> {
    let mut parts: Vec<(&str, usize, usize)> = Vec::new();
    let (mut at, mut main) = (0, source.len());
    for line in source.split_inclusive('\n') {
        if let Some(name) = line.strip_prefix(MARK) {
            match parts.last_mut() {
                Some(last) => last.2 = at,
                None => main = at,
            }
            parts.push((
                name.trim_end_matches(['\n', '\r']),
                at + line.len(),
                source.len(),
            ));
        }
        at += line.len();
    }
    let mut document = read(&source[..main])?;
    if document.include.is_none() {
        return Ok(document);
    }
    let texts: IndexMap<&str, &str> = (parts.iter())
        .map(|(name, from, to)| (*name, &source[*from..*to]))
        .collect();
    let files = all(&document, &mut |include| {
        texts
            .get(include.name().as_str())
            .map(|t| (*t).to_owned())
            .ok_or_else(|| {
                "its text does not come with the workflow (`runix pipeline submit` sends it)".into()
            })
    })?;
    let mut problems = Vec::new();
    let mut templates = Declared::default();
    let mut jobs = Declared::default();
    // Of several, the last read goes first; and its own before all.
    let mut defaults: Option<Box<Job>> = None;
    let mut copied = crate::size::Copied::default();
    for (include, _, included) in files {
        let name = include.name();
        let Document {
            version,
            project,
            name: named,
            pipeline,
            jobs: theirs,
            templates: shared,
            defaults: usual,
            fast_finish,
            env,
            parameters,
            include: _,
        } = included;
        let more = [
            ("project", project.is_some()),
            ("name", named.is_some()),
            ("pipeline", pipeline.is_some()),
            ("fast_finish", fast_finish.is_some()),
            ("env", !env.is_empty()),
            ("parameters", !parameters.is_empty()),
        ];
        for (key, _) in more.iter().filter(|(_, there)| *there) {
            problems.push(format!(
                "{name}: a file that is included holds `templates:`, `jobs:`, `defaults:` and `include:`, not `{key}:`"
            ));
        }
        if version.is_some_and(|v| v.to_string() != crate::VERSION.to_string()) {
            problems.push(format!("{name}: its version is not {}", crate::VERSION));
        }
        if let Some(mut usual) = usual {
            if let Some(before) = &defaults {
                crate::templates::put(&mut usual, before, &mut copied)?;
            }
            defaults = Some(usual);
        }
        templates.take("template", shared, &name, &mut problems);
        jobs.take("job", theirs.unwrap_or_default(), &name, &mut problems);
    }
    // Its own come last, as if the files were written above it.
    let own = "the workflow";
    templates.take(
        "template",
        std::mem::take(&mut document.templates),
        own,
        &mut problems,
    );
    document.templates = templates.jobs;
    if let Some(before) = defaults {
        match &mut document.defaults {
            Some(own) => crate::templates::put(own, &before, &mut copied)?,
            none => *none = Some(before),
        }
    }
    let place = match (&mut document.pipeline, &mut document.jobs) {
        (Some(pipeline), None) => &mut pipeline.jobs,
        // Both: said by the parser.
        (_, jobs) => jobs.get_or_insert_default(),
    };
    jobs.take("job", std::mem::take(place), own, &mut problems);
    *place = jobs.jobs;
    if problems.is_empty() {
        Ok(document)
    } else {
        Err(Error::Invalid(problems))
    }
}

/// Jobs (or templates), and which file each is of.
#[derive(Default)]
struct Declared {
    jobs: IndexMap<String, Job>,
    of: Vec<String>,
}

impl Declared {
    fn take(
        &mut self,
        what: &str,
        more: IndexMap<String, model::Job>,
        file: &str,
        problems: &mut Vec<String>,
    ) {
        for (id, job) in more {
            if let Some(at) = self.jobs.get_index_of(&id) {
                problems.push(format!(
                    "{what} `{id}` is declared twice: in {} and in {file}",
                    self.of[at]
                ));
                continue;
            }
            self.jobs.insert(id, job);
            self.of.push(file.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

    const URL: &str = "https://git.example.org/acme/ci.git";

    /// The files of a repository, and of another.
    fn found(include: &Include) -> Result<String, String> {
        Ok(match (include.repository.as_deref(), include.file.as_str()) {
            (None, "ci/lint.yml") => "jobs:\n  lint:\n    extends: rust\n    steps: [{ run: cargo clippy }]".into(),
            (Some(URL), "rust.yml") => {
                assert_eq!(include.reference.as_deref(), Some("v2"));
                "include: base.yml\ntemplates:\n  rust:\n    extends: base\n    env: { A: '1.20' }\n".into()
            }
            (Some(URL), "base.yml") => {
                assert_eq!(include.reference.as_deref(), Some("v2"));
                "templates:\n  base:\n    runner: linux\n".into()
            }
            (None, "twice.yml") => "jobs:\n  test:\n    runner: linux\n    steps: [{ run: a }]\n".into(),
            (None, "more.yml") => "pipeline:\n  jobs: {}\n".into(),
            (None, "round.yml") => "include: [round.yml, ci/round.yml]\n".into(),
            (None, "ci/round.yml") => "include: round.yml\njobs:\n  round:\n    runner: linux\n    steps: [{ run: a }]\n".into(),
            (None, "broken.yml") => "jobs: [".into(),
            _ => return Err("no such file".into()),
        })
    }

    fn whole(source: &str) -> Result<crate::Workflow, Error> {
        parse(&bundle(source, &mut found)?)
    }

    #[test]
    fn the_templates_and_the_jobs_of_other_files_are_its_own() {
        let source = format!(
            "include:\n  - ci/lint.yml\n  - {{ repository: \"{URL}\", ref: v2, file: rust.yml }}\npipeline:\n  name: app\n  jobs:\n    test:\n      extends: rust\n      depends_on: [lint]\n      steps: [{{ run: cargo test }}]"
        );
        let workflow = whole(&source).unwrap();
        assert_eq!(workflow.name, "app");
        assert_eq!(workflow.jobs.keys().collect::<Vec<_>>(), ["lint", "test"]);
        let plan = crate::plan(&workflow, &crate::Context::default());
        assert_eq!(plan.jobs[1].env["A"], "1.20");
        assert_eq!(plan.jobs[1].os.as_deref(), Some("linux"));
        // One text, whoever makes it; made again, the same.
        let text = bundle(&source, &mut found).unwrap();
        assert!(
            text.contains(&format!("\n# --- runix include: base.yml of {URL} at v2\n")),
            "{text}"
        );
        assert_eq!(bundle(&text, &mut |_| unreachable!()).unwrap(), text);
        // Without its files, it is not taken for one that has none.
        let e = parse(&source).unwrap_err().problems().join("\n");
        assert!(
            e.contains("include: ci/lint.yml: its text does not come with the workflow"),
            "{e}"
        );
    }

    #[test]
    fn a_list_of_files_is_never_read_as_one_of_a_repository() {
        for (list, count) in [
            ("[a.yml]", 1),
            ("[a.yml, b.yml]", 2),
            ("[a.yml, b.yml, c.yml]", 3),
        ] {
            let mut asked = Vec::new();
            bundle(
                &format!("include: {list}\njobs: {{}}\n"),
                &mut |include: &Include| {
                    asked.push(include.name());
                    Ok("jobs: {}\n".into())
                },
            )
            .unwrap();
            assert_eq!(asked, ["a.yml", "b.yml", "c.yml"][..count]);
        }
    }

    #[test]
    fn one_that_includes_nothing_is_left_as_it_is() {
        let source = "jobs:\n  a:\n    runner: linux\n    steps: [{ run: 'true' }]\n";
        assert_eq!(bundle(source, &mut |_| unreachable!()).unwrap(), source);
        // The `include:` of a matrix is another.
        let matrix = "jobs:\n  a:\n    runner: linux\n    matrix:\n      include:\n        - { os: x }\n    steps: [{ run: 'true' }]\n";
        assert_eq!(bundle(matrix, &mut |_| unreachable!()).unwrap(), matrix);
        assert!(parse(matrix).is_ok());
    }

    #[test]
    fn the_defaults_of_the_files_are_put_together() {
        let mut shared = |i: &Include| -> Result<String, String> {
            Ok(match i.file.as_str() {
                "acme.yml" => "defaults: { extends: base, timeout: 10m, retry: { max: 2 }, env: { A: acme, B: acme } }\ntemplates:\n  base: { runner: linux, shell: sh, cache: cargo }\n",
                "team.yml" => "defaults: { extends: team, timeout: 20m, env: { B: team, C: team } }\ntemplates:\n  team: { shell: bash }\n",
                other => return Err(format!("{other}: no such file")),
            }
            .into())
        };
        let mut job = |own: &str| {
            let source = format!(
                "include: [acme.yml, team.yml]\n{own}\njobs:\n  a: {{ steps: [checkout] }}\n"
            );
            let whole = parse(&bundle(&source, &mut shared).unwrap()).unwrap();
            whole.jobs["a"].clone()
        };
        let a = job("");
        assert_eq!(a.timeout.as_deref(), Some("20m"));
        assert!(a.retry.is_some() && a.cache.is_some() && a.runner.is_some());
        assert_eq!(a.shell.as_deref(), Some("bash"));
        let env: Vec<_> = a.env.values().map(|v| v.to_string()).collect();
        assert_eq!(env, ["acme", "team", "team"]);
        // Its own before all.
        let a = job("defaults: { timeout: 1m, shell: pwsh, env: { A: own } }");
        assert_eq!(a.timeout.as_deref(), Some("1m"));
        assert_eq!(a.shell.as_deref(), Some("pwsh"));
        assert!(a.retry.is_some());
        assert_eq!(a.env["A"].to_string(), "own");
    }

    #[test]
    fn files_that_include_each_other_are_read_once() {
        let workflow = whole("include: round.yml\n").unwrap();
        assert_eq!(workflow.jobs.len(), 1);
    }

    #[test]
    fn what_cannot_be_included_is_said() {
        let own = "jobs:\n  test:\n    runner: linux\n    steps: [{ run: b }]\n";
        for (include, why) in [
            (
                "twice.yml",
                "job `test` is declared twice: in twice.yml and in the workflow",
            ),
            (
                "more.yml",
                "more.yml: a file that is included holds `templates:`, `jobs:`, `defaults:` and `include:`, not `pipeline:`",
            ),
            ("gone.yml", "include: gone.yml: no such file"),
            ("broken.yml", "broken.yml: "),
            ("../out.yml", "is not a path of the repository"),
            ("/etc/passwd", "is not a path of the repository"),
            ("a//b.yml", "is not a path of the repository"),
            ("'C:\\x.yml'", "is not a path of the repository"),
            ("{ file: a.yml, ref: v1 }", "`ref` goes with `repository`"),
            (
                "{ file: a.yml, repository: \"--upload-pack=x\" }",
                "is not the address of a repository",
            ),
            (
                "{ file: a.yml, repository: \"ext::sh -c x\" }",
                "is not the address of a repository",
            ),
            (
                "{ file: a.yml, repository: \"https://a/b\", ref: \"-x\" }",
                "is not a branch, a tag or a commit",
            ),
            (
                "{ file: a.yml, repository: \"https://a/b\", ref: \"a:b\" }",
                "is not a branch, a tag or a commit",
            ),
            ("{ path: a.yml }", "include: takes a file of the repository"),
            ("3", "include: "),
        ] {
            let e = whole(&format!("include: {include}\n{own}")).map(|w| w.jobs.len());
            let e = e.expect_err(include).problems().join("\n");
            assert!(e.contains(why), "{include}: {e}");
        }
        let many = (0..=MOST_FILES)
            .map(|n| format!("f{n}.yml"))
            .collect::<Vec<_>>()
            .join(", ");
        let e = bundle(&format!("include: [{many}]\n"), &mut |_| {
            Ok("jobs: {}\n".into())
        });
        assert!(
            e.unwrap_err()
                .problems()
                .join("\n")
                .contains("more than 50 files")
        );
    }
}
