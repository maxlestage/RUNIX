//! An archive of a language, unpacked in the folder of its version: a `.tar.gz`, a
//! `.tar.xz`, or a `.zip` as Windows has them; and what a Windows needs besides.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Where an entry of an archive goes, its first `skip` folders left out: none for these
/// folders, an error for a path outside `to`, and once the job is over.
fn place(path: &Path, skip: usize) -> Result<Option<PathBuf>, String> {
    // Flutter has some twenty thousand entries, and takes a minute.
    if crate::again::over() {
        return Err("stopped, the job is over".into());
    }
    // `./dotnet` is `dotnet`.
    let named = path.components().filter(|c| *c != Component::CurDir);
    let inner: PathBuf = named.skip(skip).collect();
    if inner
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("{}: a path outside its folder", path.display()));
    }
    Ok(Some(inner).filter(|p| !p.as_os_str().is_empty()))
}

/// Unpacks an archive into `to`, its first `skip` folders left out; nothing outside `to`.
pub(crate) fn unpack(archive: &Path, to: &Path, skip: usize) -> Result<(), String> {
    let _placing = crate::placing();
    let mut file = File::open(archive).map_err(|e| e.to_string())?;
    let mut head = [0; 4];
    let read = file.read_exact(&mut head).is_ok();
    let zip = read && head == *b"PK\x03\x04";
    let xz = read && head == *b"\xfd7zX";
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    if zip {
        unzip(file, to, skip)
    } else if xz {
        let file = std::io::BufReader::new(file);
        let tar = lzma_rust2::XzReader::new(file, true);
        untar(tar, to, |path| place(path, skip))
    } else {
        let tar = flate2::read::GzDecoder::new(file);
        untar(tar, to, |path| place(path, skip))
    }
}

fn untar(
    tar: impl Read,
    to: &Path,
    place: impl Fn(&Path) -> Result<Option<PathBuf>, String>,
) -> Result<(), String> {
    let mut tar = tar::Archive::new(tar);
    tar.set_preserve_permissions(true);
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let Some(inner) = place(&path)? else {
            continue;
        };
        let target = to.join(&inner);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        entry
            .unpack(&target)
            .map_err(|e| format!("{}: {e}", inner.display()))?;
    }
    Ok(())
}

fn unzip(file: File, to: &Path, skip: usize) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let mut links = Vec::new();
    for at in 0..zip.len() {
        let mut entry = zip.by_index(at).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?.into_owned();
        // `\` separates folders on Windows, and is a letter elsewhere.
        if name.contains('\\') {
            return Err(format!("{name}: a path outside its folder"));
        }
        let Some(inner) = place(Path::new(&name), skip)? else {
            continue;
        };
        let target = to.join(&inner);
        let wrong = |e: std::io::Error| format!("{}: {e}", inner.display());
        if entry.is_dir() {
            std::fs::create_dir_all(&target).map_err(wrong)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(wrong)?;
        }
        if entry.is_symlink() {
            let mut to = String::new();
            entry.read_to_string(&mut to).map_err(wrong)?;
            links.push((inner, target, to));
            continue;
        }
        let mut out = File::create(&target).map_err(wrong)?;
        std::io::copy(&mut entry, &mut out).map_err(wrong)?;
        // Its programs run, where a system asks a file whether it does.
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode().filter(|mode| mode & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o644 | (mode & 0o111));
            out.set_permissions(mode).map_err(wrong)?;
        }
        // Flutter builds its tool again when what it is made of is newer than its lock.
        if let Some(date) = entry.last_modified().and_then(dated) {
            out.set_modified(date).map_err(wrong)?;
        }
    }
    // The last ones, for nothing to be written through them.
    for (inner, target, to) in links {
        link(&inner, &target, &to).map_err(|e| format!("{}: {e}", inner.display()))?;
    }
    Ok(())
}

