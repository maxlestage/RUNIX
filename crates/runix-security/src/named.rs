//! The licence a package of npm or of Python says it has, in the words its tools give it:
//! an SPDX expression, a name everybody understands (`Apache 2.0`), a classifier of PyPI, or
//! the text itself. What could be two licences (`BSD License`) is told as such, and the text
//! is then looked for: nothing is guessed.

use serde_json::Value;

use crate::licenses::{Expr, parse};
use crate::texts;

/// The licence an npm `package.json` gives: a string, the old `{ "type": "MIT" }`, or the
/// older list of these, one of which may be chosen.
pub(crate) fn npm(package: &Value) -> Option<String> {
    let one = |l: &Value| {
        l.as_str()
            .or_else(|| l["type"].as_str())
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
    };
    one(&package["license"]).or_else(|| {
        let all: Vec<String> = package["licenses"]
            .as_array()?
            .iter()
            .filter_map(one)
            .collect();
        (!all.is_empty()).then(|| all.join(" OR "))
    })
}

/// What the metadata of a Python package say of its licence.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Metadata {
    /// `License-Expression`, an SPDX one.
    pub expression: String,
    /// `License`: any words, or the whole text.
    pub license: String,
    /// The last part of its classifiers that are about licences.
    pub classifiers: Vec<String>,
}

impl Metadata {
    /// Those of a package of PyPI (`/pypi/NAME/VERSION/json`).
    pub(crate) fn of_pypi(info: &Value) -> Metadata {
        let text = |key: &str| info[key].as_str().unwrap_or_default().trim().to_owned();
        Metadata {
            expression: text("license_expression"),
            license: text("license"),
            classifiers: info["classifiers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| classifier(c.as_str()?))
                .collect(),
        }
    }

    /// Those of a package installed: its `METADATA`, and its name and version.
    pub(crate) fn installed(text: &str) -> (String, String, Metadata) {
        let mut fields: Vec<(String, String)> = Vec::new();
        for line in text.lines() {
            if line.is_empty() {
                break;
            }
            match line.split_once(':') {
                Some((key, value)) if !line.starts_with([' ', '\t']) => {
                    fields.push((key.to_ascii_lowercase(), value.trim().to_owned()));
                }
                // The lines that follow the first one of a field.
                _ => {
                    if let Some((_, value)) = fields.last_mut() {
                        value.push('\n');
                        value.push_str(line.trim_start().trim_start_matches("| "));
                    }
                }
            }
        }
        let of = |key: &str| {
            fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        };
        let metadata = Metadata {
            expression: of("license-expression"),
            license: of("license"),
            classifiers: fields
                .iter()
                .filter(|(key, _)| key == "classifier")
                .filter_map(|(_, value)| classifier(value))
                .collect(),
        };
        (of("name"), of("version"), metadata)
    }

    /// The SPDX expression they give; or what they say, that is none.
    pub(crate) fn licence(&self) -> Result<String, String> {
        if !self.expression.is_empty() {
            return Ok(self.expression.clone());
        }
        if let Some(id) = named(&self.license).or_else(|| texts::licence(&self.license)) {
            return Ok(id);
        }
        // One classifier is the licence; of several, nobody knows whether all apply.
        if let [only] = &*self.classifiers
            && let Some(id) = of_classifier(only)
        {
            return Ok(id.to_owned());
        }
        let said = if self.classifiers.is_empty() {
            self.license
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(80)
                .collect()
        } else {
            self.classifiers.join(", ")
        };
        Err(if said.is_empty() || said.eq_ignore_ascii_case("unknown") {
            "it names no licence".to_owned()
        } else {
            format!("only said to be `{said}`")
        })
    }
}

fn classifier(text: &str) -> Option<String> {
    let rest = text.strip_prefix("License :: ")?;
    let last = rest.rsplit(" :: ").next()?.trim();
    // The mere group of the others.
    (last != "OSI Approved").then(|| last.to_owned())
}

/// The classifiers that are one licence; `BSD License` or `Apache Software License` may be
/// any version of theirs.
fn of_classifier(classifier: &str) -> Option<&'static str> {
    Some(match classifier {
        "MIT License" => "MIT",
        "MIT No Attribution License (MIT-0)" => "MIT-0",
        "ISC License (ISCL)" => "ISC",
        "Zero-Clause BSD (0BSD)" => "0BSD",
        "The Unlicense (Unlicense)" => "Unlicense",
        "Boost Software License 1.0 (BSL-1.0)" => "BSL-1.0",
        "CMU License (MIT-CMU)" => "MIT-CMU",
        "Python Software Foundation License" => "PSF-2.0",
        "CC0 1.0 Universal (CC0 1.0) Public Domain Dedication" => "CC0-1.0",
        "Mozilla Public License 1.0 (MPL)" => "MPL-1.0",
        "Mozilla Public License 1.1 (MPL 1.1)" => "MPL-1.1",
        "Mozilla Public License 2.0 (MPL 2.0)" => "MPL-2.0",
        "Eclipse Public License 1.0 (EPL-1.0)" => "EPL-1.0",
        "Eclipse Public License 2.0 (EPL-2.0)" => "EPL-2.0",
        "European Union Public Licence 1.1 (EUPL 1.1)" => "EUPL-1.1",
        "European Union Public Licence 1.2 (EUPL 1.2)" => "EUPL-1.2",
        "GNU General Public License v2 (GPLv2)" => "GPL-2.0-only",
        "GNU General Public License v2 or later (GPLv2+)" => "GPL-2.0-or-later",
        "GNU General Public License v3 (GPLv3)" => "GPL-3.0-only",
        "GNU General Public License v3 or later (GPLv3+)" => "GPL-3.0-or-later",
        "GNU Lesser General Public License v2 (LGPLv2)" => "LGPL-2.0-only",
        "GNU Lesser General Public License v2 or later (LGPLv2+)" => "LGPL-2.0-or-later",
        "GNU Lesser General Public License v3 (LGPLv3)" => "LGPL-3.0-only",
        "GNU Lesser General Public License v3 or later (LGPLv3+)" => "LGPL-3.0-or-later",
        "GNU Affero General Public License v3" => "AGPL-3.0-only",
        "GNU Affero General Public License v3 or later (AGPLv3+)" => "AGPL-3.0-or-later",
        _ => return None,
    })
}

