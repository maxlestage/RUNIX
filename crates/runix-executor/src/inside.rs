//! The workspace of a job, as RUNIX itself reads and writes it: its checkout, its
//! artifacts, its reports, the folders it keeps. RUNIX does so as the user of the agent,
//! outside what the job is held to (its container, its namespaces): a link a step made
//! there (`ln -s ~/.ssh out`) would have it read, or write, what the job may not.

use std::fs;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

/// What a job made at `relative` in `base`, to be read. With `held` (a job in a
/// container, or kept apart), a link that leads out of `base` is refused; a job that
/// runs as the user of the agent reads what that user does anyway. Without any link in
/// it, so that it is what was looked at.
pub(crate) fn read(base: &Path, relative: &Path, held: bool) -> Result<PathBuf, String> {
    let path = base.join(relative);
    if !held {
        return Ok(path);
    }
    let base = fs::canonicalize(base).map_err(|e| format!("{}: {e}", base.display()))?;
    match fs::canonicalize(&path) {
        Ok(real) if real.starts_with(&base) => Ok(real),
        Ok(_) => Err(format!(
            "`{}` is a link out of the workspace: not followed",
            relative.display()
        )),
        // Said as anything that is not there.
        Err(e) if e.kind() == io::ErrorKind::NotFound && path.symlink_metadata().is_err() => {
            Ok(path)
        }
        Err(e) => Err(format!("`{}`: {e}", relative.display())),
    }
}

/// The most a report, a plugin or a workflow read whole holds: far beyond a real one.
const WHOLE: u64 = 64 * 1024 * 1024;

/// The file a job made at `relative` in `base`, opened to be read: a file, never a pipe
/// (nothing would come of it, for ever). With `held`, one inside `base`, looked for by
/// the system as it opens it: nothing can change in between.
pub(crate) fn open(base: &Path, relative: &Path, held: bool) -> Result<fs::File, String> {
    let said = |e: io::Error| format!("`{}`: {e}", relative.display());
    let path = read(base, relative, held)?;
    let file = if held {
        let base = fs::canonicalize(base).map_err(said)?;
        beneath(&base, path.strip_prefix(&base).unwrap_or(relative)).map_err(said)?
    } else {
        at_once(&path).map_err(said)?
    };
    if file.metadata().map_err(said)?.is_file() {
        Ok(file)
    } else {
        Err(format!("`{}` is not a file", relative.display()))
    }
}

/// The text of the file a job made at `relative` in `base` ([`open`]).
pub(crate) fn text(base: &Path, relative: &Path, held: bool) -> Result<String, String> {
    let mut text = String::new();
    let read = open(base, relative, held)?
        .take(WHOLE + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("`{}`: {e}", relative.display()))?;
    if read as u64 > WHOLE {
        return Err(format!("`{}` is beyond 64 MB", relative.display()));
    }
    Ok(text)
}

/// Opens without waiting for who would write in a pipe.
fn at_once(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    options.open(path)
}

/// Opens `inside` (a path without any link) in `base`, through no link: the system
/// refuses one put there since.
#[cfg(target_os = "linux")]
fn beneath(base: &Path, inside: &Path) -> io::Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    #[repr(C)]
    struct How {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    const NO_SYMLINKS: u64 = 0x04;
    const BENEATH: u64 = 0x08;
    let folder = fs::File::open(base)?;
    let name = std::ffi::CString::new(inside.as_os_str().as_bytes())?;
    let how = How {
        flags: (libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: NO_SYMLINKS | BENEATH,
    };
    // SAFETY: a folder kept open, a valid C string, and the structure the call reads
    // with its size; the file it opens is given to the one `File` that owns it.
    let opened = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            folder.as_raw_fd(),
            name.as_ptr(),
            &how as *const How,
            size_of::<How>(),
        )
    };
    if opened >= 0 {
        // SAFETY: as above.
        return Ok(unsafe { fs::File::from_raw_fd(opened as libc::c_int) });
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        // A kernel before 5.6, or a container that refuses the call: a job is then not
        // kept apart but in a container, and nothing of it changes what was copied out.
        Some(libc::ENOSYS | libc::EPERM) => at_once(&base.join(inside)),
        _ => Err(error),
    }
}

#[cfg(not(target_os = "linux"))]
fn beneath(base: &Path, inside: &Path) -> io::Result<fs::File> {
    at_once(&base.join(inside))
}

/// A place at `relative` in `base` for a file to write: its folders made, through no
/// link, and nothing left of that name (a file, a link).
pub(crate) fn place(base: &Path, relative: &Path) -> io::Result<PathBuf> {
    let name = relative
        .file_name()
        .ok_or_else(|| io::Error::other(format!("{}: no name", relative.display())))?;
    let place = folder(base, relative.parent().unwrap_or(Path::new("")))?.join(name);
    match place.symlink_metadata() {
        Ok(m) if m.is_dir() => Err(io::Error::other(format!(
            "`{}` is a folder there",
            relative.display()
        ))),
        Ok(_) => fs::remove_file(&place).map(|()| place),
        Err(_) => Ok(place),
    }
}

