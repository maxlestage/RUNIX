//! The projects of a Gradle build, of a solution of .NET and of a workspace of Dart. The
//! first two are described by programs or by files that name others: what cannot be read
//! for sure is an error, and every job then runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{Graph, Package, canonical, members, relative};

/// The files of `root` of these names, by their path from it: not through links, nor in
/// what tools write or copy there.
fn files(root: &Path, named: impl Fn(&str) -> bool) -> Result<Vec<String>, String> {
    const MOST: usize = 200_000;
    let (mut found, mut seen) = (Vec::new(), 0);
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            seen += 1;
            if seen > MOST {
                return Err("too many files to know its projects".into());
            }
            let (Ok(kind), name) = (entry.file_type(), entry.file_name()) else {
                continue;
            };
            let name = name.to_string_lossy();
            let written = ["node_modules", "target", "build", "bin", "obj"].contains(&&*name);
            if kind.is_dir() && !name.starts_with('.') && !written {
                folders.push(entry.path());
            } else if kind.is_file() && named(&name) {
                found.push(relative(root, &entry.path()));
            }
        }
    }
    found.sort();
    Ok(found)
}

fn read(root: &Path, file: &str) -> Result<String, String> {
    let bytes = fs::read(root.join(file)).map_err(|e| format!("{file}: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// Where `path`, said in the folder `from`, leads in the repository; none out of it.
fn resolved(from: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = from.split('/').filter(|p| !p.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn within(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// Adds projects: their name, their folder and what they depend on.
fn add(graph: &mut Graph, kind: &str, found: BTreeMap<String, (String, BTreeSet<String>)>) {
    let mut packages: Vec<Package> = found
        .into_iter()
        .map(|(name, (dir, deps))| Package {
            deps: deps.into_iter().filter(|d| *d != name).collect(),
            name,
            dir,
        })
        .collect();
    packages.sort_by(|a, b| a.dir.cmp(&b.dir));
    graph.packages.extend(packages);
    graph.kinds.push(kind.to_owned());
}

/// The paths a project of MSBuild names, with `/`: those of its `Include`, `Project`…
fn named_by(file: &str, text: &str) -> Result<Vec<(bool, String)>, String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(text.trim_start_matches('\u{feff}'));
    let mut out = Vec::new();
    loop {
        let event = reader.read_event().map_err(|e| format!("{file}: {e}"))?;
        let tag = match &event {
            Event::Start(tag) | Event::Empty(tag) => tag,
            Event::Eof => return Ok(out),
            _ => continue,
        };
        let element = tag.local_name().as_ref().to_owned();
        let reference = element == "ProjectReference";
        for attribute in tag.attributes() {
            let attribute = attribute.map_err(|e| format!("{file}: {e}"))?;
            let key = attribute.key.as_ref();
            if !["Include", "Project"].contains(&key) {
                continue;
            }
            let value = quick_xml::escape::unescape(&attribute.value)
                .map_err(|e| format!("{file}: {e}"))?;
            for path in value.split(';').map(str::trim).filter(|p| !p.is_empty()) {
                out.push((reference, path.replace('\\', "/")));
            }
        }
    }
}

/// The projects of .NET of a repository with a solution at its root, each named as its
/// file, and depending on those it references or takes files of.
pub(crate) fn dotnet(root: &Path, graph: &mut Graph) -> Result<(), String> {
    let solution = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.ends_with(".sln") || name.ends_with(".slnx")
        });
    if !solution {
        return Ok(());
    }
    let projects = files(root, |name| {
        [".csproj", ".fsproj", ".vbproj"]
            .iter()
            .any(|e| name.ends_with(e))
    })?;
    let mut found: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    let mut named: BTreeMap<String, String> = BTreeMap::new();
    for file in &projects {
        let stem = file.rsplit('/').next().unwrap_or(file);
        let stem = stem.rsplit_once('.').map_or(stem, |(stem, _)| stem);
        let dir = folder(file).to_owned();
        if let Some((_, (other, _))) = found
            .iter()
            .find(|(name, (d, _))| *name == stem || *d == dir)
        {
            return Err(format!(
                "{file} is not told apart from another project (of `{other}`): same name or same folder"
            ));
        }
        found.insert(stem.to_owned(), (dir, BTreeSet::new()));
        // Windows does not tell capitals apart, nor do those who write there.
        named.insert(file.to_lowercase(), stem.to_owned());
    }
    let dirs: Vec<(String, String)> = (found.iter())
        .map(|(name, (dir, _))| (name.clone(), dir.clone()))
        .collect();
    for file in &projects {
        let from = folder(file);
        let name = &named[&file.to_lowercase()];
        let mut deps = BTreeSet::new();
        for (reference, path) in named_by(file, &read(root, file)?)? {
            // `$(MSBuildThisFileDirectory)..\Core\Core.csproj`: the folder of the project.
            let path = ["$(MSBuildThisFileDirectory)", "$(MSBuildProjectDirectory)/"]
                .iter()
                .find_map(|own| path.strip_prefix(own))
                .unwrap_or(&path);
            if path.contains("$(") && (reference || path.contains("../")) {
                return Err(format!("{file}: `{path}` is only known to MSBuild"));
            }
            // As far as its first wildcard.
            let plain = path.split(['*', '?']).next().unwrap_or_default();
            let Some(place) = resolved(from, plain) else {
                continue;
            };
            if reference {
                let Some(other) = named.get(&place.to_lowercase()) else {
                    return Err(format!("{file}: no project at `{path}`"));
                };
                deps.insert(other.clone());
            } else if path.contains("../") {
                // Files of another project, compiled here too.
                let lower = place.to_lowercase();
                let theirs = |dir: &str| {
                    let dir = dir.to_lowercase();
                    within(&lower, &dir) || (plain.len() < path.len() && within(&dir, &lower))
                };
                deps.extend(
                    dirs.iter()
                        .filter(|(_, dir)| theirs(dir))
                        .map(|(n, _)| n.clone()),
                );
            }
        }
        // What is in its folder is compiled with it, the files of a project there too.
        deps.extend(
            (dirs.iter())
                .filter(|(_, dir)| within(dir, from))
                .map(|(n, _)| n.clone()),
        );
        if let Some((_, own)) = found.get_mut(name) {
            *own = deps;
        }
    }
    if !found.is_empty() {
        add(graph, "dotnet", found);
    }
    Ok(())
}

/// A text of Groovy or of Kotlin: its code, comments out, a text by the mark `\u{0}` and
/// its number, and these texts. The code within a text (`"${project(":core")}"`) is code.
fn code(text: &str) -> (String, Vec<String>) {
    let (mut out, mut texts) = (String::new(), Vec::new());
    scan(text, None, &mut out, &mut texts);
    (out, texts)
}

/// Reads code until its end, or the `}` that closes the one it is in: what is left.
fn scan<'a>(
    text: &'a str,
    within: Option<usize>,
    out: &mut String,
    texts: &mut Vec<String>,
) -> &'a str {
    /// As texts in texts.
    const DEEP: usize = 16;
    let (mut rest, mut braces) = (text, 0usize);
    while let Some(c) = rest.chars().next() {
        if let Some(after) = rest.strip_prefix("//") {
            rest = after.find('\n').map_or("", |at| &after[at..]);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, after)| after);
        } else if c == '"' || c == '\'' {
            let triple = c.to_string().repeat(3);
            let end = if rest.starts_with(&triple) {
                &*triple
            } else {
                &rest[..1]
            };
            let mut body = &rest[end.len()..];
            let (mut said, mut inside) = (String::new(), String::new());
            while !body.is_empty() && !body.starts_with(end) {
                let deep = within.unwrap_or(0) + 1;
                if let Some(code) = body.strip_prefix("${").filter(|_| c == '"' && deep < DEEP) {
                    said.push('$');
                    body = scan(code, Some(deep), &mut inside, texts);
                    continue;
                }
                let taken = if body.starts_with('\\') { 2 } else { 1 };
                let at = body
                    .char_indices()
                    .nth(taken)
                    .map_or(body.len(), |(at, _)| at);
                said.push_str(&body[..at]);
                body = &body[at..];
            }
            out.push_str(&format!("\u{0}{} ", texts.len()));
            texts.push(said);
            // On a line of its own: what it says is no argument of what is around it.
            if !inside.is_empty() {
                out.push_str(&format!("\n{inside}\n"));
            }
            rest = body.strip_prefix(end).unwrap_or("");
        } else {
            rest = &rest[c.len_utf8()..];
            match c {
                '{' => braces += 1,
                '}' if braces == 0 && within.is_some() => return rest,
                '}' => braces = braces.saturating_sub(1),
                _ => {}
            }
            out.push(c);
        }
    }
    rest
}

