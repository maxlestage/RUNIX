//! What OSV is asked about a package of a distribution. It knows these by the name of a
//! release (`Alpine:v3.22`, `Rocky Linux:9`), and not by package URL; and each distribution
//! names in its advisories the packages themselves, their source, or both.

use serde_json::{Value, json};

use crate::rpm;
use crate::vulns::decode;

/// The names OSV gives the releases of a distribution.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Release {
    /// The one name of it.
    Named(String),
    /// Red Hat, by its major version: `Red Hat:enterprise_linux:9::baseos`,
    /// `Red Hat:enterprise_linux:10.1`…
    RedHat(String),
    /// SUSE Linux Enterprise, whose modules have names of their own: `SUSE:Linux
    /// Enterprise Module for Basesystem 15 SP6`, `SUSE:Linux Enterprise Server 15 SP6-LTSS`.
    Suse(String),
}

impl Release {
    /// The ecosystem that is asked about: all of a distribution when a release has several.
    fn asked(&self) -> &str {
        match self {
            Release::Named(name) => name,
            Release::RedHat(_) => "Red Hat",
            Release::Suse(_) => "SUSE",
        }
    }

    fn is(&self, ecosystem: &str) -> bool {
        match self {
            Release::Named(name) => name == ecosystem,
            Release::RedHat(major) => ecosystem
                .strip_prefix("Red Hat:enterprise_linux:")
                .is_some_and(|rest| rest.split(['.', ':']).next() == Some(major.as_str())),
            Release::Suse(version) => (ecosystem.strip_prefix("SUSE:Linux Enterprise "))
                .and_then(|rest| rest.split_once(&format!(" {version}")))
                .is_some_and(|(_, after)| after.is_empty() || after.starts_with('-')),
        }
    }
}

/// A package of a distribution, or several of one source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Distributed {
    release: Release,
    /// The names its advisories may give it, with the version each has.
    names: Vec<(String, String)>,
    /// The module it is of, and its stream (`nodejs:18`).
    module: Option<String>,
    /// What tells its source from any other.
    pub source: String,
}

/// The release that `ID-VERSION` is, and which names its advisories use: the source of a
/// package only, or the package too.
fn release(distro: &str) -> Option<(Release, bool)> {
    let named = |name: String, both| Some((Release::Named(name), both));
    let major = |version: &str| version.split('.').next().unwrap_or_default().to_owned();
    // The longest first, when one starts as another.
    let (id, version) = [
        "opensuse-tumbleweed",
        "opensuse-leap",
        "alpine",
        "debian",
        "ubuntu",
        "wolfi",
        "chainguard",
        "minimos",
        "rocky",
        "almalinux",
        "rhel",
        "redhat",
        "centos",
        "sles",
        "azurelinux",
        "mariner",
        "openEuler",
        "mageia",
    ]
    .iter()
    .find_map(|id| {
        let rest = distro.strip_prefix(id)?;
        let version = if rest.is_empty() {
            rest
        } else {
            rest.strip_prefix('-')?
        };
        Some((*id, version))
    })?;
    if !version.starts_with(|c: char| c.is_ascii_digit())
        && !["wolfi", "chainguard", "minimos", "opensuse-tumbleweed"].contains(&id)
    {
        return None;
    }
    match id {
        // Alpine by its branch: 3.22.2 is in v3.22.
        "alpine" => {
            let mut parts = version.split('.');
            named(
                format!("Alpine:v{}.{}", parts.next()?, parts.next()?),
                false,
            )
        }
        // Debian by its major version: 12.11 is in 12.
        "debian" => named(format!("Debian:{}", major(version)), false),
        // Ubuntu by its release, those of April of the even years being LTS.
        "ubuntu" => {
            let (year, month) = version.split_once('.')?;
            let lts = month == "04" && year.parse::<u32>().ok()? % 2 == 0;
            let lts = if lts { ":LTS" } else { "" };
            named(format!("Ubuntu:{year}.{month}{lts}"), false)
        }
        "wolfi" => named("Wolfi".into(), true),
        "chainguard" => named("Chainguard".into(), true),
        "minimos" => named("MinimOS".into(), true),
        "rocky" => named(format!("Rocky Linux:{}", major(version)), true),
        "almalinux" => named(format!("AlmaLinux:{}", major(version)), true),
        "rhel" | "redhat" => Some((Release::RedHat(major(version)), true)),
        // Built from the same sources as Red Hat, up to 8: the later ones are ahead of it.
        "centos" => {
            let major = major(version);
            let rebuilt = major.parse::<u32>().is_ok_and(|n| n <= 8);
            rebuilt.then_some((Release::RedHat(major), true))
        }
        "opensuse-tumbleweed" => named("openSUSE:Tumbleweed".into(), false),
        "opensuse-leap" => named(format!("openSUSE:Leap {version}"), false),
        "sles" => {
            let version = match version.split_once('.') {
                Some((major, pack)) if major.parse::<u32>().is_ok_and(|n| n < 16) => {
                    format!("{major} SP{pack}")
                }
                _ => version.to_owned(),
            };
            Some((Release::Suse(version), false))
        }
        "azurelinux" | "mariner" => named(format!("Azure Linux:{}", major(version)), false),
        // By its service pack too: `24.03-LTS-SP1`.
        "openEuler" => named(format!("openEuler:{version}"), false),
        "mageia" => named(format!("Mageia:{}", major(version)), false),
        _ => None,
    }
}

