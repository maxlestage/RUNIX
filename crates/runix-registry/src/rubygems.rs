//! A RubyGems repository, as the `gem` client speaks to one: `gem push` sends a `.gem`
//! to `api/v1/gems`; `gem install` reads the compact index (`versions`, `info/NAME`),
//! the marshalled specification of the version it chose
//! (`quick/Marshal.4.8/NAME-VERSION.gemspec.rz`), then downloads `gems/NAME-VERSION.gem`.
//!
//! What is known of a gem comes from the specification inside it (`metadata.gz`); a
//! version, once pushed, is never replaced.

use std::io::Read;

use serde::{Deserialize, Serialize};
use sha2::Digest;

/// The largest gem taken: 256 MiB.
pub const MAX_FILE: u64 = 256 * 1024 * 1024;

/// A requirement, as `[[">=", "1.0"], ["<", "2"]]`.
pub type Requirement = Vec<(String, String)>;

/// A dependency of a gem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    pub name: String,
    pub requirement: Requirement,
    /// Only to develop the gem: not installed with it.
    #[serde(default)]
    pub development: bool,
}

/// What is known of a pushed gem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub name: String,
    pub version: String,
    /// `ruby`, or the platform it is built for (`x86_64-linux`).
    pub platform: String,
    pub summary: String,
    pub authors: Vec<String>,
    pub licenses: Vec<String>,
    pub dependencies: Vec<Dependency>,
    pub required_ruby: Requirement,
    pub required_rubygems: Requirement,
    pub rubygems_version: String,
    pub specification_version: i64,
    pub sha256: String,
    pub size: u64,
    /// The token that pushed it.
    pub by: String,
    /// Seconds since 1970.
    pub at: u64,
}

impl Stored {
    /// `NAME-VERSION`, or `NAME-VERSION-PLATFORM` when built for one.
    pub fn full_name(&self) -> String {
        if self.platform == "ruby" {
            format!("{}-{}", self.name, self.version)
        } else {
            format!("{}-{}-{}", self.name, self.version, self.platform)
        }
    }

    /// The name of its file: `NAME-VERSION.gem`.
    pub fn file_name(&self) -> String {
        format!("{}.gem", self.full_name())
    }
}

/// A name of a gem, as RubyGems takes one.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b.len() <= 100
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        && b.iter().any(|c| c.is_ascii_alphabetic())
}

/// A version, as `Gem::Version` reads one: `1.0.0`, `2.0.0.pre1`, `1.0.0-rc.1`.
pub fn valid_version(version: &str) -> bool {
    let b = version.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_digit()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
}

