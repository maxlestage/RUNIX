//! A bucket of an S3-compatible object store (Amazon S3, RustFS, SeaweedFS, MinIO, Ceph,
//! Garage…), where the store keeps a copy of every file: the nodes of a cluster then
//! need not share their artifacts folder, each fetches from the bucket the files it
//! does not have.
//!
//! Requests are signed with AWS Signature V4 (presigned URLs, path-style addressing:
//! `ENDPOINT/BUCKET/blobs/ab/abcdef…`).

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

use rusty_s3::{Credentials, S3Action, UrlStyle};

/// How long a signed URL is valid: S3 checks it when a request begins, so a long
/// transfer may outlast it.
const SIGNED_FOR: Duration = Duration::from_secs(600);

/// A bucket, with the keys to use it.
#[derive(Clone)]
pub struct Bucket {
    bucket: rusty_s3::Bucket,
    credentials: Credentials,
    agent: ureq::Agent,
}

impl std::fmt::Debug for Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never its keys.
        write!(f, "Bucket({})", self.url())
    }
}

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// What a request answered: its status, and its body when it failed.
fn status(response: &mut ureq::http::Response<ureq::Body>, doing: &str) -> io::Result<u16> {
    let code = response.status().as_u16();
    if code >= 300 && code != 404 {
        let body = response
            .body_mut()
            .with_config()
            .limit(4096)
            .read_to_string()
            .unwrap_or_default();
        let reason = body
            .split("<Message>")
            .nth(1)
            .and_then(|m| m.split("</Message>").next())
            .or_else(|| body.split("<Code>").nth(1)?.split("</Code>").next())
            .unwrap_or("")
            .to_owned();
        return Err(other(format!("{doing}: HTTP {code} {reason}").trim_end()));
    }
    Ok(code)
}

