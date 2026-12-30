//! The project of a simulated job, really read: what its Apple tools are asked for is
//! checked against it (its projects, schemes, targets, files, signing), so a simulated
//! Mac refuses what a real one would refuse for them. Nothing of the project is run.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use regex::Regex;
use runix_apple::disk::{plain, shown};
use runix_apple::plist;
use runix_apple::project::{Project, Target};
use runix_apple::settings::known;
use runix_apple::{Finding, Scan, Severity};

use crate::mac::Ran;

/// A command of a script, without what it is piped to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub text: String,
    /// What follows does not mind that it fails (`… || true`).
    pub forgiven: bool,
}

/// The commands of a script, one after the other.
pub fn commands(script: &str) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    let mut text = String::new();
    let mut quote = None;
    // After a `|` or a `||`: what is written is not a command of its own to look at.
    let mut passed = false;
    let mut chars = script.chars().peekable();
    let mut ends = |text: &mut String, forgiven: bool| {
        let one = std::mem::take(text);
        let one = one.trim();
        if !one.is_empty() && !one.starts_with('#') {
            out.push(Part {
                text: one.to_owned(),
                forgiven,
            });
        }
    };
    while let Some(c) = chars.next() {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() {
            match c {
                '\'' | '"' => quote = Some(c),
                '\\' if chars.peek() == Some(&'\n') => {
                    chars.next();
                    text.push(' ');
                    continue;
                }
                '\n' | ';' => {
                    if !passed {
                        ends(&mut text, false);
                    }
                    text.clear();
                    passed = false;
                    continue;
                }
                '&' if chars.peek() == Some(&'&') => {
                    chars.next();
                    if !passed {
                        ends(&mut text, false);
                    }
                    text.clear();
                    passed = false;
                    continue;
                }
                '|' => {
                    let or = chars.peek() == Some(&'|');
                    if or {
                        chars.next();
                    }
                    if !passed {
                        ends(&mut text, or);
                    }
                    text.clear();
                    passed = true;
                    continue;
                }
                _ => {}
            }
        }
        text.push(c);
    }
    if !passed {
        ends(&mut text, false);
    }
    out
}

/// Whether a command may make or change the project: what is said of it afterwards is not
/// certain any more.
pub fn changes(words: &[String]) -> bool {
    const QUIET: [&str; 26] = [
        "echo",
        "printf",
        "true",
        "set",
        "export",
        "pwd",
        "ls",
        "cat",
        "mkdir",
        "cd",
        "env",
        "sw_vers",
        "uname",
        "which",
        "sleep",
        "xcode-select",
        "xcrun",
        "xcodebuild",
        "swift",
        "codesign",
        "security",
        "brew",
        "gem",
        "swiftlint",
        "date",
        "defaults",
    ];
    let first = words.iter().find(|w| *w != "sudo" && !assigned(w));
    first.is_some_and(|w| !QUIET.contains(&w.as_str()))
}

/// `NAME=value`, before a command.
pub fn assigned(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The source of a job, as it was read; the folder it was in is not needed any more.
pub struct Source {
    scan: Scan,
    /// Every file, from the top.
    files: BTreeSet<PathBuf>,
    /// The `.plist` that say how to export an archive.
    exports: HashMap<PathBuf, plist::Value>,
    /// The tests of each target of tests, by its project and its name.
    tests: BTreeMap<(PathBuf, String), u32>,
}

impl Source {
    /// Reads a folder.
    pub fn read(root: &Path) -> Source {
        let scan = runix_apple::scan(root);
        let mut disk = runix_apple::disk::Disk::of(root);
        let files: BTreeSet<PathBuf> = disk
            .under(Path::new(""))
            .into_iter()
            .filter(|f| !f.starts_with(".git"))
            .collect();
        let mut exports = HashMap::new();
        for file in files
            .iter()
            .filter(|f| f.extension().is_some_and(|e| e == "plist"))
        {
            let read = disk.read(file).and_then(|b| plist::parse(&b).ok());
            exports.extend(read.map(|v| (file.clone(), v)));
        }
        let mut tests = BTreeMap::new();
        for project in &scan.projects {
            for target in project.targets.iter().filter(|t| t.is_test()) {
                let texts = target.sources.iter().filter_map(|f| disk.text(f));
                let count = texts.map(|t| count(&t)).sum();
                tests.insert((project.path.clone(), target.name.clone()), count);
            }
        }
        for package in &scan.packages {
            let folder = Path::new(&package.file).parent().unwrap_or(Path::new(""));
            for target in package.targets.iter().filter(|t| t.kind == "testTarget") {
                let at = match &target.path {
                    Some(path) => folder.join(path),
                    None => folder.join("Tests").join(&target.name),
                };
                let of = files.iter().filter(|f| f.starts_with(&at));
                let count = of.filter_map(|f| disk.text(f)).map(|t| count(&t)).sum();
                tests.insert((folder.to_owned(), target.name.clone()), count);
            }
        }
        Source {
            scan,
            files,
            exports,
            tests,
        }
    }

    /// Whether it has anything of Apple to check a command against.
    pub fn is_empty(&self) -> bool {
        self.scan.is_empty() && self.scan.findings.is_empty()
    }
}

/// The tests written in a file of Swift or Objective-C.
fn count(text: &str) -> u32 {
    static TEST: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?m)^\s*(?:@\w+(?:\([^)]*\))?\s+)*(?:(?:public|internal|final|override|open)\s+)*func\s+test\w*\s*\(\s*\)|^\s*@Test\b|^-\s*\(void\)\s*test\w*\s*\{?")
            .ok()
    });
    let found = TEST.as_ref().map_or(0, |t| t.find_iter(text).count());
    u32::try_from(found).unwrap_or(u32::MAX)
}

