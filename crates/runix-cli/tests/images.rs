//! `runix images`: an image of the catalogue built with a real Docker, where a job runs.

use std::process::Command;

fn runix(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(args)
        .output()
        .unwrap();
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

#[test]
fn an_image_of_the_catalogue_is_built_and_a_job_runs_in_it() {
    let (ok, said) = runix(&["images", "build", "cobol"]);
    assert!(
        !ok && said.contains("no image `cobol`: base, rust"),
        "{said}"
    );
    let (ok, said) = runix(&["images", "dockerfile", "node"]);
    assert!(ok && said.contains("\nFROM node:lts-trixie\n"), "{said}");

    let docker = Command::new("docker").arg("info").output();
    if !docker.is_ok_and(|o| o.status.success()) || !cfg!(target_os = "linux") {
        eprintln!("skipped: no Docker of Linux here");
        return;
    }
    // Under a name of its own: the one of somebody here is left as it is.
    let prefix = format!("test-{}-", std::process::id());
    let image = format!("{prefix}runix-linux-minimal");
    let (ok, said) = runix(&["images", "build", "minimal", "--prefix", &prefix]);
    assert!(ok, "{said}");
    let (ok, listed) = runix(&["images", "list", "--prefix", &prefix, "--json"]);
    let listed: serde_json::Value = serde_json::from_str(&listed).unwrap();
    let of = |name: &str| {
        let name = format!("{prefix}runix-linux-{name}");
        let all = listed.as_array().unwrap();
        all.iter().find(|i| i["name"] == name).unwrap()["built"].is_string()
    };
    assert!(ok && of("minimal") && !of("heavy"), "{listed}");

    let dir = std::env::temp_dir().join(format!("runix-images-{}", std::process::id()));
    std::fs::create_dir_all(dir.join(".runix")).unwrap();
    std::fs::write(
        dir.join(".runix/pipeline.yml"),
        format!(
            "name: images\njobs:\n  in:\n    runner: linux\n    container: {image}\n    steps:\n      - run: id -un && runix --version && git --version\n"
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_runix"))
        .args(["pipeline", "run"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let _ = Command::new("docker").args(["rmi", &image]).output();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "{said}");
    for word in ["runix\n", "runix 0.", "git version"] {
        assert!(said.contains(word), "{word}: {said}");
    }
}
