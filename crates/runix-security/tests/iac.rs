//! `runix iac` on what is not written as it is applied: the charts of Helm, written by the
//! Helm of the machine, and Terraform in JSON.

use std::path::{Path, PathBuf};

use runix_security::iac::scan;

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-iac-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (file, text) in files {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

fn told(root: &Path, rules: &[&str]) -> Vec<(String, usize, String)> {
    (scan(root).findings.into_iter())
        .filter(|f| rules.contains(&f.rule))
        .map(|f| (f.file.replace('\\', "/"), f.line, f.rule.to_owned()))
        .collect()
}

const POD: &str = "apiVersion: v1\nkind: Pod\nmetadata: { name: {{ .Release.Name }}-NAME }\nspec:\n  containers:\n    - name: a\n      image: a:1\n      securityContext: { privileged: {{ .Values.open }} }\n";

#[test]
fn a_chart_is_looked_at_as_helm_writes_it() {
    let web = format!(
        "# A service first.\napiVersion: v1\nkind: Service\nmetadata: {{ name: web }}\n---\n{POD}"
    )
    .replace("NAME", "web");
    let sub = POD.replace("NAME", "sub");
    let allowed = format!(
        "{{{{/* # runix:allow k8s-privileged */}}}}\n{}",
        POD.replace("NAME", "allowed")
    );
    let root = project(
        "chart",
        &[
            (
                "deploy/Chart.yaml",
                "apiVersion: v2\nname: shop\nversion: 1.0.0\n",
            ),
            ("deploy/values.yaml", "open: true\nsub: { open: true }\n"),
            ("deploy/templates/web.yaml", &web),
            ("deploy/templates/allowed.yaml", &allowed),
            (
                "deploy/charts/sub/Chart.yaml",
                "apiVersion: v2\nname: sub\nversion: 1.0.0\n",
            ),
            ("deploy/charts/sub/values.yaml", "open: false\n"),
            ("deploy/charts/sub/templates/sub.yaml", &sub),
            (
                "lib/Chart.yaml",
                "apiVersion: v2\nname: lib\ntype: library\nversion: 1.0.0\n",
            ),
            (
                "needs/Chart.yaml",
                "apiVersion: v2\nname: needs\nversion: 1.0.0\ndependencies:\n  - { name: db, version: 1.0.0, repository: \"https://example.org\" }\n",
            ),
            (
                "plain/pod.yaml",
                &POD.replace("{{ .Release.Name }}-NAME", "p")
                    .replace("{{ .Values.open }}", "true"),
            ),
        ],
    );
    let whole = scan(&root);
    let plain = ("plain/pod.yaml".to_owned(), 1, "k8s-privileged".to_owned());
    if std::process::Command::new("helm")
        .arg("version")
        .output()
        .is_err()
    {
        eprintln!("skipped: no helm here");
        assert_eq!(whole.unread.len(), 2);
        assert!(
            whole
                .unread
                .iter()
                .all(|(_, why)| why.contains("not installed"))
        );
        assert_eq!(told(&root, &["k8s-privileged"]), [plain]);
        return;
    }
    assert_eq!((whole.charts, whole.manifests), (2, 4));
    assert_eq!(whole.unread.len(), 1);
    assert_eq!(whole.unread[0].0, "needs/");
    assert!(whole.unread[0].1.contains("db"), "{:?}", whole.unread);
    let privileged = "k8s-privileged".to_owned();
    assert_eq!(
        told(&root, &["k8s-privileged"]),
        [
            (
                "deploy/charts/sub/templates/sub.yaml".to_owned(),
                1,
                privileged.clone()
            ),
            ("deploy/templates/web.yaml".to_owned(), 6, privileged),
            plain,
        ]
    );
    let _ = std::fs::remove_dir_all(root);
}

/// The pieces that Kustomize lays over an object are not accused of what they leave out,
/// but of what they write.
#[test]
fn the_patches_of_kustomize() {
    let deployment = |container: &str| {
        format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata: {{ name: app }}\nspec:\n  template:\n    spec:\n      containers:\n        - name: app\n{container}"
        )
    };
    let root = project(
        "kustomize",
        &[
            (
                "base/kustomization.yaml",
                "resources: [app.yaml]\nimages:\n  - { name: example.org/app, newTag: \"1.4\" }\n",
            ),
            (
                "base/app.yaml",
                &deployment("          image: example.org/app:latest\n"),
            ),
            (
                "prod/kustomization.yaml",
                "resources: [../base]\npatches:\n  - path: ./more.yaml\n  - path: ../shared/open.yaml\npatchesStrategicMerge:\n  - |-\n    kind: Deployment\n",
            ),
            (
                "prod/more.yaml",
                &deployment("          env: [{ name: A, value: b }]\n"),
            ),
            (
                "shared/open.yaml",
                &deployment("          securityContext: { privileged: true, runAsUser: 0 }\n"),
            ),
        ],
    );
    let found = scan(&root).findings;
    let of = |file: &str| {
        let mut rules: Vec<&str> = (found.iter())
            .filter(|f| f.file.replace('\\', "/") == file)
            .map(|f| f.rule)
            .collect();
        rules.sort();
        rules
    };
    assert_eq!(of("prod/more.yaml"), [""; 0]);
    assert_eq!(of("shared/open.yaml"), ["k8s-privileged", "k8s-root"]);
    let base = of("base/app.yaml");
    assert!(base.contains(&"k8s-no-limits") && !base.contains(&"k8s-latest"));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn terraform_in_json() {
    let root = project(
        "json",
        &[
            (
                "main.tf.json",
                r#"{
  "variable": { "anyone": { "default": "0.0.0.0/0" } },
  "resource": {
    "aws_security_group": {
      "ssh": {
        "ingress": { "from_port": 22, "to_port": 22, "protocol": "tcp", "cidr_blocks": ["${var.anyone}"] }
      },
      "inside": {
        "ingress": [{ "from_port": 22, "to_port": 22, "protocol": "tcp", "cidr_blocks": ["10.0.0.0/8"] }]
      }
    },
    "aws_db_instance": {
      "main": [{ "storage_encrypted": true,
        "password": "hunter2hunter2" }]
    }
  }
}
"#,
            ),
            (
                "prod.tfvars.json",
                "{\n  \"region\": \"eu\",\n  \"db_password\": \"hunter2hunter2\"\n}\n",
            ),
        ],
    );
    let all = scan(&root);
    assert_eq!(all.terraform, 2);
    let at: Vec<(String, usize)> = (all.findings.iter())
        .filter(|f| f.severity >= runix_security::vulns::Severity::High)
        .map(|f| (f.file.clone(), f.line))
        .collect();
    let main = "main.tf.json".to_owned();
    assert_eq!(
        at,
        [
            (main.clone(), 6),
            (main, 14),
            ("prod.tfvars.json".to_owned(), 3)
        ],
        "{:#?}",
        all.findings
    );
    std::fs::write(root.join("main.tf.json"), "{").unwrap();
    assert!((scan(&root).findings.iter()).any(|f| f.file == "main.tf.json"));
    let _ = std::fs::remove_dir_all(root);
}