impl Bucket {
    /// The bucket at `url` (`https://HOST[:PORT][/PREFIX]/BUCKET`), in `region`, used
    /// with that access key and secret key.
    pub fn new(
        url: &str,
        region: &str,
        access_key: &str,
        secret_key: &str,
    ) -> Result<Bucket, String> {
        let mut endpoint =
            url::Url::parse(url.trim_end_matches('/')).map_err(|e| format!("{url}: {e}"))?;
        let name = endpoint
            .path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| format!("{url}: no bucket named (https://HOST/BUCKET)"))?;
        endpoint
            .path_segments_mut()
            .map_err(|()| format!("{url}: not a URL of a bucket"))?
            .pop();
        if region.is_empty() || access_key.is_empty() || secret_key.is_empty() {
            return Err("a bucket needs a region, an access key and a secret key".into());
        }
        let bucket = rusty_s3::Bucket::new(endpoint, UrlStyle::Path, name, region.to_owned())
            .map_err(|e| format!("{url}: {e}"))?;
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .build()
            .into();
        Ok(Bucket {
            bucket,
            credentials: Credentials::new(access_key, secret_key),
            agent,
        })
    }

    /// Its URL, without keys.
    pub fn url(&self) -> String {
        self.bucket
            .base_url()
            .as_str()
            .trim_end_matches('/')
            .to_owned()
    }

    fn key(sha256: &str) -> String {
        format!("blobs/{}/{sha256}", &sha256[..2])
    }

    /// The bucket exists and the keys may use it.
    pub fn check(&self) -> io::Result<()> {
        let url = self
            .bucket
            .head_bucket(Some(&self.credentials))
            .sign(SIGNED_FOR);
        let mut response = self.agent.head(url.as_str()).call().map_err(other)?;
        match status(&mut response, "bucket")? {
            404 => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no bucket {}", self.url()),
            )),
            _ => Ok(()),
        }
    }

    /// Creates the bucket.
    pub fn create(&self) -> io::Result<()> {
        let url = self
            .bucket
            .create_bucket(&self.credentials)
            .sign(SIGNED_FOR);
        let mut response = self.agent.put(url.as_str()).send_empty().map_err(other)?;
        status(&mut response, "creating the bucket").map(|_| ())
    }

    /// The size of the copy of that file, if the bucket has one.
    pub fn size(&self, sha256: &str) -> io::Result<Option<u64>> {
        self.object_size(&Bucket::key(sha256))
    }

    /// The size of an object, if the bucket has it.
    pub fn object_size(&self, key: &str) -> io::Result<Option<u64>> {
        let url = self
            .bucket
            .head_object(Some(&self.credentials), key)
            .sign(SIGNED_FOR);
        let mut response = self.agent.head(url.as_str()).call().map_err(other)?;
        if status(&mut response, key)? == 404 {
            return Ok(None);
        }
        Ok(response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()?.parse().ok()))
    }

    /// Sends a file to the bucket.
    pub fn put(&self, sha256: &str, file: &Path) -> io::Result<()> {
        self.put_object(&Bucket::key(sha256), file)
    }

    /// Sends a file to the bucket, as the object `key`.
    pub fn put_object(&self, key: &str, file: &Path) -> io::Result<()> {
        let size = std::fs::metadata(file)?.len();
        let url = self
            .bucket
            .put_object(Some(&self.credentials), key)
            .sign(SIGNED_FOR);
        let mut reader = File::open(file)?;
        let mut response = self
            .agent
            .put(url.as_str())
            .header("content-length", size)
            .header("content-type", "application/octet-stream")
            .send(ureq::SendBody::from_reader(&mut reader))
            .map_err(other)?;
        match status(&mut response, key)? {
            404 => Err(other(format!("{key}: no bucket {}", self.url()))),
            _ => Ok(()),
        }
    }

    /// The content of a file, if the bucket has a copy (unchecked: the store checks it).
    pub fn get(&self, sha256: &str) -> io::Result<Option<impl Read + use<>>> {
        self.get_object(&Bucket::key(sha256))
    }

    /// The content of an object, if the bucket has it.
    pub fn get_object(&self, key: &str) -> io::Result<Option<impl Read + use<>>> {
        let url = self
            .bucket
            .get_object(Some(&self.credentials), key)
            .sign(SIGNED_FOR);
        let mut response = self.agent.get(url.as_str()).call().map_err(other)?;
        if status(&mut response, key)? == 404 {
            return Ok(None);
        }
        Ok(Some(response.into_body().into_reader()))
    }

    /// Deletes the copy of a file (none is not an error).
    pub fn delete(&self, sha256: &str) -> io::Result<()> {
        self.delete_object(&Bucket::key(sha256))
    }

    /// Deletes an object (none is not an error).
    pub fn delete_object(&self, key: &str) -> io::Result<()> {
        let url = self
            .bucket
            .delete_object(Some(&self.credentials), key)
            .sign(SIGNED_FOR);
        let mut response = self.agent.delete(url.as_str()).call().map_err(other)?;
        status(&mut response, key).map(|_| ())
    }

    /// Every file of the bucket: its SHA-256, its size, and when it was written there.
    pub fn list(&self) -> io::Result<Vec<(String, u64, SystemTime)>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut action = self.bucket.list_objects_v2(Some(&self.credentials));
            action.with_prefix("blobs/");
            if let Some(t) = &token {
                action.with_continuation_token(t.as_str());
            }
            let url = action.sign(SIGNED_FOR);
            let mut response = self.agent.get(url.as_str()).call().map_err(other)?;
            if status(&mut response, "listing the bucket")? == 404 {
                return Err(other(format!("no bucket {}", self.url())));
            }
            let body = response
                .body_mut()
                .with_config()
                .limit(64 << 20)
                .read_to_string()
                .map_err(other)?;
            let page = rusty_s3::actions::ListObjectsV2::parse_response(&body).map_err(other)?;
            for object in page.contents {
                let Some(sha) = object.key.rsplit('/').next() else {
                    continue;
                };
                if !crate::valid(sha) || object.key != Bucket::key(sha) {
                    continue;
                }
                let written = object
                    .last_modified
                    .as_deref()
                    .and_then(|t| t.parse::<jiff::Timestamp>().ok())
                    .map_or(SystemTime::UNIX_EPOCH, |t| {
                        SystemTime::UNIX_EPOCH
                            + Duration::from_secs(u64::try_from(t.as_second()).unwrap_or(0))
                    });
                out.push((sha.to_owned(), object.size.unwrap_or(0), written));
            }
            match page.next_continuation_token {
                Some(next) if !next.is_empty() => token = Some(next),
                _ => break,
            }
        }
        Ok(out)
    }
}
