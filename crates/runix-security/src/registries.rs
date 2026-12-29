//! The licences of the packages of Dart, of Elixir and Erlang, of Swift, of CocoaPods and
//! of JSR: as their public registry says them, or in the licence files of what it gives. As
//! elsewhere, what is not from that registry is not asked of it.

use std::io::Read;

use serde_json::Value;

use crate::Component;
use crate::named;
use crate::sources::{Found, MOST_SOURCES, archived, get, get_bytes, part};

/// The licence of one of these packages; `None` for one of another kind.
pub(crate) fn asked(agent: &ureq::Agent, c: &Component) -> Result<Option<Found>, String> {
    Ok(Some(match c.ecosystem {
        "pub" if c.from_elsewhere().is_none() => {
            let url = format!(
                "https://pub.dev/api/archives/{}-{}.tar.gz",
                part(&c.name),
                part(&c.version)
            );
            match get_bytes(agent, &url, MOST_SOURCES)? {
                None => Err("not on pub.dev".to_owned()),
                Some(bytes) => match archived(&bytes, 0) {
                    Ok(files) => named::of_files(&files)
                        .map(|id| (id, "its licence file, on pub.dev".to_owned())),
                    Err(e) => Err(format!("its archive cannot be read: {e}")),
                },
            }
        }
        "hex" if c.from_elsewhere().is_none() => {
            let url = format!(
                "https://repo.hex.pm/tarballs/{}-{}.tar",
                part(&c.name),
                part(&c.version)
            );
            match get_bytes(agent, &url, MOST_SOURCES)? {
                None => Err("not on hex.pm".to_owned()),
                Some(bytes) => of_hex(&bytes),
            }
        }
        "cocoapods" if c.source.is_none() => {
            let url = format!(
                "https://trunk.cocoapods.org/api/v1/pods/{}/specs/{}",
                part(&c.name),
                part(&c.version)
            );
            match get(agent, &url)? {
                None => Err("not on trunk.cocoapods.org".to_owned()),
                Some(pod) => of_pod(&pod),
            }
        }
        "jsr" => of_jsr(agent, c)?,
        "swift" | "rythme" | "cocoapods" => match c.source.as_deref().and_then(on_github) {
            Some(files) => at_root(agent, &files, "github.com")?,
            None => Err("not in a repository of github.com".to_owned()),
        },
        "url" if c.name.starts_with("deno.land/") => {
            let files = format!("https://{}@{}", c.name, part(&c.version));
            at_root(agent, &files, "deno.land")?
        }
        "pub" | "hex" => Err("not from the public registry".to_owned()),
        _ => return Ok(None),
    }))
}

/// What names the licence of a package in words, when it is known for sure.
fn told(words: &[String], from: &str) -> Found {
    let ids: Option<Vec<String>> = words.iter().map(|w| named::named(w)).collect();
    match ids.as_deref() {
        Some([]) => Err("it names no licence".to_owned()),
        Some([one]) => Ok((one.clone(), from.to_owned())),
        // Nothing says that one of them may be chosen.
        Some(all) => {
            let whole = |id: &String| match id.contains(' ') {
                true => format!("({id})"),
                false => id.clone(),
            };
            let all: Vec<String> = all.iter().map(whole).collect();
            Ok((all.join(" AND "), from.to_owned()))
        }
        None => Err(format!("`{}` is no licence for sure", words.join(", "))),
    }
}

/// The licences of a package of Hex: `licenses` of its `metadata.config`, terms of Erlang.
fn of_hex(tarball: &[u8]) -> Found {
    let metadata = || -> std::io::Result<Option<String>> {
        for entry in tar::Archive::new(tarball).entries()? {
            let mut entry = entry?;
            if entry.path()?.as_os_str() == "metadata.config" {
                let mut text = Vec::new();
                entry.by_ref().take(1024 * 1024).read_to_end(&mut text)?;
                return Ok(Some(String::from_utf8_lossy(&text).into_owned()));
            }
        }
        Ok(None)
    };
    match metadata() {
        Ok(Some(text)) => told(&hex_licenses(&text), "hex.pm"),
        Ok(None) => Err("its archive has no metadata".to_owned()),
        Err(e) => Err(format!("its archive cannot be read: {e}")),
    }
}

