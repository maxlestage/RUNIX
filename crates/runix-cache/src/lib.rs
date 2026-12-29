//! The cache of RUNIX, which explains itself.
//!
//! A job that opts in (`cache: true`, or `cache: { inputs: [...] }`) has a signature
//! (its steps, its image, its matrix values) and inputs (the files of the project it
//! reads, with their SHA-256). When it passes, both are recorded. The next time, on the
//! same system and architecture:
//!
//! - same signature and same inputs: a **hit**, the earlier result is reused, with the
//!   run it comes from and the time it saves;
//! - otherwise a **miss**, with the reason: its steps changed, or which files changed,
//!   were added or removed.
//!
//! Entries expire after a while and their number is capped (quota); the oldest go first.
//! A job is only worth caching once it is deterministic: that is why it is opt-in.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where a project keeps its cache.
pub const DIR: &str = ".runix/cache";

/// A recorded result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The job, as named in the plan.
    pub job: String,
    /// SHA-256 of what the job does.
    pub signature: String,
    /// Each input file, and its SHA-256.
    pub inputs: BTreeMap<String, String>,
    /// The run that produced it.
    pub run: u32,
    /// How long the job took then: the time a hit saves.
    pub duration_ms: u64,
    /// When it was recorded, in seconds since 1970.
    pub at: u64,
    /// What the job kept (its artifacts), as the executor describes them: a hit hands
    /// them over again.
    #[serde(default)]
    pub artifacts: serde_json::Value,
    /// What it gave to the jobs that depend on it: a hit gives it again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, String>,
}

/// What the cache decides for a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Reuse the result of `run`.
    Hit { run: u32, saved: Duration },
    /// Run it, for this reason.
    Miss(String),
}

impl Decision {
    /// One line, for the log.
    pub fn explain(&self) -> String {
        match self {
            Decision::Hit { run, saved } => format!(
                "cache hit: same steps, inputs unchanged since run #{run} · {:.1}s saved",
                saved.as_secs_f64()
            ),
            Decision::Miss(reason) => format!("cache miss: {reason}"),
        }
    }
}

/// Why a job ran instead of reusing an earlier result: what invalidated its cache.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Cause {
    /// No earlier result of this job on this machine.
    New,
    /// The result of `run` is older than the cache keeps.
    Expired { run: u32 },
    /// Its steps changed since `run` (commands, image or matrix).
    Steps { run: u32 },
    /// Input files changed, were added or removed since `run`.
    Inputs {
        run: u32,
        changed: Vec<String>,
        added: Vec<String>,
        removed: Vec<String>,
    },
    /// The artifacts of `run`, which a hit hands over, are gone.
    ArtifactsGone { run: u32 },
    /// The cache could not be read for this run (an input pattern, a file).
    Unavailable { why: String },
}

impl Cause {
    /// In a few words, as the log says it.
    pub fn explain(&self) -> String {
        match self {
            Cause::New => "no earlier result of this job on this machine".into(),
            Cause::Expired { run } => format!("the result of run #{run} has expired"),
            Cause::Steps { run } => {
                format!("its steps changed since run #{run} (commands, image or matrix)")
            }
            Cause::Inputs {
                changed,
                added,
                removed,
                ..
            } => describe(changed, added, removed),
            Cause::ArtifactsGone { run } => format!("the artifacts of run #{run} are gone"),
            Cause::Unavailable { why } => format!("cache off for this run: {why}"),
        }
    }

    /// Its kind, to count causes: `new`, `expired`, `steps`, `inputs`,
    /// `artifacts gone`, `unavailable`.
    pub fn kind(&self) -> &'static str {
        match self {
            Cause::New => "new",
            Cause::Expired { .. } => "expired",
            Cause::Steps { .. } => "steps",
            Cause::Inputs { .. } => "inputs",
            Cause::ArtifactsGone { .. } => "artifacts gone",
            Cause::Unavailable { .. } => "unavailable",
        }
    }
}

/// What the cache decided for a job that keeps one, as the server records it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// Reused: the run whose result it reused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reused: Option<u32>,
    /// The time the reuse saved: how long that run took.
    #[serde(default)]
    pub saved_ms: u64,
    /// Ran: what invalidated its cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miss: Option<Cause>,
    /// The result reused came from another machine, through the server.
    #[serde(default)]
    pub shared: bool,
}

impl Note {
    pub fn hit(run: u32, saved: Duration) -> Note {
        Note {
            reused: Some(run),
            saved_ms: u64::try_from(saved.as_millis()).unwrap_or(u64::MAX),
            miss: None,
            shared: false,
        }
    }

