//! `runix verify`: files checked against their provenance, with the public key of the
//! server that signed it, and nothing else: no server, no network, no account.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use runix_provenance::{Envelope, Expected, Given, Origin, Statement, check, keys};

use crate::Paint;

/// A file refused, or its provenance: not the same as a file that cannot be read (1).
const REFUSED: u8 = 5;

pub struct Asked {
    pub files: Vec<PathBuf>,
    pub provenance: PathBuf,
    pub key: PathBuf,
    pub source: String,
    pub tag: Option<String>,
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub builder: Option<String>,
    pub allow_origin: Vec<String>,
    pub json: bool,
}

/// The files of `paths`, those of a folder included, the provenance itself left out. A
/// folder that cannot be read is an error: what is in it was not checked.
fn files_of(paths: &[PathBuf], provenance: &Path) -> Result<Vec<PathBuf>, String> {
    let itself = provenance.canonicalize().ok();
    let mut out = Vec::new();
    let mut left: Vec<PathBuf> = paths.iter().rev().cloned().collect();
    while let Some(path) = left.pop() {
        let said = |e: std::io::Error| format!("{}: {e}", path.display());
        if path.is_dir() {
            let mut children = std::fs::read_dir(&path)
                .and_then(Iterator::collect::<Result<Vec<_>, _>>)
                .map_err(said)?;
            children.sort_by_key(std::fs::DirEntry::file_name);
            left.extend(children.iter().rev().map(std::fs::DirEntry::path));
        } else if path.canonicalize().map_err(said)? != *itself.as_deref().unwrap_or(Path::new(""))
        {
            out.push(path);
        }
    }
    Ok(out)
}

/// What was read, before it is judged.
struct Read {
    statement: Option<Statement>,
    given: Vec<Given>,
    /// Why the provenance itself does not hold.
    refused: Vec<String>,
}

fn read(asked: &Asked) -> Result<Read, String> {
    let text =
        |path: &Path| std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()));
    let keys = keys(&text(&asked.key)?).map_err(|e| format!("{}: {e}", asked.key.display()))?;
    let provenance = text(&asked.provenance)?;
    let mut given = Vec::new();
    for file in files_of(&asked.files, &asked.provenance)? {
        given.push(Given {
            sha256: runix_artifacts::sha256_of(&file)
                .map_err(|e| format!("{}: {e}", file.display()))?,
            name: file.display().to_string(),
        });
    }
    let (statement, refused) = match Envelope::read(&provenance).and_then(|e| e.open(&keys)) {
        Ok((statement, _)) => (Some(statement), Vec::new()),
        Err(e) => (None, vec![format!("{}: {e}", asked.provenance.display())]),
    };
    Ok(Read {
        statement,
        given,
        refused,
    })
}

pub fn verify(asked: &Asked, paint: &Paint) -> ExitCode {
    let mut origins = Vec::new();
    for name in &asked.allow_origin {
        match Origin::named(name) {
            Some(origin) => origins.push(origin),
            None => {
                eprintln!(
                    "{} --allow-origin {name}: unreferenced, caller or unresolved",
                    paint.err("✗")
                );
                return ExitCode::FAILURE;
            }
        }
    }
    let Read {
        statement,
        given,
        refused,
    } = match read(asked) {
        Ok(read) => read,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            return ExitCode::FAILURE;
        }
    };
    let expected = Expected {
        source: asked.source.clone(),
        tag: asked.tag.clone(),
        branch: asked.branch.clone(),
        commit: asked.commit.clone(),
        builder: asked.builder.clone(),
        origins,
    };
    let judged = match &statement {
        Some(statement) => check(statement, &given, &expected),
        None => Err(refused),
    };
    if asked.json {
        let files: Vec<_> = match &judged {
            Ok(names) => given
                .iter()
                .zip(names)
                .map(|(g, name)| {
                    serde_json::json!({ "file": g.name, "sha256": g.sha256, "name": name })
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        println!(
            "{:#}",
            serde_json::json!({
                "verified": judged.is_ok(),
                "files": files,
                "refused": judged.as_ref().err(),
                "provenance": statement,
            })
        );
    }
    let names = match judged {
        Ok(names) => names,
        Err(reasons) => {
            if !asked.json {
                for reason in &reasons {
                    eprintln!("{} {reason}", paint.err("✗"));
                }
            }
            return ExitCode::from(REFUSED);
        }
    };
    if let (Some(s), false) = (&statement, asked.json) {
        for (file, name) in given.iter().zip(&names) {
            println!("{} {} is {name}", paint.ok("✓"), file.name);
        }
        println!(
            "{} built from {}{}{}",
            paint.ok("✓"),
            s.repository(),
            s.reference()
                .map(|r| format!(" for {r}"))
                .unwrap_or_default(),
            s.commit()
                .map(|c| format!(" at {}", &c[..c.len().min(12)]))
                .unwrap_or_default(),
        );
        println!("{} by {}", paint.ok("✓"), s.builder());
        let mark = match s.origin() {
            Origin::Commit => paint.ok("✓"),
            _ => paint.wrap("33", "!"),
        };
        println!("{mark} {}", s.origin().says());
    }
    ExitCode::SUCCESS
}