impl Distributed {
    /// What a package URL says of it, whoever wrote it:
    /// `pkg:rpm/rocky/openssl-libs@3.0.7-24.el9?distro=rocky-9.3&epoch=1&upstream=openssl-3.0.7-24.el9.src.rpm`.
    pub fn of(purl: &str) -> Option<Distributed> {
        let (kind, rest) = purl.strip_prefix("pkg:")?.split_once('/')?;
        if !["apk", "deb", "rpm"].contains(&kind) {
            return None;
        }
        let rest = rest.split('#').next()?;
        let (path, qualifiers) = rest.split_once('?').unwrap_or((rest, ""));
        let (path, version) = path.split_once('@')?;
        let (namespace, name) = path.rsplit_once('/')?;
        let said = |key: &str| {
            qualifiers.split('&').find_map(|q| {
                let value = q.strip_prefix(key)?.strip_prefix('=')?;
                Some(decode(value)).filter(|value| !value.is_empty())
            })
        };
        // Those that have no releases may leave it out, and Trivy writes the version alone.
        let (release, both) = match said("distro") {
            Some(distro) => {
                release(&distro).or_else(|| release(&format!("{namespace}-{distro}")))?
            }
            None => release(namespace)?,
        };
        let epoch = said("epoch").filter(|epoch| epoch != "0");
        let whole = |version: &str| match &epoch {
            Some(epoch) if !version.contains(':') => format!("{epoch}:{version}"),
            _ => version.to_owned(),
        };
        let (name, version) = (decode(name), decode(version));
        if name.is_empty() || version.is_empty() {
            return None;
        }
        let source = said("upstream").map(|upstream| {
            if kind == "rpm" {
                let (name, version) = rpm::sources(&upstream)?;
                return Some((name, whole(&version)));
            }
            // `gcc-12`, or `gcc-12@12.2.0-14` when it has a version of its own.
            Some(match upstream.split_once('@') {
                Some((name, version)) => (name.to_owned(), version.to_owned()),
                None => (upstream, version.clone()),
            })
        });
        let package = (name, whole(&version));
        let source = source.flatten().unwrap_or_else(|| package.clone());
        let mut names = vec![source.clone()];
        if both && package != source {
            names.push(package);
        }
        Some(Distributed {
            source: format!("{} {} {}", release.asked(), source.0, source.1),
            release,
            names,
            module: said("rpmmod"),
        })
    }

    /// Another package of the same source.
    pub fn with(&mut self, other: Distributed) {
        for name in other.names {
            if !self.names.contains(&name) {
                self.names.push(name);
            }
        }
    }

    /// The ecosystem, the source and its version.
    pub fn named(&self) -> (String, String, String) {
        let (name, version) = self.names[0].clone();
        (self.release.asked().to_owned(), name, version)
    }

    /// The questions to ask OSV: one by name.
    pub fn questions(&self) -> Vec<Value> {
        let ecosystem = self.release.asked();
        (self.names.iter())
            .map(|(name, version)| {
                json!({ "package": { "name": name, "ecosystem": ecosystem }, "version": version })
            })
            .collect()
    }

