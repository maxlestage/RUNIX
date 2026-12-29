//! The images RUNIX pulled on this machine for the containers and the services of jobs:
//! Docker keeps each for ever, and they fill a disk slowly. RUNIX notes those it pulled,
//! and when a job last used them; those none has used for long go when another comes. An
//! image that came otherwise (built here, pulled by hand) is none of its business.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long an image no job uses is kept, unless told otherwise.
const UNUSED: Duration = Duration::from_secs(30 * 86_400);

/// What became of an image Docker was told to remove.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Removed {
    /// It took so many bytes.
    Gone(u64),
    /// Nobody had it any more.
    Unknown,
    /// A container uses it, or Docker does not answer.
    Kept,
}

/// The folder of the notes, one for each image.
fn folder() -> PathBuf {
    runix_toolchains::home().join(".images")
}

/// The note of `image`: a name any system takes.
fn note(folder: &Path, image: &str) -> PathBuf {
    let mut name = String::with_capacity(image.len());
    for byte in image.bytes() {
        if byte.is_ascii_alphanumeric() || b"._-".contains(&byte) {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    folder.join(name)
}

/// RUNIX pulled `image`, that is `id` for Docker.
pub(crate) fn pulled(image: &str, id: &str) {
    pulled_in(&folder(), image, id);
}

fn pulled_in(folder: &Path, image: &str, id: &str) {
    // Not noted, it stays: nothing a job should fail for.
    let _ = fs::create_dir_all(folder)
        .and_then(|()| fs::write(note(folder, image), format!("{image}\n{id}\n")));
}

/// A job uses `image`; what it was for Docker when RUNIX pulled it, if it did.
pub(crate) fn used(image: &str) -> Option<String> {
    let note = note(&folder(), image);
    let said = fs::read_to_string(&note).ok()?;
    let _ = fs::File::options()
        .append(true)
        .open(&note)
        .and_then(|file| file.set_modified(SystemTime::now()));
    said.lines().nth(1).map(str::to_owned)
}

/// Removes the images no job has used for `RUNIX_IMAGES_UNUSED` (30 days; `never` keeps
/// them all), a day when the disk is `full`; what to say of it, if there is.
pub(crate) fn unused(full: bool, remove: impl Fn(&str) -> Removed) -> Option<String> {
    match crate::room::kept_for("RUNIX_IMAGES_UNUSED", UNUSED, full) {
        Ok(unused) => unused_in(&folder(), unused?, remove),
        Err(why) => Some(why),
    }
}

fn unused_in(folder: &Path, unused: Duration, remove: impl Fn(&str) -> Removed) -> Option<String> {
    let (mut gone, mut bytes) = (Vec::new(), 0);
    for entry in fs::read_dir(folder).ok()?.flatten() {
        let used = entry.metadata().and_then(|m| m.modified());
        if !used.is_ok_and(|at| at.elapsed().unwrap_or_default() >= unused) {
            continue;
        }
        let said = fs::read_to_string(entry.path()).unwrap_or_default();
        let Some(image) = said.lines().next() else {
            let _ = fs::remove_file(entry.path());
            continue;
        };
        match remove(image) {
            Removed::Kept => continue,
            Removed::Unknown => {}
            Removed::Gone(took) => {
                gone.push(image.to_owned());
                bytes += took;
            }
        }
        let _ = fs::remove_file(entry.path());
    }
    gone.sort();
    (!gone.is_empty()).then(|| {
        format!(
            "images no job has used for {}, removed: {} ({:.1} MB)",
            crate::room::days(unused),
            gone.join(", "),
            bytes as f64 / 1e6
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_no_job_uses_goes_and_one_in_use_stays() {
        let folder = std::env::temp_dir().join(format!("runix-images-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let days = |n: u64| Duration::from_secs(n * 86_400);
        let digest = format!("ci.example.org:5000/a/b@sha256:{}", "0".repeat(64));
        for (image, age) in [
            ("rust:1", 40),
            (&*digest, 31),
            ("in/use:2", 90),
            ("gone:3", 90),
            ("alpine:3", 2),
        ] {
            pulled_in(&folder, image, "sha256:one");
            let note = fs::File::options()
                .append(true)
                .open(note(&folder, image))
                .unwrap();
            note.set_modified(SystemTime::now() - days(age)).unwrap();
        }
        let remove = |image: &str| match image {
            "in/use:2" => Removed::Kept,
            "gone:3" => Removed::Unknown,
            "alpine:3" => panic!("used two days ago"),
            _ => Removed::Gone(1_500_000),
        };
        assert_eq!(
            unused_in(&folder, days(30), remove),
            Some(format!(
                "images no job has used for 30 days, removed: {digest}, rust:1 (3.0 MB)"
            ))
        );
        let mut left: Vec<_> = (fs::read_dir(&folder).unwrap().flatten())
            .map(|e| fs::read_to_string(e.path()).unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["alpine:3\nsha256:one\n", "in/use:2\nsha256:one\n"]);
        assert_eq!(unused_in(&folder, days(30), remove), None);
        assert_eq!(unused_in(&folder.join("none"), days(30), remove), None);
        let _ = fs::remove_dir_all(&folder);
    }
}
