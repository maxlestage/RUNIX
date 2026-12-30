//! An Xcode project (`NAME.xcodeproj/project.pbxproj`): its targets, their files, their
//! configurations with their settings, and what they need.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::disk::{Disk, plain, shown};
use crate::plist::{self, Value};
use crate::settings::{SOURCE, Settings};

/// A project, read.
#[derive(Debug)]
pub struct Project {
    /// `ios/App.xcodeproj`, and its file of text.
    pub path: PathBuf,
    pub file: String,
    pub name: String,
    /// The folder its paths start from.
    pub folder: PathBuf,
    pub configurations: Vec<String>,
    pub targets: Vec<Target>,
    pub references: Vec<Reference>,
    pub packages: Vec<Package>,
    /// The scripts its targets run while they are built, and the files they say they make.
    pub scripts: String,
    /// The language it is written in.
    pub language: Option<String>,
    /// What an object names that is not in the project.
    pub dangling: Vec<Dangling>,
}

#[derive(Debug)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub line: usize,
    /// `application`, `framework`, `bundle.unit-test`… (none for an aggregate target).
    pub kind: Option<String>,
    pub configurations: Vec<Configuration>,
    /// The code it compiles, and what it takes as resources.
    pub sources: Vec<PathBuf>,
    pub resources: Vec<PathBuf>,
    /// The files it compiles twice.
    pub twice: Vec<(PathBuf, usize)>,
    /// The targets of this project it needs, and those it carries in it.
    pub needs: BTreeSet<String>,
    pub carries: BTreeSet<String>,
    /// The products of Swift packages it links.
    pub products: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Configuration {
    pub name: String,
    pub settings: Settings,
}

/// A file or a folder the project names.
#[derive(Clone, Debug)]
pub struct Reference {
    pub path: PathBuf,
    pub line: usize,
    /// The targets that take it; nobody needs it otherwise.
    pub used: BTreeSet<String>,
    /// An `.xcconfig` a configuration is based on.
    pub settings: bool,
}

/// A Swift package the project takes.
#[derive(Clone, Debug)]
pub struct Package {
    /// Its address, or its folder.
    pub from: String,
    /// `None` for a folder.
    pub rule: Option<String>,
    pub line: usize,
    /// The folder, from the root looked at.
    pub folder: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Dangling {
    pub line: usize,
    pub message: String,
    /// Something is not built for it.
    pub built: bool,
}

impl Target {
    /// Something a person opens or installs: an application, an extension of one…
    pub fn is_app(&self) -> bool {
        (self.kind.as_deref()).is_some_and(|k| k == "application" || k.starts_with("application."))
    }

    pub fn is_extension(&self) -> bool {
        (self.kind.as_deref()).is_some_and(|k| {
            k.contains("app-extension") || k.contains("extensionkit") || k == "watchkit2-extension"
        })
    }

    pub fn is_test(&self) -> bool {
        (self.kind.as_deref()).is_some_and(|k| k.contains("test"))
    }

    pub fn is_ui_test(&self) -> bool {
        self.kind.as_deref() == Some("bundle.ui-testing")
    }

    pub fn configuration(&self, name: &str) -> Option<&Configuration> {
        self.configurations.iter().find(|c| c.name == name)
    }
}

/// The objects of a project, by their identifier.
struct Objects<'a> {
    all: HashMap<&'a str, (usize, &'a Value)>,
}

impl<'a> Objects<'a> {
    fn get(&self, id: &str) -> Option<&'a Value> {
        self.all.get(id).map(|(_, v)| *v)
    }

    fn line(&self, id: &str) -> usize {
        self.all.get(id).map_or(1, |(line, _)| *line)
    }

    /// The object a key names.
    fn of(&self, value: &'a Value, key: &str) -> Option<(&'a str, &'a Value)> {
        let id = value.say(key)?;
        self.get(id).map(|v| (id, v))
    }
}

fn isa(value: &Value) -> &str {
    value.say("isa").unwrap_or_default()
}

/// The identifiers a list names.
fn ids<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = (&'a str, usize)> {
    let items = value.get(key).map(Value::items).unwrap_or_default();
    items.iter().filter_map(|v| Some((v.text()?, v.line)))
}

