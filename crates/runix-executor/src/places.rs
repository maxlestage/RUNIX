//! Where the files that a coverage report names are in the project. JaCoCo names a file by
//! its package (`acme/Cart.java`), `go test` by the module (`example.org/shop/cart.go`), and
//! others from a folder of sources: the lines of two reports add up, and are found in the
//! project, only when they say the same.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use runix_tests::coverage::Coverage;

use crate::inside;

/// The same coverage, each file by its path in the project when there is one and only one
/// it can be.
pub(crate) fn placed(coverage: Coverage, base: &Path, held: bool) -> Coverage {
    let is_there = |path: &str| {
        !path.starts_with('/')
            && !path.split('/').any(|part| part == "..")
            && std::fs::symlink_metadata(base.join(path)).is_ok_and(|m| m.is_file())
    };
    let missing: HashSet<&str> = (coverage.files.iter())
        .map(|(path, ..)| path.as_str())
        .filter(|path| !is_there(path))
        .collect();
    if missing.is_empty() {
        return coverage;
    }
    let names: HashSet<&str> = (missing.iter())
        .filter_map(|path| path.rsplit('/').next())
        .collect();
    let (found, modules) = named(base, &names, held);
    let mut places: BTreeMap<String, String> = BTreeMap::new();
    for path in missing {
        // Of a module of Go: the one of the longest name.
        let module = (modules.iter())
            .filter_map(|(module, dir)| {
                let rest = path.strip_prefix(module.as_str())?.strip_prefix('/')?;
                Some((module.len(), format!("{dir}{rest}")))
            })
            .max();
        let place = match module {
            Some((_, place)) => Some(place).filter(|place| is_there(place)),
            None => {
                let end = format!("/{path}");
                let of_name = path.rsplit('/').next().and_then(|name| found.get(name));
                let mut all = (of_name.into_iter().flatten()).filter(|f| f.ends_with(&end));
                match (all.next(), all.next()) {
                    (Some(only), None) => Some(only.trim_start_matches('/').to_owned()),
                    _ => None,
                }
            }
        };
        places.extend(place.map(|place| (path.to_owned(), place)));
    }
    coverage.renamed(|path| places.get(path).cloned())
}

/// The files of the project of these names, by their path after a `/`; and its modules of
/// Go, with the folder of each. What tools fetch or write there is not looked at.
#[allow(clippy::type_complexity)]
fn named(
    base: &Path,
    names: &HashSet<&str>,
    held: bool,
) -> (HashMap<String, Vec<String>>, Vec<(String, String)>) {
    const MOST: usize = 200_000;
    let (mut found, mut modules, mut seen) = (HashMap::<_, Vec<String>>::new(), Vec::new(), 0);
    let mut folders = vec![String::from("/")];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(base.join(folder.trim_start_matches('/')))
            .into_iter()
            .flatten()
            .flatten()
        {
            seen += 1;
            if seen > MOST {
                // Another of the same name may be further on.
                return Default::default();
            }
            let (Ok(kind), Ok(name)) = (entry.file_type(), entry.file_name().into_string()) else {
                continue;
            };
            let place = format!("{folder}{name}");
            if kind.is_dir() {
                let fetched = ["node_modules", "vendor", "target", "build"].contains(&&*name);
                if !name.starts_with('.') && !fetched {
                    folders.push(format!("{place}/"));
                }
            } else if kind.is_file() {
                if name == "go.mod" {
                    let relative = Path::new(place.trim_start_matches('/'));
                    let text = inside::text(base, relative, held).unwrap_or_default();
                    let module = (text.lines())
                        .find_map(|l| l.trim().strip_prefix("module "))
                        .map(|m| m.split("//").next().unwrap_or_default());
                    if let Some(module) = module.map(|m| m.trim().trim_matches('"')) {
                        modules.push((module.to_owned(), folder[1..].to_owned()));
                    }
                }
                if names.contains(name.as_str()) {
                    found.entry(name).or_default().push(place);
                }
            }
        }
    }
    (found, modules)
}