/// The project a job works on, as its commands go.
pub struct Work {
    pub source: Arc<Source>,
    /// The folder the commands run in.
    pub at: PathBuf,
    /// Nothing that was run before may have changed the project.
    pub certain: bool,
    /// The folders where XcodeGen made the project they describe.
    made: BTreeSet<PathBuf>,
}

/// Targets, each with its project.
type Targets<'a> = Vec<(&'a Project, &'a Target)>;

/// What `xcodebuild` opens: a project, a workspace or a package.
pub struct Opened<'a> {
    name: String,
    what: &'static str,
    projects: Vec<&'a Project>,
    /// A project or a package of others is in it: not all of it is known.
    more: bool,
    schemes: BTreeSet<String>,
}

fn refused(code: i32, line: String) -> Ran {
    Ran {
        lines: vec![line],
        code,
    }
}

/// The value of an option.
fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1).map(String::as_str)
}

/// A setting given on the command line.
fn given<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.iter()
        .find_map(|a| a.strip_prefix(key)?.strip_prefix('='))
}

impl Work {
    pub fn new(source: Arc<Source>) -> Work {
        Work {
            source,
            at: PathBuf::new(),
            certain: true,
            made: BTreeSet::new(),
        }
    }

    /// A command that runs, as far as the project is concerned.
    pub fn after(&mut self, words: &[String]) {
        match words.first().map(String::as_str) {
            Some("cd") => self.enter(words.get(1).map_or("~", String::as_str)),
            Some("xcodegen") if words.get(1).is_none_or(|w| w == "generate") => {
                let spec = option(words, "--spec").or_else(|| option(words, "-s"));
                match spec.map(|s| self.path(s)) {
                    None => {
                        self.made.insert(self.at.clone());
                    }
                    Some(Some(file)) => {
                        let folder = file.parent().unwrap_or(Path::new(""));
                        self.made.insert(folder.to_owned());
                    }
                    Some(None) => self.certain = false,
                }
            }
            _ => self.certain &= !changes(words),
        }
    }

    /// `cd`, outside of the project included: nothing is certain there.
    fn enter(&mut self, to: &str) {
        match self.path(to) {
            Some(at) => self.at = at,
            None => self.certain = false,
        }
    }

    /// A path a command names; `None` outside of the project, or with a variable.
    fn path(&self, said: &str) -> Option<PathBuf> {
        (!said.contains(['$', '`', '*', '~'])).then(|| plain(&self.at.join(said)))?
    }

