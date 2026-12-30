//! What is checked in a project, target by target.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::code::{REASONS, USES, bare, line_of};
use crate::disk::{Disk, Found, shown};
use crate::plist::{self, Value};
use crate::project::{Configuration, Project, Target};
use crate::settings::{SOURCE, Settings, known};
use crate::{Finding, Scan, Severity, finding, other_case};

/// The files a project names that are not there.
pub fn absent(disk: &mut Disk, project: &Project) -> Vec<PathBuf> {
    let mut named: Vec<PathBuf> = project.references.iter().map(|r| r.path.clone()).collect();
    for target in &project.targets {
        for configuration in &target.configurations {
            for key in ["INFOPLIST_FILE", "CODE_SIGN_ENTITLEMENTS"] {
                named.extend(configuration.settings.path(key, &project.folder));
            }
        }
    }
    named.extend(project.packages.iter().filter_map(|p| p.folder.clone()));
    named.retain(|p| disk.look(p) == Found::No);
    named
}

/// A `.plist`, `.entitlements` or `.xcprivacy` must be readable, whoever names it.
pub fn readable(disk: &mut Disk, file: &Path, out: &mut Vec<Finding>) {
    let Some(bytes) = disk.read(file) else {
        return;
    };
    // A template a tool completes (`<%= name %>`, `{{ name }}`).
    if String::from_utf8_lossy(&bytes).contains("<%") {
        return;
    }
    match plist::parse(&bytes) {
        Err((_, why)) if why.contains("binary") => {}
        Err((line, why)) => out.push(finding(
            "plist-unreadable",
            Severity::High,
            &shown(file),
            line,
            "",
            format!("it is not a property list: {why}"),
        )),
        Ok(value) => {
            let mut seen = HashMap::new();
            for entry in value.entries() {
                if let Some(first) = seen.insert(&entry.key, entry.line) {
                    out.push(finding(
                        "plist-twice",
                        Severity::Medium,
                        &shown(file),
                        entry.line,
                        "",
                        format!(
                            "`{}` is already said at line {first}: one of the two is not used",
                            entry.key
                        ),
                    ));
                }
            }
        }
    }
}

/// What the `Info.plist` of a target says in a configuration.
struct Info<'a> {
    file: Option<PathBuf>,
    value: Option<Value>,
    settings: &'a Settings,
    /// Everything that is in it is known.
    whole: bool,
}

