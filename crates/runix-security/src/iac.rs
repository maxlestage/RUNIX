//! Infrastructure as code: the Dockerfiles, the Kubernetes manifests and the Compose
//! files of a project, checked for the settings that open a machine or a cluster to
//! whoever runs in a container (privileged containers, the Docker socket, the namespaces
//! of the host, root, added capabilities), for secrets written in them, scripts piped
//! from the network, and images that change under the same name (`latest`). Those of
//! Terraform and OpenTofu are in [`crate::terraform`].
//!
//! A file ignores a rule with a comment that names it: `# runix:allow dockerfile-root`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::Value;

use crate::vulns::Severity;
use crate::{charts, terraform};

/// A setting found wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub rule: &'static str,
    pub severity: Severity,
    pub file: String,
    /// The line of the instruction (Dockerfile), or of the start of the document.
    pub line: usize,
    /// Where in the file: the stage, the object and its container, or the service.
    pub place: String,
    pub message: String,
}

/// What was looked at.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub findings: Vec<Finding>,
    pub dockerfiles: usize,
    pub manifests: usize,
    pub compose: usize,
    /// The files of Terraform or OpenTofu.
    pub terraform: usize,
    /// The charts of Helm, their objects being among the manifests.
    pub charts: usize,
    /// The charts that could not be written, by their folder, and why.
    pub unread: Vec<(String, String)>,
}

/// The files of a project that are Dockerfiles, Kubernetes manifests, Compose files or
/// Terraform, and what is wrong in them, the most serious first.
pub fn scan(root: &Path) -> Scan {
    let mut out = Scan::default();
    // The files of each module, together: one declares the variables of the others.
    // With, for one in JSON, the line of each of those it was made into.
    #[allow(clippy::type_complexity)]
    let mut modules: BTreeMap<PathBuf, Vec<(String, String, Vec<usize>)>> = BTreeMap::new();
    let files = crate::leaks::files(root);
    let names: Vec<String> = (files.iter())
        .map(|f| f.display().to_string().replace('\\', "/"))
        .collect();
    let mut written = Vec::new();
    for folder in charts::of(&names) {
        match charts::findings(root, &folder) {
            Ok((findings, manifests)) => {
                out.charts += 1;
                out.manifests += manifests;
                out.findings.extend(findings);
                written.push(folder);
            }
            Err(why) => out.unread.push((folder, why)),
        }
    }
    // Looked at as Helm writes them, and not once more as they are.
    let of_chart = |name: &str| {
        (written.iter()).any(|folder| {
            (name.strip_prefix(folder.as_str())).is_some_and(|rest| {
                ["templates/", "charts/"]
                    .iter()
                    .any(|d| rest.starts_with(d))
            })
        })
    };
    let kustomize = Kustomize::of(root, &names);
    for (relative, whole) in files.iter().zip(&names) {
        let path = root.join(relative);
        let name = relative
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dockerfile = is_dockerfile(&name);
        let yaml = (name.ends_with(".yml") || name.ends_with(".yaml")) && !of_chart(whole);
        let terraform = terraform::is_terraform(&name);
        // The modules and the providers it downloaded are not of the project.
        let brought = |c: std::path::Component<'_>| c.as_os_str() == ".terraform";
        if relative.components().any(brought) {
            continue;
        }
        if terraform::is_state(&name) {
            let file = relative.display().to_string();
            out.findings.push(terraform::state_finding(&file));
        }
        if !dockerfile && !yaml && !terraform {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let file = relative.display().to_string();
        if dockerfile {
            out.dockerfiles += 1;
            out.findings.extend(dockerfile_findings(&file, &text));
        } else if terraform {
            let folder = relative.parent().unwrap_or(Path::new("")).to_owned();
            let (text, lines) = match name.ends_with(".json") {
                true => terraform::of_json(&name, &text),
                false => (text, Vec::new()),
            };
            modules.entry(folder).or_default().push((name, text, lines));
        } else {
            let (mut findings, manifests, compose) = yaml_findings(&file, &text);
            findings.retain(|finding| kustomize.leaves(whole, &text, finding));
            out.manifests += manifests;
            out.compose += usize::from(compose);
            out.findings.extend(findings);
        }
    }
    for (folder, files) in &modules {
        out.terraform += files.len();
        let scope = terraform::Scope::of(
            files
                .iter()
                .map(|(n, t, _)| (n.trim_end_matches(".json"), t.as_str())),
        );
        for (name, text, lines) in files {
            let file = folder.join(name).display().to_string();
            let kind = file.trim_end_matches(".json");
            let mut found = terraform::findings_in(kind, text, &scope);
            for finding in found.iter_mut().filter(|_| !lines.is_empty()) {
                let from = lines.get(finding.line.saturating_sub(1));
                finding.line = from.copied().unwrap_or(1);
                finding.file.clone_from(&file);
            }
            out.findings.extend(found);
        }
    }
    out.findings.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.file.cmp(&b.file))
            .then(a.line.cmp(&b.line))
    });
    out
}

