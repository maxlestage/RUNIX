//! The database of the packages RPM installed, in the three ways it is kept: SQLite (Red
//! Hat 9, Fedora, Rocky, Alma, Azure Linux…), Berkeley DB (Red Hat 8 and before, Amazon
//! Linux 2) and NDB (SUSE). Each holds the header of every package, whose format is the
//! same. Read without the libraries of any: only what is asked here, from bytes nobody
//! vouches for.

use std::cmp::Ordering;
use std::collections::HashMap;

/// A package installed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Package {
    pub name: String,
    /// `1:3.0.7-27.el9`, its epoch when it has one.
    pub version: String,
    /// The package of sources it was made of, and its version.
    pub source: (String, String),
    /// The module it is of, and its stream (`nodejs:18`).
    pub module: Option<String>,
    /// The files it brought.
    pub files: Vec<String>,
    /// Its licence, in the words of its distribution.
    pub licence: String,
}

fn at<const N: usize>(bytes: &[u8], from: usize) -> Option<[u8; N]> {
    bytes.get(from..from.checked_add(N)?)?.try_into().ok()
}

fn be32(bytes: &[u8], from: usize) -> Option<usize> {
    at(bytes, from).map(|b| u32::from_be_bytes(b) as usize)
}

fn le32(bytes: &[u8], from: usize) -> Option<usize> {
    at(bytes, from).map(|b| u32::from_le_bytes(b) as usize)
}

fn be16(bytes: &[u8], from: usize) -> Option<usize> {
    at(bytes, from).map(|b| u16::from_be_bytes(b) as usize)
}

fn le16(bytes: &[u8], from: usize) -> Option<usize> {
    at(bytes, from).map(|b| u16::from_le_bytes(b) as usize)
}

/// The packages of a database, whichever of the three it is; `wal` is what SQLite had not
/// yet written in it.
pub(crate) fn packages(database: &[u8], wal: Option<&[u8]>) -> Result<Vec<Package>, String> {
    let headers = if database.starts_with(b"SQLite format 3\0") {
        sqlite(database, wal.unwrap_or_default()).ok_or("the SQLite database of RPM is cut")?
    } else if database.starts_with(b"RpmP") {
        ndb(database).ok_or("the NDB database of RPM is cut")?
    } else if le32(database, 12) == Some(0x0006_1561) {
        berkeley(database).ok_or("the Berkeley database of RPM is cut")?
    } else {
        return Err("a database of RPM of a kind that is not known".into());
    };
    let packages: Option<Vec<Package>> = headers.iter().map(|h| package(h)).collect();
    let mut packages = packages.ok_or("a package of the database of RPM cannot be read")?;
    // The keys that sign the others are kept as packages.
    packages.retain(|p| p.name != "gpg-pubkey");
    Ok(packages)
}

/// The header of a package: its index (a tag, a type, where, how many), then its data.
fn package(header: &[u8]) -> Option<Package> {
    let (entries, length) = (be32(header, 0)?, be32(header, 4)?);
    let start = entries.checked_mul(16)?.checked_add(8)?;
    let data = header.get(start..start.checked_add(length)?)?;
    let mut index: HashMap<usize, (usize, usize, usize)> = HashMap::new();
    for entry in header.get(8..start)?.as_chunks::<16>().0 {
        let field = |n: usize| be32(entry, n * 4);
        index.insert(field(0)?, (field(1)?, field(2)?, field(3)?));
    }
    let texts = |tag: usize| -> Vec<String> {
        // 6: a text, 8: several, 9: in several languages.
        let Some((6 | 8 | 9, from, count)) = index.get(&tag).copied() else {
            return Vec::new();
        };
        (data.get(from..).unwrap_or_default())
            .split(|b| *b == 0)
            .take(count)
            .map(|text| String::from_utf8_lossy(text).into_owned())
            .collect()
    };
    let numbers = |tag: usize| -> Vec<usize> {
        let Some((4, from, count)) = index.get(&tag).copied() else {
            return Vec::new();
        };
        (0..count)
            .map_while(|n| be32(data, from.checked_add(n.checked_mul(4)?)?))
            .collect()
    };
    let text = |tag: usize| texts(tag).into_iter().next();
    let (name, version, release) = (text(1000)?, text(1001)?, text(1002)?);
    let epoch = numbers(1003).first().copied().filter(|e| *e != 0);
    let whole = |version: &str| match epoch {
        Some(epoch) => format!("{epoch}:{version}"),
        None => version.to_owned(),
    };
    let source = text(1044)
        .and_then(|rpm| sources(&rpm))
        .map(|(name, version)| (name, whole(&version)));
    let version = whole(&format!("{version}-{release}"));
    // `nodejs:18:8090020240101:rhel8:x86_64`
    let module = text(5096).and_then(|label| {
        let mut parts = label.split(':');
        let (module, stream) = (parts.next()?, parts.next()?);
        Some(format!("{module}:{stream}"))
    });
    let folders = texts(1118);
    let files = (texts(1117).into_iter().zip(numbers(1116)))
        .filter_map(|(file, folder)| {
            let folder = folders.get(folder)?.trim_start_matches('/');
            Some(format!("{folder}{file}"))
        })
        .collect();
    Some(Package {
        licence: text(1014).unwrap_or_default(),
        source: source.unwrap_or_else(|| (name.clone(), version.clone())),
        name,
        version,
        module,
        files,
    })
}