/// Where a word is in a text, not in a longer one: what follows it.
fn after<'a>(code: &'a str, word: &str) -> Vec<&'a str> {
    let inside = |c: char| c.is_alphanumeric() || c == '_';
    (code.match_indices(word))
        .filter(|(at, _)| !code[..*at].ends_with(inside))
        .map(|(at, _)| &code[at + word.len()..])
        .filter(|rest| !rest.starts_with(inside))
        .collect()
}

/// The texts of the arguments that start `rest`: none when one is not a text alone.
fn literals(rest: &str, texts: &[String]) -> Option<Vec<String>> {
    let trimmed = rest.trim_start_matches([' ', '\t']);
    let arguments = match trimmed.strip_prefix('(') {
        Some(inside) => inside.split_once(')')?.0,
        // Groovy does without parentheses, over lines that end with a comma.
        None => {
            let mut end = trimmed.len();
            for (at, _) in trimmed.match_indices('\n') {
                if !trimmed[..at].trim_end().ends_with(',') {
                    end = at;
                    break;
                }
            }
            trimmed[..end].split(';').next()?
        }
    };
    (arguments
        .split(',')
        .map(str::trim)
        .filter(|a| !a.is_empty()))
    .map(|argument| {
        let number = argument.strip_prefix('\u{0}')?;
        let text = texts.get(number.parse::<usize>().ok()?)?;
        (!text.contains('$')).then(|| text.clone())
    })
    .collect()
}