    /// The versions that fix a record in this release; nothing when the record is not
    /// about it: of another release, that was asked about with it, or of another stream
    /// of its module.
    pub fn fixed(&self, record: &Value) -> Option<Vec<String>> {
        if let Some(module) = &self.module
            && other_stream(record["summary"].as_str().unwrap_or_default(), module)
        {
            return None;
        }
        let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
        let mut concerned = false;
        let mut out = Vec::new();
        for affected in list(&record["affected"]) {
            let package = &affected["package"];
            let Some((_, version)) = (self.names.iter())
                .find(|(name, _)| package["name"].as_str() == Some(name.as_str()))
            else {
                continue;
            };
            if !(package["ecosystem"].as_str()).is_some_and(|name| self.release.is(name)) {
                continue;
            }
            let fixes: Vec<String> = (list(&affected["ranges"]).iter())
                .flat_map(|range| list(&range["events"]))
                .filter_map(|event| event["fixed"].as_str().map(str::to_owned))
                .collect();
            // Of a name that is that of the release alone, OSV compared the versions.
            concerned |= matches!(self.release, Release::Named(_))
                || fixes.is_empty()
                || (fixes.iter()).any(|fix| rpm::compare(version, fix).is_lt());
            out.extend(fixes.into_iter().map(|fix| match fix.strip_prefix("0:") {
                Some(bare) => bare.to_owned(),
                None => fix,
            }));
        }
        out.sort();
        out.dedup();
        concerned.then_some(out)
    }
}