/// A number of SQLite, of one to nine bytes, and what follows it.
fn varint(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let mut value = 0u64;
    for n in 0..9 {
        let byte = *bytes.get(n)?;
        if n == 8 {
            return Some(((value << 8) | u64::from(byte), &bytes[9..]));
        }
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Some((value, &bytes[n + 1..]));
        }
    }
    None
}

/// The pages of a SQLite database, those written ahead of it included.
struct Pages<'a> {
    database: &'a [u8],
    size: usize,
    /// What a page holds that is of use: some may be left at its end.
    usable: usize,
    ahead: HashMap<usize, &'a [u8]>,
}

impl<'a> Pages<'a> {
    fn of(database: &'a [u8], wal: &'a [u8]) -> Option<Pages<'a>> {
        let size = match be16(database, 16)? {
            1 => 65536,
            size if size >= 512 => size,
            _ => return None,
        };
        Some(Pages {
            database,
            size,
            usable: size.checked_sub(usize::from(*database.get(20)?))?,
            ahead: ahead(wal, size),
        })
    }

    fn page(&self, number: usize) -> Option<&'a [u8]> {
        if let Some(page) = self.ahead.get(&number) {
            return Some(page);
        }
        let from = number.checked_sub(1)?.checked_mul(self.size)?;
        self.database.get(from..from.checked_add(self.size)?)
    }

    /// More pages than there may be: a chain of them that goes round is not followed.
    fn most(&self) -> usize {
        self.database.len() / self.size + self.ahead.len() + 1
    }

    /// The rows of a table, by the page its tree starts at: the columns of each.
    fn rows(&self, root: usize) -> Option<Vec<Vec<Vec<u8>>>> {
        let (mut rows, mut waiting, mut seen) = (Vec::new(), vec![root], 0);
        while let Some(number) = waiting.pop() {
            seen += 1;
            if seen > self.most() {
                return None;
            }
            let page = self.page(number)?;
            // The first page has the header of the database before its own.
            let head = if number == 1 { 100 } else { 0 };
            let cells = be16(page, head + 3)?;
            match page.get(head)? {
                // A node: the pages under it, the last to look at put first.
                0x05 => {
                    waiting.push(be32(page, head + 8)?);
                    for cell in (0..cells).rev() {
                        waiting.push(be32(page, be16(page, head + 12 + cell * 2)?)?);
                    }
                }
                0x0d => {
                    for cell in 0..cells {
                        let cell = page.get(be16(page, head + 8 + cell * 2)?..)?;
                        let (length, rest) = varint(cell)?;
                        let (_, rest) = varint(rest)?;
                        let record = self.payload(rest, usize::try_from(length).ok()?)?;
                        rows.push(columns(&record)?);
                    }
                }
                _ => return None,
            }
        }
        Some(rows)
    }

    /// A record: its start in the cell, the rest in pages of its own.
    fn payload(&self, cell: &[u8], length: usize) -> Option<Vec<u8>> {
        let whole = self.usable.checked_sub(35)?;
        if length <= whole {
            return cell.get(..length).map(<[u8]>::to_vec);
        }
        if length > self.most().checked_mul(self.size)? {
            return None;
        }
        let least = (self.usable - 12) * 32 / 255 - 23;
        let start = least + (length - least) % (self.usable - 4);
        let start = if start <= whole { start } else { least };
        let mut out = cell.get(..start)?.to_vec();
        let mut next = be32(cell, start)?;
        while out.len() < length {
            let page = self.page(next)?;
            let end = (length - out.len()).min(self.usable - 4) + 4;
            out.extend_from_slice(page.get(4..end)?);
            next = be32(page, 0)?;
        }
        Some(out)
    }
}