    pub fn miss(cause: Cause) -> Note {
        Note {
            reused: None,
            saved_ms: 0,
            miss: Some(cause),
            shared: false,
        }
    }
}

/// A cache in a folder.
pub struct Cache {
    dir: PathBuf,
    /// Entries older than this are ignored, then removed.
    pub max_age: Duration,
    /// At most this many entries; the oldest are removed first.
    pub max_entries: usize,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// SHA-256, in hexadecimal.
pub fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The input patterns, as globs (`src/**`, `Cargo.lock`, `**/*.rs`).
pub fn patterns(globs: &[String]) -> Result<GlobSet, String> {
    let mut set = GlobSetBuilder::new();
    for glob in globs {
        set.add(
            GlobBuilder::new(glob)
                .literal_separator(true)
                .build()
                .map_err(|e| format!("input `{glob}`: {e}"))?,
        );
    }
    set.build().map_err(|e| e.to_string())
}

/// The inputs of a job: among `files` (under `root`), those matching `globs` (all of
/// them when there are none), with their SHA-256.
pub fn inputs(
    root: &Path,
    files: &[PathBuf],
    globs: &[String],
) -> Result<BTreeMap<String, String>, String> {
    let set = patterns(globs)?;
    let mut found = BTreeMap::new();
    for file in files {
        let Ok(relative) = file.strip_prefix(root) else {
            continue;
        };
        let name = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if !globs.is_empty() && !set.is_match(&name) {
            continue;
        }
        // A link is what it says, as a checkout copies it: it may lead to a folder, to
        // nothing, or out of the project.
        let link = file.symlink_metadata().is_ok_and(|m| m.is_symlink());
        let bytes = if link {
            fs::read_link(file).map(|to| to.to_string_lossy().into_owned().into_bytes())
        } else {
            fs::read(file)
        }
        .map_err(|e| format!("{name}: {e}"))?;
        found.insert(name, sha256(&bytes));
    }
    Ok(found)
}

/// The files changed, added and removed between two sets of inputs.
pub fn diff(
    before: &BTreeMap<String, String>,
    now: &BTreeMap<String, String>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let changed = now
        .iter()
        .filter(|(path, hash)| before.get(*path).is_some_and(|h| h != *hash))
        .map(|(p, _)| p.clone())
        .collect();
    let added = now
        .keys()
        .filter(|p| !before.contains_key(*p))
        .cloned()
        .collect();
    let removed = before
        .keys()
        .filter(|p| !now.contains_key(*p))
        .cloned()
        .collect();
    (changed, added, removed)
}

/// What changed between two sets of inputs, in a few words.
pub fn changes(before: &BTreeMap<String, String>, now: &BTreeMap<String, String>) -> String {
    let (changed, added, removed) = diff(before, now);
    describe(&changed, &added, &removed)
}

fn describe(changed: &[String], added: &[String], removed: &[String]) -> String {
    let list = |paths: &[String]| {
        let shown: Vec<&str> = paths.iter().take(3).map(String::as_str).collect();
        let more = paths.len().saturating_sub(3);
        if more > 0 {
            format!("{} and {more} more", shown.join(", "))
        } else {
            shown.join(", ")
        }
    };
    let mut parts = Vec::new();
    if !changed.is_empty() {
        parts.push(format!("{} changed", list(changed)));
    }
    if !added.is_empty() {
        parts.push(format!("{} added", list(added)));
    }
    if !removed.is_empty() {
        parts.push(format!("{} removed", list(removed)));
    }
    if parts.is_empty() {
        "inputs unchanged".to_owned()
    } else {
        parts.join("; ")
    }
}

impl Cache {
    /// The cache of a project: `.runix/cache`, 30 days, 1000 entries.
    pub fn of(project: &Path) -> Cache {
        Cache {
            dir: project.join(DIR),
            max_age: Duration::from_secs(30 * 24 * 3600),
            max_entries: 1000,
        }
    }

    /// A cache kept in `dir` (an agent keeps one per repository, from one job to the
    /// next, out of the fresh clone of each job): 30 days, 1000 entries.
    pub fn in_dir(dir: PathBuf) -> Cache {
        Cache {
            dir,
            ..Cache::of(Path::new(""))
        }
    }

    /// The key of a job on a system and an architecture.
    pub fn key(job: &str, os: &str, arch: &str) -> String {
        sha256(format!("{job}\n{os}\n{arch}").as_bytes())[..32].to_owned()
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.json"))
    }

