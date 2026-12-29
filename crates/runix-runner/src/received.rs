//! The artifacts of earlier jobs a job downloads (`artifact: { download: NAME }`): asked
//! for by its agent before its steps, each file checked against the SHA-256 the server
//! keeps it under. The small ones come together.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::time::Duration;

use runix_artifacts::transfer;
use runix_executor::{Received, ReceivedFile};
use sha2::Digest;

use crate::protocol::{self, Assignment, ForJob, Task};
use crate::{Client, Error, folders, lots, size};

/// A file on its way here.
struct Coming {
    file: std::fs::File,
    hasher: sha2::Sha256,
    came: u64,
}

/// How many times the source of a job is asked for again.
const SOURCE_TRIES: u32 = 20;

fn refused(why: String) -> Error {
    Error::Refused(0, why)
}

impl Client {
    /// The artifacts of earlier jobs the job of `task` downloads.
    pub fn received(&self, task: Task) -> Result<Vec<ForJob>, Error> {
        let request = self
            .http
            .get(format!("{}{}", self.base, protocol::received(task)));
        let mut response = self.asked(request)?;
        response
            .body_mut()
            .with_config()
            .limit(128 << 20)
            .read_json()
            .map_err(|e| Error::Unreachable(e.to_string()))
    }

    /// A file of one of them, of `size` bytes, written to `path`: a new one. Cut on its way,
    /// it goes on from what came, for as long as more of it does each time.
    pub(crate) fn received_file(
        &self,
        task: Task,
        sha256: &str,
        size: u64,
        path: &Path,
    ) -> Result<(), Error> {
        let written = |e: std::io::Error| refused(format!("cannot write a file received: {e}"));
        let mut into = Coming {
            file: std::fs::File::create(path).map_err(written)?,
            hasher: sha2::Sha256::new(),
            came: 0,
        };
        let mut stuck = 0;
        loop {
            let before = into.came;
            match self.received_rest(task, sha256, size, &mut into) {
                Err(e @ Error::Unreachable(_)) => {
                    stuck = if into.came > before { 0 } else { stuck + 1 };
                    // Nothing of it, or nothing more: asked for again a little later.
                    if into.came == 0 || stuck > 2 {
                        return Err(e);
                    }
                    std::thread::sleep(Duration::from_secs(1 + stuck));
                }
                done => {
                    done?;
                    break;
                }
            }
        }
        let got = runix_artifacts::hex(&into.hasher.finalize());
        if got != sha256 {
            return Err(refused(format!(
                "what was received has the SHA-256 {got}, not {sha256}"
            )));
        }
        Ok(())
    }

