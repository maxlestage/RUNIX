//! A body written to the disk as it arrives, for the files too large to be held in
//! memory: nothing of one that is refused, or cut, stays there.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::StatusCode;
use http_body_util::BodyExt;
use tokio::io::AsyncWriteExt;

type Refused = (StatusCode, String);

/// A file that did not all come: it goes, whatever stops it from coming (its sender gone,
/// the request is dropped where it waits).
struct Part(Option<PathBuf>);

impl Drop for Part {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The status of a write that failed: a full disk is told as such, for whoever sent the
/// file to know that nothing is wrong with it.
pub(crate) fn status(e: &std::io::Error) -> StatusCode {
    use std::io::ErrorKind::{QuotaExceeded, StorageFull};
    match e.kind() {
        StorageFull | QuotaExceeded => StatusCode::INSUFFICIENT_STORAGE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub(crate) fn unkept(e: &std::io::Error) -> Refused {
    let status = status(e);
    let why = match status {
        StatusCode::INSUFFICIENT_STORAGE => {
            format!("the disk of the server is full: the file cannot be kept: {e}")
        }
        _ => format!("the file cannot be kept: {e}"),
    };
    (status, why)
}

/// Lets the rest of a refused body come, to nowhere: whoever sends it reads no answer
/// before, and would only know that the connection was cut.
pub(crate) async fn rest(mut body: Body) {
    // Not from whoever never ends.
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(300);
    let all = async { while let Some(Ok(_)) = body.frame().await {} };
    let _ = tokio::time::timeout(PATIENCE, all).await;
}

/// Appends a body of at most `most` bytes to `out`, the file `path`, for good; its bytes,
/// each piece given to `each`. Refused, the file is removed.
pub(crate) async fn append(
    out: tokio::fs::File,
    path: &Path,
    mut body: Body,
    most: u64,
    mut each: impl FnMut(&[u8]),
) -> Result<u64, Refused> {
    let mut part = Part(Some(path.to_owned()));
    // After it, to be closed before: Windows removes no open file.
    let mut out = out;
    let written = async {
        let mut size = 0u64;
        while let Some(frame) = body.frame().await {
            let frame =
                frame.map_err(|e| (StatusCode::BAD_REQUEST, format!("the upload was cut: {e}")))?;
            let Ok(data) = frame.into_data() else {
                continue;
            };
            size += data.len() as u64;
            if size > most {
                let why = format!("a file is at most {most} bytes");
                return Err((StatusCode::PAYLOAD_TOO_LARGE, why));
            }
            each(&data);
            out.write_all(&data).await.map_err(|e| unkept(&e))?;
        }
        out.flush().await.map_err(|e| unkept(&e))?;
        out.sync_all().await.map_err(|e| unkept(&e))?;
        Ok(size)
    }
    .await;
    match written {
        Ok(size) => {
            part.0 = None;
            Ok(size)
        }
        Err(refused) => {
            // Gone first: it may be what fills the disk.
            drop(out.into_std().await);
            drop(part);
            rest(body).await;
            Err(refused)
        }
    }
}

/// The same, to a new file, in a folder made if it has to be.
pub(crate) async fn keep(
    path: &Path,
    body: Body,
    most: u64,
    each: impl FnMut(&[u8]),
) -> Result<u64, Refused> {
    let made = async {
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::fs::File::create(path).await
    };
    match made.await {
        Ok(out) => append(out, path, body, most, each).await,
        Err(e) => {
            rest(body).await;
            Err(unkept(&e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body, and what it is sent with.
    fn sent() -> (tokio::io::DuplexStream, Body) {
        let (sender, came) = tokio::io::duplex(8);
        let came = tokio_util::io::ReaderStream::new(came);
        (sender, Body::from_stream(came))
    }

    fn folder(name: &str) -> PathBuf {
        let name = format!("runix-arriving-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn nothing_of_a_file_refused_or_cut_stays() {
        let dir = folder("refused");
        let path = dir.join("part");
        let size = keep(&path, Body::from("whole"), 5, |_| {}).await;
        assert_eq!(
            (size, std::fs::read(&path).unwrap()),
            (Ok(5), b"whole".to_vec())
        );
        std::fs::remove_file(&path).unwrap();
        // Too large: read to its end all the same, for its sender to be told.
        let (mut sender, body) = sent();
        let sending = tokio::spawn(async move { sender.write_all(&[b'x'; 100]).await });
        let (status, why) = keep(&path, body, 12, |_| {}).await.unwrap_err();
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{why}");
        sending.await.unwrap().unwrap();
        assert!(!path.exists());
        // Its sender goes away, and the request is dropped as it waits.
        let (mut sender, body) = sent();
        sender.write_all(b"half").await.unwrap();
        let there = path.clone();
        let waits = tokio::spawn(async move { keep(&there, body, 100, |_| {}).await });
        while !path.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        waits.abort();
        let _ = waits.await;
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_full_disk_is_told() {
        let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let (status, why) = unkept(&full);
        assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
        assert!(why.starts_with("the disk of the server is full"), "{why}");
        let other = std::io::Error::other("why");
        assert_eq!(unkept(&other).0, StatusCode::INTERNAL_SERVER_ERROR);
    }
}