/// What Kustomize makes of the manifests of a project: some are only pieces of an object,
/// laid over the whole one, and the tags of some images are set apart.
#[derive(Default)]
struct Kustomize {
    patches: HashSet<String>,
    /// The images it gives a tag or a digest, by their name.
    images: HashSet<String>,
}

impl Kustomize {
    fn of(root: &Path, names: &[String]) -> Kustomize {
        let mut out = Kustomize::default();
        for name in names {
            let (folder, file) = name.rsplit_once('/').unwrap_or(("", name));
            if !["kustomization.yaml", "kustomization.yml", "Kustomization"].contains(&file) {
                continue;
            }
            let text = std::fs::read_to_string(root.join(name)).unwrap_or_default();
            let Ok(said) = serde_saphyr::from_str::<Value>(&text) else {
                continue;
            };
            let list = |key: &str| said[key].as_array().cloned().unwrap_or_default();
            let patches = (list("patches").into_iter())
                .chain(list("patchesJson6902"))
                .map(|patch| patch["path"].clone())
                .chain(list("patchesStrategicMerge"));
            for patch in patches {
                // Or the patch itself, written there.
                let path = patch.as_str().filter(|p| !p.contains('\n'));
                out.patches.extend(path.and_then(|p| joined(folder, p)));
            }
            for image in list("images") {
                let tag = image["newTag"].as_str().is_some_and(|tag| tag != "latest");
                if let Some(name) = image["name"].as_str()
                    && (tag || image["digest"].is_string())
                {
                    out.images.insert(name.to_owned());
                }
            }
        }
        out
    }

    /// Whether a finding stays: nothing is said of what a piece of an object does not write,
    /// nor of a tag set apart.
    fn leaves(&self, file: &str, text: &str, finding: &Finding) -> bool {
        let unwritten = match finding.rule {
            "k8s-no-limits" | "k8s-writable-root" => true,
            "k8s-root" => finding.severity == Severity::Medium,
            "k8s-privilege-escalation" => !text.contains("allowPrivilegeEscalation: true"),
            _ => false,
        };
        let tagged = || {
            let image = finding.message.strip_prefix("image ")?;
            let image = image.split(": no tag").next()?;
            let name = image.strip_suffix(":latest").unwrap_or(image);
            Some(self.images.contains(name))
        };
        !(unwritten && self.patches.contains(file))
            && !(finding.rule == "k8s-latest" && tagged().unwrap_or(false))
    }
}