    /// The names in the folder where the commands run.
    fn beside(&self, ending: &str) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = (self.source.files.iter())
            .filter_map(|f| {
                let rest = f.strip_prefix(&self.at).ok()?;
                let first = Path::new(rest.components().next()?.as_os_str()).to_owned();
                (first.extension().is_some_and(|e| e == ending)).then(|| self.at.join(first))
            })
            .collect();
        out.dedup();
        out
    }

    /// What `xcodebuild` finds to work on.
    pub fn open<'a>(&'a self, args: &[String]) -> Result<Option<Opened<'a>>, Ran> {
        let scan = &self.source.scan;
        let (ending, said) = match (option(args, "-workspace"), option(args, "-project")) {
            (Some(name), _) => ("xcworkspace", Some(name)),
            (_, Some(name)) => ("xcodeproj", Some(name)),
            _ => ("", None),
        };
        let path = match said {
            Some(name) => match self.path(name) {
                Some(path) => path,
                None => return Ok(None),
            },
            None => {
                let mut found = self.beside("xcworkspace");
                if found.is_empty() {
                    found = self.beside("xcodeproj");
                    let of = self.generated().filter(|(d, _)| d.folder == self.at);
                    found.extend(of.map(|(_, path)| path));
                    found.sort();
                    found.dedup();
                }
                match found.as_slice() {
                    [one] => one.clone(),
                    [] => {
                        let package = scan
                            .packages
                            .iter()
                            .find(|p| Path::new(&p.file).parent() == Some(self.at.as_path()));
                        if let Some(package) = package {
                            // A scheme for each of its products, and one for all.
                            return Ok(Some(Opened {
                                name: package.name.clone(),
                                what: "package",
                                projects: Vec::new(),
                                more: true,
                                schemes: BTreeSet::from([package.name.clone()]),
                            }));
                        }
                        return match self.described() {
                            Some(_) => Err(refused(
                                66,
                                format!(
                                    "xcodebuild: error: '/{}' does not contain an Xcode project, workspace or package: `xcodegen generate` makes it, and was not run",
                                    shown(&self.at)
                                ),
                            )),
                            None => Err(refused(
                                66,
                                format!(
                                    "xcodebuild: error: '/{}' does not contain an Xcode project, workspace or package.",
                                    shown(&self.at)
                                ),
                            )),
                        };
                    }
                    several => {
                        let kind = match several[0].extension() {
                            Some(e) if e == "xcworkspace" => "workspace",
                            _ => "project",
                        };
                        return Err(refused(
                            66,
                            format!(
                                "xcodebuild: error: The directory /{} contains {} {kind}s. Specify the {kind} to use with the -{kind} option.",
                                shown(&self.at),
                                several.len()
                            ),
                        ));
                    }
                }
            }
        };
        let name = path.file_stem().map(|n| n.to_string_lossy().into_owned());
        let name = name.unwrap_or_default();
        if let Some((of, _)) = self.generated().find(|(_, at)| *at == path) {
            let targets = of.targets.iter();
            let mut schemes: BTreeSet<String> = of.schemes.iter().cloned().collect();
            if schemes.is_empty() {
                schemes.extend(targets.map(|(name, _)| name.clone()));
            }
            return Ok(Some(Opened {
                name,
                what: "project",
                projects: Vec::new(),
                more: true,
                schemes,
            }));
        }
        let unread = (scan.findings.iter())
            .find(|f| f.severity == Severity::Critical && Path::new(&f.file).starts_with(&path));
        if let Some(why) = unread {
            return Err(refused(
                74,
                format!(
                    "xcodebuild: error: Unable to read project '{}': {} ({}:{})",
                    shown(&path),
                    why.message,
                    why.file,
                    why.line
                ),
            ));
        }
        let schemes_of = |holders: &[&Path]| -> BTreeSet<String> {
            (scan.schemes.iter())
                .filter(|h| holders.contains(&h.holder.as_path()))
                .map(|h| h.scheme.name.clone())
                .collect()
        };
        // Without a scheme of its own, a project has one for each target.
        let made = |projects: &[&Project]| -> BTreeSet<String> {
            let targets = projects.iter().flat_map(|p| &p.targets);
            targets
                .filter(|t| !t.is_test())
                .map(|t| t.name.clone())
                .collect()
        };
        if let Some(project) = scan.projects.iter().find(|p| p.path == path) {
            let mut schemes = schemes_of(&[&path]);
            if schemes.is_empty() {
                schemes = made(&[project]);
            }
            return Ok(Some(Opened {
                name,
                what: "project",
                more: !project.packages.is_empty(),
                projects: vec![project],
                schemes,
            }));
        }
        if let Some(workspace) = scan.workspaces.iter().find(|w| w.path == path) {
            let projects: Vec<&Project> = (scan.projects.iter())
                .filter(|p| workspace.projects.contains(&p.path))
                .collect();
            let mut holders: Vec<&Path> = projects.iter().map(|p| p.path.as_path()).collect();
            holders.push(&path);
            let mut schemes = schemes_of(&holders);
            if schemes.is_empty() {
                schemes = made(&projects);
            }
            return Ok(Some(Opened {
                name,
                what: "workspace",
                more: projects.len() < workspace.projects.len()
                    || projects.iter().any(|p| !p.packages.is_empty()),
                projects,
                schemes,
            }));
        }
        if self.source.files.iter().any(|f| f.starts_with(&path)) {
            return Ok(None);
        }
        if ending == "xcworkspace" && self.at_podfile(&path) {
            return Err(refused(
                66,
                format!(
                    "xcodebuild: error: '{}' does not exist: `pod install` makes it, and was not run",
                    shown(&path)
                ),
            ));
        }
        Err(refused(
            66,
            format!("xcodebuild: error: '{}' does not exist.", shown(&path)),
        ))
    }

    fn at_podfile(&self, path: &Path) -> bool {
        self.source.files.contains(&path.with_file_name("Podfile"))
    }

    /// The projects XcodeGen made, and where.
    fn generated(&self) -> impl Iterator<Item = (&runix_apple::xcodegen::Described, PathBuf)> {
        let of = self.source.scan.described.iter();
        of.filter(|d| self.made.contains(&d.folder))
            .map(|d| (d, d.folder.join(format!("{}.xcodeproj", d.name))))
    }

    fn described(&self) -> Option<&runix_apple::xcodegen::Described> {
        self.source
            .scan
            .described
            .iter()
            .find(|d| d.folder == self.at)
    }

    /// `xcodebuild -list`.
    pub fn list(&self, of: &Opened) -> Ran {
        let mut lines = Vec::new();
        for project in &of.projects {
            lines.push(format!("Information about project \"{}\":", project.name));
            lines.push("    Targets:".into());
            lines.extend(
                project
                    .targets
                    .iter()
                    .map(|t| format!("        {}", t.name)),
            );
            lines.push("    Build Configurations:".into());
            lines.extend(
                project
                    .configurations
                    .iter()
                    .map(|c| format!("        {c}")),
            );
        }
        lines.push("    Schemes:".into());
        lines.extend(of.schemes.iter().map(|s| format!("        {s}")));
        lines.push("(read from the project: no Xcode was run)".into());
        Ran { lines, code: 0 }
    }

    /// The targets a scheme builds, with those they need, and those it tests.
    fn targets<'a>(&self, of: &Opened<'a>, scheme: &str) -> (Targets<'a>, Targets<'a>) {
        let held = (self.source.scan.schemes.iter())
            .filter(|h| h.scheme.name == scheme)
            .min_by_key(|h| !h.shared);
        let find = |project: Option<&Path>, id: &str, name: &str| {
            let of = of
                .projects
                .iter()
                .filter(|p| project.is_none_or(|at| at == p.path));
            of.flat_map(|p| p.targets.iter().map(move |t| (*p, t)))
                .find(|(_, t)| t.id == id || t.name == name)
        };
        let (builds, tests): (Vec<_>, Vec<_>) = match held {
            Some(held) => {
                let each = |of: &[runix_apple::scheme::Buildable]| -> Vec<_> {
                    (of.iter())
                        .filter_map(|b| find(b.project.as_deref(), &b.id, &b.name))
                        .collect()
                };
                (each(&held.scheme.builds), each(&held.scheme.tests))
            }
            None => {
                let one = find(None, "", scheme);
                let tests = of.projects.iter().flat_map(|p| {
                    let of = p
                        .targets
                        .iter()
                        .filter(|t| t.is_test() && t.needs.contains(scheme));
                    of.map(move |t| (*p, t))
                });
                (one.into_iter().collect(), tests.collect())
            }
        };
        (with_needs(builds), tests)
    }

    /// Checks a build, tests or an archive, as each step of the chain finds them: what is
    /// said of each, and how many tests there are.
    pub fn check(
        &self,
        of: &Opened,
        scheme: Option<&str>,
        actions: &[&str],
        args: &[String],
    ) -> Result<(Vec<String>, Option<u32>), Ran> {
        let mut lines = Vec::new();
        if scheme.is_some_and(|s| s.contains('$')) || of.what == "package" {
            return Ok((lines, None));
        }
        if let Some(scheme) = scheme
            && !of.schemes.contains(scheme)
        {
            // A product of a package has a scheme of its own.
            let package = of.projects.iter().any(|p| {
                p.packages.iter().any(|k| k.from.contains(scheme))
                    || p.targets
                        .iter()
                        .any(|t| t.products.iter().any(|n| n == scheme))
            });
            if package || scheme.starts_with("Pods") {
                return Ok((lines, None));
            }
            return Err(refused(
                65,
                format!(
                    "xcodebuild: error: The {} named \"{}\" does not contain a scheme named \"{scheme}\". It has: {}",
                    of.what,
                    of.name,
                    names(of.schemes.iter().map(String::as_str))
                ),
            ));
        }
        let (builds, tests) = match scheme {
            Some(scheme) => self.targets(of, scheme),
            None => (alone(of, args)?, Vec::new()),
        };
        let mut all = builds.clone();
        let testing = actions.iter().any(|a| a.contains("test"));
        if testing {
            all.extend(&tests);
        }
        lines.push(format!(
            "Project inspection: {} {}, {}, {}",
            of.what,
            of.name,
            scheme.map_or_else(|| "no scheme".to_owned(), |s| format!("scheme {s}")),
            names(all.iter().map(|(_, t)| t.name.as_str()))
        ));
        let packages: Vec<&str> = (of.projects.iter())
            .flat_map(|p| p.packages.iter().map(|k| k.from.as_str()))
            .collect();
        lines.push(match packages.is_empty() {
            true => "Dependency analysis: no Swift package".to_owned(),
            false => format!("Dependency analysis: {}", names(packages.into_iter())),
        });
        let configuration = option(args, "-configuration").map(str::to_owned);
        let configuration = configuration.unwrap_or_else(|| {
            let action = if actions.contains(&"archive") {
                "Archive"
            } else {
                "Launch"
            };
            let held = self
                .source
                .scan
                .schemes
                .iter()
                .find(|h| Some(h.scheme.name.as_str()) == scheme);
            let said = held.and_then(|h| {
                let of = &h.scheme.configurations;
                of.iter()
                    .find(|(a, _, _)| a == action)
                    .map(|(_, c, _)| c.clone())
            });
            said.unwrap_or_else(|| {
                let usual = if action == "Archive" || scheme.is_none() {
                    "Release"
                } else {
                    "Debug"
                };
                usual.to_owned()
            })
        });
        let known_to = |p: &&Project| p.configurations.contains(&configuration);
        if !configuration.contains('$')
            && !of.projects.is_empty()
            && !of.projects.iter().any(known_to)
        {
            let has = of
                .projects
                .iter()
                .flat_map(|p| p.configurations.iter().map(String::as_str));
            lines.push(format!(
                "warning: no configuration named \"{configuration}\" in \"{}\". It has: {}",
                of.name,
                names(has)
            ));
        }
        let stopped: Vec<&Finding> = (self.source.scan.findings.iter())
            .filter(|f| stops(f, &all, &configuration))
            .collect();
        if !stopped.is_empty() {
            for one in &stopped {
                lines.push(format!("{}:{}: error: {}", one.file, one.line, one.message));
            }
            lines.push(format!(
                "** {} FAILED **",
                actions.last().unwrap_or(&"build").to_uppercase()
            ));
            return Err(Ran { lines, code: 65 });
        }
        lines.push(format!("Build configuration: {configuration}"));
        if let Some(scheme) = scheme.filter(|_| testing && tests.is_empty() && !of.more) {
            return Err(refused(
                66,
                format!(
                    "xcodebuild: error: Scheme {scheme} is not currently configured for the test action."
                ),
            ));
        }
        let simulator = option(args, "-destination").is_some_and(|d| d.contains("Simulator"))
            || option(args, "-sdk").is_some_and(|s| s.contains("simulator"));
        if !testing && !simulator {
            lines.extend(self.signing(&builds, &configuration, args)?);
        }
        let counted = tests.iter().map(|(p, t)| {
            let key = (p.path.clone(), t.name.clone());
            self.source.tests.get(&key).copied().unwrap_or_default()
        });
        let known = testing && !of.projects.is_empty();
        Ok((lines, known.then(|| counted.sum())))
    }

    /// What an application needs to be signed for a device.
    fn signing(
        &self,
        builds: &[(&Project, &Target)],
        configuration: &str,
        args: &[String],
    ) -> Result<Vec<String>, Ran> {
        let off = |key: &str, value: &str| given(args, key) == Some(value);
        if off("CODE_SIGNING_ALLOWED", "NO")
            || off("CODE_SIGNING_REQUIRED", "NO")
            || off("CODE_SIGN_IDENTITY", "")
        {
            return Ok(vec!["Signing: none asked for".into()]);
        }
        let mut lines = Vec::new();
        for (_, target) in builds {
            let Some(of) = target.configuration(configuration) else {
                continue;
            };
            let of = &of.settings;
            if !(target.is_app() || target.is_extension()) || of.partial {
                continue;
            }
            let sdk = of.get("SDKROOT").unwrap_or_default();
            let get = |key: &str| {
                let said = given(args, key).map(str::to_owned);
                said.or_else(|| of.on(key, "iphoneos")).unwrap_or_default()
            };
            if sdk != "iphoneos" || get("CODE_SIGNING_ALLOWED") == "NO" {
                continue;
            }
            let (style, team) = (get("CODE_SIGN_STYLE"), get("DEVELOPMENT_TEAM"));
            let profile = get("PROVISIONING_PROFILE_SPECIFIER") + &get("PROVISIONING_PROFILE");
            if style == "Automatic" && team.is_empty() {
                return Err(refused(
                    65,
                    format!(
                        "error: Signing for \"{}\" requires a development team. Select a development team in the Signing & Capabilities editor, or give DEVELOPMENT_TEAM=…",
                        target.name
                    ),
                ));
            }
            if style == "Manual" && profile.is_empty() {
                return Err(refused(
                    65,
                    format!(
                        "error: \"{}\" requires a provisioning profile. Select a provisioning profile in the Signing & Capabilities editor, or give PROVISIONING_PROFILE_SPECIFIER=…",
                        target.name
                    ),
                ));
            }
            let how = match style.as_str() {
                "Automatic" if known(&team) => format!("automatic, team {team}"),
                "Manual" if known(&profile) => format!("by hand, profile {profile}"),
                _ => "as its settings say".into(),
            };
            lines.push(format!("Signing: {}, {how}", target.name));
        }
        Ok(lines)
    }

    /// `xcodebuild -exportArchive`: the file that says how.
    pub fn export(&self, options: &str) -> Result<Option<String>, Ran> {
        let Some(path) = self.path(options) else {
            return Ok(None);
        };
        let Some(value) = self.source.exports.get(&path) else {
            if self.source.files.contains(&path) {
                return Err(refused(
                    64,
                    format!("xcodebuild: error: '{options}' is not a property list"),
                ));
            }
            return Err(refused(
                64,
                format!("xcodebuild: error: the exportOptionsPlist '{options}' does not exist"),
            ));
        };
        const METHODS: [&str; 12] = [
            "app-store-connect",
            "release-testing",
            "enterprise",
            "debugging",
            "developer-id",
            "mac-application",
            "validation",
            "package",
            "app-store",
            "ad-hoc",
            "development",
            "app-store-validation",
        ];
        match value.say("method") {
            Some(method) if !METHODS.contains(&method) => Err(refused(
                70,
                format!(
                    "error: exportArchive: exportOptionsPlist error for key \"method\": expected one of {}, but found {method}",
                    names(METHODS[..8].iter().copied())
                ),
            )),
            method => Ok(Some(format!("Export: {}", method.unwrap_or("debugging")))),
        }
    }

    /// `swift build` and `swift test`: the package, and how many tests it has.
    pub fn package(&self, args: &[String]) -> Result<(Vec<String>, Option<u32>), Ran> {
        let at = match option(args, "--package-path") {
            Some(path) => match self.path(path) {
                Some(path) => path,
                None => return Ok((Vec::new(), None)),
            },
            None => self.at.clone(),
        };
        let found = at.ancestors().find_map(|folder| {
            let manifest = folder.join("Package.swift");
            let of = self.source.scan.packages.iter();
            let one = of.into_iter().find(|p| Path::new(&p.file) == manifest)?;
            Some((folder.to_owned(), one))
        });
        let Some((folder, package)) = found else {
            return Err(refused(
                1,
                "error: Could not find Package.swift in this directory or any of its parent directories."
                    .into(),
            ));
        };
        let wrong: Vec<String> = (self.source.scan.findings.iter())
            .filter(|f| f.file == package.file && f.severity >= Severity::High)
            .map(|f| format!("{}:{}: error: {}", f.file, f.line, f.message))
            .collect();
        if !wrong.is_empty() {
            return Err(Ran {
                lines: wrong,
                code: 1,
            });
        }
        let testing = args.first().is_some_and(|a| a == "test");
        let tests = package.targets.iter().filter(|t| t.kind == "testTarget");
        let tests: Vec<u32> = tests
            .filter_map(|t| {
                self.source
                    .tests
                    .get(&(folder.clone(), t.name.clone()))
                    .copied()
            })
            .collect();
        if testing && tests.is_empty() && package.targets.iter().all(|t| t.kind != "testTarget") {
            return Err(refused(
                1,
                "error: no tests found; create a target in the 'Tests' directory".into(),
            ));
        }
        let targets = package.targets.iter().map(|t| t.name.as_str());
        let line = format!("Package {}: {}", package.name, names(targets));
        Ok((vec![line], testing.then(|| tests.iter().sum())))
    }
}