/// The SPDX ids people write as they are. Any other word that would read as one (`BSD`,
/// `GPL`, `Proprietary`) is no licence known.
const IDS: [&str; 62] = [
    "0BSD",
    "AFL-2.1",
    "AFL-3.0",
    "AGPL-3.0",
    "AGPL-3.0+",
    "AGPL-3.0-only",
    "AGPL-3.0-or-later",
    "Apache-1.1",
    "Apache-2.0",
    "Artistic-1.0",
    "Artistic-2.0",
    "BlueOak-1.0.0",
    "BSD-2-Clause",
    "BSD-2-Clause-Patent",
    "BSD-3-Clause",
    "BSD-3-Clause-Clear",
    "BSD-4-Clause",
    "BSL-1.0",
    "BUSL-1.1",
    "CC-BY-3.0",
    "CC-BY-4.0",
    "CC-BY-SA-4.0",
    "CC0-1.0",
    "CDDL-1.0",
    "CECILL-2.1",
    "CNRI-Python",
    "ECL-2.0",
    "Elastic-2.0",
    "EPL-1.0",
    "EPL-2.0",
    "EUPL-1.1",
    "EUPL-1.2",
    "GPL-2.0",
    "GPL-2.0+",
    "GPL-2.0-only",
    "GPL-2.0-or-later",
    "GPL-3.0",
    "GPL-3.0+",
    "GPL-3.0-only",
    "GPL-3.0-or-later",
    "HPND",
    "ISC",
    "LGPL-2.1",
    "LGPL-2.1+",
    "LGPL-2.1-only",
    "LGPL-2.1-or-later",
    "LGPL-3.0",
    "LGPL-3.0+",
    "LGPL-3.0-only",
    "LGPL-3.0-or-later",
    "MIT",
    "MIT-0",
    "MIT-CMU",
    "MPL-1.1",
    "MPL-2.0",
    "PostgreSQL",
    "PSF-2.0",
    "Python-2.0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
    "ZPL-2.1",
];

