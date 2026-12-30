//! What a project takes from others: Swift packages and CocoaPods, and the manifest of a
//! Swift package (`Package.swift`), read without running it.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value as Json;
use sha1::{Digest, Sha1};

use crate::disk::{Disk, Found, plain, shown};
use crate::project::Project;
use crate::{Finding, Severity, finding};

/// A Swift package, as its manifest says it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Manifest {
    pub file: String,
    pub name: String,
    /// `6.0`, of its first line.
    pub tools: Option<String>,
    pub targets: Vec<Declared>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Declared {
    pub name: String,
    /// `target`, `executableTarget`, `testTarget`, `binaryTarget`, `macro`, `plugin`…
    pub kind: String,
    pub path: Option<String>,
    pub line: usize,
    /// It is made by the code of the manifest: its folder cannot be told.
    pub computed: bool,
}

/// The text of a manifest with its comments made of spaces, its texts kept.
fn uncommented(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let passed = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            rest.find("*/").map_or(rest.len(), |at| at + 2)
        } else {
            let kept = match rest.strip_prefix('"') {
                Some(inside) => (inside.find(['"', '\n'])).map_or(rest.len(), |at| at + 2),
                None => first.len_utf8(),
            };
            out.push_str(&rest[..kept]);
            rest = &rest[kept..];
            continue;
        };
        out.extend((rest[..passed].chars()).map(|c| if c == '\n' { '\n' } else { ' ' }));
        rest = &rest[passed..];
    }
    out
}

/// What is between the parenthesis opened just before and the one that closes it.
fn within(text: &str) -> &str {
    let (mut depth, mut quoted) = (0, false);
    for (at, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' => depth += 1,
            ')' | ']' if depth == 0 => return &text[..at],
            ')' | ']' => depth -= 1,
            _ => {}
        }
    }
    text
}

/// The text given for `label:`, at the first level.
fn given(arguments: &str, label: &str) -> Option<Result<String, ()>> {
    let (mut depth, mut quoted) = (0, false);
    for (at, c) in arguments.char_indices() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ if depth == 0 => {
                let after = arguments[at..].strip_prefix(label);
                let begins = arguments[..at]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric());
                let Some(value) = after.and_then(|a| a.trim_start().strip_prefix(':')) else {
                    continue;
                };
                if !begins {
                    continue;
                }
                let said = value.trim_start().strip_prefix('"').and_then(|v| {
                    let end = v.find('"')?;
                    let rest = v[end + 1..].trim_start();
                    let whole = rest.is_empty() || rest.starts_with(',');
                    (whole && !v[..end].contains('\\')).then(|| v[..end].to_owned())
                });
                return Some(said.ok_or(()));
            }
            _ => {}
        }
    }
    None
}

/// Reads a manifest.
pub fn manifest(text: &str, file: &str) -> Manifest {
    static TOOLS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^//\s*swift-tools-version\s*:?\s*([0-9.]+)").ok());
    static TARGET: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"\.\s*(target|executableTarget|testTarget|binaryTarget|macro|plugin|systemLibrary)\s*\(",
        )
        .ok()
    });
    static PACKAGE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\bPackage\s*\(").ok());
    let code = uncommented(text);
    let mut out = Manifest {
        file: file.to_owned(),
        tools: (TOOLS.as_ref())
            .and_then(|r| r.captures(text.lines().find(|l| !l.trim().is_empty())?))
            .map(|c| c[1].to_owned()),
        ..Manifest::default()
    };
    if let Some(found) = PACKAGE.as_ref().and_then(|r| r.find(&code))
        && let Some(Ok(name)) = given(within(&code[found.end()..]), "name")
    {
        out.name = name;
    }
    for found in TARGET.iter().flat_map(|r| r.captures_iter(&code)) {
        let (Some(whole), Some(kind)) = (found.get(0), found.get(1)) else {
            continue;
        };
        let arguments = within(&code[whole.end()..]);
        let Some(Ok(name)) = given(arguments, "name") else {
            continue;
        };
        let line = 1 + code[..whole.start()].matches('\n').count();
        // `.target(name: "x")` in the dependencies of another is no target of its own:
        // it is one name, within the parentheses of a target.
        let before = &code[..whole.start()];
        if in_dependencies(before) {
            continue;
        }
        let path = given(arguments, "path");
        out.targets.push(Declared {
            name,
            kind: kind.as_str().to_owned(),
            computed: matches!(path, Some(Err(()))) || given(arguments, "url").is_some(),
            path: path.and_then(Result::ok),
            line,
        });
    }
    out
}