/// The pages of the write-ahead log of SQLite, up to the last change that was finished.
fn ahead(wal: &[u8], size: usize) -> HashMap<usize, &[u8]> {
    let mut done = HashMap::new();
    if !matches!(be32(wal, 0), Some(0x377f_0682 | 0x377f_0683)) || be32(wal, 8) != Some(size) {
        return done;
    }
    let mut waiting = Vec::new();
    for frame in wal[32.min(wal.len())..].chunks_exact(24 + size) {
        // Of an older log, which this one is written over.
        if frame[8..16] != wal[16..24] {
            break;
        }
        waiting.push((be32(frame, 0).unwrap_or(0), &frame[24..]));
        if be32(frame, 4) != Some(0) {
            done.extend(waiting.drain(..));
        }
    }
    done
}

/// The columns of a record of SQLite, as their bytes.
fn columns(record: &[u8]) -> Option<Vec<Vec<u8>>> {
    let (length, mut types) = varint(record)?;
    let length = usize::try_from(length).ok()?;
    let left = length.checked_sub(record.len() - types.len())?;
    types = types.get(..left)?;
    let mut data = record.get(length..)?;
    let mut out = Vec::new();
    while !types.is_empty() {
        let (kind, rest) = varint(types)?;
        types = rest;
        let size = match kind {
            0 | 8 | 9 => 0,
            1..=4 => usize::try_from(kind).ok()?,
            5 => 6,
            6 | 7 => 8,
            // Bytes when it is even, a text when it is odd.
            _ => usize::try_from(kind.checked_sub(12)? / 2).ok()?,
        };
        out.push(data.get(..size)?.to_vec());
        data = &data[size..];
    }
    Some(out)
}

/// The `blob` of each row of the table `Packages`.
fn sqlite(database: &[u8], wal: &[u8]) -> Option<Vec<Vec<u8>>> {
    let pages = Pages::of(database, wal)?;
    // `sqlite_schema`: type, name, tbl_name, rootpage, sql.
    let schema = pages.rows(1)?;
    let packages = (schema.iter())
        .find(|row| row.len() == 5 && row[0] == b"table" && row[1] == b"Packages")?;
    let root = (packages[3].iter()).fold(0usize, |n, b| (n << 8) | usize::from(*b));
    // Its columns: hnum, blob.
    (pages.rows(root)?.into_iter())
        .map(|mut row| row.pop())
        .collect()
}

/// The values of the hash table of Berkeley DB, little-endian as every machine of today
/// writes it.
fn berkeley(database: &[u8]) -> Option<Vec<Vec<u8>>> {
    let size = le32(database, 20).filter(|size| (512..=65536).contains(size))?;
    let page = |number: usize| -> Option<&[u8]> {
        let from = number.checked_mul(size)?;
        database.get(from..from.checked_add(size)?)
    };
    let pages = database.len() / size;
    let mut out = Vec::new();
    for number in 1..pages {
        let bucket = page(number)?;
        // The pages of a hash table, sorted or not; the others are its overflow and its free.
        if !matches!(bucket[25], 2 | 13) {
            continue;
        }
        let items = le16(bucket, 20)?;
        // A key, then its value: only the values.
        for item in (1..items).step_by(2) {
            let place = |n: usize| le16(bucket, 26 + n * 2);
            let (from, end) = (place(item)?, place(item - 1)?);
            match bucket.get(from)? {
                1 => out.push(bucket.get(from + 1..end)?.to_vec()),
                // Kept in pages of its own.
                3 => {
                    let (mut next, length) = (le32(bucket, from + 4)?, le32(bucket, from + 8)?);
                    if length > database.len() {
                        return None;
                    }
                    let mut value = Vec::new();
                    while value.len() < length {
                        let more = page(next).filter(|_| next != 0)?;
                        let held = le16(more, 22).filter(|held| *held != 0)?;
                        value.extend_from_slice(more.get(26..held.checked_add(26)?)?);
                        next = le32(more, 16)?;
                    }
                    value.truncate(length);
                    out.push(value);
                }
                _ => return None,
            }
        }
    }
    // Under the key 0, the number of the last package.
    out.retain(|value| value.len() > 4);
    Some(out)
}