    fn load(&self, key: &str) -> Option<Entry> {
        let text = fs::read_to_string(self.path(key)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// The entry of a key, if there is one.
    pub fn get(&self, key: &str) -> Option<Entry> {
        self.load(key)
    }

    /// Every entry it holds, with its key, ordered by job: what `runix cache inspect`
    /// lists. Entries it cannot read are left out.
    pub fn entries(&self) -> Vec<(String, Entry)> {
        let Ok(read) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut entries: Vec<(String, Entry)> = read
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| {
                let key = p.file_stem()?.to_string_lossy().into_owned();
                let entry = serde_json::from_str(&fs::read_to_string(&p).ok()?).ok()?;
                Some((key, entry))
            })
            .collect();
        entries.sort_by(|(_, a), (_, b)| a.job.cmp(&b.job).then(a.at.cmp(&b.at)));
        entries
    }

    /// Hit or miss, and why.
    pub fn check(&self, key: &str, signature: &str, inputs: &BTreeMap<String, String>) -> Decision {
        match self.verdict(key, signature, inputs) {
            Ok((run, saved)) => Decision::Hit { run, saved },
            Err(cause) => Decision::Miss(cause.explain()),
        }
    }

    /// The run to reuse and the time it saves, or what invalidated the cache.
    pub fn verdict(
        &self,
        key: &str,
        signature: &str,
        inputs: &BTreeMap<String, String>,
    ) -> Result<(u32, Duration), Cause> {
        let Some(entry) = self.load(key) else {
            return Err(Cause::New);
        };
        let run = entry.run;
        if now().saturating_sub(entry.at) > self.max_age.as_secs() {
            return Err(Cause::Expired { run });
        }
        if entry.signature != signature {
            return Err(Cause::Steps { run });
        }
        if &entry.inputs != inputs {
            let (changed, added, removed) = diff(&entry.inputs, inputs);
            return Err(Cause::Inputs {
                run,
                changed,
                added,
                removed,
            });
        }
        Ok((run, Duration::from_millis(entry.duration_ms)))
    }

    /// Records a passing result, then keeps the cache within its age and its quota.
    pub fn store(&self, key: &str, entry: &Entry) -> std::io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let text = serde_json::to_string_pretty(entry).map_err(std::io::Error::other)?;
        // Written whole, then renamed: a reader never sees half an entry.
        let partial = self.dir.join(format!("{key}.json.partial"));
        fs::write(&partial, text)?;
        fs::rename(&partial, self.path(key))?;
        self.prune();
        Ok(())
    }