/// A path said from a folder of the project, from its root; none out of it.
fn joined(folder: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|p| !p.is_empty()).collect();
    for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
        match part {
            ".." => drop(parts.pop()?),
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

fn is_dockerfile(name: &str) -> bool {
    name == "Dockerfile"
        || name == "Containerfile"
        || name.starts_with("Dockerfile.")
        || name.ends_with(".Dockerfile")
        || name.ends_with(".dockerfile")
}

/// The rules a file ignores (`runix:allow RULE`, in a comment).
pub(crate) fn allowed(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.split_once('#').map(|(_, c)| c))
        .filter_map(|c| c.split_once("runix:allow").map(|(_, r)| r))
        .flat_map(|r| r.split([' ', ',']).map(str::trim).map(str::to_owned))
        .filter(|r| !r.is_empty())
        .collect()
}

/// A name that holds a secret: a password, a token, a key.
pub(crate) fn secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    [
        "PASSWORD",
        "PASSWD",
        "SECRET",
        "TOKEN",
        "API_KEY",
        "APIKEY",
        "PRIVATE_KEY",
        "ACCESS_KEY",
    ]
    .iter()
    .any(|w| upper.contains(w))
}

/// An image whose content changes under the same name: no tag, or `latest`, and no
/// digest.
fn floating(image: &str) -> bool {
    if image.contains('@') || image.contains('$') || image == "scratch" {
        return false;
    }
    // The tag follows the last `:` after the last `/` (a registry may have a port).
    let last = image.rsplit('/').next().unwrap_or(image);
    match last.split_once(':') {
        None => true,
        Some((_, tag)) => tag == "latest",
    }
}

/// The instructions of a Dockerfile: (line, keyword, arguments), continuations joined.
fn instructions(text: &str) -> Vec<(usize, String, String)> {
    let mut out: Vec<(usize, String, String)> = Vec::new();
    let mut pending: Option<(usize, String)> = None;
    for (n, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if pending.is_none() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        if pending.is_some() && trimmed.starts_with('#') {
            continue;
        }
        let (start, mut joined) = pending.take().unwrap_or((n + 1, String::new()));
        let (body, continues) = match trimmed.strip_suffix('\\') {
            Some(body) => (body, true),
            None => (trimmed, false),
        };
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(body.trim());
        if continues {
            pending = Some((start, joined));
        } else {
            let (keyword, rest) = joined
                .split_once(char::is_whitespace)
                .unwrap_or((&joined, ""));
            out.push((start, keyword.to_ascii_uppercase(), rest.trim().to_owned()));
        }
    }
    if let Some((start, joined)) = pending {
        let (keyword, rest) = joined
            .split_once(char::is_whitespace)
            .unwrap_or((&joined, ""));
        out.push((start, keyword.to_ascii_uppercase(), rest.trim().to_owned()));
    }
    out
}

