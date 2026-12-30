//! What is on the disk, its letter case included: a Mac opens `Icon.PNG` for `icon.png`,
//! Linux does not, nor a Mac with a volume that tells them apart.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// The folder looked at, and what was seen of it.
pub struct Disk {
    root: PathBuf,
    seen: HashMap<PathBuf, Option<Vec<String>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    There,
    /// Only with other capitals: this one.
    OtherCase(String),
    No,
    /// Outside of the folder looked at: nothing is said of it.
    Outside,
}

impl Disk {
    pub fn of(root: &Path) -> Disk {
        Disk {
            root: root.to_owned(),
            seen: HashMap::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The names in a folder, sorted; none when it is no folder.
    pub fn names(&mut self, folder: &Path) -> Option<&Vec<String>> {
        let root = &self.root;
        let seen = self.seen.entry(folder.to_owned()).or_insert_with(|| {
            let read = std::fs::read_dir(root.join(folder)).ok()?;
            let mut names: Vec<String> = (read.flatten())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            Some(names)
        });
        seen.as_ref()
    }

    pub fn look(&mut self, path: &Path) -> Found {
        let mut at = PathBuf::new();
        let mut other = false;
        for part in path.components() {
            let name = match part {
                Component::Normal(name) => name.to_string_lossy().into_owned(),
                Component::CurDir => continue,
                _ => return Found::Outside,
            };
            let Some(names) = self.names(&at) else {
                return Found::No;
            };
            if names.binary_search(&name).is_ok() {
                at.push(&name);
                continue;
            }
            let near = (names.iter()).find(|n| n.to_lowercase() == name.to_lowercase());
            let Some(near) = near.cloned() else {
                return Found::No;
            };
            other = true;
            at.push(near);
        }
        if other {
            Found::OtherCase(shown(&at))
        } else {
            Found::There
        }
    }

    pub fn is_there(&mut self, path: &Path) -> bool {
        matches!(self.look(path), Found::There | Found::OtherCase(_))
    }

    /// Its bytes, up to 20 MB, whatever the capitals of its name.
    pub fn read(&mut self, path: &Path) -> Option<Vec<u8>> {
        let path = match self.look(path) {
            Found::There => self.root.join(path),
            Found::OtherCase(name) => self.root.join(name),
            _ => return None,
        };
        let size = std::fs::metadata(&path).ok().filter(|m| m.is_file())?.len();
        (size <= 20 << 20)
            .then(|| std::fs::read(&path).ok())
            .flatten()
    }

    pub fn text(&mut self, path: &Path) -> Option<String> {
        self.read(path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The files under a folder, however deep.
    pub fn under(&mut self, folder: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut next = vec![(folder.to_owned(), 0)];
        while let Some((at, depth)) = next.pop() {
            for name in self.names(&at).cloned().unwrap_or_default() {
                let path = at.join(&name);
                let kind = std::fs::symlink_metadata(self.root.join(&path)).map(|m| m.file_type());
                match kind {
                    Ok(kind) if kind.is_dir() && depth < 50 => next.push((path, depth + 1)),
                    Ok(kind) if kind.is_file() => out.push(path),
                    _ => {}
                }
            }
        }
        out.sort();
        out
    }
}

/// A path with its `.` and `..` followed, `None` when it leaves the folder it starts from.
pub fn plain(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A path as it is said, `/` on every system.
pub fn shown(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}