    /// The rest of a file, after what came of it.
    fn received_rest(
        &self,
        task: Task,
        sha256: &str,
        size: u64,
        into: &mut Coming,
    ) -> Result<(), Error> {
        let written = |e: std::io::Error| refused(format!("cannot write a file received: {e}"));
        let patience = self.patience(size);
        let mut request = self.transfers.get(format!(
            "{}{}/{sha256}",
            self.base,
            protocol::received(task)
        ));
        if into.came > 0 {
            request = request
                .header("Range", format!("bytes={}-", into.came))
                .header("Accept-Encoding", "identity");
        }
        let request = request
            .config()
            .timeout_recv_response(Some(patience))
            .timeout_recv_body(None)
            .timeout_per_read(Some(patience))
            .build();
        let mut response = self.asked(request)?;
        // The whole of it again, from a server older than this.
        if into.came > 0 && response.status().as_u16() != 206 {
            into.file.set_len(0).map_err(written)?;
            into.file.rewind().map_err(written)?;
            (into.hasher, into.came) = (sha2::Sha256::new(), 0);
        }
        let mut reader = response.body_mut().as_reader();
        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|e| Error::Unreachable(e.to_string()))?;
            if read == 0 {
                break;
            }
            self.goes_on()?;
            into.came += read as u64;
            if into.came > size {
                return Err(refused(format!("more than its {size} bytes")));
            }
            into.hasher.update(&buffer[..read]);
            into.file.write_all(&buffer[..read]).map_err(written)?;
        }
        // Cut on its way: the rest is asked for.
        if into.came < size {
            return Err(Error::Unreachable(format!(
                "{} bytes came, of the {size} of a file",
                into.came
            )));
        }
        Ok(())
    }

    /// Several small files of them, in one answer, each written to its path.
    fn received_together(&self, task: Task, files: &[(&str, &Path, u64)]) -> Result<(), Error> {
        let asked: Vec<&str> = files.iter().map(|(sha256, ..)| *sha256).collect();
        let patience = self.patience(files.iter().map(|f| f.2).sum());
        self.ready()?;
        let mut request = self
            .transfers
            .post(format!(
                "{}{}/together",
                self.base,
                protocol::received(task)
            ))
            .config()
            .timeout_recv_response(Some(patience))
            .build();
        if let Some(secret) = &self.secret {
            request = request.header("Authorization", format!("Bearer {secret}"));
        }
        let answer = request
            .send_json(&asked)
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        let mut response = answered(self, answer)?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(transfer::LOT_MOST)
            .read_to_vec()
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        let came = transfer::unbundle(&bytes).map_err(refused)?;
        let paths: HashMap<&str, &Path> = files.iter().map(|(s, p, _)| (*s, *p)).collect();
        let mut seen = HashSet::new();
        for (sha256, bytes) in came {
            let path = paths
                .get(sha256)
                .ok_or_else(|| refused(format!("the file {sha256} was not asked for")))?;
            let got = runix_artifacts::sha256_of_bytes(bytes);
            if got != sha256 {
                return Err(refused(format!(
                    "what was received has the SHA-256 {got}, not {sha256}"
                )));
            }
            std::fs::write(path, bytes)
                .map_err(|e| refused(format!("cannot write a file received: {e}")))?;
            seen.insert(sha256);
        }
        match asked.iter().find(|s| !seen.contains(*s)) {
            Some(missing) => Err(refused(format!("the file {missing} did not come"))),
            None => Ok(()),
        }
    }

    /// The repository of the job of `task`, as a bundle of Git the server makes, written to
    /// `path`. It may take it a while: asked again, it goes on with the same.
    pub(crate) fn source(&self, task: Task, path: &Path) -> Result<(), Error> {
        let mut tries = 0;
        loop {
            match self.source_once(task, path) {
                Err(Error::Unreachable(_)) if tries < SOURCE_TRIES => tries += 1,
                done => return done,
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn source_once(&self, task: Task, path: &Path) -> Result<(), Error> {
        let written = |e: std::io::Error| refused(format!("cannot write the source: {e}"));
        let request = self
            .transfers
            .get(format!("{}{}", self.base, protocol::source(task)))
            .header("Accept-Encoding", "identity")
            .config()
            // Not longer: a job cancelled meanwhile stops soon.
            .timeout_recv_response(Some(Duration::from_secs(50)))
            .timeout_recv_body(None)
            .timeout_per_read(Some(Duration::from_secs(50)))
            .build();
        let mut response = self.asked(request)?;
        let size: Option<u64> = (response.headers().get("Content-Length"))
            .and_then(|size| size.to_str().ok()?.parse().ok());
        let mut file = std::fs::File::create(path).map_err(written)?;
        let mut reader = response.body_mut().as_reader();
        let mut buffer = vec![0u8; 256 * 1024];
        let mut came = 0u64;
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|e| Error::Unreachable(e.to_string()))?;
            if read == 0 {
                break;
            }
            self.goes_on()?;
            came += read as u64;
            file.write_all(&buffer[..read]).map_err(written)?;
        }
        match size {
            Some(size) if size != came => Err(Error::Unreachable(format!(
                "{came} bytes came, of the {size} of the source"
            ))),
            _ => Ok(()),
        }
    }

    /// The answer to a request, with the secret of the agent.
    fn asked(
        &self,
        mut request: ureq::RequestBuilder<ureq::typestate::WithoutBody>,
    ) -> Result<ureq::http::Response<ureq::Body>, Error> {
        self.ready()?;
        if let Some(secret) = &self.secret {
            request = request.header("Authorization", format!("Bearer {secret}"));
        }
        let answer = request
            .call()
            .map_err(|e| Error::Unreachable(e.to_string()))?;
        answered(self, answer)
    }
}