/// The packages of the database of SUSE: slots that say where each is.
fn ndb(database: &[u8]) -> Option<Vec<Vec<u8>>> {
    let slots = le32(database, 12)?.checked_mul(4096)?;
    let mut out = Vec::new();
    for slot in database.get(32..slots)?.as_chunks::<16>().0 {
        if !slot.starts_with(b"Slot") {
            return None;
        }
        if le32(slot, 4)? == 0 {
            continue;
        }
        let at = le32(slot, 8)?.checked_mul(16)?;
        let blob = database.get(at..)?;
        if !blob.starts_with(b"BlbS") {
            return None;
        }
        let length = le32(blob, 12)?;
        out.push(blob.get(16..length.checked_add(16)?)?.to_vec());
    }
    Some(out)
}

/// The manifest that the images of Azure Linux without a package manager have in place of a
/// database: a package by line, its fields between tabs.
pub(crate) fn manifest(text: &str) -> Vec<Package> {
    let mut out = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, version, _, _, _, _, _, _, epoch, source, ..] = fields[..] else {
            continue;
        };
        let whole = |version: &str| match epoch {
            "" | "0" | "(none)" => version.to_owned(),
            epoch => format!("{epoch}:{version}"),
        };
        let version = whole(version);
        out.push(Package {
            source: sources(source)
                .map(|(name, version)| (name, whole(&version)))
                .unwrap_or_else(|| (name.to_owned(), version.clone())),
            name: name.to_owned(),
            version,
            ..Package::default()
        });
    }
    out
}

/// The name and the version of a package of sources: `openssl-3.0.7-27.el9.src.rpm`.
pub(crate) fn sources(file: &str) -> Option<(String, String)> {
    let file = file.strip_suffix(".rpm")?.rsplit_once('.')?.0;
    let mut parts = file.rsplitn(3, '-');
    let (release, version, name) = (parts.next()?, parts.next()?, parts.next()?);
    Some((name.to_owned(), format!("{version}-{release}")))
}

/// Which of two versions (`1:3.0.7-27.el9`) comes first, as RPM compares them.
pub(crate) fn compare(a: &str, b: &str) -> Ordering {
    let split = |whole: &str| -> (u64, String, String) {
        let (epoch, rest) = whole.split_once(':').unwrap_or(("0", whole));
        let (version, release) = rest.rsplit_once('-').unwrap_or((rest, ""));
        (epoch.parse().unwrap_or(0), version.into(), release.into())
    };
    let (a, b) = (split(a), split(b));
    let releases = if a.2.is_empty() || b.2.is_empty() {
        Ordering::Equal
    } else {
        part(&a.2, &b.2)
    };
    a.0.cmp(&b.0).then(part(&a.1, &b.1)).then(releases)
}