/// `:libs:my-core` as Kotlin and Groovy name it in `projects`: `libs.myCore`.
fn accessor(name: &str) -> String {
    let camel = |part: &str| {
        let mut words = part.split(['-', '_', '.']).filter(|w| !w.is_empty());
        let mut out = words.next().unwrap_or_default().to_owned();
        for word in words {
            let mut chars = word.chars();
            out.extend(chars.next().map(|c| c.to_ascii_uppercase()));
            out.push_str(chars.as_str());
        }
        out
    };
    name.split(':').map(camel).collect::<Vec<_>>().join(".")
}

/// The projects a script names.
fn projects_named(
    file: &str,
    script: &str,
    own: &str,
    all: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>, String> {
    let (code, texts) = code(script);
    let mut found = BTreeSet::new();
    // `:core`, or the task `:core:jar` of it: the longest that is a project.
    let known = |path: &str| -> Option<String> {
        let mut path = path;
        loop {
            if all.contains_key(path) {
                return Some(path.to_owned());
            }
            path = path.rsplit_once(':')?.0;
        }
    };
    for text in texts.iter().filter_map(|t| t.strip_prefix(':')) {
        found.extend(known(text));
    }
    // `project(":core")`, that the texts say; `project(path = ":core")`; or with a name.
    for rest in after(&code, "project") {
        let Some(inside) = rest.trim_start_matches([' ', '\t']).strip_prefix('(') else {
            continue;
        };
        let argument = inside.split([')', ',']).next().unwrap_or_default().trim();
        let argument = (argument.strip_prefix("path"))
            .map_or(argument, |a| a.trim_start_matches([' ', ':', '=']));
        let text = argument
            .strip_prefix('\u{0}')
            .and_then(|n| n.trim().parse::<usize>().ok());
        let text = text.and_then(|n| texts.get(n)).filter(|t| !t.contains('$'));
        let text = text.ok_or_else(|| format!("{file}: a project whose name is computed"))?;
        if !text.starts_with(':') {
            let path = [own, text]
                .iter()
                .filter(|p| !p.is_empty())
                .copied()
                .collect::<Vec<_>>();
            found.extend(known(&path.join(":")));
        }
    }
    // `projects.libs.myCore`
    for rest in after(&code, "projects") {
        let Some(rest) = rest.strip_prefix('.') else {
            continue;
        };
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'));
        let said = &rest[..end.unwrap_or(rest.len())];
        let of =
            |name: &&String| within(&said.replace('.', "/"), &accessor(name).replace('.', "/"));
        let longest = all.keys().filter(of).max_by_key(|name| name.len());
        let name = longest.ok_or_else(|| format!("{file}: no project for `projects.{said}`"))?;
        found.insert(name.clone());
    }
    Ok(found)
}

/// The projects of a Gradle build, that its settings include: named by their path without
/// its first `:` (`libs:core`), each depending on those its script names, on its parent
/// when that one has a script, and on those that the scripts of all of them name.
pub(crate) fn gradle(root: &Path, graph: &mut Graph) -> Result<(), String> {
    let settings = ["settings.gradle.kts", "settings.gradle"];
    let Some(settings) = settings.iter().find(|f| root.join(f).is_file()) else {
        return Ok(());
    };
    let (text, texts) = code(&read(root, settings)?);
    if text.contains("projectDir") {
        return Err(format!("{settings}: a project in a folder of another name"));
    }
    let mut all: BTreeMap<String, String> = BTreeMap::new();
    for rest in after(&text, "include") {
        let names = literals(rest, &texts)
            .ok_or_else(|| format!("{settings}: projects whose names are computed"))?;
        for name in names {
            let mut path = String::new();
            // `:libs:core` makes `:libs` too.
            for part in name.split([':', '/']).filter(|p| !p.is_empty()) {
                if !path.is_empty() {
                    path.push(':');
                }
                path.push_str(part);
                all.insert(path.clone(), path.replace(':', "/"));
            }
        }
    }
    if all.is_empty() {
        return Ok(());
    }
    // The script of a project: `build.gradle`, or `core.gradle` as some name it.
    let scripts = files(root, |name| {
        [".gradle", ".gradle.kts", ".kt", ".groovy"]
            .iter()
            .any(|e| name.ends_with(e))
    })?;
    let mut found: BTreeMap<String, (String, BTreeSet<String>)> = (all.iter())
        .map(|(name, dir)| (name.clone(), (dir.clone(), BTreeSet::new())))
        .collect();
    let mut common = BTreeSet::new();
    let mut scripted = BTreeSet::new();
    for file in &scripts {
        let script = file.ends_with(".gradle") || file.ends_with(".gradle.kts");
        let of = (all.iter()).find(|(_, dir)| script && *dir == folder(file));
        // What builds the build: its sources are those of every project.
        let build = ["buildSrc/", "build-logic/", "gradle/"]
            .iter()
            .any(|d| file.starts_with(d));
        if file == settings || (!script && !build) {
            continue;
        }
        let named = projects_named(file, &read(root, file)?, of.map_or("", |(n, _)| n), &all)?;
        match of.and_then(|(name, _)| Some((name, found.get_mut(name)?))) {
            Some((name, (_, deps))) => {
                scripted.insert(name.clone());
                deps.extend(named);
            }
            None => common.extend(named),
        }
    }
    for (name, (_, deps)) in &mut found {
        deps.extend(common.iter().cloned());
        let parent = name.rsplit_once(':').map(|(parent, _)| parent.to_owned());
        deps.extend(parent.filter(|p| scripted.contains(p)));
    }
    add(graph, "gradle", found);
    Ok(())
}

/// The members of a workspace of Dart (`workspace:` of its `pubspec.yaml`), by their name.
pub(crate) fn dart(root: &Path, graph: &mut Graph) -> Result<(), String> {
    let pubspec = |file: &str| -> Result<Value, String> {
        let text = read(root, file)?;
        serde_saphyr::from_str(&text).map_err(|e| {
            let said = e.to_string();
            format!("{file}: {}", said.lines().next().unwrap_or_default())
        })
    };
    if !root.join("pubspec.yaml").is_file() {
        return Ok(());
    }
    let croot = canonical(root);
    let listed = |spec: &Value| -> Vec<String> {
        let list = spec["workspace"].as_array().into_iter().flatten();
        list.filter_map(|p| p.as_str().map(|p| p.trim_start_matches("./").to_owned()))
            .collect()
    };
    // A member may have its own.
    let mut waiting: Vec<(PathBuf, Vec<String>)> =
        vec![(root.to_path_buf(), listed(&pubspec("pubspec.yaml")?))];
    let mut found: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    while let Some((at, patterns)) = waiting.pop() {
        for pattern in patterns {
            let dirs = match pattern.contains(['*', '?', '[', '{']) {
                true => members(&at, &[pattern], &[]),
                false => vec![at.join(pattern)],
            };
            for dir in dirs {
                let place = relative(&croot, &canonical(&dir));
                if !canonical(&dir).starts_with(&croot) {
                    return Err(format!(
                        "pubspec.yaml: {} is not in the repository",
                        dir.display()
                    ));
                }
                let file = format!("{place}/pubspec.yaml");
                // A pattern may take a folder that is no package.
                if !root.join(&file).is_file() && dir.is_dir() {
                    continue;
                }
                let spec = pubspec(&file)?;
                let name = spec["name"]
                    .as_str()
                    .ok_or_else(|| format!("{file}: no name"))?;
                let needs = ["dependencies", "dev_dependencies", "dependency_overrides"];
                let needs = needs.iter().filter_map(|key| spec[*key].as_object());
                let needs = needs.flat_map(|table| table.keys().cloned()).collect();
                if found.insert(name.to_owned(), (place, needs)).is_none() {
                    waiting.push((dir, listed(&spec)));
                }
            }
        }
    }
    if found.is_empty() {
        return Ok(());
    }
    let names: BTreeSet<String> = found.keys().cloned().collect();
    for (_, deps) in found.values_mut() {
        deps.retain(|d| names.contains(d));
    }
    add(graph, "dart", found);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_texts_and_the_code_of_a_script() {
        let (code, texts) = code(
            "a('x') // project(\":no\")\n/* 'y' */ b(\"\"\"z\"w\"\"\") \"in ${p(\":core\") { it }} out\" + 'it\\'s ${q}'",
        );
        assert_eq!(texts, ["x", "z\"w", ":core", "in $ out", "it\\'s ${q}"]);
        assert!(
            !code.contains("no") && code.contains("p(\u{0}2 )"),
            "{code:?}"
        );
    }

    #[test]
    fn a_project_is_named_in_many_ways() {
        let all: BTreeMap<String, String> = ["core", "libs", "libs:my-tool", "app", "app:sub"]
            .map(|n| (n.to_owned(), n.replace(':', "/")))
            .into();
        let of = |script: &str| projects_named("build.gradle", script, "app", &all);
        for (script, wanted) in [
            ("implementation project(':core')", "core"),
            (
                "implementation(project(path = \":libs:my-tool\", configuration = \"x\"))",
                "libs:my-tool",
            ),
            ("compileOnly project(path: ':core')", "core"),
            ("api(projects.libs.myTool)", "libs:my-tool"),
            (
                "api(projects.libs.myTool.dependencyProject)",
                "libs:my-tool",
            ),
            ("dependsOn(\":core:generate\")", "core"),
            ("project(\"sub\")", "app:sub"),
            ("from(\"${project(\":core\").projectDir}/api\")", "core"),
        ] {
            assert_eq!(of(script).unwrap(), [wanted.to_owned()].into(), "{script}");
        }
        for script in [
            "project(name)",
            "project(\":$name\")",
            "api(projects.unknown)",
        ] {
            assert!(of(script).is_err(), "{script}");
        }
        assert!(
            of("println(project.name); subprojects { }")
                .unwrap()
                .is_empty()
        );
    }
}