/// Whether a finding stops the build of these targets in this configuration.
fn stops(finding: &Finding, targets: &[(&Project, &Target)], configuration: &str) -> bool {
    if finding.severity < Severity::High {
        return false;
    }
    let of_target = || {
        targets.iter().any(|(project, target)| {
            let of_project = project.file == finding.file
                || Path::new(&finding.file).starts_with(&project.folder);
            let mut place = finding.place.split(", ");
            // `App, Release`: said of a configuration, and `App, Widget` of two targets.
            let named = place.any(|p| p == target.name);
            let other = (project.configurations.iter())
                .any(|c| c != configuration && finding.place.ends_with(&format!(", {c}")));
            of_project && named && !other
        })
    };
    let held = || {
        let file = Path::new(&finding.file);
        targets.iter().any(|(_, t)| {
            let mut of = t.resources.iter().chain(&t.sources);
            of.any(|r| file.starts_with(r))
        })
    };
    match finding.rule {
        "missing-file" | "same-name" | "swift-version" | "info-plist" | "bundle-identifier"
        | "minimum-version" => of_target(),
        "package-missing" => targets.iter().any(|(p, _)| p.file == finding.file),
        "asset-catalog" | "translation-unreadable" => held(),
        _ => false,
    }
}

/// The target built when no scheme is named: the one asked for, all of them, or the first
/// of the project.
fn alone<'a>(of: &Opened<'a>, args: &[String]) -> Result<Targets<'a>, Ran> {
    let mut all = of
        .projects
        .iter()
        .flat_map(|p| p.targets.iter().map(move |t| (*p, t)));
    if args.iter().any(|a| a == "-alltargets") {
        return Ok(all.collect());
    }
    let Some(name) = option(args, "-target") else {
        return Ok(with_needs(all.next().into_iter().collect()));
    };
    match all.clone().find(|(_, t)| t.name == name) {
        Some(one) => Ok(with_needs(vec![one])),
        None if name.contains('$') || of.projects.is_empty() => Ok(Vec::new()),
        None => Err(refused(
            65,
            format!(
                "xcodebuild: error: The project named \"{}\" does not contain a target named \"{name}\". It has: {}",
                of.name,
                names(all.map(|(_, t)| t.name.as_str()))
            ),
        )),
    }
}

