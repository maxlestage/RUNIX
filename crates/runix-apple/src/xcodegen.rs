//! A project described for XcodeGen (`project.yml`), which makes the Xcode project on the
//! Mac: its targets and its schemes, without having to make it.

use std::path::{Path, PathBuf};

use serde_json::Value as Json;

use crate::disk::{Disk, Found, plain, shown};
use crate::{Finding, Severity, finding};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Described {
    pub name: String,
    pub file: String,
    pub folder: PathBuf,
    pub configurations: Vec<String>,
    /// `(name, type)`.
    pub targets: Vec<(String, String)>,
    pub schemes: Vec<String>,
}

/// Reads a `project.yml`, `None` when it is not one of XcodeGen.
pub fn read(disk: &mut Disk, path: &Path, out: &mut Vec<Finding>) -> Option<Described> {
    let text = disk.text(path)?;
    let whole: Json = serde_saphyr::from_str(&text).ok()?;
    let name = whole.get("name")?.as_str()?.to_owned();
    let targets = whole.get("targets")?.as_object()?;
    // One thing at least only XcodeGen says.
    if !(targets.values()).any(|t| t.get("type").is_some() && t.get("platform").is_some()) {
        return None;
    }
    let file = shown(path);
    let folder = path.parent().unwrap_or(Path::new("")).to_owned();
    let names = |key: &str| -> Vec<String> {
        let of = whole.get(key).and_then(Json::as_object);
        of.into_iter().flatten().map(|(k, _)| k.clone()).collect()
    };
    let mut configurations = names("configs");
    if configurations.is_empty() {
        configurations = vec!["Debug".into(), "Release".into()];
    }
    let mut schemes = names("schemes");
    let line = |name: &str| {
        let key = |l: &str| l.trim().trim_matches('"').starts_with(&format!("{name}:"));
        text.lines().position(key).map_or(1, |n| n + 1)
    };
    // What templates, includes or variables complete is not told here.
    let whole_here = whole.get("include").is_none();
    for (name, target) in targets {
        if target.get("scheme").is_some() {
            schemes.push(name.clone());
        }
        let sources = match target.get("sources") {
            Some(Json::Array(all)) => all.iter().collect(),
            Some(one) => vec![one],
            None => Vec::new(),
        };
        for source in sources {
            let of = source.as_str().or_else(|| source.get("path")?.as_str());
            let optional = source
                .get("optional")
                .is_some_and(|o| o == &Json::Bool(true));
            let Some(of) = of.filter(|p| whole_here && !optional && !p.contains("${")) else {
                continue;
            };
            let Some(at) = plain(&folder.join(of)) else {
                continue;
            };
            let (severity, rule, message) = match disk.look(&at) {
                Found::No => (
                    Severity::High,
                    "missing-file",
                    format!("its sources `{of}` are not there: XcodeGen refuses the project"),
                ),
                Found::OtherCase(real) => (
                    Severity::Medium,
                    "letter-case",
                    format!("`{of}` is `{real}` on the disk: it is not found where capitals count"),
                ),
                _ => continue,
            };
            out.push(finding(rule, severity, &file, line(name), name, message));
        }
        let scheme = target.get("scheme").and_then(|s| s.get("testTargets"));
        for tested in scheme.and_then(Json::as_array).into_iter().flatten() {
            let of = tested.as_str().or_else(|| tested.get("name")?.as_str());
            if let Some(of) = of
                && whole_here
                && !of.contains(['/', '$'])
                && !targets.contains_key(of)
            {
                out.push(finding(
                    "scheme-target",
                    Severity::High,
                    &file,
                    line(name),
                    name,
                    format!("its scheme tests `{of}`, which is no target of the project"),
                ));
            }
        }
    }
    schemes.sort();
    schemes.dedup();
    let say = |target: &Json, key: &str| {
        let of = target.get(key).and_then(Json::as_str);
        of.unwrap_or_default().to_owned()
    };
    Some(Described {
        name,
        file,
        folder,
        configurations,
        targets: (targets.iter())
            .map(|(n, t)| (n.clone(), say(t, "type")))
            .collect(),
        schemes,
    })
}