fn known(expr: &Expr) -> bool {
    match expr {
        Expr::License(id) | Expr::With(id, _) => {
            IDS.iter().any(|known| known.eq_ignore_ascii_case(id))
        }
        Expr::And(all) | Expr::Or(all) => all.iter().all(known),
    }
}

/// The licence some words name for sure.
pub(crate) fn named(text: &str) -> Option<String> {
    let text = text.trim();
    if parse(text).is_ok_and(|expr| known(&expr)) {
        return Some(text.to_owned());
    }
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '.' | '+'))
        .map(|w| match w.strip_prefix('v') {
            Some(number) if number.starts_with(|c: char| c.is_ascii_digit()) => number.to_owned(),
            _ => w.to_owned(),
        })
        .filter(|w| {
            !matches!(
                &**w,
                "" | "the" | "license" | "licence" | "version" | "software" | "."
            )
        })
        .collect();
    let id = match &*words.join(" ") {
        "mit" => "MIT",
        "apache 2.0" | "apache 2" | "apache2" | "apache2.0" | "asl 2.0" | "asl 2" => "Apache-2.0",
        "bsd 3 clause" | "3 clause bsd" | "new bsd" | "modified bsd" | "bsd 3" => "BSD-3-Clause",
        "bsd 2 clause" | "2 clause bsd" | "simplified bsd" | "bsd 2" => "BSD-2-Clause",
        "isc" => "ISC",
        "mpl 2.0" | "mpl 2" | "mozilla public 2.0" | "mpl2" => "MPL-2.0",
        "psf" | "python foundation" => "PSF-2.0",
        "gplv2" | "gpl 2" | "gpl 2.0" => "GPL-2.0-only",
        "gplv2+" | "gpl 2+" => "GPL-2.0-or-later",
        "gplv3" | "gpl 3" | "gpl 3.0" => "GPL-3.0-only",
        "gplv3+" | "gpl 3+" => "GPL-3.0-or-later",
        "lgplv3" | "lgpl 3" | "lgpl 3.0" => "LGPL-3.0-only",
        "lgplv3+" | "lgpl 3+" => "LGPL-3.0-or-later",
        "agplv3" | "agpl 3" | "agpl 3.0" => "AGPL-3.0-only",
        "agplv3+" | "agpl 3+" => "AGPL-3.0-or-later",
        _ => return None,
    };
    Some(id.to_owned())
}

/// Whether a file, by its name, is the licence of what is beside it: `LICENSE`,
/// `LICENCE.md`, `COPYING.LESSER`, `LICENSE-MIT`; not `license.go`.
pub(crate) fn file(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let source = [
        "py", "go", "js", "ts", "c", "h", "rs", "json", "toml", "html",
    ]
    .iter()
    .any(|ext| name.ends_with(&format!(".{ext}")));
    !source
        && ["license", "licence", "copying", "unlicense"]
            .iter()
            .any(|start| name.starts_with(start))
}