impl<'a> Info<'a> {
    fn of(disk: &mut Disk, project: &Project, configuration: &'a Configuration) -> Info<'a> {
        let settings = &configuration.settings;
        let file = settings.path("INFOPLIST_FILE", &project.folder);
        let value = (file.as_ref())
            .and_then(|f| disk.read(f))
            .and_then(|b| plist::parse(&b).ok());
        let named = settings
            .get("INFOPLIST_FILE")
            .is_some_and(|f| !f.is_empty());
        Info {
            whole: (value.is_some() || !named) && !settings.partial,
            file,
            value,
            settings,
        }
    }

    fn made(&self) -> bool {
        self.settings.yes("GENERATE_INFOPLIST_FILE", false)
    }

    /// The text of a key, its settings expanded; `None` when it is not said.
    fn say(&self, key: &str) -> Option<String> {
        let written = self.value.as_ref().and_then(|v| v.say(key));
        written.map(|t| self.settings.expand(t)).or_else(|| {
            let setting = match key {
                "CFBundleShortVersionString" => "MARKETING_VERSION".to_owned(),
                "CFBundleVersion" => "CURRENT_PROJECT_VERSION".to_owned(),
                "CFBundleIdentifier" => "PRODUCT_BUNDLE_IDENTIFIER".to_owned(),
                key => format!("INFOPLIST_KEY_{key}"),
            };
            self.settings.get(&setting).filter(|_| self.made())
        })
    }

    /// The file to say a finding of, and the line of a key in it.
    fn place(&self, project: &Project, target: &Target, key: &str) -> (String, usize) {
        match (&self.file, &self.value) {
            (Some(file), Some(value)) => {
                let entry = value.entries().iter().find(|e| e.key == key);
                (shown(file), entry.map_or(1, |e| e.line))
            }
            _ => (project.file.clone(), target.line),
        }
    }
}

/// The configuration that is published: the one named so, or else none.
fn published(configuration: &Configuration) -> bool {
    let name = configuration.name.to_lowercase();
    name.contains("release") || name.contains("production") || name.contains("appstore")
}

/// The configuration a target is told by: the one published, or else the last.
pub fn main(target: &Target) -> Option<&Configuration> {
    let all = &target.configurations;
    all.iter().find(|c| published(c)).or(all.last())
}

/// The systems a target is for: `iphoneos`, `macosx`…
pub fn platforms(settings: &Settings) -> BTreeSet<String> {
    let said = (settings.get("SUPPORTED_PLATFORMS").filter(|p| known(p)))
        .or_else(|| settings.get("SDKROOT").filter(|p| known(p)));
    (said.unwrap_or_default().split_whitespace())
        .map(|p| {
            p.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
                .to_owned()
        })
        .filter(|p| !p.ends_with("simulator"))
        .collect()
}

/// `17.0` as numbers.
fn version(text: &str) -> Option<Vec<u32>> {
    let mut parts: Vec<u32> = (text.split('.'))
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    while parts.len() > 1 && parts.last() == Some(&0) {
        parts.pop();
    }
    Some(parts)
}

/// The settings of a minimum version, the system, and the oldest Xcode 16 still builds for.
pub const MINIMUMS: [(&str, &str, &str, u32); 5] = [
    ("IPHONEOS_DEPLOYMENT_TARGET", "iphoneos", "iOS", 12),
    ("MACOSX_DEPLOYMENT_TARGET", "macosx", "macOS", 10),
    ("TVOS_DEPLOYMENT_TARGET", "appletvos", "tvOS", 12),
    ("WATCHOS_DEPLOYMENT_TARGET", "watchos", "watchOS", 4),
    ("XROS_DEPLOYMENT_TARGET", "xros", "visionOS", 1),
];

fn plain_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() <= 3
        && (parts.iter())
            .all(|p| !p.is_empty() && p.len() < 19 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The value of a setting as it is said to a person.
fn say(value: &str) -> String {
    value.replace(SOURCE, "$(SRCROOT)")
}

/// The folders of the icons of the applications.
pub fn icons(disk: &mut Disk, projects: &[Project]) -> HashSet<PathBuf> {
    let mut out = HashSet::new();
    for target in projects
        .iter()
        .flat_map(|p| &p.targets)
        .filter(|t| t.is_app())
    {
        let names: BTreeSet<String> = (target.configurations.iter())
            .filter_map(|c| c.settings.get("ASSETCATALOG_COMPILER_APPICON_NAME"))
            .collect();
        for catalog in &target.resources {
            if catalog.extension().is_some_and(|e| e == "xcassets") {
                let folders = disk.under(catalog).into_iter();
                let folders = folders.filter_map(|f| f.parent().map(Path::to_owned));
                out.extend(folders.filter(|f| {
                    let of = f.file_name().map(|n| n.to_string_lossy().into_owned());
                    (of.unwrap_or_default().strip_suffix(".appiconset"))
                        .is_some_and(|n| names.contains(n))
                }));
            }
        }
    }
    out
}

/// Everything about a project.
pub fn project(
    disk: &mut Disk,
    project: &Project,
    made: &dyn Fn(&Path) -> bool,
    out: &mut Vec<Finding>,
) {
    for one in &project.dangling {
        out.push(finding(
            "project-dangling",
            if one.built {
                Severity::Medium
            } else {
                Severity::Low
            },
            &project.file,
            one.line,
            &project.name,
            one.message.clone(),
        ));
    }
    references(disk, project, made, out);
    for target in &project.targets {
        phases(project, target, out);
        for configuration in &target.configurations {
            settings(disk, project, target, configuration, made, out);
        }
        code(disk, project, target, out);
    }
    relations(disk, project, out);
}

fn references(
    disk: &mut Disk,
    project: &Project,
    made: &dyn Fn(&Path) -> bool,
    out: &mut Vec<Finding>,
) {
    for reference in &project.references {
        let users: Vec<&str> = reference.used.iter().map(String::as_str).collect();
        let place = match users.is_empty() {
            true => project.name.clone(),
            false => users.join(", "),
        };
        let path = &reference.path;
        if other_case(disk, path, &project.file, reference.line, &place, out) || made(path) {
            continue;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        let of_script = name.is_some_and(|n| project.scripts.contains(&n));
        let (severity, why) = if reference.settings {
            (
                Severity::High,
                "a configuration is based on it: the build stops",
            )
        } else if users.is_empty() {
            (Severity::Low, "no target needs it")
        } else if of_script {
            (
                Severity::Low,
                "a script of the project names it, and may make it",
            )
        } else {
            (Severity::High, "the build stops")
        };
        out.push(finding(
            "missing-file",
            severity,
            &project.file,
            reference.line,
            &place,
            format!("{} is not there: {why}", shown(path)),
        ));
    }
}

fn phases(project: &Project, target: &Target, out: &mut Vec<Finding>) {
    for (path, line) in &target.twice {
        out.push(finding(
            "compiled-twice",
            Severity::Low,
            &project.file,
            *line,
            &target.name,
            format!("{} is twice in what is compiled", shown(path)),
        ));
    }
    let mut names: HashMap<String, &PathBuf> = HashMap::new();
    for path in target
        .sources
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "swift"))
    {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if let Some(first) = names.insert(name.clone(), path) {
            out.push(finding(
                "same-name",
                Severity::High,
                &project.file,
                target.line,
                &target.name,
                format!(
                    "{} and {} have the same name: Swift refuses two `{name}` in one target",
                    shown(first),
                    shown(path)
                ),
            ));
        }
    }
}

/// The settings of a target in a configuration.
fn settings(
    disk: &mut Disk,
    project: &Project,
    target: &Target,
    configuration: &Configuration,
    made: &dyn Fn(&Path) -> bool,
    out: &mut Vec<Finding>,
) {
    let of = &configuration.settings;
    let place = format!("{}, {}", target.name, configuration.name);
    let whence = |key: &str| {
        of.whence(key)
            .map_or((project.file.clone(), target.line), |w| {
                (w.file.clone(), w.line)
            })
    };
    let mut tell = |rule, severity, key: &str, message: String| {
        let (file, line) = whence(key);
        out.push(finding(rule, severity, &file, line, &place, message));
    };
    let bundle = target.is_app() || target.is_extension();
    // The minimum versions.
    let systems = platforms(of);
    for (key, sdk, system, oldest) in MINIMUMS {
        let Some(value) = of.get(key).filter(|v| known(v)) else {
            continue;
        };
        if !systems.contains(sdk) {
            continue;
        }
        match version(&value) {
            None => tell(
                "minimum-version",
                Severity::High,
                key,
                format!("`{value}` is no version of {system}"),
            ),
            Some(v) if v[0] < oldest => tell(
                "minimum-version",
                Severity::Low,
                key,
                format!(
                    "{system} {value}: the present Xcode builds for {system} {oldest} at least"
                ),
            ),
            Some(_) => {}
        }
    }
    // Swift.
    let swift = (target.sources.iter()).any(|p| p.extension().is_some_and(|e| e == "swift"));
    if swift && target.kind.is_some() {
        match of.get("SWIFT_VERSION") {
            None if !of.partial => tell(
                "swift-version",
                Severity::High,
                "SWIFT_VERSION",
                "it has Swift, and no SWIFT_VERSION: Xcode refuses to build it".into(),
            ),
            Some(v) if known(&v) && version(&v).is_none_or(|v| v[0] < 4) => tell(
                "swift-version",
                Severity::High,
                "SWIFT_VERSION",
                format!("SWIFT_VERSION `{v}`: Xcode takes 4.0, 4.2, 5.0 and 6.0"),
            ),
            _ => {}
        }
    }
    // The architectures.
    for key in ["EXCLUDED_ARCHS", "EXCLUDED_ARCHS[sdk=iphoneos*]"] {
        let all = of.get(key).unwrap_or_default();
        if bundle && all.split_whitespace().any(|a| a == "arm64") && systems.contains("iphoneos") {
            tell(
                "architecture",
                Severity::High,
                key,
                "arm64 is left out: no iPhone runs the application".into(),
            );
        }
    }
    let simulated = of
        .on("EXCLUDED_ARCHS", "iphonesimulator")
        .unwrap_or_default();
    if bundle && simulated.split_whitespace().any(|a| a == "arm64") {
        tell(
            "architecture",
            Severity::Low,
            "EXCLUDED_ARCHS",
            "arm64 is left out for the simulator: a Mac with an Apple chip needs Rosetta to test it"
                .into(),
        );
    }
    if bundle && published(configuration) {
        release(of, &mut tell);
    }
    if !bundle {
        return;
    }
    signing(of, &systems, published(configuration), &mut tell);
    // The entitlements.
    if let Some(path) = of.path("CODE_SIGN_ENTITLEMENTS", &project.folder) {
        let (file, line) = whence("CODE_SIGN_ENTITLEMENTS");
        if other_case(disk, &path, &file, line, &place, out) {
            entitlements(disk, &path, configuration, &systems, &place, out);
        } else if !made(&path) {
            out.push(finding(
                "missing-file",
                Severity::High,
                &file,
                line,
                &place,
                format!(
                    "its entitlements, {}, are not there: the build stops",
                    shown(&path)
                ),
            ));
        }
    }
    info(disk, project, target, configuration, made, &place, out);
}

fn release(of: &Settings, tell: &mut impl FnMut(&'static str, Severity, &str, String)) {
    let is = |key: &str, value: &str| of.get(key).is_some_and(|v| v == value);
    if is("SWIFT_OPTIMIZATION_LEVEL", "-Onone") {
        tell(
            "release-settings",
            Severity::Medium,
            "SWIFT_OPTIMIZATION_LEVEL",
            "what is published is not optimised (-Onone)".into(),
        );
    }
    let words = |key: &str| of.get(key).unwrap_or_default();
    if words("SWIFT_ACTIVE_COMPILATION_CONDITIONS")
        .split_whitespace()
        .any(|w| w == "DEBUG")
    {
        tell(
            "release-settings",
            Severity::Medium,
            "SWIFT_ACTIVE_COMPILATION_CONDITIONS",
            "what is published has the code of `#if DEBUG`".into(),
        );
    }
    if words("GCC_PREPROCESSOR_DEFINITIONS")
        .split_whitespace()
        .any(|w| w == "DEBUG=1" || w == "DEBUG")
    {
        tell(
            "release-settings",
            Severity::Medium,
            "GCC_PREPROCESSOR_DEFINITIONS",
            "what is published has the code of `#if DEBUG`".into(),
        );
    }
    for (key, value, why) in [
        (
            "ENABLE_BITCODE",
            "YES",
            "ENABLE_BITCODE: Apple takes bitcode no more",
        ),
        (
            "ONLY_ACTIVE_ARCH",
            "YES",
            "ONLY_ACTIVE_ARCH: what is published is for one architecture only",
        ),
        (
            "ENABLE_TESTABILITY",
            "YES",
            "ENABLE_TESTABILITY: what is published shows everything it has inside",
        ),
        (
            "DEBUG_INFORMATION_FORMAT",
            "dwarf",
            "no dSYM is made: the crashes of the application cannot be read",
        ),
    ] {
        if is(key, value) {
            tell("release-settings", Severity::Low, key, why.into());
        }
    }
}

fn signing(
    of: &Settings,
    systems: &BTreeSet<String>,
    published: bool,
    tell: &mut impl FnMut(&'static str, Severity, &str, String),
) {
    let sdk = match systems.iter().next() {
        Some(sdk) if systems.len() == 1 => sdk.as_str(),
        _ => "iphoneos",
    };
    if of.on("CODE_SIGNING_ALLOWED", sdk).as_deref() == Some("NO") || of.partial {
        return;
    }
    let get = |key: &str| {
        let value = of.on(key, sdk).unwrap_or_default();
        value.trim().to_owned()
    };
    let (style, profile, identity) = (
        get("CODE_SIGN_STYLE"),
        get("PROVISIONING_PROFILE_SPECIFIER"),
        get("CODE_SIGN_IDENTITY"),
    );
    if style == "Automatic" && !profile.is_empty() && known(&profile) {
        tell(
            "signing",
            Severity::High,
            "PROVISIONING_PROFILE_SPECIFIER",
            format!(
                "it is signed automatically, and by the profile `{profile}`: Xcode refuses both"
            ),
        );
    }
    if style == "Automatic" && identity.contains("Distribution") {
        tell(
            "signing",
            Severity::High,
            "CODE_SIGN_IDENTITY",
            format!(
                "it is signed automatically, and by the identity `{identity}`: Xcode refuses both"
            ),
        );
    }
    if style == "Manual"
        && published
        && profile.is_empty()
        && get("PROVISIONING_PROFILE").is_empty()
        && systems.contains("iphoneos")
        && !identity.is_empty()
        && identity != "-"
    {
        tell(
            "signing",
            Severity::Medium,
            "CODE_SIGN_STYLE",
            "it is signed by hand, and no provisioning profile is named: say one when it is archived"
                .into(),
        );
    }
}

fn entitlements(
    disk: &mut Disk,
    path: &Path,
    configuration: &Configuration,
    systems: &BTreeSet<String>,
    place: &str,
    out: &mut Vec<Finding>,
) {
    let read = disk.read(path).and_then(|b| plist::parse(&b).ok());
    // What cannot be read is said once, with every other list.
    let Some(value) = read else { return };
    let file = shown(path);
    let mut tell = |line, severity, message| {
        out.push(finding(
            "entitlements",
            severity,
            &file,
            line,
            place,
            message,
        ));
    };
    for entry in value.entries() {
        match entry.key.as_str() {
            "get-task-allow" | "com.apple.security.get-task-allow"
                if published(configuration) && entry.value.yes() =>
            {
                tell(
                    entry.line,
                    Severity::High,
                    format!(
                        "`{}` lets a debugger into what is published: Apple refuses it",
                        entry.key
                    ),
                );
            }
            "com.apple.security.application-groups" => {
                for group in entry.value.items() {
                    let Some(name) = group.text().filter(|n| known(n)) else {
                        continue;
                    };
                    if !name.starts_with("group.")
                        && systems.iter().all(|s| s == "iphoneos")
                        && !systems.is_empty()
                    {
                        tell(
                            group.line,
                            Severity::High,
                            format!(
                                "the group `{name}` does not begin with `group.`: no profile can hold it"
                            ),
                        );
                    }
                }
            }
            "com.apple.developer.associated-domains" => {
                for domain in entry.value.items() {
                    let Some(name) = domain.text().filter(|n| known(n)) else {
                        continue;
                    };
                    let right = (name.split_once(':')).is_some_and(|(service, host)| {
                        [
                            "applinks",
                            "webcredentials",
                            "activitycontinuation",
                            "appclips",
                        ]
                        .contains(&service)
                            && !host.contains('/')
                            && !host.is_empty()
                    });
                    if !right {
                        tell(
                            domain.line,
                            Severity::High,
                            format!("`{name}` is no domain: it is written `applinks:example.org`"),
                        );
                    }
                }
            }
            "aps-environment" => {
                let value = entry.value.text().unwrap_or_default();
                if known(value) && !["development", "production"].contains(&value) {
                    tell(
                        entry.line,
                        Severity::High,
                        format!("aps-environment `{value}`: it is `development` or `production`"),
                    );
                }
            }
            _ => {}
        }
    }
}

/// The `Info.plist` of an application or of an extension.
fn info(
    disk: &mut Disk,
    project: &Project,
    target: &Target,
    configuration: &Configuration,
    made: &dyn Fn(&Path) -> bool,
    place: &str,
    out: &mut Vec<Finding>,
) {
    let of = &configuration.settings;
    let whence = |key: &str| {
        of.whence(key)
            .map_or((project.file.clone(), target.line), |w| {
                (w.file.clone(), w.line)
            })
    };
    let info = Info::of(disk, project, configuration);
    if let Some(path) = &info.file {
        let (file, line) = whence("INFOPLIST_FILE");
        if !other_case(disk, path, &file, line, place, out) {
            if !made(path) {
                out.push(finding(
                    "missing-file",
                    Severity::High,
                    &file,
                    line,
                    place,
                    format!(
                        "its Info.plist, {}, is not there: the build stops",
                        shown(path)
                    ),
                ));
            }
            return;
        }
        if target.resources.contains(path) {
            out.push(finding(
                "info-plist",
                Severity::High,
                &file,
                line,
                place,
                format!(
                    "{} is also among its resources: two commands make it, and the build stops",
                    shown(path)
                ),
            ));
        }
    } else if !info.made() && !of.partial && of.get("INFOPLIST_FILE").is_none_or(|f| f.is_empty()) {
        out.push(finding(
            "info-plist",
            Severity::High,
            &project.file,
            target.line,
            place,
            "it has no Info.plist, and none is made for it: it cannot be signed".into(),
        ));
        return;
    }
    // Its identifier.
    let identifier = info.say("CFBundleIdentifier");
    if let Some(id) = identifier.filter(|i| known(i)) {
        let wrong = |c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.');
        if let Some(c) = id.chars().find(|c| wrong(*c)) {
            let (file, line) = whence("PRODUCT_BUNDLE_IDENTIFIER");
            out.push(finding(
                "bundle-identifier",
                Severity::Medium,
                &file,
                line,
                place,
                format!("`{id}` has a `{c}`: Apple registers letters, digits, `-` and `.` only"),
            ));
        } else if id.is_empty() && !of.partial {
            out.push(finding(
                "bundle-identifier",
                Severity::High,
                &project.file,
                target.line,
                place,
                "it has no identifier (PRODUCT_BUNDLE_IDENTIFIER)".into(),
            ));
        }
    }
    // Its versions.
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        let (file, line) = info.place(project, target, key);
        match info.say(key) {
            Some(v) if known(&v) && !v.is_empty() && !plain_version(&v) => out.push(finding(
                "bundle-version",
                Severity::Medium,
                &file,
                line,
                place,
                format!("{key} `{v}`: the App Store takes one to three numbers, as `1.4.2`"),
            )),
            Some(v) if v.is_empty() && !of.partial => out.push(finding(
                "bundle-version",
                Severity::Medium,
                &file,
                line,
                place,
                format!("{key} is empty: the App Store refuses the application"),
            )),
            None if info.whole && published(configuration) => out.push(finding(
                "bundle-version",
                Severity::Medium,
                &file,
                line,
                place,
                format!("it has no {key}: the App Store refuses the application"),
            )),
            _ => {}
        }
    }
    let transport = info
        .value
        .as_ref()
        .and_then(|v| v.get("NSAppTransportSecurity"));
    let open = transport.and_then(|t| {
        t.entries()
            .iter()
            .find(|e| e.key == "NSAllowsArbitraryLoads")
    });
    if let Some(entry) = open.filter(|e| e.value.yes()) {
        let file = info.file.as_deref().map(shown).unwrap_or_default();
        out.push(finding(
            "cleartext",
            Severity::Medium,
            &file,
            entry.line,
            &target.name,
            "NSAllowsArbitraryLoads: the application may talk to any server without encryption"
                .into(),
        ));
    }
    // The set of its icons.
    let icon = of
        .get("ASSETCATALOG_COMPILER_APPICON_NAME")
        .filter(|n| known(n) && !n.is_empty());
    if let Some(name) = icon.filter(|_| target.is_app()) {
        let catalogs: Vec<&PathBuf> = (target.resources.iter())
            .filter(|p| p.extension().is_some_and(|e| e == "xcassets"))
            .collect();
        // One that is not there is already said.
        let whole = !catalogs.is_empty() && catalogs.iter().all(|c| disk.is_there(c));
        let set = |ending: &str| format!("{name}.{ending}");
        let there = target
            .resources
            .iter()
            .any(|p| p.file_name().is_some_and(|n| n == set("icon").as_str()))
            || catalogs.iter().any(|c| {
                disk.under(c).iter().any(|f| {
                    f.components().any(|p| {
                        let part = p.as_os_str().to_string_lossy();
                        part == set("appiconset")
                            || part == set("solidimagestack")
                            || part == set("brandassets")
                            || part == set("stickersiconset")
                    })
                })
            });
        if whole && !there {
            let (file, line) = whence("ASSETCATALOG_COMPILER_APPICON_NAME");
            out.push(finding(
                "app-icon",
                Severity::Medium,
                &file,
                line,
                place,
                format!("its icons `{name}` are in none of its catalogs: it has no icon"),
            ));
        }
    }
}

/// What the code of an application asks, and what its `Info.plist` and its privacy
/// manifest say.
fn code(disk: &mut Disk, project: &Project, target: &Target, out: &mut Vec<Finding>) {
    if !target.is_app() && !target.is_extension() {
        return;
    }
    // Its code, and that of the targets it is made with.
    let mut of = vec![target];
    let mut seen: HashSet<&str> = HashSet::from([target.name.as_str()]);
    let mut at = 0;
    while let Some(one) = of.get(at).copied() {
        at += 1;
        for needed in project
            .targets
            .iter()
            .filter(|t| one.needs.contains(&t.name))
        {
            let part = !needed.is_app() && !needed.is_extension() && !needed.is_test();
            if part && seen.insert(&needed.name) {
                of.push(needed);
            }
        }
    }
    let mut uses: BTreeMap<usize, (String, usize)> = BTreeMap::new();
    let mut reasons: BTreeMap<usize, (String, usize)> = BTreeMap::new();
    let mut old = None;
    static WEB: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\bUIWebView\b").ok());
    let endings = ["swift", "m", "mm"];
    for path in of.iter().flat_map(|t| &t.sources) {
        if !(path.extension()).is_some_and(|e| endings.contains(&&*e.to_string_lossy())) {
            continue;
        }
        let Some(text) = disk.text(path) else {
            continue;
        };
        let text = bare(&text);
        for (n, one) in USES.iter().enumerate() {
            if let Some(line) = one.line(&text) {
                uses.entry(n).or_insert_with(|| (shown(path), line));
            }
        }
        for (n, (_, _, pattern)) in REASONS.iter().enumerate() {
            if let Some(line) = line_of(pattern, &text) {
                reasons.entry(n).or_insert_with(|| (shown(path), line));
            }
        }
        if old.is_none() {
            old = (WEB.as_ref())
                .and_then(|w| line_of(w, &text))
                .map(|line| (shown(path), line));
        }
    }
    let Some(configuration) = main(target) else {
        return;
    };
    let systems = platforms(&configuration.settings);
    let phone = systems.contains("iphoneos");
    if let Some((file, line)) = old.filter(|_| phone) {
        out.push(finding(
            "web-view",
            Severity::High,
            &file,
            line,
            &target.name,
            "UIWebView: the App Store refuses an application that has it (WKWebView replaces it)"
                .into(),
        ));
    }
    let info = Info::of(disk, project, configuration);
    if info.whole {
        for (n, (file, line)) in uses {
            let one = &USES[n];
            if one.ios && !phone {
                continue;
            }
            let said = one.keys.iter().find_map(|k| info.say(k));
            let missing = match said {
                None => "says nothing for it",
                Some(text) if text.trim().is_empty() => "says it with an empty text",
                Some(_) => continue,
            };
            out.push(finding(
                "usage-description",
                Severity::High,
                &file,
                line,
                &target.name,
                format!(
                    "it asks for {}, and its Info.plist {missing} ({}): the system refuses it, or ends the application",
                    one.what, one.keys[0]
                ),
            ));
        }
    }
    if !phone || !target.is_app() && !target.is_extension() || reasons.is_empty() {
        return;
    }
    let manifests: Vec<PathBuf> = (of.iter().flat_map(|t| &t.resources))
        .filter(|p| p.extension().is_some_and(|e| e == "xcprivacy"))
        .cloned()
        .collect();
    let mut told: HashSet<String> = HashSet::new();
    for path in &manifests {
        let Some(value) = disk.read(path).and_then(|b| plist::parse(&b).ok()) else {
            // It is there, and said elsewhere to be unreadable.
            return;
        };
        for one in (value.get("NSPrivacyAccessedAPITypes").map(Value::items)).unwrap_or_default() {
            let reasons = one.get("NSPrivacyAccessedAPITypeReasons").map(Value::items);
            if reasons.is_some_and(|r| !r.is_empty()) {
                told.extend(one.say("NSPrivacyAccessedAPIType").map(str::to_owned));
            }
        }
    }
    for (n, (file, line)) in reasons {
        let (category, what, _) = &REASONS[n];
        if told.contains(*category) {
            continue;
        }
        let where_ = match manifests.first() {
            Some(path) => format!("{} gives no reason for it", shown(path)),
            None => "it has no privacy manifest (PrivacyInfo.xcprivacy)".to_owned(),
        };
        out.push(finding(
            "privacy-manifest",
            Severity::Medium,
            &file,
            line,
            &target.name,
            format!("it uses {what}, and {where_}: the App Store asks for one ({category})"),
        ));
    }
}

/// What the targets say of each other.
fn relations(disk: &mut Disk, project: &Project, out: &mut Vec<Finding>) {
    let named = |name: &str| project.targets.iter().find(|t| t.name == name);
    for target in &project.targets {
        for configuration in &target.configurations {
            let of = &configuration.settings;
            let place = format!("{}, {}", target.name, configuration.name);
            let whence = |settings: &Settings, key: &str, line: usize| {
                (settings.whence(key))
                    .map_or((project.file.clone(), line), |w| (w.file.clone(), w.line))
            };
            // What is carried by an application is of it.
            for inside in target.carries.iter().filter_map(|n| named(n)) {
                let Some(other) = inside.configuration(&configuration.name) else {
                    continue;
                };
                if !inside.is_extension() && !inside.is_app() {
                    continue;
                }
                let theirs = Info::of(disk, project, other);
                let ours = Info::of(disk, project, configuration);
                let ids = (
                    ours.say("CFBundleIdentifier"),
                    theirs.say("CFBundleIdentifier"),
                );
                if let (Some(app), Some(id)) = &ids
                    && known(app)
                    && known(id)
                    && !app.is_empty()
                    && !id.is_empty()
                    && !(id.strip_prefix(app.as_str()))
                        .is_some_and(|r| r.starts_with('.') && r.len() > 1)
                {
                    let (file, line) =
                        whence(&other.settings, "PRODUCT_BUNDLE_IDENTIFIER", inside.line);
                    out.push(finding(
                        "bundle-identifier",
                        Severity::High,
                        &file,
                        line,
                        &format!("{}, {}", inside.name, other.name),
                        format!(
                            "`{id}` is carried by `{app}`, and does not begin with `{app}.`: the build stops"
                        ),
                    ));
                }
                for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
                    if let (Some(app), Some(its)) = (ours.say(key), theirs.say(key))
                        && known(&app)
                        && known(&its)
                        && !app.is_empty()
                        && app != its
                        && published(configuration)
                    {
                        let (file, line) = theirs.place(project, inside, key);
                        out.push(finding(
                            "bundle-version",
                            Severity::Low,
                            &file,
                            line,
                            &format!("{}, {}", inside.name, other.name),
                            format!(
                                "{key} `{its}`, and `{app}` in {}, which carries it: the App Store wants the same",
                                target.name
                            ),
                        ));
                    }
                }
                let teams = (
                    of.get("DEVELOPMENT_TEAM"),
                    other.settings.get("DEVELOPMENT_TEAM"),
                );
                if let (Some(app), Some(its)) = teams
                    && known(&app)
                    && known(&its)
                    && !app.is_empty()
                    && !its.is_empty()
                    && app != its
                {
                    let (file, line) = whence(&other.settings, "DEVELOPMENT_TEAM", inside.line);
                    out.push(finding(
                        "signing",
                        Severity::High,
                        &file,
                        line,
                        &format!("{}, {}", inside.name, other.name),
                        format!(
                            "its team is `{its}`, and that of {}, which carries it, `{app}`: it is not installed",
                            target.name
                        ),
                    ));
                }
            }
            // What is needed must run where the one that needs it runs.
            for needed in target.needs.iter().filter_map(|n| named(n)) {
                let part = needed
                    .kind
                    .as_deref()
                    .is_some_and(|k| k.contains("framework") || k.contains("library"));
                let hosted = target.kind.as_deref() == Some("bundle.unit-test") && needed.is_app();
                let swift = needed
                    .sources
                    .iter()
                    .any(|p| p.extension().is_some_and(|e| e == "swift"));
                let Some(other) = needed.configuration(&configuration.name) else {
                    continue;
                };
                if !(part || hosted) || !swift || !imports(disk, target, needed, other) {
                    continue;
                }
                let (mine, theirs) = (platforms(of), platforms(&other.settings));
                for (key, sdk, system, _) in MINIMUMS {
                    if !mine.contains(sdk) || !theirs.contains(sdk) {
                        continue;
                    }
                    let (Some(a), Some(b)) = (of.get(key), other.settings.get(key)) else {
                        continue;
                    };
                    let (Some(ours), Some(its)) = (version(&a), version(&b)) else {
                        continue;
                    };
                    if ours < its {
                        let (file, line) = whence(of, key, target.line);
                        out.push(finding(
                            "minimum-version",
                            Severity::High,
                            &file,
                            line,
                            &place,
                            format!(
                                "it is for {system} {a}, and {}, that it needs, for {system} {b}: Swift refuses to import it",
                                needed.name
                            ),
                        ));
                    }
                }
            }
            tests(project, target, configuration, &place, out);
        }
    }
}

/// Whether the code of a target imports another one.
fn imports(disk: &mut Disk, target: &Target, needed: &Target, of: &Configuration) -> bool {
    let module = (of.settings.get("PRODUCT_MODULE_NAME"))
        .or_else(|| of.settings.get("PRODUCT_NAME"))
        .filter(|m| known(m))
        .unwrap_or_else(|| needed.name.clone());
    let module: String = (module.chars())
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    let Ok(import) = Regex::new(&format!(r"\bimport\s+{module}\b")) else {
        return false;
    };
    (target.sources.iter())
        .filter(|p| p.extension().is_some_and(|e| e == "swift"))
        .any(|p| disk.text(p).is_some_and(|t| import.is_match(&bare(&t))))
}

/// The application a test target runs in.
fn tests(
    project: &Project,
    target: &Target,
    configuration: &Configuration,
    place: &str,
    out: &mut Vec<Finding>,
) {
    let of = &configuration.settings;
    let whence = |key: &str| {
        (of.whence(key)).map_or((project.file.clone(), target.line), |w| {
            (w.file.clone(), w.line)
        })
    };
    if !target.is_test() || of.partial {
        return;
    }
    let products: BTreeSet<String> = (project.targets.iter())
        .filter(|t| t.is_app())
        .filter_map(|t| t.configuration(&configuration.name))
        .filter_map(|c| c.settings.get("PRODUCT_NAME"))
        .collect();
    static APP: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"/([^/$()]+)\.app(?:/|$)").ok());
    let host = of.get("TEST_HOST").unwrap_or_default();
    let host = (APP.as_ref())
        .and_then(|a| a.captures(&host))
        .map(|c| c[1].to_owned());
    if let Some(app) = host
        && !products.contains(&app)
        && products.iter().all(|p| known(p))
    {
        let (file, line) = whence("TEST_HOST");
        out.push(finding(
            "test-host",
            Severity::High,
            &file,
            line,
            place,
            format!("its tests run in `{app}.app`, that no target makes"),
        ));
    }
    let app = of
        .get("TEST_TARGET_NAME")
        .filter(|n| known(n) && !n.is_empty());
    if let Some(app) = app.filter(|_| target.is_ui_test())
        && !project.targets.iter().any(|t| t.name == app)
    {
        let (file, line) = whence("TEST_TARGET_NAME");
        out.push(finding(
            "test-host",
            Severity::High,
            &file,
            line,
            place,
            format!("its tests open `{}`, which is no target", say(&app)),
        ));
    }
}

