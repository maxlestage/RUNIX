//! What a workflow becomes once its templates, its variables and its matrices are written
//! out: a small file may ask for more than a machine holds. Counted before anything is
//! copied, and refused beyond what these limits say.

use std::collections::HashMap;
use std::fmt::{self, Write};

use indexmap::IndexMap;

use crate::model::{Job, Matrix};
use crate::{MAX_LINKS, MAX_TEXT, job_texts, matrix_references, plan};

/// About what a value takes: its text, without writing it, and a little for each of its
/// parts, or thousands of empty ones would count for nothing.
fn length(value: &impl fmt::Debug) -> usize {
    struct Count(usize);
    impl Write for Count {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.0 += text.len() + 8;
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = write!(count, "{value:?}");
    count.0
}

/// The text copied so far for the jobs of a workflow.
#[derive(Default)]
pub(crate) struct Copied(usize);

impl Copied {
    /// One more copy of `value`: whether there is room for it.
    pub(crate) fn fits(&mut self, value: &impl fmt::Debug) -> bool {
        self.adds(length(value))
    }

    fn adds(&mut self, bytes: usize) -> bool {
        self.0 = self.0.saturating_add(bytes);
        self.0 <= MAX_TEXT
    }
}

pub(crate) fn too_long() -> String {
    format!(
        "the jobs, each with what it takes from the templates, the variables and its matrix, hold more than {} MB",
        MAX_TEXT >> 20
    )
}

/// How many combinations the axes of a matrix make, before `exclude` and `include`; as
/// many as can be counted when they are more.
pub(crate) fn combinations(matrix: &Matrix) -> usize {
    if matrix.axes.values().any(Vec::is_empty) {
        return 0;
    }
    matrix
        .axes
        .values()
        .fold(1, |product, values| product.saturating_mul(values.len()))
}

/// What the jobs of the plan wait for, and their text, against the limits. The matrices
/// were checked: together they make few jobs.
pub(crate) fn check(jobs: &IndexMap<String, Job>, problems: &mut Vec<String>) {
    let mut instances = Vec::with_capacity(jobs.len());
    let mut text = Copied::default();
    let mut fits = true;
    for job in jobs.values() {
        let Some(matrix) = &job.matrix else {
            instances.push(1);
            fits = fits && text.fits(job);
            continue;
        };
        let combinations = plan::combinations(matrix);
        instances.push(combinations.len());
        if !fits {
            continue;
        }
        // Each has all of the job but its matrix, of which it has its own values.
        let shared = length(job).saturating_sub(length(matrix));
        fits = text.adds(shared.saturating_mul(combinations.len()));
        // And each value, everywhere its name is.
        let mut named: HashMap<String, usize> = HashMap::new();
        for name in job_texts(job).into_iter().flat_map(matrix_references) {
            *named.entry(name).or_default() += 1;
        }
        for values in &combinations {
            fits = text.fits(values) && fits;
            for (name, times) in &named {
                let value = values.get(name).map_or(0, String::len);
                fits = text.adds(value.saturating_mul(*times)) && fits;
            }
        }
    }
    if !fits {
        problems.push(too_long());
    }
    let links = jobs
        .values()
        .zip(&instances)
        .map(|(job, mine)| {
            let waits: usize = job
                .depends_on
                .iter()
                .filter_map(|d| jobs.get_index_of(d))
                .map(|d| instances[d])
                .sum();
            waits.saturating_mul(*mine)
        })
        .fold(0, usize::saturating_add);
    if links > MAX_LINKS {
        problems.push(format!(
            "each job waits for every job of the matrices it needs: {links} dependencies, more than {MAX_LINKS}; a job of its own between two matrices makes far fewer"
        ));
    }
}