fn answered(
    client: &Client,
    mut answer: ureq::http::Response<ureq::Body>,
) -> Result<ureq::http::Response<ureq::Body>, Error> {
    match answer.status().as_u16() {
        200 | 206 => Ok(answer),
        401 => Err(Error::Unknown),
        // Too many requests, a server that restarts: later.
        code @ (429 | 502..=504) => Err(Error::Unreachable(format!(
            "{} answers {code}",
            client.server()
        ))),
        code => Err(Error::Refused(code, crate::refusal(&mut answer))),
    }
}

/// Fetches the files of `artifacts` into `dir`, each once, under its SHA-256.
fn fetch(client: &Client, task: Task, artifacts: &[ForJob], dir: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(dir).map_err(|e| refused(format!("{}: {e}", dir.display())))?;
    let mut seen = HashSet::new();
    let files: Vec<(&str, std::path::PathBuf, u64)> = artifacts
        .iter()
        .flat_map(|a| a.files.iter())
        .filter(|f| seen.insert(f.sha256.as_str()))
        // Its name on the disk: nothing but a SHA-256.
        .filter(|f| runix_artifacts::valid(&f.sha256))
        .map(|f| (f.sha256.as_str(), dir.join(&f.sha256), f.size))
        .collect();
    let all = files
        .iter()
        .map(|(s, p, size)| (*s, p.as_path(), *size))
        .collect();
    folders::each(&lots(all), true, |lot| match lot.as_slice() {
        [(sha256, path, size)] => client.received_file(task, sha256, *size, path),
        several => client.received_together(task, several),
    })
    .map(|_| ())
}

/// The artifacts the job of `assignment` downloads, their files in `dir`; what became of
/// them is said. Those that did not come fail the step that brings them.
pub(crate) fn before(
    client: &Client,
    assignment: &Assignment,
    dir: &Path,
    say: &dyn Fn(String),
) -> Vec<Received> {
    let wanted: Vec<(&str, &str)> = runix_executor::wanted(&assignment.job).collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let none = |why: String| {
        let each = wanted.iter().map(|(job, name)| Received {
            job: (*job).to_owned(),
            name: (*name).to_owned(),
            files: Err(why.clone()),
        });
        each.collect()
    };
    let task = assignment.task;
    let mut asked = client.received(task);
    for wait in [1, 4] {
        if matches!(asked, Err(Error::Unreachable(_))) {
            std::thread::sleep(Duration::from_secs(wait));
            asked = client.received(task);
        }
    }
    let artifacts = match asked {
        Ok(artifacts) => artifacts,
        Err(e) => return none(format!("the artifacts of earlier jobs were not given: {e}")),
    };
    let began = std::time::Instant::now();
    if let Err(e) = fetch(client, task, &artifacts, dir) {
        return none(format!("not received: {e}"));
    }
    let given: Vec<&ForJob> = artifacts.iter().filter(|a| a.refused.is_none()).collect();
    if !given.is_empty() {
        let files: usize = given.iter().map(|a| a.files.len()).sum();
        let bytes = given.iter().flat_map(|a| a.files.iter().map(|f| f.size));
        let names: Vec<String> = given
            .iter()
            .map(|a| format!("{} of {}", a.name, a.job))
            .collect();
        say(format!(
            "artifacts received from the server: {} ({files} file{}, {}) in {:.1} s",
            names.join(", "),
            if files == 1 { "" } else { "s" },
            size(bytes.sum()),
            began.elapsed().as_secs_f64()
        ));
    }
    artifacts
        .into_iter()
        .map(|a| Received {
            job: a.job,
            name: a.name,
            files: match a.refused {
                Some(why) => Err(why),
                None => {
                    let files = a.files.iter().map(|f| ReceivedFile {
                        path: f.path.clone(),
                        sha256: f.sha256.clone(),
                        from: dir.join(&f.sha256),
                        executable: f.executable,
                    });
                    Ok(files.collect())
                }
            },
        })
        .collect()
}