/// What is wrong in a Dockerfile.
pub fn dockerfile_findings(file: &str, text: &str) -> Vec<Finding> {
    let allow = allowed(text);
    let piped = Regex::new(r"\b(curl|wget)\b[^|;&]*\|\s*(sudo\s+)?(ba|z|da|k)?sh\b").unwrap();
    let sudo = Regex::new(r"(^|[;&|(]\s*|\s)sudo\s").unwrap();
    let world = Regex::new(r"chmod\s+(-R\s+)?(0?777|a\+rwx|ugo\+rwx)\b").unwrap();
    let mut found = Vec::new();
    let mut say = |rule: &'static str, severity, line, place: String, message: String| {
        if !allow.iter().any(|a| a == rule) {
            found.push(Finding {
                rule,
                severity,
                file: file.to_owned(),
                line,
                place,
                message,
            });
        }
    };
    // The user of a stage, with its line.
    type User = Option<(usize, String)>;
    // The stages so far, by name (Docker takes them in any case), each with its user.
    let mut stages: HashMap<String, User> = HashMap::new();
    let mut count = 0;
    // The last stage: where it starts, its name, and its user.
    type Stage = (usize, String, User);
    let mut last: Option<Stage> = None;
    for (line, keyword, args) in instructions(text) {
        let stage = last
            .as_ref()
            .map(|(_, name, _)| name.clone())
            .unwrap_or_default();
        match keyword.as_str() {
            "FROM" => {
                count += 1;
                let words: Vec<&str> = args
                    .split_whitespace()
                    .filter(|w| !w.starts_with("--"))
                    .collect();
                let image = words.first().copied().unwrap_or("");
                let name = match words.as_slice() {
                    [_, as_, name, ..] if as_.eq_ignore_ascii_case("as") => (*name).to_owned(),
                    _ => format!("stage {count}"),
                };
                // A stage built on another one keeps its user; an image whose tag says so
                // has one (those of distroless).
                let before = stages.get(&image.to_ascii_lowercase());
                let user = match before {
                    Some(user) => user.clone(),
                    None => (image.split('@').next())
                        .and_then(|i| i.rsplit('/').next()?.split_once(':'))
                        .filter(|(_, tag)| tag.split('-').any(|word| word == "nonroot"))
                        .map(|_| (line, "nonroot".to_owned())),
                };
                if before.is_none() && floating(image) {
                    say(
                        "dockerfile-latest",
                        Severity::Medium,
                        line,
                        name.clone(),
                        format!(
                            "FROM {image}: no tag, or `latest`: the build changes when the image does; give a version, or a digest"
                        ),
                    );
                }
                stages.insert(name.to_ascii_lowercase(), user.clone());
                last = Some((line, name, user));
            }
            "USER" => {
                if let Some((_, name, user)) = last.as_mut() {
                    *user = Some((line, args.clone()));
                    stages.insert(name.to_ascii_lowercase(), user.clone());
                }
            }
            "ENV" | "ARG" => {
                // `ENV A=1 B=2`, `ENV A 1`, `ARG A=1`; an ARG without a value is given at
                // build time, and is no secret written here.
                let pairs: Vec<(String, bool)> = if args.contains('=') {
                    args.split_whitespace()
                        .filter_map(|p| p.split_once('='))
                        .map(|(k, v)| (k.to_owned(), !v.is_empty() && !v.starts_with('$')))
                        .collect()
                } else if keyword == "ENV" {
                    let mut it = args.splitn(2, char::is_whitespace);
                    let key = it.next().unwrap_or("").to_owned();
                    let value = it.next().unwrap_or("").trim();
                    vec![(key, !value.is_empty() && !value.starts_with('$'))]
                } else {
                    Vec::new()
                };
                for (key, literal) in pairs {
                    if literal && secret_name(&key) {
                        say(
                            "dockerfile-secret",
                            Severity::High,
                            line,
                            stage.clone(),
                            format!(
                                "{keyword} {key}: a secret written in the image, for whoever pulls it; give it at run time, or as a build secret (RUN --mount=type=secret)"
                            ),
                        );
                    }
                }
            }
            "RUN" => {
                if piped.is_match(&args) {
                    say(
                        "dockerfile-pipe-shell",
                        Severity::High,
                        line,
                        stage.clone(),
                        "a script from the network piped to a shell, unchecked: download it, check its checksum, then run it".into(),
                    );
                }
                if sudo.is_match(&format!(" {args}")) {
                    say(
                        "dockerfile-sudo",
                        Severity::Medium,
                        line,
                        stage.clone(),
                        "sudo in the image: a build runs as root already, and a running container should not gain it".into(),
                    );
                }
                if world.is_match(&args) {
                    say(
                        "dockerfile-world-writable",
                        Severity::Medium,
                        line,
                        stage.clone(),
                        "files made writable by every user".into(),
                    );
                }
            }
            "ADD" => {
                let remote = args
                    .split_whitespace()
                    .any(|w| w.starts_with("http://") || w.starts_with("https://"));
                if remote && !args.contains("--checksum") {
                    say(
                        "dockerfile-add-url",
                        Severity::Medium,
                        line,
                        stage.clone(),
                        "ADD of a URL, unchecked: give --checksum, or download and check it in a RUN".into(),
                    );
                }
            }
            _ => {}
        }
    }
    if let Some((from, name, user)) = last {
        let root = match &user {
            None => true,
            Some((_, u)) => {
                let who = u.split(':').next().unwrap_or("").trim();
                who == "root" || who == "0"
            }
        };
        if root {
            say(
                "dockerfile-root",
                Severity::High,
                user.as_ref().map_or(from, |(l, _)| *l),
                name,
                "the image runs as root (no USER in its last stage, or USER root): give it a user of its own".into(),
            );
        }
    }
    found
}