    /// Removes what has expired, then the oldest beyond the quota.
    pub fn prune(&self) {
        let Ok(read) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut entries: Vec<(u64, PathBuf)> = read
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| {
                let at = fs::read_to_string(&p)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Entry>(&t).ok())
                    .map_or(0, |e| e.at);
                (at, p)
            })
            .collect();
        let limit = now().saturating_sub(self.max_age.as_secs());
        entries.retain(|(at, path)| {
            let keep = *at >= limit;
            if !keep {
                let _ = fs::remove_file(path);
            }
            keep
        });
        if entries.len() > self.max_entries {
            entries.sort();
            for (_, path) in &entries[..entries.len() - self.max_entries] {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// A new entry, recorded now.
pub fn entry(
    job: &str,
    signature: &str,
    inputs: BTreeMap<String, String>,
    run: u32,
    duration: Duration,
) -> Entry {
    Entry {
        job: job.to_owned(),
        signature: signature.to_owned(),
        inputs,
        run,
        duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        at: now(),
        artifacts: serde_json::Value::Null,
        outputs: BTreeMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("runix-cache-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn hits_and_misses_say_why() {
        let dir = temp("decide");
        let cache = Cache::of(&dir);
        let key = Cache::key("test", "linux", "x86_64");
        let inputs = map(&[("src/a.rs", "1"), ("Cargo.lock", "2")]);
        let miss = cache.check(&key, "sig", &inputs);
        assert_eq!(
            miss,
            Decision::Miss("no earlier result of this job on this machine".into())
        );
        cache
            .store(
                &key,
                &entry(
                    "test",
                    "sig",
                    inputs.clone(),
                    7,
                    Duration::from_millis(4200),
                ),
            )
            .unwrap();
        let hit = cache.check(&key, "sig", &inputs);
        assert_eq!(
            hit,
            Decision::Hit {
                run: 7,
                saved: Duration::from_millis(4200)
            }
        );
        assert_eq!(
            hit.explain(),
            "cache hit: same steps, inputs unchanged since run #7 · 4.2s saved"
        );
        assert!(
            matches!(cache.check(&key, "other", &inputs), Decision::Miss(m) if m.contains("steps changed since run #7"))
        );
        let changed = map(&[("src/a.rs", "9"), ("Cargo.lock", "2"), ("src/b.rs", "3")]);
        assert_eq!(
            cache.check(&key, "sig", &changed),
            Decision::Miss("src/a.rs changed; src/b.rs added".into())
        );
        let removed = map(&[("src/a.rs", "1")]);
        assert_eq!(
            cache.check(&key, "sig", &removed).explain(),
            "cache miss: Cargo.lock removed"
        );
        // Another machine has its own key.
        assert!(matches!(
            cache.check(&Cache::key("test", "macos", "arm64"), "sig", &inputs),
            Decision::Miss(_)
        ));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn expired_entries_miss_and_the_quota_drops_the_oldest() {
        let dir = temp("quota");
        let mut cache = Cache::of(&dir);
        let old = Entry {
            at: now() - 40 * 24 * 3600,
            ..entry("old", "s", BTreeMap::new(), 1, Duration::ZERO)
        };
        fs::create_dir_all(dir.join(DIR)).unwrap();
        fs::write(cache.path("old"), serde_json::to_string(&old).unwrap()).unwrap();
        assert_eq!(
            cache.check("old", "s", &BTreeMap::new()),
            Decision::Miss("the result of run #1 has expired".into())
        );
        cache.max_entries = 2;
        for (i, key) in ["a", "b", "c"].iter().enumerate() {
            let e = Entry {
                at: now() - 10 + i as u64,
                ..entry(key, "s", BTreeMap::new(), i as u32, Duration::ZERO)
            };
            cache.store(key, &e).unwrap();
        }
        let left: Vec<String> = fs::read_dir(dir.join(DIR))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(!left.contains(&"a.json".to_owned()) && !left.contains(&"old.json".to_owned()));
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_what_it_says_wherever_it_leads() {
        let root = temp("links");
        fs::create_dir_all(root.join("v2")).unwrap();
        let read = |to: &str| {
            let _ = fs::remove_file(root.join("latest"));
            std::os::unix::fs::symlink(to, root.join("latest")).unwrap();
            inputs(&root, &[root.join("latest")], &[]).unwrap()
        };
        let (folder, nothing) = (read("v2"), read("nowhere"));
        assert_eq!(folder["latest"], sha256(b"v2"));
        assert_ne!(folder, nothing);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn inputs_follow_the_patterns() {
        let dir = temp("inputs");
        fs::create_dir_all(dir.join("src/deep")).unwrap();
        fs::write(dir.join("src/deep/a.rs"), "a").unwrap();
        fs::write(dir.join("README.md"), "r").unwrap();
        fs::write(dir.join("Cargo.lock"), "l").unwrap();
        let files = vec![
            dir.join("src/deep/a.rs"),
            dir.join("README.md"),
            dir.join("Cargo.lock"),
        ];
        let some = inputs(&dir, &files, &["src/**".into(), "Cargo.lock".into()]).unwrap();
        assert_eq!(
            some.keys().collect::<Vec<_>>(),
            ["Cargo.lock", "src/deep/a.rs"]
        );
        assert_eq!(some["Cargo.lock"], sha256(b"l"));
        assert_eq!(inputs(&dir, &files, &[]).unwrap().len(), 3);
        assert!(inputs(&dir, &files, &["src/[".into()]).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_entries_are_listed_by_job_unreadable_ones_left_out() {
        let dir = temp("entries");
        let cache = Cache::of(&dir);
        assert!(cache.entries().is_empty());
        let one = entry("test", "s", map(&[("a", "1")]), 2, Duration::from_secs(3));
        let two = entry("build", "s", map(&[]), 1, Duration::from_secs(1));
        cache
            .store(&Cache::key("test", "linux", "x86_64"), &one)
            .unwrap();
        cache
            .store(&Cache::key("build", "linux", "x86_64"), &two)
            .unwrap();
        fs::write(dir.join(DIR).join("broken.json"), "{").unwrap();
        let listed = cache.entries();
        assert_eq!(
            listed
                .iter()
                .map(|(_, e)| e.job.as_str())
                .collect::<Vec<_>>(),
            ["build", "test"]
        );
        assert_eq!(listed[1].0, Cache::key("test", "linux", "x86_64"));
        assert_eq!(listed[1].1, one);
        let _ = fs::remove_dir_all(dir);
    }
}