/// `{<<"licenses">>,[<<"Apache-2.0">>,<<"MIT">>]}.`
fn hex_licenses(metadata: &str) -> Vec<String> {
    // At the start of a line, where a term is: not in the words of a description.
    let start = "{<<\"licenses\">>,";
    let at = match metadata.starts_with(start) {
        true => 0,
        false => match metadata.find(&format!("\n{start}")) {
            Some(at) => at + 1,
            None => return Vec::new(),
        },
    };
    let rest = &metadata[at + start.len()..];
    let list = rest.split_once("]}.").map_or("", |(list, _)| list);
    let texts = list.split("<<\"").skip(1);
    texts
        .filter_map(|t| Some(t.split_once('"')?.0.to_owned()))
        .collect()
}

/// The licence a description of a pod names: `"MIT"`, or `{ "type": "MIT" }`.
fn of_pod(pod: &Value) -> Found {
    let said = &pod["license"];
    let words: Vec<String> = (said.as_str().or(said["type"].as_str()).into_iter())
        .map(str::to_owned)
        .collect();
    told(&words, "trunk.cocoapods.org")
}

/// The licence files of a package of JSR.
fn of_jsr(agent: &ureq::Agent, c: &Component) -> Result<Found, String> {
    let at = format!("https://jsr.io/{}/{}", c.name, part(&c.version));
    let Some(package) = get(agent, &format!("{at}_meta.json"))? else {
        return Ok(Err("not on jsr.io".to_owned()));
    };
    let names = (package["manifest"].as_object().into_iter().flatten())
        .filter_map(|(path, _)| path.strip_prefix('/'))
        .filter(|name| !name.contains('/') && named::file(name));
    let mut files = Vec::new();
    for name in names {
        if let Some(text) = get_bytes(agent, &format!("{at}/{}", part(name)), 1024 * 1024)? {
            let text = String::from_utf8_lossy(&text).into_owned();
            files.push((name.to_owned(), text));
        }
    }
    Ok(named::of_files(&files).map(|id| (id, "its licence file, on jsr.io".to_owned())))
}

/// Where the files of a commit or of a tag are, for a repository of GitHub: what is told
/// there of the package is what is there already.
fn on_github(source: &str) -> Option<String> {
    let (url, at) = source.strip_prefix("git+")?.rsplit_once('#')?;
    let place = crate::others::place(url);
    let mut parts = place.strip_prefix("github.com/")?.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    (!at.is_empty() && parts.next().is_none()).then(|| {
        let (owner, name, at) = (part(owner), part(name), part(at));
        format!("https://raw.githubusercontent.com/{owner}/{name}/{at}")
    })
}

/// The licence file of the folder at `files`, a page of `site`.
fn at_root(agent: &ureq::Agent, files: &str, site: &str) -> Result<Found, String> {
    // The folder is not listed: the names it is under nearly always.
    for name in ["LICENSE", "LICENSE.txt", "LICENSE.md", "LICENCE", "COPYING"] {
        if let Some(text) = get_bytes(agent, &format!("{files}/{name}"), 1024 * 1024)? {
            let text = String::from_utf8_lossy(&text).into_owned();
            return Ok(named::of_files(&[(name.to_owned(), text)])
                .map(|id| (id, format!("its {name}, on {site}"))));
        }
    }
    Ok(Err("no licence file at its root".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_package_of_hex_names() {
        let text = "{<<\"description\">>,\n <<\"of {<<\\\"licenses\\\">>,[<<\\\"X\\\">>]}.\">>}.\n{<<\"licenses\">>,[<<\"Apache 2.0\">>,<<\"MIT\">>]}.\n{<<\"name\">>,<<\"a\">>}.\n";
        assert_eq!(hex_licenses(text), ["Apache 2.0", "MIT"]);
        assert_eq!(
            told(&hex_licenses(text), "").unwrap().0,
            "Apache-2.0 AND MIT"
        );
        assert!(hex_licenses("{<<\"name\">>,<<\"a\">>}.").is_empty());
        assert!(told(&["Mine".to_owned()], "").is_err());
        assert!(told(&[], "").is_err());
    }

    #[test]
    fn only_a_repository_of_github_is_looked_at() {
        let commit = "a".repeat(40);
        assert_eq!(
            on_github(&format!("git+git@github.com:acme/tool.git#{commit}")).unwrap(),
            format!("https://raw.githubusercontent.com/acme/tool/{commit}")
        );
        for no in [
            format!("git+https://git.example/acme/tool#{commit}"),
            format!("git+https://github.com/acme/tool/x#{commit}"),
            "git+https://github.com/acme/tool".into(),
            "https://github.com/acme/tool".into(),
        ] {
            assert_eq!(on_github(&no), None, "{no}");
        }
    }
}