/// The documents of a YAML file, each with its first line.
pub(crate) fn documents(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut start = 1;
    let mut current = String::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim_end() == "---" || line.starts_with("--- ") {
            if !current.trim().is_empty() {
                out.push((start, std::mem::take(&mut current)));
            }
            current.clear();
            start = n + 2;
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }
    if !current.trim().is_empty() {
        out.push((start, current));
    }
    out
}

/// What is wrong in a YAML file: the Kubernetes objects it holds and its Compose
/// services (a file of neither is not looked at). With how many objects it held, and
/// whether it was a Compose file.
pub fn yaml_findings(file: &str, text: &str) -> (Vec<Finding>, usize, bool) {
    let allow = allowed(text);
    let mut found = Vec::new();
    let mut objects = 0;
    let mut compose = false;
    for (line, document) in documents(text) {
        // A template (Helm, Jinja) is not YAML yet: not looked at.
        let Ok(value) = serde_saphyr::from_str::<Value>(&document) else {
            continue;
        };
        let mut say = |rule: &'static str, severity, place: String, message: String| {
            if !allow.iter().any(|a| a == rule) {
                found.push(Finding {
                    rule,
                    severity,
                    file: file.to_owned(),
                    line,
                    place,
                    message,
                });
            }
        };
        if value["apiVersion"].is_string() && value["kind"].is_string() {
            if let Some(pod) = pod_spec(&value) {
                objects += 1;
                let place = format!(
                    "{}/{}",
                    value["kind"].as_str().unwrap_or(""),
                    value["metadata"]["name"].as_str().unwrap_or("?")
                );
                kubernetes(pod, &place, &mut say);
            }
        } else if let Some(services) = value["services"].as_object().filter(|s| {
            s.values()
                .any(|v| v.get("image").is_some() || v.get("build").is_some())
        }) {
            compose = true;
            for (name, service) in services {
                compose_service(service, &format!("service {name}"), &mut say);
            }
        }
    }
    (found, objects, compose)
}

/// The pod of a workload: a Pod, the template of a Deployment, a StatefulSet, a
/// DaemonSet, a ReplicaSet or a Job, or the job template of a CronJob.
fn pod_spec(object: &Value) -> Option<&Value> {
    let spec = &object["spec"];
    let pod = match object["kind"].as_str()? {
        "Pod" => spec,
        "Deployment"
        | "StatefulSet"
        | "DaemonSet"
        | "ReplicaSet"
        | "Job"
        | "ReplicationController" => &spec["template"]["spec"],
        "CronJob" => &spec["jobTemplate"]["spec"]["template"]["spec"],
        _ => return None,
    };
    pod.is_object().then_some(pod)
}

const DANGEROUS_CAPABILITIES: [&str; 6] = [
    "ALL",
    "SYS_ADMIN",
    "NET_ADMIN",
    "SYS_PTRACE",
    "SYS_MODULE",
    "DAC_READ_SEARCH",
];

fn sockets(path: &str) -> bool {
    path.ends_with("docker.sock")
        || path.ends_with("containerd.sock")
        || path.ends_with("crio.sock")
}