/// The date of an entry of a zip, that says no time zone.
fn dated(date: zip::DateTime) -> Option<std::time::SystemTime> {
    // Days since 1970, the year beginning in March for its last day to be the odd one.
    let (month, day) = (u64::from(date.month()), u64::from(date.day()));
    let year = u64::from(date.year()) - u64::from(month <= 2);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = (365 * year + year / 4 - year / 100 + year / 400 + of_year).checked_sub(719_468)?;
    let hours = days * 24 + u64::from(date.hour());
    let seconds = (hours * 60 + u64::from(date.minute())) * 60 + u64::from(date.second());
    std::time::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// The link `inner` of an archive, as the frameworks of a Mac have; only to what is in
/// the same archive.
fn link(inner: &Path, target: &Path, to: &str) -> Result<(), String> {
    let mut depth = inner.components().count() - 1;
    for step in Path::new(to).components() {
        depth = match step {
            Component::Normal(_) => Some(depth + 1),
            Component::CurDir => Some(depth),
            Component::ParentDir => depth.checked_sub(1),
            _ => None,
        }
        .ok_or_else(|| format!("a link to {to}, a path outside its folder"))?;
    }
    #[cfg(unix)]
    return std::os::unix::fs::symlink(to, target).map_err(|e| e.to_string());
    // A Windows gives this right to few, and no archive for it has one.
    #[cfg(not(unix))]
    return Err(format!("a link to {to} ({})", target.display()));
}

/// What the installer of Rust in `archive` would copy into `to`, without the shell it is
/// written for: the files of each of its components, one folder for all. Its
/// documentation is left out, tens of thousands of files no step reads.
pub(crate) fn components(archive: &Path, to: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    // `rust-1.84.1-x86_64-pc-windows-msvc/rustc/bin/rustc.exe`
    untar(flate2::read::GzDecoder::new(file), to, |path| {
        let component = path.components().nth(1).map(|c| c.as_os_str());
        let docs = component.is_some_and(|c| c.to_string_lossy().starts_with("rust-docs"));
        let inner = place(path, 2)?;
        Ok(inner.filter(|inner| !docs && inner != Path::new("manifest.in")))
    })
}

/// Python as the steps of the other systems call it: `python3`, that a Windows without
/// it answers by its store, and `pip`, that comes without a program of its own.
pub(crate) fn named_as_elsewhere(python: &Path) -> Result<(), String> {
    let wrong = |e: std::io::Error| format!("{}: {e}", python.display());
    std::fs::copy(python.join("python.exe"), python.join("python3.exe")).map_err(wrong)?;
    let scripts = python.join("Scripts");
    std::fs::create_dir_all(&scripts).map_err(wrong)?;
    for name in ["pip.cmd", "pip3.cmd"] {
        std::fs::write(scripts.join(name), "@\"%~dp0..\\python.exe\" -m pip %*\r\n")
            .map_err(wrong)?;
    }
    Ok(())
}

/// `bunx`, as the installer of Bun names it: Bun itself, that sees how it is called.
/// Nothing in the folder of another language.
pub(crate) fn bunx(folder: &Path) -> Result<(), String> {
    let of = |name: &str| folder.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let (bun, bunx) = (of("bun"), of("bunx"));
    if !bun.is_file() || bunx.exists() {
        return Ok(());
    }
    std::fs::hard_link(&bun, &bunx)
        .or_else(|_| std::fs::copy(&bun, &bunx).map(drop))
        .map_err(|e| format!("{}: {e}", bunx.display()))
}

/// The folder of a toolchain to be, that every job of a Windows may read and run, as it
/// may what is in `Program Files`: one without network runs in an AppContainer, that
/// opens nothing it was not given. It gives no right to write there. What is unpacked in
/// the folder has it from it. Elsewhere, nothing to do.
pub(crate) fn readable(folder: &Path) -> Result<(), String> {
    if !cfg!(windows) {
        return Ok(());
    }
    std::fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    // ALL APPLICATION PACKAGES, whatever the language of the system calls it. A disk
    // without rights (FAT) has none to give, and refuses nobody.
    let _ = std::process::Command::new(Path::new(&root).join("System32").join("icacls.exe"))
        .arg(folder)
        .args(["/grant", "*S-1-15-2-1:(OI)(CI)RX", "/Q"])
        .output();
    Ok(())
}

/// Renames a folder just written. On Windows, what watches the new files (an antivirus)
/// may hold one a moment, and the folder with it.
pub(crate) fn settle(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e)
                if cfg!(windows)
                    && e.kind() == std::io::ErrorKind::PermissionDenied
                    && !to.exists()
                    && tries < 100 =>
            {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("runix-unpacked-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zipped(at: &Path, files: &[(&str, &str)]) {
        let mut zip = zip::ZipWriter::new(File::create(at).unwrap());
        for (name, text) in files {
            let options = zip::write::SimpleFileOptions::default();
            if name.ends_with('/') {
                zip.add_directory(*name, options).unwrap();
            } else {
                zip.start_file(*name, options).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
        }
        zip.finish().unwrap();
    }

    fn tarred(at: &Path, files: &[(&str, &str)]) {
        let gz = flate2::write::GzEncoder::new(File::create(at).unwrap(), Default::default());
        let mut tar = tar::Builder::new(gz);
        for (name, text) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, name, text.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn a_zip_is_unpacked_without_its_first_folder_and_nowhere_else() {
        let dir = temp("zip");
        // Whatever its name says: `install` names every archive the same.
        let archive = dir.join("a.archive");
        zipped(
            &archive,
            &[
                ("node-v1/", ""),
                ("node-v1/node.exe", "the program"),
                ("node-v1/node_modules/npm/index.js", "npm"),
            ],
        );
        let to = dir.join("to");
        unpack(&archive, &to, 1).unwrap();
        assert_eq!(
            std::fs::read_to_string(to.join("node.exe")).unwrap(),
            "the program"
        );
        assert!(to.join("node_modules/npm/index.js").is_file());
        for outside in [
            "node-v1/../../outside",
            "node-v1/..\\..\\outside",
            "node-v1/a/../../../outside",
        ] {
            zipped(&archive, &[(outside, "x")]);
            let e = unpack(&archive, &dir.join("no"), 1).unwrap_err();
            assert!(e.contains("a path outside its folder"), "{e}");
        }
        assert!(!dir.join("outside").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// As in the Flutter for a Mac: its frameworks are made of links, and the date of its
    /// files says what is to be built again.
    #[cfg(unix)]
    #[test]
    fn a_zip_keeps_its_links_and_the_dates_of_its_files() {
        let dir = temp("links");
        let archive = dir.join("a.archive");
        let zipped = |links: &[(&str, &str)]| {
            let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
            let date = zip::DateTime::from_date_and_time(2024, 2, 29, 13, 51, 2).unwrap();
            let options = zip::write::SimpleFileOptions::default().last_modified_time(date);
            for (name, to) in links {
                zip.add_symlink(*name, *to, options).unwrap();
            }
            zip.start_file(
                "f/X.framework/Versions/A/X",
                options.unix_permissions(0o755),
            )
            .unwrap();
            zip.write_all(b"the program").unwrap();
            zip.finish().unwrap();
        };
        zipped(&[
            ("f/X.framework/X", "Versions/Current/X"),
            ("f/X.framework/Versions/Current", "A"),
            ("f/X.framework/Versions/A/up", "../../X"),
        ]);
        let to = dir.join("to");
        unpack(&archive, &to, 1).unwrap();
        let x = to.join("X.framework/X");
        assert_eq!(std::fs::read_to_string(&x).unwrap(), "the program");
        assert_eq!(
            std::fs::read_link(&x).unwrap(),
            Path::new("Versions/Current/X")
        );
        assert!(to.join("X.framework/Versions/A/up").is_file());
        let date = std::fs::metadata(&x).unwrap().modified().unwrap();
        // date -u -d '2024-02-29 13:51:02' +%s
        let date = date.duration_since(std::time::UNIX_EPOCH).unwrap();
        assert_eq!(date.as_secs(), 1_709_214_662);
        for (name, outside) in [("f/a", "/etc"), ("f/a", "../a"), ("f/b/a", "c/../../../d")] {
            zipped(&[(name, outside)]);
            let e = unpack(&archive, &dir.join("no"), 1).unwrap_err();
            assert!(e.contains("a path outside its folder"), "{e}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tar_xz_is_unpacked_as_a_tar_gz() {
        let dir = temp("xz");
        let archive = dir.join("a.archive");
        tarred(&archive, &[("flutter/bin/flutter", "the program")]);
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(File::open(&archive).unwrap())
            .read_to_end(&mut tar)
            .unwrap();
        let options = lzma_rust2::XzOptions::with_preset(1);
        let mut xz = lzma_rust2::XzWriter::new(File::create(&archive).unwrap(), options).unwrap();
        xz.write_all(&tar).unwrap();
        xz.finish().unwrap();
        let to = dir.join("to");
        unpack(&archive, &to, 1).unwrap();
        assert_eq!(
            std::fs::read_to_string(to.join("bin/flutter")).unwrap(),
            "the program"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_components_of_rust_go_in_one_folder_without_its_documentation() {
        let dir = temp("components");
        let archive = dir.join("rust.archive");
        tarred(
            &archive,
            &[
                ("rust-1/components", "rustc\ncargo\nrust-docs\n"),
                ("rust-1/install.sh", "never run"),
                ("rust-1/rustc/manifest.in", "file:bin/rustc.exe"),
                ("rust-1/rustc/bin/rustc.exe", "rustc"),
                ("rust-1/cargo/bin/cargo.exe", "cargo"),
                ("rust-1/rust-std-x/lib/rustlib/x/lib/std.rlib", "std"),
                ("rust-1/rust-docs/share/doc/index.html", "docs"),
                ("rust-1/rust-docs-json-preview/share/doc/std.json", "docs"),
            ],
        );
        let to = dir.join("to");
        components(&archive, &to).unwrap();
        for there in [
            "bin/rustc.exe",
            "bin/cargo.exe",
            "lib/rustlib/x/lib/std.rlib",
        ] {
            assert!(to.join(there).is_file(), "{there}");
        }
        for not in ["manifest.in", "install.sh", "components", "share"] {
            assert!(!to.join(not).exists(), "{not}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
