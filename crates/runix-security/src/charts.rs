//! The charts of Helm of a project, as `helm template` writes them with their own values:
//! their templates are no YAML before. Helm is that of the machine; a chart that could not
//! be written is said, and why.

use std::path::Path;
use std::process::Command;

use crate::iac::{Finding, allowed, documents, yaml_findings};

/// The charts a project holds, by the folder of each: those a chart brings in its own
/// `charts/` are written with it.
pub(crate) fn of(files: &[String]) -> Vec<String> {
    let folders: Vec<&str> = (files.iter())
        .filter_map(|file| file.strip_suffix("Chart.yaml"))
        .filter(|folder| folder.is_empty() || folder.ends_with('/'))
        .collect();
    (folders.iter())
        .filter(|folder| {
            !(folders.iter()).any(|other| {
                (folder.strip_prefix(other)).is_some_and(|rest| rest.starts_with("charts/"))
            })
        })
        .map(|folder| (*folder).to_owned())
        .collect()
}

/// What is wrong in a chart, how many objects it makes; or why it was not written.
pub(crate) fn findings(root: &Path, folder: &str) -> Result<(Vec<Finding>, usize), String> {
    let at = root.join(folder);
    let about = std::fs::read_to_string(at.join("Chart.yaml")).map_err(|e| e.to_string())?;
    // One that others use makes nothing alone.
    let library = |l: &str| {
        (l.strip_prefix("type:")).is_some_and(|t| t.trim().trim_matches(['"', '\'']) == "library")
    };
    if about.lines().any(library) {
        return Ok((Vec::new(), 0));
    }
    let out = Command::new("helm")
        .args(["template", "release", "."])
        .current_dir(&at)
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "helm is not installed here".to_owned(),
            _ => format!("helm: {e}"),
        })?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let mut lines = said.lines().map(str::trim).filter(|l| !l.is_empty());
        let why = (lines.clone().find(|l| l.starts_with("Error:"))).or_else(|| lines.next());
        return Err(why.unwrap_or("helm template failed").to_owned());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let (mut found, mut objects) = (Vec::new(), 0);
    for (_, document) in documents(&text) {
        // `# Source: NAME/templates/web.yaml`, where NAME is that of the chart.
        let source = (document.lines())
            .find_map(|l| l.strip_prefix("# Source: "))
            .and_then(|s| s.split_once('/'));
        let template = source.map_or("Chart.yaml", |(_, path)| path.trim());
        let written = std::fs::read_to_string(at.join(template));
        // That of a chart kept packed is in no file of the project.
        let (template, written) = match written {
            Ok(written) => (template, written),
            Err(_) => ("Chart.yaml", about.clone()),
        };
        let allow = allowed(&written);
        let (mut here, manifests, _) = yaml_findings(&format!("{folder}{template}"), &document);
        here.retain(|f| !allow.iter().any(|a| a == f.rule));
        for finding in &mut here {
            // The document of the template that makes an object of this kind.
            let kind = finding.place.split('/').next().unwrap_or_default();
            let kind = format!("kind: {kind}");
            finding.line = (documents(&written).iter())
                .find(|(_, d)| d.lines().any(|l| l.trim_end() == kind))
                .map_or(1, |(line, _)| *line);
        }
        found.extend(here);
        objects += manifests;
    }
    Ok((found, objects))
}