fn kubernetes(
    pod: &Value,
    place: &str,
    say: &mut impl FnMut(&'static str, Severity, String, String),
) {
    for key in ["hostNetwork", "hostPID", "hostIPC"] {
        if pod[key] == Value::Bool(true) {
            say(
                "k8s-host-namespace",
                Severity::High,
                place.to_owned(),
                format!("{key}: the pod shares the namespace of its node"),
            );
        }
    }
    for volume in pod["volumes"].as_array().into_iter().flatten() {
        if let Some(path) = volume["hostPath"]["path"].as_str() {
            let name = volume["name"].as_str().unwrap_or("?");
            if sockets(path) {
                say(
                    "k8s-runtime-socket",
                    Severity::Critical,
                    place.to_owned(),
                    format!("volume {name}: {path}, the container runtime of the node: root on it"),
                );
            } else {
                say(
                    "k8s-host-path",
                    Severity::High,
                    place.to_owned(),
                    format!("volume {name}: {path}, a folder of the node"),
                );
            }
        }
    }
    let pod_context = &pod["securityContext"];
    let containers = pod["containers"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(pod["initContainers"].as_array().into_iter().flatten());
    for container in containers {
        let at = format!(
            "{place}, container {}",
            container["name"].as_str().unwrap_or("?")
        );
        let context = &container["securityContext"];
        if context["privileged"] == Value::Bool(true) {
            say(
                "k8s-privileged",
                Severity::Critical,
                at.clone(),
                "privileged: the container has every power of its node".into(),
            );
        }
        let user = context["runAsUser"]
            .as_i64()
            .or_else(|| pod_context["runAsUser"].as_i64());
        let non_root = context["runAsNonRoot"] == Value::Bool(true)
            || (context["runAsNonRoot"].is_null()
                && pod_context["runAsNonRoot"] == Value::Bool(true));
        if user == Some(0) {
            say(
                "k8s-root",
                Severity::High,
                at.clone(),
                "runAsUser: 0, it runs as root".into(),
            );
        } else if !non_root && user.is_none() {
            say(
                "k8s-root",
                Severity::Medium,
                at.clone(),
                "nothing keeps it from running as root: set runAsNonRoot: true (or a runAsUser)"
                    .into(),
            );
        }
        if context["allowPrivilegeEscalation"] != Value::Bool(false) {
            say(
                "k8s-privilege-escalation",
                Severity::Medium,
                at.clone(),
                "allowPrivilegeEscalation is not false: a process may gain more than its parent"
                    .into(),
            );
        }
        for capability in context["capabilities"]["add"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let name = capability.as_str().unwrap_or("").trim_start_matches("CAP_");
            if DANGEROUS_CAPABILITIES.contains(&name) {
                say(
                    "k8s-capabilities",
                    Severity::High,
                    at.clone(),
                    format!("capability {name} added"),
                );
            }
        }
        if let Some(image) = container["image"].as_str()
            && floating(image)
        {
            say(
                "k8s-latest",
                Severity::Medium,
                at.clone(),
                format!(
                    "image {image}: no tag, or `latest`: what runs changes when the image does"
                ),
            );
        }
        let limits = &container["resources"]["limits"];
        if limits["memory"].is_null() || limits["cpu"].is_null() {
            say(
                "k8s-no-limits",
                Severity::Low,
                at.clone(),
                "no limit of memory or CPU: it may take its node from the others".into(),
            );
        }
        if context["readOnlyRootFilesystem"] != Value::Bool(true) {
            say(
                "k8s-writable-root",
                Severity::Low,
                at,
                "its root filesystem is writable: readOnlyRootFilesystem: true".into(),
            );
        }
    }
}

fn compose_service(
    service: &Value,
    place: &str,
    say: &mut impl FnMut(&'static str, Severity, String, String),
) {
    if service["privileged"] == Value::Bool(true) {
        say(
            "compose-privileged",
            Severity::Critical,
            place.to_owned(),
            "privileged: the container has every power of its host".into(),
        );
    }
    for key in ["network_mode", "pid", "ipc"] {
        if service[key].as_str() == Some("host") {
            say(
                "compose-host-namespace",
                Severity::High,
                place.to_owned(),
                format!("{key}: host, the container shares the namespace of its host"),
            );
        }
    }
    for volume in service["volumes"].as_array().into_iter().flatten() {
        let source = volume
            .as_str()
            .map(|v| v.split(':').next().unwrap_or("").to_owned())
            .or_else(|| volume["source"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if sockets(&source) {
            say(
                "compose-runtime-socket",
                Severity::Critical,
                place.to_owned(),
                format!("{source} mounted: root on the host"),
            );
        }
    }
    for capability in service["cap_add"].as_array().into_iter().flatten() {
        let name = capability.as_str().unwrap_or("").trim_start_matches("CAP_");
        if DANGEROUS_CAPABILITIES.contains(&name) {
            say(
                "compose-capabilities",
                Severity::High,
                place.to_owned(),
                format!("capability {name} added"),
            );
        }
    }
    if let Some(image) = service["image"].as_str()
        && floating(image)
    {
        say(
            "compose-latest",
            Severity::Medium,
            place.to_owned(),
            format!("image {image}: no tag, or `latest`"),
        );
    }
    // `environment:` as a list of `KEY=value`, or as a map.
    let pairs: Vec<(String, String)> = match &service["environment"] {
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|e| e.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    match v {
                        Value::String(s) => s.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    },
                )
            })
            .collect(),
        _ => Vec::new(),
    };
    for (key, value) in pairs {
        if secret_name(&key) && !value.is_empty() && !value.starts_with('$') {
            say(
                "compose-secret",
                Severity::High,
                place.to_owned(),
                format!(
                    "{key}: a secret written in the file; take it from the environment (${{{key}}}) or a secrets: entry"
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(found: &[Finding]) -> Vec<(&str, Severity)> {
        found.iter().map(|f| (f.rule, f.severity)).collect()
    }

    #[test]
    fn a_dockerfile_is_checked_stage_by_stage() {
        let text = "\
FROM rust:1.95 AS build
RUN curl -fsSL https://sh.rustup.rs \\
    | sh -s -- -y
COPY . .
RUN cargo build --release

FROM debian
ENV API_TOKEN=abc123 LANG=C.UTF-8
ARG NPM_TOKEN
ADD https://example.org/tool.tar.gz /opt/
RUN chmod -R 777 /opt && sudo apt-get update
COPY --from=build /app /app
";
        let found = dockerfile_findings("Dockerfile", text);
        assert_eq!(
            rules(&found),
            [
                ("dockerfile-pipe-shell", Severity::High),
                ("dockerfile-latest", Severity::Medium),
                ("dockerfile-secret", Severity::High),
                ("dockerfile-add-url", Severity::Medium),
                ("dockerfile-sudo", Severity::Medium),
                ("dockerfile-world-writable", Severity::Medium),
                ("dockerfile-root", Severity::High),
            ]
        );
        // Lines as written: the continued RUN starts on 2, the last stage on 7.
        assert_eq!(found[0].line, 2);
        assert_eq!((found[1].line, found[1].place.as_str()), (7, "stage 2"));
        assert!(found[2].message.contains("ENV API_TOKEN"), "{:?}", found[2]);
        assert_eq!(found[6].line, 7);

        // Pinned, a user of its own, a stage named before, and a rule allowed.
        let good = "\
FROM rust:1.95@sha256:0123 AS build
FROM build AS test
FROM gcr.io/distroless/cc-debian12:nonroot
# runix:allow dockerfile-add-url
ADD https://example.org/tool.tar.gz /opt/
ADD --checksum=sha256:abcd https://example.org/other.tar.gz /opt/
ENV PASSWORD_FILE=
USER 10001:10001
";
        assert_eq!(dockerfile_findings("Dockerfile", good), []);
        // The user of the stage it is built on, or of an image that says it has one.
        let kept = "FROM debian:13 AS Base\nUSER app\nFROM base AS tools\nUSER root\n";
        assert_eq!(
            dockerfile_findings("Dockerfile", &format!("{kept}FROM base\n")),
            []
        );
        let found = dockerfile_findings("Dockerfile", &format!("{kept}FROM tools\n"));
        assert_eq!(rules(&found), [("dockerfile-root", Severity::High)]);
        let distroless = "FROM gcr.io/distroless/cc-debian12:nonroot\n";
        assert_eq!(dockerfile_findings("Dockerfile", distroless), []);
        // USER root at the end: root again.
        let back = "FROM alpine:3.22\nUSER app\nUSER root\n";
        let found = dockerfile_findings("Dockerfile", back);
        assert_eq!(rules(&found), [("dockerfile-root", Severity::High)]);
        assert_eq!(found[0].line, 3);
    }

    #[test]
    fn kubernetes_manifests_and_compose_files_are_checked() {
        let manifests = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: web
spec:
  template:
    spec:
      hostNetwork: true
      volumes:
        - name: docker
          hostPath:
            path: /var/run/docker.sock
      containers:
        - name: app
          image: nginx
          securityContext:
            privileged: true
            capabilities:
              add: [SYS_ADMIN]
---
apiVersion: batch/v1
kind: CronJob
metadata:
  name: backup
spec:
  jobTemplate:
    spec:
      template:
        spec:
          securityContext:
            runAsNonRoot: true
          containers:
            - name: backup
              image: registry.example.org:5000/backup:1.4@sha256:abc
              securityContext:
                allowPrivilegeEscalation: false
                readOnlyRootFilesystem: true
              resources:
                limits: { memory: 256Mi, cpu: 500m }
---
apiVersion: v1
kind: Service
metadata:
  name: web
";
        let (found, objects, compose) = yaml_findings("k8s/web.yaml", manifests);
        assert_eq!((objects, compose), (2, false));
        let mut got = rules(&found);
        got.sort();
        let mut want = vec![
            ("k8s-host-namespace", Severity::High),
            ("k8s-runtime-socket", Severity::Critical),
            ("k8s-privileged", Severity::Critical),
            ("k8s-root", Severity::Medium),
            ("k8s-privilege-escalation", Severity::Medium),
            ("k8s-capabilities", Severity::High),
            ("k8s-latest", Severity::Medium),
            ("k8s-no-limits", Severity::Low),
            ("k8s-writable-root", Severity::Low),
        ];
        want.sort();
        assert_eq!(got, want);
        assert!(
            found
                .iter()
                .all(|f| f.line == 1 && f.place.starts_with("Deployment/web"))
        );

        let compose = "\
services:
  app:
    image: example/app:2.1
    environment:
      DATABASE_PASSWORD: hunter2
      API_TOKEN: ${API_TOKEN}
  agent:
    image: example/agent
    privileged: true
    network_mode: host
    cap_add: [NET_ADMIN]
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock
      - data:/data
";
        let (found, objects, is_compose) = yaml_findings("compose.yml", compose);
        assert_eq!((objects, is_compose), (0, true));
        assert_eq!(
            rules(&found),
            [
                ("compose-privileged", Severity::Critical),
                ("compose-host-namespace", Severity::High),
                ("compose-runtime-socket", Severity::Critical),
                ("compose-capabilities", Severity::High),
                ("compose-latest", Severity::Medium),
                ("compose-secret", Severity::High),
            ]
        );
        assert_eq!(found[0].place, "service agent");
        assert_eq!(found[5].place, "service app");
        assert!(found[5].message.starts_with("DATABASE_PASSWORD:"));

        // A workflow of RUNIX, a template of Helm: neither.
        let (found, objects, compose) = yaml_findings(
            ".runix/pipeline.yml",
            "jobs:\n  test:\n    runner: linux\n    steps:\n      - run: make\n",
        );
        assert_eq!((found.len(), objects, compose), (0, 0, false));
        let (found, objects, _) = yaml_findings(
            "chart/templates/pod.yaml",
            "apiVersion: v1\nkind: Pod\nspec:\n  containers:\n{{- include \"c\" . }}\n",
        );
        assert_eq!((found.len(), objects), (0, 0));
    }
}
