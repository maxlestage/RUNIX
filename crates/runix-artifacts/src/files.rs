use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::StoredFile;

/// The files of an artifact: many, and never changed once it is kept. A copy of the list
/// is the same list, whatever its length: those who read it do not keep the server busy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Files(Arc<[StoredFile]>);

impl Deref for Files {
    type Target = [StoredFile];

    fn deref(&self) -> &[StoredFile] {
        &self.0
    }
}

impl From<Vec<StoredFile>> for Files {
    fn from(files: Vec<StoredFile>) -> Files {
        Files(files.into())
    }
}

impl FromIterator<StoredFile> for Files {
    fn from_iter<I: IntoIterator<Item = StoredFile>>(files: I) -> Files {
        Files(files.into_iter().collect())
    }
}

impl<'a> IntoIterator for &'a Files {
    type Item = &'a StoredFile;
    type IntoIter = std::slice::Iter<'a, StoredFile>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl Serialize for Files {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(to)
    }
}

impl<'de> Deserialize<'de> for Files {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Files, D::Error> {
        Vec::deserialize(from).map(Files::from)
    }
}