/// Reads a project; the line where it cannot be, and why.
pub fn read(disk: &mut Disk, path: &Path) -> Result<Project, plist::Wrong> {
    let file = path.join("project.pbxproj");
    let bytes = (disk.read(&file)).ok_or((1, "its project.pbxproj is not there".to_owned()))?;
    let whole = plist::parse(&bytes)?;
    let Some(objects) = whole.get("objects") else {
        return Err((1, "it has no objects".into()));
    };
    let objects = Objects {
        all: (objects.entries().iter())
            .map(|e| (e.key.as_str(), (e.line, &e.value)))
            .collect(),
    };
    let Some((_, root)) = objects.of(&whole, "rootObject") else {
        return Err((1, "its root object is not in it".into()));
    };
    let folder = path.parent().unwrap_or(Path::new("")).to_owned();
    let folder = (root.say("projectDirPath"))
        .filter(|d| !d.is_empty())
        .and_then(|d| plain(&folder.join(d)))
        .unwrap_or(folder);
    let name = path
        .file_stem()
        .map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let mut project = Project {
        path: path.to_owned(),
        file: shown(&file),
        name,
        folder,
        configurations: Vec::new(),
        targets: Vec::new(),
        references: Vec::new(),
        packages: Vec::new(),
        scripts: String::new(),
        language: root.say("developmentRegion").map(str::to_owned),
        dangling: Vec::new(),
    };
    for (_, value) in objects.all.values() {
        if isa(value) == "PBXShellScriptBuildPhase" {
            project.scripts += value.say("shellScript").unwrap_or_default();
            let made = value.get("outputPaths").map(Value::items);
            for made in made.unwrap_or_default().iter().filter_map(Value::text) {
                project.scripts.push('\n');
                project.scripts += made;
            }
            project.scripts.push('\n');
        }
    }
    // Where each file is, from the folders of the project that hold it.
    let mut places: HashMap<&str, Option<PathBuf>> = HashMap::new();
    if let Some(group) = root.say("mainGroup") {
        place(&objects, &mut project, group, &mut places);
    }
    if let Some((id, _)) = objects.of(root, "productRefGroup")
        && !places.contains_key(id)
    {
        place(&objects, &mut project, id, &mut places);
    }
    configurations_of(&objects, root).for_each(|(_, name)| project.configurations.push(name));
    for (key, value) in objects.all.values().map(|(l, v)| (*l, *v)) {
        package(&mut project, key, value);
    }
    project.packages.sort_by_key(|p| p.line);
    let mut used: HashMap<PathBuf, BTreeSet<String>> = HashMap::new();
    let mut based: Vec<(PathBuf, usize)> = Vec::new();
    for (id, line) in ids(root, "targets") {
        let Some(value) = objects.get(id) else {
            project.dangling.push(Dangling {
                line,
                message: format!("the project lists the target {id}, which is not in it"),
                built: true,
            });
            continue;
        };
        let mut target = target(&objects, &mut project, disk, id, value, &places, &mut used);
        settings(
            &objects,
            &project,
            disk,
            root,
            value,
            &mut target,
            &places,
            &mut based,
        );
        project.targets.push(target);
    }
    // The files it names, each once.
    let mut seen = HashSet::new();
    let mut references: Vec<(&str, &PathBuf)> = (places.iter())
        .filter_map(|(id, p)| Some((*id, p.as_ref()?)))
        .collect();
    references.sort_by_key(|(id, _)| objects.line(id));
    for (id, path) in references {
        let Some(value) = objects.get(id) else {
            continue;
        };
        let is_file = matches!(
            isa(value),
            "PBXFileReference" | "PBXFileSystemSynchronizedRootGroup" | "XCVersionGroup"
        );
        if is_file && seen.insert(path.clone()) {
            project.references.push(Reference {
                path: path.clone(),
                line: objects.line(id),
                used: used.remove(path).unwrap_or_default(),
                settings: based.iter().any(|(p, _)| p == path),
            });
        }
    }
    Ok(project)
}

/// Where each object of a group is, the groups in it followed.
fn place<'a>(
    objects: &Objects<'a>,
    project: &mut Project,
    group: &'a str,
    places: &mut HashMap<&'a str, Option<PathBuf>>,
) {
    let mut next = vec![(group, Some(project.folder.clone()), 0)];
    while let Some((id, within, line)) = next.pop() {
        let Some(value) = objects.get(id) else {
            project.dangling.push(Dangling {
                line,
                message: format!("a group lists {id}, which is not in the project"),
                built: false,
            });
            continue;
        };
        if places.contains_key(id) {
            continue;
        }
        let base = match value.say("sourceTree") {
            Some("<group>") | None => within,
            Some("SOURCE_ROOT" | "SRCROOT") => Some(project.folder.clone()),
            // What is built, of Xcode, of the SDK, or anywhere on one machine.
            _ => None,
        };
        let path = value.say("path").unwrap_or_default();
        // With a variable, it is where the machine says.
        let here = (base.filter(|_| !path.contains('$'))).and_then(|base| plain(&base.join(path)));
        // A group of the translations of a file is not a folder, but holds its files.
        places.insert(id, here.clone());
        for (child, line) in ids(value, "children") {
            next.push((child, here.clone(), line));
        }
    }
}

