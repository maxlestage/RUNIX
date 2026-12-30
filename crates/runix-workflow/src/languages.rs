//! What a project is written in, from the files at its root: what `runix init` writes a
//! workflow for, what `if: language == "swift"` and the `languages:` of a trigger are asked
//! of. Its root only: that is where the steps of its jobs begin.

use std::path::Path;

/// The files that say each of them; `*.sln`: any of that ending.
const SIGNS: [(&str, &[&str]); 16] = [
    ("rust", &["Cargo.toml"]),
    ("node", &["package.json"]),
    ("go", &["go.mod"]),
    (
        "python",
        &["pyproject.toml", "requirements.txt", "setup.py", "Pipfile"],
    ),
    (
        "java",
        &[
            "pom.xml",
            "build.gradle",
            "build.gradle.kts",
            // Of a build whose projects are all in folders.
            "settings.gradle",
            "settings.gradle.kts",
        ],
    ),
    // Its files are named after the project: the solutions, then the projects.
    (
        "dotnet",
        &[
            "*.slnx",
            "*.sln",
            "*.csproj",
            "*.fsproj",
            "*.vbproj",
            "global.json",
        ],
    ),
    ("deno", &["deno.json", "deno.jsonc"]),
    ("ruby", &["Gemfile", "gems.rb"]),
    ("php", &["composer.json"]),
    ("swift", &["Package.swift"]),
    ("xcode", &["*.xcworkspace", "*.xcodeproj"]),
    ("dart", &["pubspec.yaml"]),
    ("elixir", &["mix.exs"]),
    ("cmake", &["CMakeLists.txt"]),
    ("rythme", &["rythme.toml"]),
    ("docker", &["Dockerfile", "Containerfile"]),
];

/// Those of a project whose root holds these names, each with the one that says it.
pub fn of_names(names: &[String]) -> Vec<(&'static str, String)> {
    let said = |sign: &str| match sign.strip_prefix('*') {
        Some(end) => names.iter().filter(|n| n.ends_with(end)).min(),
        None => names.iter().find(|n| *n == sign),
    };
    (SIGNS.iter())
        .filter_map(|(language, signs)| {
            let by = signs.iter().find_map(|sign| said(sign))?;
            Some((*language, by.clone()))
        })
        .collect()
}

/// Those of the project in the folder `root`; none known when it cannot be read.
pub fn of_folder(root: &Path) -> Option<Vec<(&'static str, String)>> {
    let entries = std::fs::read_dir(root).ok()?.flatten();
    let names: Vec<String> = entries
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    Some(of_names(&names))
}

/// Refuses a name that no project would ever have.
pub fn check(name: &str) -> Result<(), String> {
    if SIGNS.iter().any(|(known, _)| *known == name) {
        return Ok(());
    }
    let known: Vec<&str> = SIGNS.iter().map(|(name, _)| *name).collect();
    Err(format!(
        "unknown language `{name}`: use {}",
        known.join(", ")
    ))
}

/// Whether the project (`of`) has one of the `wanted`, or why its pipeline does not start;
/// when nobody knows what it is written in, it does.
pub fn among(wanted: &[String], of: Option<&[String]>) -> Result<(), String> {
    let Some(of) = of.filter(|of| !wanted.is_empty() && !of.iter().any(|l| wanted.contains(l)))
    else {
        return Ok(());
    };
    let has = match of {
        [] => "none that RUNIX knows".to_owned(),
        some => some.join(", "),
    };
    Err(format!(
        "the trigger is for projects of [{}], and the files at the root of this one say {has}",
        wanted.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_at_the_root_say_what_a_project_is() {
        let of = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
            let found = of_names(&names).into_iter();
            found.map(|(l, by)| format!("{l} {by}")).collect::<Vec<_>>()
        };
        assert_eq!(of(&["src", "Cargo.toml"]), ["rust Cargo.toml"]);
        assert_eq!(
            of(&["App.csproj", "Zed.sln", "App.sln", "global.json"]),
            ["dotnet App.sln"]
        );
        assert_eq!(
            of(&["Shop.xcodeproj", "Package.swift", "Dockerfile"]),
            [
                "swift Package.swift",
                "xcode Shop.xcodeproj",
                "docker Dockerfile"
            ]
        );
        assert!(of(&["README.md", "web"]).is_empty());
        assert!(check("rust").is_ok());
        assert!(check("rustt").unwrap_err().contains("use rust, node"));
    }
}
