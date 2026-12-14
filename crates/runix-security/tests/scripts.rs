//! What the rules of the scripts say, checked with real shells: an empty variable in
//! `rm -rf "$DIR/"` gives `/`, and what stops it (`${DIR:?}`, `set -u`) stops it.

use std::process::Command;

use runix_security::scripts::script_findings;

/// What a shell prints of `script` (`None`: it stopped with an error), `DIR` unset.
fn shell(program: &str, script: &str) -> Option<String> {
    let out = Command::new(program)
        .args(["-c", script])
        .env_remove("DIR")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn an_unguarded_removal_is_one_a_shell_runs_on_the_root() {
    for program in ["sh", "bash"] {
        if Command::new(program)
            .arg("-c")
            .arg("true")
            .output()
            .is_err()
        {
            eprintln!("{program} is not here");
            continue;
        }
        // `echo` in place of `rm`: what the command would be given.
        let unguarded = r#"echo rm -rf "$DIR/""#;
        assert_eq!(
            shell(program, unguarded).as_deref(),
            Some("rm -rf /\n"),
            "{program}"
        );
        let flagged = script_findings("a.sh", "rm -rf \"$DIR/\"\n", 1, "script");
        assert_eq!(flagged.len(), 1);
        assert_eq!(flagged[0].rule, "script-unguarded-rm");

        // `${DIR:?}` and `set -u`: the shell stops before the command, and so no finding.
        for guarded in [
            r#"echo rm -rf "${DIR:?}/""#,
            "set -u\necho rm -rf \"$DIR/\"",
        ] {
            assert_eq!(shell(program, guarded), None, "{program}: {guarded}");
            let as_rm = guarded.replace("echo rm", "rm");
            assert!(
                script_findings("a.sh", &as_rm, 1, "script").is_empty(),
                "{as_rm}"
            );
        }
    }
}