/// Targets with those they need, and those they carry.
fn with_needs(mut builds: Targets<'_>) -> Targets<'_> {
    let mut at = 0;
    while let Some((project, target)) = builds.get(at).copied() {
        at += 1;
        for other in &project.targets {
            let taken = target.needs.contains(&other.name) || target.carries.contains(&other.name);
            if taken
                && !builds
                    .iter()
                    .any(|(p, t)| p.path == project.path && t.id == other.id)
            {
                builds.push((project, other));
            }
        }
    }
    builds
}

/// Names in a line, the first ones when there are many.
fn names<'a>(all: impl Iterator<Item = &'a str>) -> String {
    let all: Vec<&str> = all.collect();
    match all.len() {
        0 => "none".into(),
        n if n > 12 => format!("{} and {} more", all[..12].join(", "), n - 12),
        _ => all.join(", "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac;

    const PROJECT: &str = r#"{objects = {
        A = {isa = PBXFileReference; path = App/App.swift; sourceTree = "<group>"; };
        U = {isa = PBXFileReference; path = Tests/T.swift; sourceTree = "<group>"; };
        BA = {isa = PBXBuildFile; fileRef = A; };
        BU = {isa = PBXBuildFile; fileRef = U; };
        G = {isa = PBXGroup; children = (A, U, ); sourceTree = "<group>"; };
        SA = {isa = PBXSourcesBuildPhase; files = (BA, ); };
        SU = {isa = PBXSourcesBuildPhase; files = (BU, ); };
        D = {isa = PBXTargetDependency; target = T1; };
        T1 = {isa = PBXNativeTarget; name = App; buildPhases = (SA, ); buildConfigurationList = L1; productType = "com.apple.product-type.application"; };
        T2 = {isa = PBXNativeTarget; name = AppTests; buildPhases = (SU, ); dependencies = (D, ); buildConfigurationList = L2; productType = "com.apple.product-type.bundle.unit-test"; };
        P = {isa = PBXProject; mainGroup = G; targets = (T1, T2, ); buildConfigurationList = L0; };
        L0 = {isa = XCConfigurationList; buildConfigurations = (C1, C2, ); };
        C1 = {isa = XCBuildConfiguration; name = Debug; buildSettings = {SDKROOT = iphoneos; SWIFT_VERSION = 6.0; }; };
        C2 = {isa = XCBuildConfiguration; name = Release; buildSettings = {SDKROOT = iphoneos; SWIFT_VERSION = 6.0; }; };
        L1 = {isa = XCConfigurationList; buildConfigurations = (C3, C4, ); };
        C3 = {isa = XCBuildConfiguration; name = Debug; buildSettings = {CODE_SIGN_STYLE = Automatic; GENERATE_INFOPLIST_FILE = YES; PRODUCT_BUNDLE_IDENTIFIER = com.example.app; }; };
        C4 = {isa = XCBuildConfiguration; name = Release; buildSettings = {CODE_SIGN_STYLE = Automatic; GENERATE_INFOPLIST_FILE = YES; PRODUCT_BUNDLE_IDENTIFIER = com.example.app; }; };
        L2 = {isa = XCConfigurationList; buildConfigurations = (C5, C6, ); };
        C5 = {isa = XCBuildConfiguration; name = Debug; buildSettings = {}; };
        C6 = {isa = XCBuildConfiguration; name = Release; buildSettings = {}; };
    }; rootObject = P; }"#;

    fn source(name: &str, change: impl Fn(&Path)) -> Arc<Source> {
        let dir = std::env::temp_dir().join(format!("runix-played-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (file, text) in [
            ("ios/App.xcodeproj/project.pbxproj", PROJECT),
            ("ios/App/App.swift", "import SwiftUI\n"),
            (
                "ios/Tests/T.swift",
                "import XCTest\nfinal class T: XCTestCase {\n    func testOne() {}\n    func testTwo() async throws {}\n    func helper() {}\n}\n",
            ),
            (
                "export.plist",
                "<plist version=\"1.0\"><dict><key>method</key><string>app-store</string></dict></plist>",
            ),
            (
                "bad.plist",
                "<plist version=\"1.0\"><dict><key>method</key><string>store</string></dict></plist>",
            ),
            (
                "kit/Package.swift",
                "// swift-tools-version: 6.0\nlet package = Package(name: \"Kit\", targets: [.target(name: \"Kit\"), .testTarget(name: \"KitTests\")])\n",
            ),
            ("kit/Sources/Kit/Kit.swift", ""),
            (
                "made/project.yml",
                "name: Made\ntargets:\n  Made:\n    type: application\n    platform: iOS\n    sources: [Code]\n",
            ),
            ("made/Code/a.swift", ""),
            (
                "kit/Tests/KitTests/K.swift",
                "import Testing\n@Test func one() {}\n@Test(\"Two\") func two() {}\n",
            ),
        ] {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        change(&dir);
        let read = Source::read(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        Arc::new(read)
    }

    fn ran(source: &Arc<Source>, command: &str, certain: bool) -> (i32, String) {
        let mac = crate::built_in("mac-mini").unwrap();
        let mut work = Work::new(source.clone());
        work.certain = certain;
        let mut lines = Vec::new();
        for part in commands(command) {
            let words = mac::tool(&part.text);
            work.after(&words);
            let Some(ran) = mac::run(&part.text, &mac, &|_| 0.5, Some(&work)) else {
                continue;
            };
            lines.extend(ran.lines);
            if ran.code != 0 && !part.forgiven {
                return (ran.code, lines.join("\n"));
            }
        }
        (0, lines.join("\n"))
    }

    #[test]
    fn a_script_is_its_commands() {
        let of = |script: &str| -> Vec<(String, bool)> {
            (commands(script).into_iter())
                .map(|p| (p.text, p.forgiven))
                .collect()
        };
        let one = |text: &str, forgiven| (text.to_owned(), forgiven);
        assert_eq!(
            of(
                "# build\nset -e\ncd ios && xcodebuild \\\n  test -scheme 'a;b' | xcbeautify; swift test || true"
            ),
            [
                one("set -e", false),
                one("cd ios", false),
                one("xcodebuild    test -scheme 'a;b'", false),
                one("swift test", true),
            ]
        );
        let tool = |text: &str| mac::tool(text)[0].clone();
        assert_eq!(
            tool("NSUnbufferedIO=YES xcrun xcodebuild test"),
            "xcodebuild"
        );
        assert!(changes(&words("npx pod-install")) && !changes(&words("sudo xcode-select -s x")));
    }

    fn words(text: &str) -> Vec<String> {
        mac::words(text)
    }

    #[test]
    fn the_real_project_is_asked_of() {
        let source = source("right", |_| {});
        let say = |command: &str| ran(&source, command, true);
        let (code, told) = say(
            "cd ios && xcodebuild test -scheme App -destination 'platform=iOS Simulator,name=iPhone 16'",
        );
        assert_eq!(code, 0, "{told}");
        assert!(told.contains("Executed 2 tests"), "its own tests: {told}");
        assert!(told.contains("Project inspection: project App, scheme App, App, AppTests"));
        let (code, told) = say("xcodebuild -project ios/App.xcodeproj -list");
        assert!(code == 0 && told.contains("AppTests") && told.contains("Release"));
        let (code, told) = say("cd kit && swift test");
        assert!(code == 0 && told.contains("Executed 2 tests"), "{told}");

        for (command, due, said) in [
            (
                "xcodebuild test -scheme App",
                66,
                "does not contain an Xcode project",
            ),
            (
                "xcodebuild test -project App.xcodeproj -scheme App",
                66,
                "'App.xcodeproj' does not exist",
            ),
            (
                "cd ios && xcodebuild build -scheme Ap",
                65,
                "does not contain a scheme named \"Ap\". It has: App",
            ),
            (
                "cd ios && xcodebuild archive -scheme App",
                65,
                "Signing for \"App\" requires a development team",
            ),
            ("swift build", 1, "Could not find Package.swift"),
            (
                "cd ios && xcodebuild test",
                64,
                "requires specifying a scheme",
            ),
            (
                "cd ios && xcodebuild -target Ap CODE_SIGNING_ALLOWED=NO",
                65,
                "a target named \"Ap\". It has: App, AppTests",
            ),
            (
                "xcodebuild -exportArchive -archivePath a -exportOptionsPlist no.plist",
                64,
                "does not exist",
            ),
            (
                "xcodebuild -exportArchive -archivePath a -exportOptionsPlist bad.plist",
                70,
                "but found store",
            ),
        ] {
            let (code, told) = say(command);
            assert_eq!(code, due, "{command}: {told}");
            assert!(told.contains(said), "{command}: {told}");
        }
        for right in [
            "cd ios && xcodebuild archive -scheme App DEVELOPMENT_TEAM=ABCDE12345",
            "cd ios && xcodebuild build -scheme App CODE_SIGNING_ALLOWED=NO",
            "cd ios && xcodebuild build CODE_SIGNING_ALLOWED=NO",
            "cd ios && xcodebuild -target AppTests CODE_SIGNING_ALLOWED=NO",
            "cd ios && xcodebuild build -scheme \"$SCHEME\" CODE_SIGNING_ALLOWED=NO",
            "xcodebuild -exportArchive -archivePath a -exportOptionsPlist export.plist",
            "swift build || true",
        ] {
            let (code, told) = say(right);
            assert_eq!(code, 0, "{right}: {told}");
        }
        // The project XcodeGen makes: only once it ran, with the schemes it is told.
        let build = "xcodebuild build -project Made.xcodeproj -scheme";
        let (code, told) = say(&format!("cd made && {build} Made"));
        assert_eq!(code, 66, "{told}");
        let (code, told) = say(&format!("cd made && xcodegen generate && {build} Made"));
        assert_eq!(code, 0, "{told}");
        assert!(told.contains("project Made, scheme Made"), "{told}");
        let (code, told) = say(&format!("cd made && xcodegen && {build} Other"));
        assert_eq!(code, 65, "{told}");
        // What a command before may have made is not refused, but told.
        let (code, told) = ran(&source, "xcodebuild build -scheme App", false);
        assert_eq!(code, 0);
        assert!(told.contains("a command before may have made"), "{told}");
    }

    #[test]
    fn what_stops_a_build_stops_this_one() {
        let source = source("spoiled", |dir| {
            std::fs::remove_file(dir.join("ios/App/App.swift")).unwrap();
        });
        let (code, told) = ran(
            &source,
            "cd ios && xcodebuild build -scheme App -sdk iphonesimulator",
            true,
        );
        assert_eq!(code, 65, "{told}");
        assert!(
            told.contains(
                "ios/App.xcodeproj/project.pbxproj:2: error: ios/App/App.swift is not there"
            ),
            "{told}"
        );
        assert!(told.ends_with("** BUILD FAILED **"), "{told}");
    }
}