/// Whether the title of an advisory is about another stream of the same module:
/// `Important: nodejs:20 security update` for `nodejs:18`.
fn other_stream(title: &str, module: &str) -> bool {
    let Some((name, stream)) = module.split_once(':') else {
        return false;
    };
    title.split_whitespace().any(|word| {
        word.split_once(':')
            .is_some_and(|(n, s)| n == name && !s.is_empty() && s != stream)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(purl: &str) -> Vec<String> {
        let Some(package) = Distributed::of(purl) else {
            return Vec::new();
        };
        let text = |value: &Value| value.as_str().unwrap_or("?").to_owned();
        (package.questions().iter())
            .map(|q| {
                let package = &q["package"];
                let (ecosystem, name) = (text(&package["ecosystem"]), text(&package["name"]));
                format!("{ecosystem}|{name}|{}", text(&q["version"]))
            })
            .collect()
    }

    #[test]
    fn what_is_asked_of_each_distribution() {
        let libs = "3.0.7-24.el9?arch=x86_64&distro";
        let up = "epoch=1&upstream=openssl-3.0.7-24.el9.src.rpm";
        for (purl, questions) in [
            // The source, and the package: the advisories name one, the other or both.
            (
                format!("pkg:rpm/rocky/openssl-libs@{libs}=rocky-9.3&{up}"),
                vec![
                    "Rocky Linux:9|openssl|1:3.0.7-24.el9",
                    "Rocky Linux:9|openssl-libs|1:3.0.7-24.el9",
                ],
            ),
            (
                format!("pkg:rpm/almalinux/openssl@{libs}=almalinux-9.3&{up}"),
                vec!["AlmaLinux:9|openssl|1:3.0.7-24.el9"],
            ),
            (
                format!("pkg:rpm/redhat/openssl@{libs}=rhel-9.3&{up}"),
                vec!["Red Hat|openssl|1:3.0.7-24.el9"],
            ),
            (
                "pkg:rpm/centos/bc@1.06.95-13.el7?distro=centos-7".into(),
                vec!["Red Hat|bc|1.06.95-13.el7"],
            ),
            // The later ones are ahead of Red Hat.
            (
                "pkg:rpm/centos/bc@1.07-1.el9?distro=centos-9".into(),
                vec![],
            ),
            (
                "pkg:rpm/fedora/bc@1.07-1.fc41?distro=fedora-41".into(),
                vec![],
            ),
            // The source alone.
            (
                "pkg:rpm/opensuse/libz1@1.2.13-1?distro=opensuse-leap-15.6&upstream=zlib-1.2.13-1.src.rpm".into(),
                vec!["openSUSE:Leap 15.6|zlib|1.2.13-1"],
            ),
            (
                "pkg:rpm/opensuse/libz1@1.3-1?distro=opensuse-tumbleweed-20261227&upstream=zlib-1.3-1.src.rpm".into(),
                vec!["openSUSE:Tumbleweed|zlib|1.3-1"],
            ),
            (
                "pkg:rpm/suse/libz1@1.2.13-1?distro=sles-15.6&upstream=zlib-1.2.13-1.src.rpm"
                    .into(),
                vec!["SUSE|zlib|1.2.13-1"],
            ),
            (
                "pkg:rpm/azurelinux/krb5@1.21.3-8.azl3?distro=azurelinux-3.0".into(),
                vec!["Azure Linux:3|krb5|1.21.3-8.azl3"],
            ),
            (
                "pkg:rpm/openeuler/bc@1.07.1-12.oe2403sp1?distro=openEuler-24.03-LTS-SP1".into(),
                vec!["openEuler:24.03-LTS-SP1|bc|1.07.1-12.oe2403sp1"],
            ),
            (
                "pkg:apk/wolfi/libssl3@3.6.0-r0?distro=wolfi-20230201&upstream=openssl".into(),
                vec!["Wolfi|openssl|3.6.0-r0", "Wolfi|libssl3|3.6.0-r0"],
            ),
            (
                "pkg:apk/chainguard/openssl@3.6.0-r0".into(),
                vec!["Chainguard|openssl|3.6.0-r0"],
            ),
            // As Syft and Trivy write them.
            (
                "pkg:deb/debian/libgcc-s1@12.2.0-14?arch=amd64&distro=debian-12.5&upstream=gcc-12".into(),
                vec!["Debian:12|gcc-12|12.2.0-14"],
            ),
            (
                "pkg:deb/debian/libdb5.3@5.3.28%2Bdfsg2-1%2Bb1?distro=debian-12&upstream=db5.3%405.3.28%2Bdfsg2-1".into(),
                vec!["Debian:12|db5.3|5.3.28+dfsg2-1"],
            ),
            (
                "pkg:apk/alpine/libssl3@3.1.4-r2?arch=x86_64&distro=3.19.0&upstream=openssl"
                    .into(),
                vec!["Alpine:v3.19|openssl|3.1.4-r2"],
            ),
            ("pkg:deb/debian/openssl@3.0.11-1".into(), vec![]),
            ("pkg:cargo/serde@1.0.0".into(), vec![]),
        ] {
            assert_eq!(asked(&purl), questions, "{purl}");
        }
    }

    fn record(title: &str, affected: &[(&str, &str, &str)]) -> Value {
        let affected: Vec<Value> = (affected.iter())
            .map(|(ecosystem, name, fixed)| {
                json!({
                    "package": { "ecosystem": ecosystem, "name": name },
                    "ranges": [{ "events": [{ "introduced": "0" }, { "fixed": fixed }] }],
                })
            })
            .collect();
        json!({ "summary": title, "affected": affected })
    }

    #[test]
    fn a_record_of_another_release_or_another_stream() {
        let of = |purl: &str| Distributed::of(purl).unwrap();
        let eight = of("pkg:rpm/rhel/openssl@1.1.1k-9.el8_7?distro=rhel-8.8&epoch=1");
        let fix = |ecosystem: &str, fixed: &str| {
            eight.fixed(&record("", &[(ecosystem, "openssl", fixed)]))
        };
        let later = Some(vec!["1:1.1.1k-12.el8_9".to_owned()]);
        let base = "Red Hat:enterprise_linux:8::baseos";
        assert_eq!(fix(base, "1:1.1.1k-12.el8_9"), later);
        assert_eq!(
            fix("Red Hat:enterprise_linux:8.10", "1:1.1.1k-12.el8_9"),
            later
        );
        assert_eq!(fix(base, "1:1.1.1k-9.el8_7"), None);
        assert_eq!(
            fix("Red Hat:enterprise_linux:9::baseos", "1:3.0.7-1.el9"),
            None
        );
        assert_eq!(
            fix("Red Hat:rhel_eus:8.8::baseos", "1:1.1.1k-12.el8_8"),
            None
        );

        let suse = of("pkg:rpm/sles/curl@8.0-1?distro=sles-15.6");
        for (ecosystem, is) in [
            ("SUSE:Linux Enterprise Module for Basesystem 15 SP6", true),
            ("SUSE:Linux Enterprise Server 15 SP6-LTSS", true),
            ("SUSE:Linux Enterprise Server 15 SP5-LTSS", false),
            ("SUSE:Linux Enterprise Micro 5.5", false),
            ("openSUSE:Leap 15.6", false),
        ] {
            let found = suse.fixed(&record("", &[(ecosystem, "curl", "8.1-1")]));
            assert_eq!(found.is_some(), is, "{ecosystem}");
        }

        let node = of(
            "pkg:rpm/almalinux/nodejs@18.20.4-1.module_el8.10.0?distro=almalinux-8.10&epoch=1&rpmmod=nodejs%3A18",
        );
        let of_stream = |stream: &str| {
            let title = format!("Important: nodejs:{stream} security update");
            node.fixed(&record(&title, &[("AlmaLinux:8", "nodejs", "1:99-1")]))
        };
        assert!(of_stream("18").is_some());
        assert!(of_stream("20").is_none());
    }
}