/// The licence the files of a package give, each by its name and its text.
pub(crate) fn of_files(files: &[(String, String)]) -> Result<String, String> {
    let mut ids: Vec<String> = Vec::new();
    for (name, text) in files {
        let id = texts::licence(text).ok_or_else(|| format!("{name} is no licence known here"))?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids.sort();
    match &*ids {
        [] => Err("no licence file".to_owned()),
        [only] => Ok(only.clone()),
        // The lesser one is written as an addition to the other, which comes with it.
        [gpl, lgpl] if gpl == "GPL-3.0-only" && lgpl == "LGPL-3.0-only" => Ok(lgpl.clone()),
        several => Err(format!(
            "several licences, all or one of them: {}",
            several.join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(expression: &str, license: &str, classifiers: &[&str]) -> Metadata {
        Metadata {
            expression: expression.into(),
            license: license.into(),
            classifiers: classifiers.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    #[test]
    fn what_a_python_package_says_is_read_or_told_as_it_is() {
        for (expression, license, classifiers, is) in [
            ("MIT", "", &[][..], "MIT"),
            (
                "Apache-2.0 OR BSD-2-Clause",
                "BSD",
                &["BSD License"],
                "Apache-2.0 OR BSD-2-Clause",
            ),
            (
                "",
                "Apache License, Version 2.0",
                &["Apache Software License"],
                "Apache-2.0",
            ),
            (
                "",
                "Apache-2.0 OR BSD-3-Clause",
                &[],
                "Apache-2.0 OR BSD-3-Clause",
            ),
            ("", "BSD 3-Clause", &["BSD License"], "BSD-3-Clause"),
            ("", "", &["MIT License"], "MIT"),
            ("", "GPLv3+", &[], "GPL-3.0-or-later"),
        ] {
            assert_eq!(
                metadata(expression, license, classifiers)
                    .licence()
                    .as_deref(),
                Ok(is)
            );
        }
        for (license, classifiers, why) in [
            ("BSD", &["BSD License"][..], "only said to be `BSD License`"),
            (
                "Dual License",
                &["Apache Software License", "BSD License"],
                "only said to be `Apache Software License, BSD License`",
            ),
            // One of them, or both?
            (
                "",
                &["MIT License", "ISC License (ISCL)"],
                "only said to be `MIT License, ISC License (ISCL)`",
            ),
            ("GPL", &[], "only said to be `GPL`"),
            ("UNKNOWN", &[], "it names no licence"),
            ("", &[], "it names no licence"),
        ] {
            assert_eq!(
                metadata("", license, classifiers).licence().unwrap_err(),
                why
            );
        }
    }

    #[test]
    fn the_metadata_of_a_package_installed_are_read_up_to_its_description() {
        let (name, version, metadata) = Metadata::installed(
            "Metadata-Version: 2.1\nName: Some_Package\nVersion: 1.0\nLicense: The first line\n        of a text\nClassifier: License :: OSI Approved\nClassifier: License :: OSI Approved :: MIT License\nClassifier: Topic :: Internet\n\nLicense: not a field\n",
        );
        assert_eq!((&*name, &*version), ("Some_Package", "1.0"));
        assert_eq!(metadata.license, "The first line\nof a text");
        assert_eq!(metadata.classifiers, ["MIT License"]);
    }

    #[test]
    fn what_an_npm_package_says() {
        let of = |text: &str| npm(&serde_json::from_str(text).unwrap());
        assert_eq!(of(r#"{"license":"MIT"}"#).as_deref(), Some("MIT"));
        assert_eq!(of(r#"{"license":{"type":"ISC"}}"#).as_deref(), Some("ISC"));
        assert_eq!(
            of(r#"{"licenses":[{"type":"MIT"},{"type":"GPL-2.0"}]}"#).as_deref(),
            Some("MIT OR GPL-2.0")
        );
        assert_eq!(of(r#"{"license":""}"#), None);
        assert_eq!(of("{}"), None);
    }

    #[test]
    fn the_files_that_are_a_licence() {
        for yes in [
            "LICENSE",
            "Licence.md",
            "COPYING.LESSER",
            "LICENSE-MIT",
            "LICENSE.APACHE",
        ] {
            assert!(file(yes), "{yes}");
        }
        for no in ["license.go", "licenses.py", "README.md", "NOTICE"] {
            assert!(!file(no), "{no}");
        }
    }
}
