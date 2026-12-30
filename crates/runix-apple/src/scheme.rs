//! The schemes (`NAME.xcscheme`): what each builds, tests and archives, and with which
//! configuration; and the workspaces (`NAME.xcworkspace`): the projects they hold.

use std::path::{Path, PathBuf};

use crate::disk::{Disk, plain, shown};
use crate::plist::Wrong;
use crate::xml::{self, Element};

/// A scheme, read.
#[derive(Clone, Debug, PartialEq)]
pub struct Scheme {
    pub name: String,
    pub file: String,
    pub builds: Vec<Buildable>,
    pub tests: Vec<Buildable>,
    pub plans: Vec<(PathBuf, usize)>,
    /// `(action, configuration, line)`: `Test`, `Launch`, `Profile`, `Analyze`, `Archive`.
    pub configurations: Vec<(String, String, usize)>,
}

/// A target a scheme names.
#[derive(Clone, Debug, PartialEq)]
pub struct Buildable {
    pub id: String,
    pub name: String,
    pub project: Option<PathBuf>,
    pub line: usize,
}

/// A project or a folder a workspace holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub path: PathBuf,
    pub line: usize,
}

/// `container:App.xcodeproj`, from the folder of what holds the scheme.
fn contained(said: &str, folder: &Path) -> Option<PathBuf> {
    plain(&folder.join(said.strip_prefix("container:")?))
}

/// Reads a scheme, held by a project or a workspace in `folder`.
pub fn read(disk: &mut Disk, path: &Path, folder: &Path) -> Result<Scheme, Wrong> {
    let text = (disk.text(path)).ok_or((1, "it cannot be read".to_owned()))?;
    let root = xml::parse(&text)?;
    if root.name != "Scheme" {
        return Err((root.line, format!("`<{}>` is not a scheme", root.name)));
    }
    let references = |under: &Element| -> Vec<Buildable> {
        (under.all("BuildableReference").into_iter())
            .map(|b| Buildable {
                id: b
                    .attribute("BlueprintIdentifier")
                    .unwrap_or_default()
                    .into(),
                name: b.attribute("BlueprintName").unwrap_or_default().into(),
                project: b
                    .attribute("ReferencedContainer")
                    .and_then(|c| contained(c, folder)),
                line: b.line,
            })
            .collect()
    };
    let mut scheme = Scheme {
        name: (path.file_stem()).map_or(String::new(), |n| n.to_string_lossy().into_owned()),
        file: shown(path),
        builds: Vec::new(),
        tests: Vec::new(),
        plans: Vec::new(),
        configurations: Vec::new(),
    };
    for entry in root.all("BuildActionEntry") {
        scheme.builds.extend(references(entry));
    }
    for testable in root.all("TestableReference") {
        if testable.attribute("skipped") != Some("YES") {
            scheme.tests.extend(references(testable));
        }
    }
    for plan in root.all("TestPlanReference") {
        let path = (plan.attribute("reference")).and_then(|r| contained(r, folder));
        scheme.plans.extend(path.map(|p| (p, plan.line)));
    }
    for action in &root.children {
        if let Some(name) = action.attribute("buildConfiguration") {
            let of = action.name.trim_end_matches("Action").to_owned();
            scheme
                .configurations
                .push((of, name.to_owned(), action.line));
        }
    }
    Ok(scheme)
}

/// What a workspace holds.
pub fn workspace(disk: &mut Disk, path: &Path) -> Result<Vec<Held>, Wrong> {
    let file = path.join("contents.xcworkspacedata");
    let text = (disk.text(&file)).ok_or((1, "its contents are not there".to_owned()))?;
    let root = xml::parse(&text)?;
    let folder = path.parent().unwrap_or(Path::new(""));
    let mut out = Vec::new();
    held(&root, folder, folder, &mut out);
    Ok(out)
}

fn held(at: &Element, group: &Path, container: &Path, out: &mut Vec<Held>) {
    for child in &at.children {
        let said = child.attribute("location").unwrap_or_default();
        let here = match said.split_once(':') {
            Some(("group", rest)) => plain(&group.join(rest)),
            Some(("container", rest)) => plain(&container.join(rest)),
            _ => None,
        };
        match child.name.as_str() {
            "FileRef" => out.extend(here.map(|path| Held {
                path,
                line: child.line,
            })),
            "Group" => {
                if let Some(here) = here {
                    held(child, &here, container, out);
                }
            }
            _ => {}
        }
    }
}