fn valid_platform(platform: &str) -> bool {
    let b = platform.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn valid_operator(op: &str) -> bool {
    matches!(op, "=" | "!=" | ">" | "<" | ">=" | "<=" | "~>")
}

// The specification, as `metadata.gz` writes it (YAML; the tags of Ruby's objects are
// not needed to read it).
#[derive(Deserialize)]
struct VersionYaml {
    version: Scalar,
}

#[derive(Deserialize, Default)]
struct RequirementYaml {
    #[serde(default)]
    requirements: Vec<(String, VersionYaml)>,
}

#[derive(Deserialize)]
struct DependencyYaml {
    name: Scalar,
    #[serde(default)]
    requirement: RequirementYaml,
    #[serde(default, rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct SpecYaml {
    name: Scalar,
    version: VersionYaml,
    #[serde(default)]
    platform: Option<Scalar>,
    #[serde(default)]
    summary: Option<Scalar>,
    #[serde(default)]
    authors: Option<Vec<Scalar>>,
    #[serde(default)]
    licenses: Option<Vec<Scalar>>,
    #[serde(default)]
    dependencies: Option<Vec<DependencyYaml>>,
    #[serde(default)]
    required_ruby_version: Option<RequirementYaml>,
    #[serde(default)]
    required_rubygems_version: Option<RequirementYaml>,
    #[serde(default)]
    rubygems_version: Option<Scalar>,
    #[serde(default)]
    specification_version: Option<i64>,
}

/// A scalar of YAML read as text, whatever it looks like (`1.0`, `2`, `true`).
struct Scalar(String);

impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Scalar;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a scalar")
            }
            fn visit_str<E>(self, v: &str) -> Result<Scalar, E> {
                Ok(Scalar(v.to_owned()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Scalar, E> {
                Ok(Scalar(v.to_string()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Scalar, E> {
                Ok(Scalar(v.to_string()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Scalar, E> {
                Ok(Scalar(v.to_string()))
            }
            fn visit_bool<E>(self, v: bool) -> Result<Scalar, E> {
                Ok(Scalar(v.to_string()))
            }
            fn visit_unit<E>(self) -> Result<Scalar, E> {
                Ok(Scalar(String::new()))
            }
            fn visit_none<E>(self) -> Result<Scalar, E> {
                Ok(Scalar(String::new()))
            }
            fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Scalar, D::Error> {
                Scalar::deserialize(d)
            }
        }
        d.deserialize_any(V)
    }
}

fn requirement(r: Option<RequirementYaml>) -> Result<Requirement, String> {
    let r: Requirement = r
        .unwrap_or_default()
        .requirements
        .into_iter()
        .map(|(op, v)| (op, v.version.0))
        .collect();
    for (op, v) in &r {
        if !valid_operator(op) || !valid_version(v) {
            return Err(format!("`{op} {v}` is not a requirement"));
        }
    }
    Ok(if r.is_empty() {
        vec![(">=".into(), "0".into())]
    } else {
        r
    })
}

/// The specification of a `.gem` (a tar holding `metadata.gz`), checked; `by` pushes it
/// at `at`.
pub fn inspect(bytes: &[u8], by: &str, at: u64) -> Result<Stored, String> {
    let mut archive = tar::Archive::new(bytes);
    let entries = archive
        .entries()
        .map_err(|e| format!("a gem is a tar archive: {e}"))?;
    let mut metadata = None;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("a gem is a tar archive: {e}"))?;
        let is_metadata = entry.path().is_ok_and(|p| p.as_os_str() == "metadata.gz");
        if is_metadata {
            let mut text = String::new();
            flate2::read::GzDecoder::new(&mut entry)
                .take(4 * 1024 * 1024)
                .read_to_string(&mut text)
                .map_err(|e| format!("metadata.gz cannot be read: {e}"))?;
            metadata = Some(text);
            break;
        }
    }
    let text = metadata.ok_or("the gem has no metadata.gz: it is not a gem")?;
    let spec: SpecYaml = serde_saphyr::from_str(&text)
        .map_err(|e| format!("the specification of the gem cannot be read: {e}"))?;
    let name = spec.name.0;
    let version = spec.version.version.0;
    let platform = spec
        .platform
        .map(|p| p.0)
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "ruby".into());
    if !valid_name(&name) {
        return Err(format!("`{name}` is not a name of a gem"));
    }
    if !valid_version(&version) {
        return Err(format!("`{version}` is not a version of a gem"));
    }
    if !valid_platform(&platform) {
        return Err(format!("`{platform}` is not a platform"));
    }
    let mut dependencies = Vec::new();
    for d in spec.dependencies.unwrap_or_default() {
        if !valid_name(&d.name.0) {
            return Err(format!("`{}` is not a name of a gem", d.name.0));
        }
        dependencies.push(Dependency {
            name: d.name.0,
            requirement: requirement(Some(d.requirement))?,
            development: d.kind.as_deref() == Some(":development"),
        });
    }
    let texts = |v: Option<Vec<Scalar>>| v.unwrap_or_default().into_iter().map(|s| s.0).collect();
    Ok(Stored {
        name,
        version,
        platform,
        summary: spec.summary.map(|s| s.0).unwrap_or_default(),
        authors: texts(spec.authors),
        licenses: texts(spec.licenses),
        dependencies,
        required_ruby: requirement(spec.required_ruby_version)?,
        required_rubygems: requirement(spec.required_rubygems_version)?,
        rubygems_version: spec
            .rubygems_version
            .map(|s| s.0)
            .unwrap_or_else(|| "0".into()),
        specification_version: spec.specification_version.unwrap_or(4),
        sha256: sha2::Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
        size: bytes.len() as u64,
        by: by.to_owned(),
        at,
    })
}

fn requirement_line(r: &Requirement) -> String {
    r.iter()
        .map(|(op, v)| format!("{op} {v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// `info/NAME` of the compact index: a line per version, as pushed.
pub fn info(gems: &[&Stored]) -> String {
    let mut out = String::from("---\n");
    for g in gems {
        let version = if g.platform == "ruby" {
            g.version.clone()
        } else {
            format!("{}-{}", g.version, g.platform)
        };
        let deps: Vec<String> = g
            .dependencies
            .iter()
            .filter(|d| !d.development)
            .map(|d| format!("{}:{}", d.name, requirement_line(&d.requirement)))
            .collect();
        out.push_str(&format!(
            "{version} {}|checksum:{},ruby:{},rubygems:{}\n",
            deps.join(","),
            g.sha256,
            requirement_line(&g.required_ruby),
            requirement_line(&g.required_rubygems)
        ));
    }
    out
}

/// `names` of the compact index.
pub fn names<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::from("---\n");
    for n in names {
        out.push_str(n);
        out.push('\n');
    }
    out
}

/// A line of `versions`: the versions of a gem and the MD5 of its `info`.
pub fn versions_line(gems: &[&Stored]) -> String {
    let Some(first) = gems.first() else {
        return String::new();
    };
    let versions: Vec<String> = gems
        .iter()
        .map(|g| {
            if g.platform == "ruby" {
                g.version.clone()
            } else {
                format!("{}-{}", g.version, g.platform)
            }
        })
        .collect();
    let md5: String = md5::Md5::digest(info(gems).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{} {} {md5}\n", first.name, versions.join(","))
}

/// Ruby's `Marshal` (format 4.8), as much of it as a specification needs.
struct Marshal {
    out: Vec<u8>,
    symbols: Vec<String>,
}

impl Marshal {
    fn new() -> Self {
        Marshal {
            out: vec![4, 8],
            symbols: Vec::new(),
        }
    }

    fn int(&mut self, n: i64) {
        match n {
            0 => self.out.push(0),
            1..=122 => self.out.push((n + 5) as u8),
            -123..=-1 => self.out.push((n - 5) as u8),
            _ => {
                let bytes = n.to_le_bytes();
                let mut len = 8;
                let fill = if n < 0 { 0xff } else { 0 };
                while len > 1 && bytes[len - 1] == fill {
                    len -= 1;
                }
                self.out.push(if n < 0 {
                    (-(len as i8)) as u8
                } else {
                    len as u8
                });
                self.out.extend_from_slice(&bytes[..len]);
            }
        }
    }

    fn integer(&mut self, n: i64) {
        self.out.push(b'i');
        self.int(n);
    }

    fn bytes(&mut self, b: &[u8]) {
        self.int(b.len() as i64);
        self.out.extend_from_slice(b);
    }

    fn symbol(&mut self, s: &str) {
        if let Some(i) = self.symbols.iter().position(|k| k == s) {
            self.out.push(b';');
            self.int(i as i64);
        } else {
            self.out.push(b':');
            self.bytes(s.as_bytes());
            self.symbols.push(s.to_owned());
        }
    }

    fn nil(&mut self) {
        self.out.push(b'0');
    }

    fn bool(&mut self, v: bool) {
        self.out.push(if v { b'T' } else { b'F' });
    }

    /// A string of UTF-8.
    fn string(&mut self, s: &str) {
        self.out.extend_from_slice(b"I\"");
        self.bytes(s.as_bytes());
        self.int(1);
        self.symbol("E");
        self.bool(true);
    }

    fn array(&mut self, len: usize) {
        self.out.push(b'[');
        self.int(len as i64);
    }

    fn strings(&mut self, v: &[String]) {
        self.array(v.len());
        for s in v {
            self.string(s);
        }
    }

    fn version(&mut self, v: &str) {
        self.out.push(b'U');
        self.symbol("Gem::Version");
        self.array(1);
        self.string(v);
    }

    fn requirement(&mut self, r: &Requirement) {
        self.out.push(b'U');
        self.symbol("Gem::Requirement");
        self.array(1);
        self.array(r.len());
        for (op, v) in r {
            self.array(2);
            self.string(op);
            self.version(v);
        }
    }

    fn dependency(&mut self, d: &Dependency) {
        self.out.push(b'o');
        self.symbol("Gem::Dependency");
        self.int(4);
        self.symbol("@name");
        self.string(&d.name);
        self.symbol("@requirement");
        self.requirement(&d.requirement);
        self.symbol("@type");
        self.symbol(if d.development {
            "development"
        } else {
            "runtime"
        });
        self.symbol("@prerelease");
        self.bool(false);
    }
}

/// `quick/Marshal.4.8/NAME-VERSION.gemspec.rz`: the specification as
/// `Gem::Specification#_dump` writes it, marshalled, then deflated.
pub fn quick_spec(g: &Stored) -> Vec<u8> {
    let mut inner = Marshal::new();
    inner.array(19);
    inner.string(&g.rubygems_version);
    inner.integer(g.specification_version);
    inner.string(&g.name);
    inner.version(&g.version);
    inner.nil(); // the date: today
    inner.string(&g.summary);
    inner.requirement(&g.required_ruby);
    inner.requirement(&g.required_rubygems);
    inner.string(&g.platform);
    inner.array(g.dependencies.len());
    for d in &g.dependencies {
        inner.dependency(d);
    }
    inner.string(""); // rubyforge_project, gone
    inner.nil(); // email
    inner.strings(&g.authors);
    inner.nil(); // description
    inner.nil(); // homepage
    inner.bool(true); // has_rdoc
    inner.string(&g.platform);
    inner.strings(&g.licenses);
    inner.out.extend_from_slice(b"{\0"); // metadata
    let mut outer = Marshal::new();
    outer.out.push(b'u');
    outer.symbol("Gem::Specification");
    outer.bytes(&inner.out);
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let _ = std::io::Write::write_all(&mut z, &outer.out);
    z.finish().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const METADATA: &str = "--- !ruby/object:Gem::Specification
name: runix-hello
version: !ruby/object:Gem::Version
  version: 1.0.0
platform: ruby
authors:
- RUNIX
autorequire:
bindir: bin
cert_chain: []
date: 2026-12-03 00:00:00.000000000 Z
dependencies:
- !ruby/object:Gem::Dependency
  name: rake
  requirement: !ruby/object:Gem::Requirement
    requirements:
    - - \">=\"
      - !ruby/object:Gem::Version
        version: '1.0'
    - - \"<\"
      - !ruby/object:Gem::Version
        version: '100'
  type: :runtime
  prerelease: false
- !ruby/object:Gem::Dependency
  name: minitest
  requirement: !ruby/object:Gem::Requirement
    requirements:
    - - \"~>\"
      - !ruby/object:Gem::Version
        version: '5'
  type: :development
  prerelease: false
description:
email:
executables: []
files:
- lib/hello.rb
homepage:
licenses:
- MIT
metadata: {}
required_ruby_version: !ruby/object:Gem::Requirement
  requirements:
  - - \">=\"
    - !ruby/object:Gem::Version
      version: '2.7'
required_rubygems_version: !ruby/object:Gem::Requirement
  requirements:
  - - \">=\"
    - !ruby/object:Gem::Version
      version: '0'
rubygems_version: 3.5.22
specification_version: 4
summary: A gem
";

    fn gem(metadata: &str) -> Vec<u8> {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, metadata.as_bytes()).unwrap();
        let gz = gz.finish().unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(gz.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "metadata.gz", &gz[..])
            .unwrap();
        tar.into_inner().unwrap()
    }

    #[test]
    fn a_gem_read_from_its_specification() {
        let g = inspect(&gem(METADATA), "ci", 7).unwrap();
        assert_eq!(g.full_name(), "runix-hello-1.0.0");
        assert_eq!(g.file_name(), "runix-hello-1.0.0.gem");
        assert_eq!(g.authors, ["RUNIX"]);
        assert_eq!(g.licenses, ["MIT"]);
        assert_eq!(g.required_ruby, [(">=".into(), "2.7".into())]);
        assert_eq!(g.dependencies.len(), 2);
        assert!(g.dependencies[1].development);
        let line = info(&[&g]);
        assert_eq!(
            line,
            format!(
                "---\n1.0.0 rake:>= 1.0&< 100|checksum:{},ruby:>= 2.7,rubygems:>= 0\n",
                g.sha256
            )
        );
        assert!(versions_line(&[&g]).starts_with("runix-hello 1.0.0 "));
        assert_eq!(names(["a", "b"]), "---\na\nb\n");

        assert!(inspect(b"not a tar", "ci", 7).is_err());
        assert!(inspect(&gem(&METADATA.replace("runix-hello", "../x")), "ci", 7).is_err());
        assert!(inspect(&gem(&METADATA.replace("1.0.0", "1.0 0")), "ci", 7).is_err());
    }

    #[test]
    fn marshal_as_ruby_writes_it() {
        let mut m = Marshal::new();
        m.array(6);
        for n in [0, 5, -3, 300, -300, 70000] {
            m.integer(n);
        }
        // Marshal.dump([0, 5, -3, 300, -300, 70000])
        assert_eq!(
            m.out,
            [
                4, 8, 91, 11, 105, 0, 105, 10, 105, 248, 105, 2, 44, 1, 105, 254, 212, 254, 105, 3,
                112, 17, 1
            ]
        );
        let mut m = Marshal::new();
        m.version("1.0.0");
        // Marshal.dump(Gem::Version.new("1.0.0")), but for the encoding of its string.
        assert_eq!(
            m.out,
            b"\x04\x08U:\x11Gem::Version[\x06I\"\x0a1.0.0\x06:\x06ET"
        );
    }
}
