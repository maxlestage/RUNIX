//! A plugin as one file, to share it: its folder, `NAME/…`, in a `tar.gz`. The same
//! folder makes the same archive: neither dates nor users are in it. Only folders and
//! files go in, and only they come out, all of them under the name of the plugin.

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::{Origin, Plugin, load};

/// The most a plugin may hold once unpacked.
const MOST: u64 = 1 << 30;

/// The generic package of a server that holds the versions of the plugin `name`.
pub fn package(name: &str) -> String {
    format!("{PREFIX}{name}")
}

/// What the generic packages that hold a plugin start with.
pub const PREFIX: &str = "plugin-";

/// The file of a version in it.
pub fn file(name: &str) -> String {
    format!("{name}.tar.gz")
}

/// The archive of `plugin`, written to `to`.
pub fn pack(plugin: &Plugin, to: impl Write) -> Result<(), String> {
    let gz = flate2::write::GzEncoder::new(to, flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    add(&mut tar, &plugin.dir, Path::new(&plugin.manifest.name))?;
    tar.into_inner()
        .and_then(|gz| gz.finish())
        .and_then(|mut to| to.flush())
        .map_err(|e| e.to_string())
}

fn add(tar: &mut tar::Builder<impl Write>, dir: &Path, name: &Path) -> Result<(), String> {
    let said = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let mut entries = std::fs::read_dir(dir)
        .and_then(|d| d.collect::<Result<Vec<_>, _>>())
        .map_err(|e| said(dir, e))?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let (path, name) = (entry.path(), name.join(entry.file_name()));
        // Not what a link leads to: it may be out of the plugin.
        let metadata = std::fs::symlink_metadata(&path).map_err(|e| said(&path, e))?;
        if metadata.is_dir() {
            add(tar, &path, &name)?;
        } else if metadata.is_file() {
            let file = std::fs::File::open(&path).map_err(|e| said(&path, e))?;
            let mut header = tar::Header::new_gnu();
            header.set_size(metadata.len());
            header.set_mode(if runs(&metadata) { 0o755 } else { 0o644 });
            tar.append_data(&mut header, &name, file)
                .map_err(|e| said(&path, e))?;
        } else {
            return Err(format!(
                "{}: neither a file nor a folder: a plugin that is shared holds nothing else",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn runs(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

/// Windows does not say which files are programs: they all may be.
#[cfg(not(unix))]
fn runs(_: &std::fs::Metadata) -> bool {
    true
}

/// Unpacks the archive of the plugin `name` in `into`, an empty folder: `into/NAME`,
/// whose manifest is checked. Anything but folders and files under `NAME` is refused.
pub fn unpack(archive: impl Read, name: &str, into: &Path) -> Result<Plugin, String> {
    let read = flate2::read::GzDecoder::new(archive);
    // One byte more than allowed: when it is reached, there was too much.
    let mut tar = tar::Archive::new(read.take(MOST + 1));
    let mut left = MOST;
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let mut parts = path.components();
        let inside = parts.next() == Some(Component::Normal(name.as_ref()))
            && parts.all(|p| matches!(p, Component::Normal(_)));
        if !inside {
            return Err(format!(
                "it holds {}, which is not under {name}",
                path.display()
            ));
        }
        let kind = entry.header().entry_type();
        if !kind.is_file() && !kind.is_dir() {
            return Err(format!(
                "it holds {}, neither a file nor a folder",
                path.display()
            ));
        }
        left = left
            .checked_sub(entry.size())
            .ok_or_else(|| format!("it holds more than {MOST} bytes"))?;
        entry
            .unpack_in(into)
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    load(&into.join(name), Origin::Project)
}

/// Whether two folders hold the same files, with the same content.
pub fn same(one: &Path, other: &Path) -> std::io::Result<bool> {
    let list = |dir: &Path| -> std::io::Result<Vec<(std::ffi::OsString, PathBuf)>> {
        let mut all = std::fs::read_dir(dir)?
            .map(|e| e.map(|e| (e.file_name(), e.path())))
            .collect::<Result<Vec<_>, _>>()?;
        all.sort();
        Ok(all)
    };
    let (ones, others) = (list(one)?, list(other)?);
    if ones.len() != others.len() {
        return Ok(false);
    }
    for ((name, a), (other, b)) in ones.iter().zip(&others) {
        let (x, y) = (std::fs::symlink_metadata(a)?, std::fs::symlink_metadata(b)?);
        let alike = name == other
            && x.file_type() == y.file_type()
            && if x.is_dir() {
                same(a, b)?
            } else {
                x.len() == y.len() && std::fs::read(a)? == std::fs::read(b)?
            };
        if !alike {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("runix-plugin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn greet(at: &Path) -> Plugin {
        let dir = at.join("greet");
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        std::fs::write(
            dir.join(crate::MANIFEST),
            "name: greet\nversion: 1.2.0\nrun: sh \"$RUNIX_PLUGIN_DIR/greet.sh\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("greet.sh"), "echo hello\n").unwrap();
        std::fs::write(dir.join("lib/words"), "hello\n").unwrap();
        load(&dir, Origin::Project).unwrap()
    }

    #[test]
    fn a_plugin_goes_in_a_file_and_comes_back_the_same() {
        let (from, to) = (temp("from"), temp("to"));
        let plugin = greet(&from);
        let (mut one, mut two) = (Vec::new(), Vec::new());
        pack(&plugin, &mut one).unwrap();
        // As if it was checked out later: nothing of it is in the archive.
        let words = std::fs::File::options()
            .append(true)
            .open(from.join("greet/lib/words"))
            .unwrap();
        words.set_modified(std::time::UNIX_EPOCH).unwrap();
        pack(&plugin, &mut two).unwrap();
        assert_eq!(one, two);
        let back = unpack(&one[..], "greet", &to).unwrap();
        assert_eq!(back.manifest, plugin.manifest);
        assert!(same(&plugin.dir, &back.dir).unwrap());
        std::fs::write(back.dir.join("lib/words"), "other\n").unwrap();
        assert!(!same(&plugin.dir, &back.dir).unwrap());
        // The archive of another plugin.
        let refused = unpack(&one[..], "other", &temp("other")).unwrap_err();
        assert!(refused.contains("not under other"), "{refused}");
    }

    #[test]
    fn nothing_leaves_the_folder_of_the_plugin() {
        let archive = |path: &str, kind: tar::EntryType| {
            let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
                Vec::new(),
                flate2::Compression::fast(),
            ));
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_mode(0o644);
            // Written as it is: the crate would refuse to.
            header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
            if kind.is_symlink() {
                header.set_link_name("/etc").unwrap();
                header.set_size(0);
                header.set_cksum();
                tar.append(&header, std::io::empty()).unwrap();
            } else {
                header.set_size(2);
                header.set_cksum();
                tar.append(&header, &b"x\n"[..]).unwrap();
            }
            tar.into_inner().unwrap().finish().unwrap()
        };
        let into = temp("out").join("in");
        std::fs::create_dir_all(&into).unwrap();
        for (path, kind, why) in [
            ("greet/../../escaped", tar::EntryType::Regular, "not under"),
            ("/escaped", tar::EntryType::Regular, "not under"),
            ("greet/link", tar::EntryType::Symlink, "neither a file"),
        ] {
            let refused = unpack(&archive(path, kind)[..], "greet", &into).unwrap_err();
            assert!(refused.contains(why), "{path}: {refused}");
        }
        assert!(!into.parent().unwrap().join("escaped").exists());
        assert!(std::fs::read_dir(&into).unwrap().next().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_plugin_with_a_link_is_not_shared() {
        let from = temp("link");
        let plugin = greet(&from);
        std::os::unix::fs::symlink("/etc/passwd", plugin.dir.join("link")).unwrap();
        let refused = pack(&plugin, Vec::new()).unwrap_err();
        assert!(refused.contains("neither a file nor a folder"), "{refused}");
    }
}
