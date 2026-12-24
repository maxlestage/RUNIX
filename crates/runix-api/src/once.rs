//! What many pipelines have alike, kept once: the plan of a workflow that did not change
//! between two commits, the tools of the machine that ran a job. A server keeps the
//! pipelines of years in its memory.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use runix_runner::protocol::Tool;
use runix_workflow::Plan;

/// How many different ones are kept before those nothing holds any more are looked for.
const LOOK: usize = 64;

/// The SHA-256 of a value, as it is written: two that have the same are the same.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Digest([u8; 32]);

impl Digest {
    pub(crate) fn of(value: &impl serde::Serialize) -> Option<Self> {
        use sha2::Digest as _;
        let mut sha = sha2::Sha256::new();
        // Into the hash as it is written: nothing of its size is made.
        struct Into<'a>(&'a mut sha2::Sha256);
        impl std::io::Write for Into<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                sha2::Digest::update(self.0, bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut out = std::io::BufWriter::with_capacity(1024, Into(&mut sha));
        serde_json::to_writer(&mut out, value).ok()?;
        std::io::Write::flush(&mut out).ok()?;
        drop(out);
        Some(Digest(sha.finalize().into()))
    }
}

/// The values of one kind that something holds, each once.
struct Once<T> {
    known: HashMap<Digest, Weak<T>>,
    /// From how many on those nothing holds are forgotten.
    look_at: usize,
}

impl<T> Default for Once<T> {
    fn default() -> Self {
        Once {
            known: HashMap::new(),
            look_at: LOOK,
        }
    }
}

impl<T: serde::Serialize> Once<T> {
    /// The one kept that is the same, or this one from now on.
    fn share(&mut self, value: Arc<T>) -> Arc<T> {
        let Some(digest) = Digest::of(&*value) else {
            return value;
        };
        if let Some(same) = self.known.get(&digest).and_then(Weak::upgrade) {
            return same;
        }
        if self.known.len() >= self.look_at {
            self.known.retain(|_, held| held.strong_count() > 0);
            self.look_at = LOOK.max(2 * self.known.len());
        }
        self.known.insert(digest, Arc::downgrade(&value));
        value
    }
}

#[derive(Default)]
pub(crate) struct Kept {
    plans: Once<Plan>,
    tools: Once<Vec<Tool>>,
}

impl Kept {
    pub(crate) fn plan(&mut self, plan: Arc<Plan>) -> Arc<Plan> {
        self.plans.share(plan)
    }

    pub(crate) fn tools(&mut self, tools: Vec<Tool>) -> Arc<Vec<Tool>> {
        self.tools.share(Arc::new(tools))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(version: usize) -> Vec<Tool> {
        vec![Tool {
            name: "git".into(),
            version: version.to_string(),
        }]
    }

    #[test]
    fn the_same_is_kept_once_and_forgotten_with_the_last_that_holds_it() {
        let mut kept = Kept::default();
        let one = kept.tools(tools(1));
        assert!(Arc::ptr_eq(&one, &kept.tools(tools(1))));
        assert!(!Arc::ptr_eq(&one, &kept.tools(tools(2))));
        for version in 0..10 * LOOK {
            drop(kept.tools(tools(version)));
        }
        assert!(kept.tools.known.len() <= LOOK + 1);
        assert!(Arc::ptr_eq(&one, &kept.tools(tools(1))));
        // As many as are held, however many.
        let held: Vec<_> = (0..10 * LOOK).map(|v| kept.tools(tools(v))).collect();
        assert_eq!(kept.tools.known.len(), held.len());
    }
}