fn configurations_of<'a>(
    objects: &Objects<'a>,
    of: &'a Value,
) -> impl Iterator<Item = (&'a Value, String)> {
    let list = objects.of(of, "buildConfigurationList").map(|(_, v)| v);
    let all: Vec<_> = (list.into_iter())
        .flat_map(|list| ids(list, "buildConfigurations"))
        .filter_map(|(id, _)| objects.get(id))
        .filter_map(|v| Some((v, v.say("name")?.to_owned())))
        .collect();
    all.into_iter()
}

fn package(project: &mut Project, line: usize, value: &Value) {
    match isa(value) {
        "XCRemoteSwiftPackageReference" => {
            let rule = value.get("requirement");
            let kind = rule.and_then(|r| r.say("kind")).unwrap_or_default();
            project.packages.push(Package {
                from: value
                    .say("repositoryURL")
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
                rule: Some(kind.to_owned()),
                line,
                folder: None,
            });
        }
        "XCLocalSwiftPackageReference" => {
            let from = value.say("relativePath").unwrap_or_default();
            project.packages.push(Package {
                from: from.to_owned(),
                rule: None,
                line,
                folder: plain(&project.folder.join(from)),
            });
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn target<'a>(
    objects: &Objects<'a>,
    project: &mut Project,
    disk: &mut Disk,
    id: &str,
    value: &'a Value,
    places: &HashMap<&'a str, Option<PathBuf>>,
    used: &mut HashMap<PathBuf, BTreeSet<String>>,
) -> Target {
    let name = value.say("name").unwrap_or(id).to_owned();
    let kind = value
        .say("productType")
        .map(|k| k.trim_start_matches("com.apple.product-type.").to_owned());
    let mut target = Target {
        id: id.to_owned(),
        name,
        line: objects.line(id),
        kind,
        configurations: Vec::new(),
        sources: Vec::new(),
        resources: Vec::new(),
        twice: Vec::new(),
        needs: BTreeSet::new(),
        carries: BTreeSet::new(),
        products: Vec::new(),
    };
    let mut takes = |path: &Path| {
        let of = used.entry(path.to_owned()).or_default();
        of.insert(target.name.clone());
    };
    // The folders whose files are all of the target, but those it says.
    for (group, line) in ids(value, "fileSystemSynchronizedGroups") {
        let Some(folder) = places.get(group).cloned().flatten() else {
            if objects.get(group).is_none() {
                project.dangling.push(Dangling {
                    line,
                    message: format!(
                        "the target {} takes the folder {group}, which is not in the project",
                        target.name
                    ),
                    built: true,
                });
            }
            continue;
        };
        takes(&folder);
        let mut not: HashSet<PathBuf> = HashSet::new();
        for (set, _) in objects
            .get(group)
            .into_iter()
            .flat_map(|g| ids(g, "exceptions"))
        {
            if let Some(set) = objects.get(set).filter(|s| s.say("target") == Some(id)) {
                not.extend(ids(set, "membershipExceptions").map(|(p, _)| folder.join(p)));
            }
        }
        for file in disk.under(&folder) {
            if file.ancestors().any(|a| not.contains(a)) {
                continue;
            }
            // What is in a catalog or a bundle is of it.
            let whole = (file.ancestors().skip(1))
                .take_while(|a| *a != folder)
                .filter(|a| a.extension().is_some_and(|e| e != "lproj"))
                .last()
                .map(Path::to_owned);
            let taken = whole.unwrap_or(file);
            let list = if is_code(&taken) {
                &mut target.sources
            } else {
                &mut target.resources
            };
            if list.last() != Some(&taken) {
                list.push(taken);
            }
        }
    }
    for (phase, line) in ids(value, "buildPhases") {
        let Some(phase) = objects.get(phase) else {
            project.dangling.push(Dangling {
                line,
                message: format!(
                    "the target {} has the build phase {phase}, which is not in the project",
                    target.name
                ),
                built: true,
            });
            continue;
        };
        let kind = isa(phase);
        for (file, line) in ids(phase, "files") {
            let Some(built) = objects.get(file) else {
                project.dangling.push(Dangling {
                    line,
                    message: format!(
                        "the target {} builds {file}, which is not in the project",
                        target.name
                    ),
                    built: true,
                });
                continue;
            };
            let Some(of) = built.say("fileRef") else {
                continue;
            };
            let Some(reference) = objects.get(of) else {
                project.dangling.push(Dangling {
                    line: objects.line(file),
                    message: format!(
                        "the target {} builds the file {of}, which is not in the project",
                        target.name
                    ),
                    built: true,
                });
                continue;
            };
            // The file, or the translations of it.
            let mut paths = Vec::new();
            if isa(reference) == "PBXVariantGroup" {
                paths.extend(ids(reference, "children").filter_map(|(c, _)| places.get(c)));
            } else {
                paths.extend(places.get(of));
            }
            let paths: Vec<PathBuf> = paths.into_iter().flatten().cloned().collect();
            for path in &paths {
                takes(path);
            }
            match kind {
                "PBXSourcesBuildPhase" => {
                    for path in paths {
                        if target.sources.contains(&path) {
                            target.twice.push((path, line));
                        } else {
                            target.sources.push(path);
                        }
                    }
                }
                "PBXResourcesBuildPhase" => target.resources.extend(paths),
                // The product of another target, put in this one.
                "PBXCopyFilesBuildPhase" => {
                    let carried = (objects.all.values()).find(|(_, v)| {
                        isa(v) == "PBXNativeTarget" && v.say("productReference") == Some(of)
                    });
                    target
                        .carries
                        .extend(carried.and_then(|(_, v)| v.say("name").map(str::to_owned)));
                }
                _ => {}
            }
        }
    }
    for (dependency, line) in ids(value, "dependencies") {
        let Some(dependency) = objects.get(dependency) else {
            project.dangling.push(Dangling {
                line,
                message: format!(
                    "the target {} needs {dependency}, which is not in the project",
                    target.name
                ),
                built: true,
            });
            continue;
        };
        let of = dependency.say("target");
        match of.map(|id| (id, objects.get(id))) {
            Some((_, Some(of))) => {
                target.needs.extend(of.say("name").map(str::to_owned));
            }
            Some((id, None)) => project.dangling.push(Dangling {
                line: dependency.line,
                message: format!(
                    "the target {} needs the target {id}, which is not in the project",
                    target.name
                ),
                built: true,
            }),
            None => {}
        }
    }
    for (product, _) in ids(value, "packageProductDependencies") {
        let product = objects.get(product).and_then(|p| p.say("productName"));
        target.products.extend(product.map(str::to_owned));
    }
    target
}

/// What is compiled, by the name of the file.
fn is_code(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        [
            "swift",
            "m",
            "mm",
            "c",
            "cc",
            "cpp",
            "s",
            "metal",
            "xcdatamodeld",
            "intentdefinition",
        ]
        .contains(&&*e.to_string_lossy())
    })
}