/// What is written there is in a list of dependencies (`dependencies: [ …`).
fn in_dependencies(before: &str) -> bool {
    let mut depth = 0;
    for (at, c) in before.char_indices().rev() {
        match c {
            ')' | ']' => depth += 1,
            '(' | '[' if depth > 0 => depth -= 1,
            '[' => return before[..at].trim_end().ends_with("dependencies:"),
            '(' => return false,
            _ => {}
        }
    }
    false
}

/// Looks at a Swift package.
pub fn package(disk: &mut Disk, path: &Path, out: &mut Vec<Finding>) -> Option<Manifest> {
    let text = disk.text(path)?;
    let file = shown(path);
    let read = manifest(&text, &file);
    let folder = path.parent().unwrap_or(Path::new(""));
    if read.tools.is_none() {
        out.push(finding(
            "package-manifest",
            Severity::High,
            &file,
            1,
            &read.name,
            "its first line does not say its version of the tools (`// swift-tools-version: 6.0`): Swift refuses it"
                .into(),
        ));
    }
    let sources = |test: bool| -> &'static [&'static str] {
        if test {
            &["Tests", "Sources", "Source", "src", "srcs"]
        } else {
            &["Sources", "Source", "src", "srcs"]
        }
    };
    let ordinary = (read.targets.iter()).filter(|t| !t.kind.contains("test"));
    let alone = ordinary.count() == 1;
    for target in read.targets.iter().filter(|t| !t.computed) {
        let place = if target.name.contains('\\') {
            continue;
        } else {
            &target.name
        };
        let wrong = match &target.path {
            Some(at) => match plain(&folder.join(at)).map(|p| (disk.look(&p), p)) {
                Some((Found::No, _)) => Some((
                    Severity::High,
                    "package-target",
                    format!("its folder `{at}` is not there: the package is not built"),
                )),
                Some((Found::OtherCase(real), _)) => Some((
                    Severity::Medium,
                    "letter-case",
                    format!("`{at}` is `{real}` on the disk: it is not found where capitals count"),
                )),
                _ => None,
            },
            None if target.kind == "binaryTarget" => None,
            None => {
                let within = if target.kind == "plugin" {
                    &["Plugins"][..]
                } else {
                    sources(target.kind == "testTarget")
                };
                let there = (within.iter()).any(|s| disk.is_there(&folder.join(s).join(place)));
                // The code of a package of one target may be in `Sources` itself.
                let bare = alone && target.kind != "testTarget" && {
                    (sources(false).iter()).any(|s| {
                        disk.names(&folder.join(s)).is_some_and(|n| {
                            n.iter().any(|n| n.ends_with(".swift") || n.ends_with(".c"))
                        })
                    })
                };
                (!there && !bare).then(|| {
                    (
                        Severity::High,
                        "package-target",
                        format!(
                            "its folder `{}/{place}` is not there: the package is not built",
                            within[0]
                        ),
                    )
                })
            }
        };
        if let Some((severity, rule, message)) = wrong {
            out.push(finding(rule, severity, &file, target.line, place, message));
        }
    }
    Some(read)
}

/// Where the exact versions of the packages of a project or a workspace are kept.
pub fn resolved_of(holder: &Path) -> PathBuf {
    let inside = if holder.extension().is_some_and(|e| e == "xcodeproj") {
        holder.join("project.xcworkspace")
    } else {
        holder.to_owned()
    };
    inside.join("xcshareddata/swiftpm/Package.resolved")
}

fn address(url: &str) -> String {
    let url = url.trim().trim_end_matches('/').to_lowercase();
    let url = url.strip_suffix(".git").unwrap_or(&url);
    let url = url.split("://").last().unwrap_or(url);
    url.trim_start_matches("git@").replace(':', "/")
}