/// The schemes, with the projects they name.
pub fn schemes(disk: &mut Disk, scan: &Scan, out: &mut Vec<Finding>) {
    for held in &scan.schemes {
        let scheme = &held.scheme;
        let mut configurations: BTreeSet<&str> = BTreeSet::new();
        let mut whole = true;
        for (what, of) in [("builds", &scheme.builds), ("tests", &scheme.tests)] {
            for one in of {
                let Some(path) = &one.project else {
                    whole = false;
                    continue;
                };
                let Some(project) = scan.projects.iter().find(|p| p.path == *path) else {
                    whole = false;
                    // A package, a project of others, or one that cannot be read.
                    let ours = path.extension().is_some_and(|e| e == "xcodeproj");
                    if ours && disk.look(path) == Found::No && !crate::of_others(path) {
                        out.push(finding(
                            "scheme-target",
                            Severity::High,
                            &scheme.file,
                            one.line,
                            &scheme.name,
                            format!(
                                "it {what} `{}` of {}, which is not there",
                                one.name,
                                shown(path)
                            ),
                        ));
                    }
                    continue;
                };
                configurations.extend(project.configurations.iter().map(String::as_str));
                let there = (project.targets.iter()).any(|t| t.id == one.id || t.name == one.name);
                // What is not there is not built, or its tests are not run.
                let severity = match what {
                    "builds" => Severity::High,
                    _ => Severity::Medium,
                };
                if !there {
                    out.push(finding(
                        "scheme-target",
                        severity,
                        &scheme.file,
                        one.line,
                        &scheme.name,
                        format!(
                            "it {what} `{}`, which is no target of {}",
                            one.name,
                            shown(path)
                        ),
                    ));
                }
            }
        }
        for (action, name, line) in &scheme.configurations {
            if whole && !configurations.is_empty() && !configurations.contains(name.as_str()) {
                out.push(finding(
                    "scheme-configuration",
                    Severity::High,
                    &scheme.file,
                    *line,
                    &scheme.name,
                    format!("its action {action} is for the configuration `{name}`, that the project does not have"),
                ));
            }
        }
        for (plan, line) in &scheme.plans {
            if !other_case(disk, plan, &scheme.file, *line, &scheme.name, out) {
                out.push(finding(
                    "scheme-plan",
                    Severity::High,
                    &scheme.file,
                    *line,
                    &scheme.name,
                    format!("its test plan {} is not there", shown(plan)),
                ));
            }
        }
    }
    for project in &scan.projects {
        let of = |held: &&crate::Held| {
            held.holder == project.path
                || (scan.workspaces.iter())
                    .any(|w| w.path == held.holder && w.projects.contains(&project.path))
        };
        let apps = project.targets.iter().any(Target::is_app);
        if apps && !scan.schemes.iter().filter(of).any(|h| h.shared) {
            out.push(finding(
                "scheme-shared",
                Severity::Low,
                &project.file,
                1,
                &project.name,
                "no scheme is shared: another machine has those Xcode makes, one for each target"
                    .into(),
            ));
        }
    }
}