#[allow(clippy::too_many_arguments)]
fn settings<'a>(
    objects: &Objects<'a>,
    project: &Project,
    disk: &mut Disk,
    root: &'a Value,
    value: &'a Value,
    target: &mut Target,
    places: &HashMap<&'a str, Option<PathBuf>>,
    based: &mut Vec<(PathBuf, usize)>,
) {
    let of_project: HashMap<String, &Value> = configurations_of(objects, root)
        .map(|(v, name)| (name, v))
        .collect();
    let mut file = |settings: &mut Settings, disk: &mut Disk, of: &'a Value| {
        // A file, or one in a folder Xcode follows by itself.
        let path = match of.say("baseConfigurationReference") {
            Some(id) => places.get(id).cloned().flatten(),
            None => {
                let anchor = of.say("baseConfigurationReferenceAnchor");
                let folder = anchor.and_then(|id| places.get(id).cloned().flatten());
                (folder.zip(of.say("baseConfigurationReferenceRelativePath")))
                    .map(|(folder, name)| folder.join(name))
            }
        };
        match path {
            Some(path) => {
                based.push((path.clone(), of.line));
                settings.file(disk, &path);
            }
            None => {
                settings.partial |= of.say("baseConfigurationReference").is_some()
                    || of.say("baseConfigurationReferenceAnchor").is_some();
            }
        }
    };
    for (of_target, name) in configurations_of(objects, value) {
        let mut settings = Settings::default();
        for (key, given) in [
            ("TARGET_NAME", target.name.as_str()),
            ("TARGETNAME", target.name.as_str()),
            ("PRODUCT_NAME", target.name.as_str()),
            ("PROJECT_NAME", project.name.as_str()),
            ("CONFIGURATION", name.as_str()),
            ("SRCROOT", SOURCE),
            ("SOURCE_ROOT", SOURCE),
            ("PROJECT_DIR", SOURCE),
        ] {
            settings.give(key, given);
        }
        if let Some(of) = of_project.get(&name) {
            file(&mut settings, disk, of);
            settings.written(of.get("buildSettings"), &project.file);
        }
        file(&mut settings, disk, of_target);
        settings.written(of_target.get("buildSettings"), &project.file);
        target.configurations.push(Configuration { name, settings });
    }
}
