//! The artifacts a job downloads (`artifact: { download: NAME }`): the very files an
//! earlier job of its pipeline kept, brought into its workspace. Each is checked against
//! the SHA-256 it had when it was kept: what is tested, published or deployed is what
//! was built.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use runix_workflow::{Action, PlannedJob};
use sha2::Digest;

use crate::docker::Container;
use crate::{Artifact, Output, inside};

/// An artifact an earlier job kept, for the job that downloads it.
#[derive(Clone, Debug)]
pub struct Received {
    /// The job that kept it, as the plan names it.
    pub job: String,
    pub name: String,
    /// Its files; or why it has none for this job.
    pub files: Result<Vec<ReceivedFile>, String>,
}

/// A file of an artifact an earlier job kept.
#[derive(Clone, Debug)]
pub struct ReceivedFile {
    /// Its path inside the artifact, with `/`.
    pub path: String,
    pub sha256: String,
    /// Where it is on this machine.
    pub from: PathBuf,
    /// Whether it is a program that runs; not said, its permissions tell.
    pub executable: Option<bool>,
}

impl ReceivedFile {
    /// The files of an artifact a job of this machine kept.
    pub(crate) fn of(artifact: &Artifact) -> Vec<ReceivedFile> {
        let files = artifact.files.iter().map(|(path, sha256)| ReceivedFile {
            path: path.clone(),
            sha256: sha256.clone(),
            from: artifact.dir.join(path),
            executable: None,
        });
        files.collect()
    }
}

/// The artifacts `job` downloads: the job that keeps each, and its name.
pub fn wanted(job: &PlannedJob) -> impl Iterator<Item = (&str, &str)> {
    job.actions.iter().filter_map(|action| match action {
        Action::Download { name, from, .. } => {
            Some((from.as_deref().unwrap_or_default(), name.as_str()))
        }
        _ => None,
    })
}

/// The files of artifact `name` of job `from`, as they were received.
fn files<'a>(
    received: &'a [Received],
    from: &str,
    name: &str,
) -> Result<&'a [ReceivedFile], String> {
    match received.iter().find(|r| r.job == from && r.name == name) {
        Some(Received { files: Ok(all), .. }) => Ok(all),
        Some(Received { files: Err(e), .. }) => Err(e.clone()),
        None if from.is_empty() => Err(format!(
            "no job it depends on keeps an artifact `{name}` in this pipeline"
        )),
        None => Err(format!("job {from} kept no artifact `{name}`")),
    }
}

/// What the cache of a job reads of the artifacts it downloads: each file, and its
/// SHA-256.
pub(crate) fn inputs(
    job: &PlannedJob,
    received: &[Received],
) -> Result<Vec<(String, String)>, String> {
    let mut inputs = Vec::new();
    for (from, name) in wanted(job) {
        for file in files(received, from, name)? {
            let said = format!("artifact {name} of {from}: {}", file.path);
            inputs.push((said, file.sha256.clone()));
        }
    }
    Ok(inputs)
}

/// Brings artifact `name` of job `from` into folder `to` of the workspace; what to say of
/// it. The files that were there stay, but those of the same name.
pub(crate) fn bring(
    received: &[Received],
    (from, name, to): (&str, &str, &str),
    whose: &str,
    workdir: &Path,
    container: Option<&Container>,
    (deadline, dated): (Option<std::time::Instant>, Option<u64>),
    output: &Output,
) -> Result<String, String> {
    let files = files(received, from, name)?;
    let bytes = match container {
        None => copy(files, from, workdir, to, dated, output)?,
        Some(container) => {
            let stage = workdir.join(".runix-in");
            let _ = fs::remove_dir_all(&stage);
            fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
            let brought = copy(files, from, &stage, to, dated, output)
                .and_then(|bytes| container.copy_in(&stage, deadline, output).map(|()| bytes));
            let _ = fs::remove_dir_all(&stage);
            brought?
        }
    };
    let to = to.trim_end_matches('/');
    Ok(format!(
        "{} file{} of {whose}, {bytes} bytes, in {}",
        files.len(),
        if files.len() == 1 { "" } else { "s" },
        if to == "." {
            "the workspace".to_owned()
        } else {
            format!("{to}/")
        }
    ))
}

/// Copies the files of an artifact to `to` in `base`; their size.
fn copy(
    files: &[ReceivedFile],
    from: &str,
    base: &Path,
    to: &str,
    dated: Option<u64>,
    output: &Output,
) -> Result<u64, String> {
    let _placing = runix_toolchains::placing();
    let mut bytes = 0;
    for file in files {
        let (path, sha256) = (&file.path, &file.sha256);
        if output.cancelled() {
            return Err("cancelled".into());
        }
        let relative = Path::new(path);
        if path.is_empty()
            || !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(format!("`{path}` is not a path inside it"));
        }
        let said = |e: std::io::Error| format!("{path}: {e}");
        let target = inside::place(base, &Path::new(to).join(relative)).map_err(said)?;
        let (got, size) = copy_file(file, &target, dated).map_err(said)?;
        if got != *sha256 {
            let _ = fs::remove_file(&target);
            return Err(format!(
                "{path} is not what job {from} kept (SHA-256 {got}, not {sha256})"
            ));
        }
        bytes += size;
    }
    // An artifact without any file is a folder all the same.
    inside::folder(base, Path::new(to)).map_err(|e| format!("{to}: {e}"))?;
    Ok(bytes)
}

/// Copies a file, with its permissions, over nothing that came there since; the SHA-256
/// of what was copied, and its size. `dated` (a job built twice): it has that date, and
/// the modes Git knows.
fn copy_file(file: &ReceivedFile, to: &Path, dated: Option<u64>) -> std::io::Result<(String, u64)> {
    let mut source = fs::File::open(&file.from)?;
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut size = 0;
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        target.write_all(&buffer[..read])?;
        size += read as u64;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut permissions = source.metadata()?.permissions();
    #[cfg(unix)]
    if dated.is_some() || file.executable.is_some() {
        use std::os::unix::fs::PermissionsExt;
        let runs = (file.executable).unwrap_or(permissions.mode() & 0o100 != 0);
        permissions.set_mode(if runs { 0o755 } else { 0o644 });
    }
    if let Some(at) = dated {
        target.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at))?;
    }
    target.set_permissions(permissions)?;
    let sha256 = (hasher.finalize().iter())
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok((sha256, size))
}
