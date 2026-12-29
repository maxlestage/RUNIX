//! An archive of a language, unpacked in the folder of its version: a `.tar.gz`, or a
//! `.zip` as Windows has them; and what a Windows needs besides.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Where an entry of an archive goes, its first `skip` folders left out: none for these
/// folders, an error for a path outside `to`.
fn place(path: &Path, skip: usize) -> Result<Option<PathBuf>, String> {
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
    let mut file = File::open(archive).map_err(|e| e.to_string())?;
    let mut head = [0; 4];
    let zip = file.read_exact(&mut head).is_ok() && head == *b"PK\x03\x04";
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    if zip {
        unzip(file, to, skip)
    } else {
        untar(file, to, |path| place(path, skip))
    }
}

fn untar(
    file: File,
    to: &Path,
    place: impl Fn(&Path) -> Result<Option<PathBuf>, String>,
) -> Result<(), String> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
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
        let mut out = File::create(&target).map_err(wrong)?;
        std::io::copy(&mut entry, &mut out).map_err(wrong)?;
        // Its programs run, where a system asks a file whether it does.
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode().filter(|mode| mode & 0o111 != 0) {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o644 | (mode & 0o111));
            out.set_permissions(mode).map_err(wrong)?;
        }
    }
    Ok(())
}

/// What the installer of Rust in `archive` would copy into `to`, without the shell it is
/// written for: the files of each of its components, one folder for all. Its
/// documentation is left out, tens of thousands of files no step reads.
pub(crate) fn components(archive: &Path, to: &Path) -> Result<(), String> {
    let file = File::open(archive).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    // `rust-1.84.1-x86_64-pc-windows-msvc/rustc/bin/rustc.exe`
    untar(file, to, |path| {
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