/// A place at `relative` in `base` for a link of the project, as [`place`]; a folder
/// there (one kept from a run before, restored where the project has a link) is removed.
pub(crate) fn place_of_link(base: &Path, relative: &Path) -> io::Result<PathBuf> {
    let folder = folder(base, relative.parent().unwrap_or(Path::new("")))?;
    if let Some(name) = relative.file_name()
        && let there = folder.join(name)
        && there.symlink_metadata().is_ok_and(|m| m.is_dir())
    {
        fs::remove_dir_all(there)?;
    }
    place(base, relative)
}

/// The folder at `relative` in `base`, made when it is not there, through no link.
pub(crate) fn folder(base: &Path, relative: &Path) -> io::Result<PathBuf> {
    let mut path = base.to_path_buf();
    for part in relative.components() {
        match part {
            Component::Normal(part) => path.push(part),
            Component::CurDir => continue,
            _ => {
                return Err(io::Error::other(format!(
                    "`{}` leads out of the workspace",
                    relative.display()
                )));
            }
        }
        match path.symlink_metadata() {
            Ok(m) if m.is_dir() => {}
            Ok(m) if m.file_type().is_symlink() => {
                return Err(io::Error::other(format!(
                    "`{}` is a link in the workspace: nothing is written through it",
                    path.strip_prefix(base).unwrap_or(&path).display()
                )));
            }
            _ => match fs::create_dir(&path) {
                // Another job of the run made it at the same time.
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && path.symlink_metadata().is_ok_and(|m| m.is_dir()) => {}
                made => made?,
            },
        }
    }
    Ok(path)
}

/// Copies `from` to `to` (a [`place`]) with its permissions, over nothing that came
/// there since.
pub(crate) fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = fs::File::open(from)?;
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)?;
    io::copy(&mut source, &mut target)?;
    target.set_permissions(source.metadata()?.permissions())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_link_out_of_the_workspace_is_neither_read_nor_written_through() {
        let root = std::env::temp_dir().join(format!("runix-inside-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (base, secret) = (root.join("workspace"), root.join("secret"));
        fs::create_dir_all(base.join("build/bin")).unwrap();
        fs::create_dir_all(&secret).unwrap();
        fs::write(secret.join("key"), "KEY").unwrap();
        fs::write(base.join("build/bin/app"), "app").unwrap();
        symlink(&secret, base.join("loot")).unwrap();
        symlink(secret.join("key"), base.join("one")).unwrap();
        symlink("build/bin", base.join("bin")).unwrap();
        symlink("nowhere", base.join("dangling")).unwrap();

        for path in ["loot", "loot/key", "one", "dangling"] {
            assert!(read(&base, Path::new(path), true).is_err(), "{path}");
        }
        // As the user of the agent: what it reads itself.
        assert!(read(&base, Path::new("one"), false).is_ok());
        // One that stays inside is what it leads to.
        let app = read(&base, Path::new("bin/app"), true).unwrap();
        assert_eq!(fs::read_to_string(app).unwrap(), "app");
        assert!(!read(&base, Path::new("not/there"), true).unwrap().exists());
        assert_eq!(text(&base, Path::new("bin/app"), true).unwrap(), "app");
        assert!(text(&base, Path::new("one"), true).is_err());
        assert!(beneath(&base, Path::new("bin/app")).is_err() || !cfg!(target_os = "linux"));
        // A pipe is refused at once, held or not: nobody writes in it.
        let pipe = std::ffi::CString::new(base.join("pipe").to_str().unwrap()).unwrap();
        // SAFETY: a valid C string.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        for held in [true, false] {
            let refused = text(&base, Path::new("pipe"), held).unwrap_err();
            assert_eq!(refused, "`pipe` is not a file");
        }

        // Written: never through a link, even one that stays inside.
        for path in ["loot/new", "bin/new", "loot/deep/new"] {
            assert!(place(&base, Path::new(path)).is_err(), "{path}");
        }
        assert!(place(&base, Path::new("../out")).is_err());
        let one = place(&base, Path::new("one")).unwrap();
        fs::write(&one, "mine").unwrap();
        assert_eq!(fs::read_to_string(secret.join("key")).unwrap(), "KEY");
        // A link that came since is not written through either.
        symlink(secret.join("new"), base.join("raced")).unwrap();
        assert!(copy(&one, &base.join("raced")).is_err());
        assert_eq!(fs::read_dir(&secret).unwrap().count(), 1);
        fs::remove_dir_all(&root).unwrap();
    }
}