/// Two versions, or two releases: runs of digits and of letters, one after the other.
fn part(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        let separator = |c: &u8| !c.is_ascii_alphanumeric() && *c != b'~' && *c != b'^';
        let skip = |s: &[u8]| s.iter().take_while(|c| separator(c)).count();
        a = &a[skip(a)..];
        b = &b[skip(b)..];
        // Before the version itself: `1.0~rc1`.
        match (a.first() == Some(&b'~'), b.first() == Some(&b'~')) {
            (true, true) => {
                (a, b) = (&a[1..], &b[1..]);
                continue;
            }
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ => {}
        }
        // After it, but before any other that follows: `1.0^git1`.
        match (a.first(), b.first()) {
            (Some(b'^'), Some(b'^')) => {
                (a, b) = (&a[1..], &b[1..]);
                continue;
            }
            (Some(b'^'), None) => return Ordering::Greater,
            (None, Some(b'^')) => return Ordering::Less,
            (Some(b'^'), _) => return Ordering::Less,
            (_, Some(b'^')) => return Ordering::Greater,
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            _ => {}
        }
        let digits = a[0].is_ascii_digit();
        let run = |s: &[u8]| {
            let same = |c: &&u8| c.is_ascii_alphanumeric() && c.is_ascii_digit() == digits;
            s.iter().take_while(same).count()
        };
        let (first, second) = (&a[..run(a)], &b[..run(b)]);
        // Digits are newer than letters.
        if second.is_empty() {
            return if digits {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        let order = if digits {
            let bare = |s: &[u8]| s.iter().position(|c| *c != b'0').unwrap_or(s.len());
            let (x, y) = (&first[bare(first)..], &second[bare(second)..]);
            x.len().cmp(&y.len()).then(x.cmp(y))
        } else {
            first.cmp(second)
        };
        if order != Ordering::Equal {
            return order;
        }
        (a, b) = (&a[first.len()..], &b[second.len()..]);
    }
}

/// Where the databases are kept, from the root of the system: the newer place first.
pub(crate) const FOLDERS: [&str; 2] = ["usr/lib/sysimage/rpm/", "var/lib/rpm/"];
/// Their names, one by kind.
pub(crate) const NAMES: [&str; 3] = ["rpmdb.sqlite", "Packages.db", "Packages"];

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn unpacked(gz: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(gz)
            .read_to_end(&mut out)
            .unwrap();
        out
    }

    /// Three packages, installed by the real `rpm` in the two databases it still writes.
    fn sqlite_database() -> Vec<u8> {
        unpacked(include_bytes!("../tests/rpm/rpmdb.sqlite.gz"))
    }

    fn check(mut found: Vec<Package>) {
        found.sort_by(|a, b| a.name.cmp(&b.name));
        let told: Vec<String> = (found.iter())
            .map(|p| {
                let module = p.module.as_deref().unwrap_or("-");
                format!(
                    "{} {} {} {} {module}",
                    p.name, p.version, p.source.0, p.source.1
                )
            })
            .collect();
        assert_eq!(
            told,
            [
                "greeting 1:2.10-3.el9 greeting 1:2.10-3.el9 greeting:2",
                "greeting-libs 1:2.10-3.el9 greeting 1:2.10-3.el9 greeting:2",
                "tiny-tool 0.1~rc1-1 tiny-tool 0.1~rc1-1 -",
            ]
        );
        assert_eq!(found[0].files, ["usr/bin/greeting"]);
        assert_eq!(found[1].files.len(), 201);
        assert!(
            (found[1].files)
                .iter()
                .any(|f| f == "usr/share/greeting/a-file-of-the-library-number-200.txt")
        );
    }

    #[test]
    fn the_three_databases() {
        let database = sqlite_database();
        check(packages(&database, None).unwrap());
        check(
            packages(
                &unpacked(include_bytes!("../tests/rpm/Packages.db.gz")),
                None,
            )
            .unwrap(),
        );
        check(packages(&old(&sqlite(&database, &[]).unwrap()), None).unwrap());
        // What was changed since, in the log written ahead.
        let wal = unpacked(include_bytes!("../tests/rpm/rpmdb.sqlite-wal.gz"));
        let names = |wal: &[u8]| -> Vec<String> {
            let mut names: Vec<String> = (packages(&database, Some(wal)).unwrap().into_iter())
                .map(|p| p.name)
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&wal), ["greeting", "greeting-libs"]);
        // A change that was not finished is none.
        assert_eq!(names(&wal[..wal.len() - 1]).len(), 3);
    }

    /// The headers in a hash table of Berkeley DB, as RPM kept them before: only the pages
    /// that matter, those too large for one in pages of their own.
    fn old(headers: &[Vec<u8>]) -> Vec<u8> {
        const SIZE: usize = 4096;
        let mut pages = vec![vec![0u8; SIZE]; 2];
        pages[0][12..16].copy_from_slice(&0x0006_1561u32.to_le_bytes());
        pages[0][20..24].copy_from_slice(&(SIZE as u32).to_le_bytes());
        pages[1][25] = 13;
        let (mut end, mut items) = (SIZE, 0u16);
        let mut add = |bucket: &mut Vec<u8>, item: &[u8]| {
            end -= item.len();
            bucket[end..end + item.len()].copy_from_slice(item);
            let at = 26 + usize::from(items) * 2;
            bucket[at..at + 2].copy_from_slice(&(end as u16).to_le_bytes());
            items += 1;
            bucket[20..22].copy_from_slice(&items.to_le_bytes());
        };
        let mut bucket = pages[1].clone();
        // The number of the last package, under the key 0.
        add(&mut bucket, &[1, 0, 0, 0, 0]);
        add(&mut bucket, &[1, 3, 0, 0, 0]);
        for (n, header) in headers.iter().enumerate() {
            add(&mut bucket, &[1, n as u8 + 1, 0, 0, 0]);
            let mut value = vec![3, 0, 0, 0];
            value.extend((pages.len() as u32).to_le_bytes());
            value.extend((header.len() as u32).to_le_bytes());
            add(&mut bucket, &value);
            let parts: Vec<&[u8]> = header.chunks(SIZE - 26).collect();
            for (i, part) in parts.iter().enumerate() {
                let mut page = vec![0u8; SIZE];
                if i + 1 < parts.len() {
                    let next = pages.len() as u32 + 1;
                    page[16..20].copy_from_slice(&next.to_le_bytes());
                }
                page[22..24].copy_from_slice(&(part.len() as u16).to_le_bytes());
                page[25] = 7;
                page[26..26 + part.len()].copy_from_slice(part);
                pages.push(page);
            }
        }
        pages[1] = bucket;
        pages.concat()
    }

    /// Cut anywhere, or with any byte changed, a database is read or refused: never a
    /// panic, nor a loop without an end.
    #[test]
    fn a_database_nobody_vouches_for() {
        let sqlite_one = sqlite_database();
        let ndb_one = unpacked(include_bytes!("../tests/rpm/Packages.db.gz"));
        let old_one = old(&sqlite(&sqlite_one, &[]).unwrap());
        for whole in [&sqlite_one, &ndb_one, &old_one] {
            for cut in (0..whole.len()).step_by(997) {
                let _ = packages(&whole[..cut], None);
            }
            let mut changed = whole.clone();
            for at in (0..whole.len().min(20_000)).step_by(7) {
                let kept = changed[at];
                changed[at] = 0xff;
                let _ = packages(&changed, None);
                changed[at] = kept;
            }
        }
        assert!(packages(b"nothing known", None).is_err());
    }

    /// The cases of the tests of RPM itself.
    #[test]
    fn versions_as_rpm_compares_them() {
        let cases = [
            ("1.0", "1.0", 0),
            ("1.0", "2.0", -1),
            ("2.0.1a", "2.0.1", 1),
            ("5.5p2", "5.5p10", -1),
            ("10xyz", "10.1xyz", -1),
            ("xyz10", "xyz10.1", -1),
            ("xyz.4", "8", -1),
            ("5.5p2", "5.6p1", -1),
            ("6.0.rc1", "6.0", 1),
            ("10b2", "10a1", 1),
            ("10a2", "10b2", -1),
            ("1.0aa", "1.0a", 1),
            ("10.0001", "10.1", 0),
            ("10.0001", "10.0039", -1),
            ("4.999.9", "5.0", -1),
            ("20101121", "20101122", -1),
            ("2_0", "2.0", 0),
            ("a+", "a_", 0),
            ("+_", "_+", 0),
            ("1.0~rc1", "1.0", -1),
            ("1.0~rc1", "1.0~rc2", -1),
            ("1.0~rc1~git123", "1.0~rc1", -1),
            ("1.0^", "1.0", 1),
            ("1.0^git1", "1.0^git2", -1),
            ("1.0^20160101", "1.0.1", -1),
            ("1.0^20160101^git1", "1.0^20160102", -1),
            ("1.0~rc1^git1", "1.0~rc1", 1),
            ("1.0^git1~pre", "1.0^git1", -1),
            // With their epochs and their releases.
            ("1:3.0.7-24.el9", "0:3.5.0-1.el9", 1),
            ("3.0.7-24.el9", "0:3.0.7-24.el9", 0),
            ("3.0.7-24.el9", "3.0.7-24.el9_9.1", -1),
            ("3.0.7-24.el9", "3.0.7", 0),
        ];
        for (a, b, order) in cases {
            let order = order.cmp(&0);
            assert_eq!(compare(a, b), order, "{a} {b}");
            assert_eq!(compare(b, a), order.reverse(), "{b} {a}");
        }
    }

    #[test]
    fn a_manifest_in_place_of_a_database() {
        let found = manifest(
            "glibc\t2.38-21.azl3\t1\t2\tMicrosoft Corporation\t(none)\t3\tx86_64\t0\tglibc-2.38-21.azl3.src.rpm\nopenssl-libs\t3.3.7-9.azl3\t1\t2\tM\t(none)\t3\tx86_64\t1\topenssl-3.3.7-9.azl3.src.rpm\n",
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].version, "2.38-21.azl3");
        assert_eq!(found[1].version, "1:3.3.7-9.azl3");
        assert_eq!(
            found[1].source,
            ("openssl".to_owned(), "1:3.3.7-9.azl3".to_owned())
        );
    }
}