/// Looks at the Swift packages of a project; `workspaces`: those that hold it.
pub fn of_project(
    disk: &mut Disk,
    project: &Project,
    workspaces: &[PathBuf],
    ignored: &dyn Fn(&Path) -> bool,
    out: &mut Vec<Finding>,
) {
    for package in &project.packages {
        if let Some(folder) = &package.folder {
            if disk.look(&folder.join("Package.swift")) == Found::No && !ignored(folder) {
                out.push(finding(
                    "package-missing",
                    Severity::High,
                    &project.file,
                    package.line,
                    &project.name,
                    format!(
                        "the Swift package `{}` is not there: the project is not built",
                        package.from
                    ),
                ));
            }
        } else if package.rule.as_deref() == Some("branch") {
            out.push(finding(
                "package-branch",
                Severity::Medium,
                &project.file,
                package.line,
                &project.name,
                format!(
                    "`{}` follows a branch: what is built changes with it, on nobody's decision",
                    package.from
                ),
            ));
        }
    }
    let far: Vec<_> = (project.packages.iter())
        .filter(|p| p.folder.is_none() && p.rule.is_some())
        .collect();
    let Some(first) = far.first() else { return };
    let kept: Vec<PathBuf> = (std::iter::once(&project.path).chain(workspaces))
        .map(|p| resolved_of(p))
        .filter(|p| disk.is_there(p))
        .collect();
    if kept.is_empty() {
        out.push(finding(
            "package-lock",
            Severity::Medium,
            &project.file,
            first.line,
            &project.name,
            "no Package.resolved is with it: each build may take other versions of its Swift packages"
                .into(),
        ));
        return;
    }
    for file in kept {
        let name = shown(&file);
        let read: Option<Json> = (disk.read(&file)).and_then(|b| serde_json::from_slice(&b).ok());
        let Some(read) = read else {
            out.push(finding(
                "package-lock",
                Severity::High,
                &name,
                1,
                &project.name,
                "it is not JSON: Xcode refuses it".into(),
            ));
            continue;
        };
        let pins = read
            .get("pins")
            .or_else(|| read.get("object")?.get("pins"))
            .and_then(Json::as_array);
        let pinned: Vec<String> = (pins.into_iter().flatten())
            .filter_map(|p| {
                p.get("location")
                    .or_else(|| p.get("repositoryURL"))?
                    .as_str()
            })
            .map(address)
            .collect();
        for package in &far {
            // A registry (`scope.name`) has no address.
            if package.from.contains('/') && !pinned.contains(&address(&package.from)) {
                out.push(finding(
                    "package-lock",
                    Severity::Medium,
                    &project.file,
                    package.line,
                    &project.name,
                    format!("`{}` has no version in {name}", package.from),
                ));
            }
        }
    }
}

/// Looks at the pods of a folder that has a `Podfile`.
pub fn pods(disk: &mut Disk, podfile: &Path, out: &mut Vec<Finding>) {
    let Some(bytes) = disk.read(podfile) else {
        return;
    };
    let lock = podfile.with_file_name("Podfile.lock");
    let file = shown(podfile);
    let Some(text) = disk.text(&lock) else {
        out.push(finding(
            "pods-lock",
            Severity::Medium,
            &file,
            1,
            "",
            "no Podfile.lock is with it: each `pod install` may take other versions".into(),
        ));
        return;
    };
    let said = (text.lines().enumerate())
        .find_map(|(n, l)| Some((n + 1, l.strip_prefix("PODFILE CHECKSUM:")?.trim())));
    let found: String = (Sha1::digest(&bytes).iter())
        .map(|b| format!("{b:02x}"))
        .collect();
    if let Some((line, said)) = said
        && said != found
        // With the ends of lines of Windows, or not.
        && !bytes.contains(&b'\r')
    {
        out.push(finding(
            "pods-lock",
            Severity::Medium,
            &shown(&lock),
            line,
            "",
            "the Podfile changed since: `pod install --deployment` refuses it".into(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_is_read_without_running_it() {
        let read = manifest(
            r#"// swift-tools-version:5.9
import PackageDescription
let package = Package(
    name: "Kit", // .target(name: "Not")
    products: [.library(name: "Kit", targets: ["Kit"])],
    targets: [
        .target(name: "Kit", dependencies: [.target(name: "Core"), "Other"], path: "code/Kit"),
        .testTarget(
            name: "KitTests",
            dependencies: [.product(name: "X", package: "x")]
        ),
        .binaryTarget(name: "Bin", url: "https://example.org/a.zip", checksum: "0"),
        .target(name: "Made", path: base + "/x"),
    ]
)
"#,
            "Package.swift",
        );
        assert_eq!(
            (read.name.as_str(), read.tools.as_deref()),
            ("Kit", Some("5.9"))
        );
        let of: Vec<_> = (read.targets.iter())
            .map(|t| (t.name.as_str(), t.line, t.path.as_deref(), t.computed))
            .collect();
        assert_eq!(
            of,
            [
                ("Kit", 7, Some("code/Kit"), false),
                ("KitTests", 8, None, false),
                ("Bin", 12, None, true),
                ("Made", 13, None, true),
            ]
        );
    }

    #[test]
    fn an_address_is_the_same_in_each_of_its_forms() {
        let same = address("https://github.com/A/b.git");
        assert_eq!(same, address("git@github.com:a/B"));
        assert_eq!(same, "github.com/a/b");
    }
}
