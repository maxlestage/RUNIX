//! `runix images`: the catalogue of the Linux images of RUNIX. Each is a machine ready for
//! one kind of job: the tools it needs, Git, and `runix`, which makes it an agent
//! (`runix lab start --docker`) as well as the container of a job (`container:`). They are
//! built here, on the official image of each tool; none is taken from elsewhere.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use crate::Paint;

/// Before the name of each.
pub const PREFIX: &str = "runix-linux-";

/// The one the machines of a lab are made of when nobody says which.
pub const DEFAULT: &str = "runix-linux-base";

struct Image {
    name: &'static str,
    what: &'static str,
    /// The official image it is built on.
    from: &'static str,
    /// The packages of Debian it adds.
    packages: &'static [&'static [&'static str]],
    /// What is done then, as root.
    then: &'static str,
    /// What its containers have in their environment, and their `PATH` first.
    environment: &'static str,
}

const DEBIAN: &str = "debian:trixie-slim";

/// What every one of them needs: HTTPS, and the sources of a job.
const ALWAYS: &[&str] = &["ca-certificates", "git"];

/// The tools of a system, and what tells why something fails.
const SYSTEM: &[&str] = &[
    "bzip2",
    "curl",
    "dnsutils",
    "file",
    "iproute2",
    "iputils-ping",
    "jq",
    "less",
    "make",
    "openssh-client",
    "procps",
    "rsync",
    "strace",
    "unzip",
    "wget",
    "xz-utils",
    "zip",
];

const C: &[&str] = &[
    "build-essential",
    "ccache",
    "cmake",
    "gdb",
    "libssl-dev",
    "ninja-build",
    "pkg-config",
];

const LARGE: &[&str] = &["clang", "lld", "mold", "protobuf-compiler"];

const TESTS: &[&str] = &[
    "apache2-utils",
    "bats",
    "chromium",
    "firefox-esr",
    "mariadb-client",
    "postgresql-client",
    "redis-tools",
    "sqlite3",
    "xauth",
    "xvfb",
];

const RUST: &str = "rustup component add clippy rustfmt";

const CATALOGUE: [Image; 14] = [
    Image {
        name: "base",
        what: "system tools, shell, Git, diagnostics",
        from: DEBIAN,
        packages: &[SYSTEM],
        then: "",
        environment: "",
    },
    Image {
        name: "rust",
        what: "Rust, Cargo, rustfmt, Clippy, a C compiler",
        from: "rust:1-trixie",
        packages: &[SYSTEM, C],
        then: RUST,
        environment: "",
    },
    Image {
        name: "node",
        what: "Node.js, npm, pnpm, Yarn",
        from: "node:lts-trixie",
        packages: &[SYSTEM],
        then: "rm -f /usr/local/bin/yarn /usr/local/bin/yarnpkg\nnpm install --global --no-fund --no-audit pnpm yarn\nnpm cache clean --force",
        environment: "ENV NPM_CONFIG_PREFIX=/home/runix/.npm PATH=/home/runix/.npm/bin:$PATH\n",
    },
    Image {
        name: "python",
        what: "Python, pip, uv, Poetry, pytest, Ruff",
        from: "python:3-trixie",
        packages: &[SYSTEM],
        then: "pip install --no-cache-dir --root-user-action=ignore uv poetry pytest ruff",
        environment: "ENV PATH=/home/runix/.local/bin:$PATH\n",
    },
    Image {
        name: "go",
        what: "Go, a C compiler for cgo",
        from: "golang:1-trixie",
        packages: &[SYSTEM],
        then: "",
        environment: "ENV GOPATH=/home/runix/go PATH=/home/runix/go/bin:$PATH\n",
    },
    Image {
        name: "java",
        what: "Java (Temurin), Maven, Gradle",
        from: "gradle:jdk25",
        packages: &[SYSTEM],
        then: "",
        environment: "COPY --from=maven:3-eclipse-temurin-25 /usr/share/maven /usr/share/maven\nRUN ln -s /usr/share/maven/bin/mvn /usr/local/bin/mvn\n",
    },
    Image {
        name: "cpp",
        what: "C, C++, CMake, Ninja, ccache, gdb",
        from: DEBIAN,
        packages: &[SYSTEM, C],
        then: "",
        environment: "",
    },
    Image {
        name: "dotnet",
        what: ".NET SDK",
        from: "mcr.microsoft.com/dotnet/sdk:10.0",
        packages: &[SYSTEM],
        then: "",
        environment: "ENV DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 DOTNET_SKIP_WORKLOAD_INTEGRITY_CHECK=1 PATH=/home/runix/.dotnet/tools:$PATH\n",
    },
    Image {
        name: "swift",
        what: "Swift for Linux, SwiftPM",
        from: "swift:latest",
        packages: &[SYSTEM],
        then: "",
        environment: "",
    },
    Image {
        name: "docker",
        what: "the commands of Docker: client, Buildx, Compose (the Docker is the one given to it)",
        from: DEBIAN,
        packages: &[SYSTEM],
        then: "",
        environment: "COPY --from=docker:cli /usr/local/bin/docker /usr/local/bin/docker\nCOPY --from=docker:cli /usr/local/libexec/docker/cli-plugins /usr/local/libexec/docker/cli-plugins\n",
    },
    Image {
        name: "security",
        what: "the scanners of RUNIX (vulns, leaks, iac, scripts, licenses, sbom, dast), ShellCheck, OpenSSL",
        from: DEBIAN,
        packages: &[SYSTEM, &["openssl", "shellcheck"]],
        then: "",
        environment: "",
    },
    Image {
        name: "test",
        what: "browsers without a screen (Chromium, Firefox, Xvfb), clients of PostgreSQL, MySQL, Redis and SQLite, bats, ab",
        from: DEBIAN,
        packages: &[SYSTEM, TESTS],
        then: "",
        environment: "",
    },
    Image {
        name: "heavy",
        what: "large builds: Rust, Clang, lld, mold, ccache, CMake, Ninja, protoc",
        from: "rust:1-trixie",
        packages: &[SYSTEM, C, LARGE],
        then: RUST,
        environment: "",
    },
    Image {
        name: "minimal",
        what: "Git and `runix` alone",
        from: DEBIAN,
        packages: &[],
        then: "",
        environment: "",
    },
];

/// The certificates of this machine, when it says which, for what the images download.
const AUTHORITIES: &str = "/run/secrets/authorities";

impl Image {
    /// Its Dockerfile, for a folder that holds `runix`, the program of its containers.
    fn dockerfile(&self) -> String {
        let mut packages: Vec<&str> = ALWAYS.to_vec();
        packages.extend(self.packages.iter().flat_map(|p| p.iter()));
        let then = match self.then {
            "" => String::new(),
            then => format!("{then}\n"),
        };
        format!(
            "# {PREFIX}{name}: {what}.\n\
             FROM {from}\n\
             USER root\n\
             RUN --mount=type=secret,id=authorities,mode=0444 <<'SETUP'\n\
             set -eu\n\
             export DEBIAN_FRONTEND=noninteractive\n\
             if [ -s {AUTHORITIES} ]; then\n\
             \x20 export SSL_CERT_FILE={AUTHORITIES} NODE_EXTRA_CA_CERTS={AUTHORITIES} PIP_CERT={AUTHORITIES}\n\
             fi\n\
             apt-get update\n\
             apt-get install --yes --no-install-recommends {packages}\n\
             rm -rf /var/lib/apt/lists/*\n\
             {then}\
             useradd --uid 10001 --user-group --create-home --shell /bin/bash runix\n\
             SETUP\n\
             {environment}\
             COPY --chmod=755 runix /usr/local/bin/runix\n\
             USER runix\n\
             WORKDIR /home/runix\n\
             RUN runix --version\n\
             ENTRYPOINT [\"runix\"]\n\
             CMD [\"--help\"]\n",
            name = self.name,
            what = self.what,
            from = self.from,
            packages = packages.join(" "),
            environment = self.environment,
        )
    }
}

/// The one called `name`, with or without its prefix.
fn of(name: &str) -> Result<&'static Image, String> {
    let short = name.strip_prefix(PREFIX).unwrap_or(name);
    CATALOGUE.iter().find(|i| i.name == short).ok_or_else(|| {
        let names: Vec<&str> = CATALOGUE.iter().map(|i| i.name).collect();
        format!("no image `{name}`: {}", names.join(", "))
    })
}

fn docker(args: &[&str]) -> Result<String, String> {
    let out = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("docker cannot run: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// `runix images list`: the catalogue, and which are built here.
pub fn list(prefix: &str, json: bool, paint: &Paint) -> ExitCode {
    let built: Vec<(String, String)> = docker(&[
        "image",
        "ls",
        "--format",
        "{{.Repository}}\t{{.Size}}, {{.CreatedSince}}",
    ])
    .unwrap_or_default()
    .lines()
    .filter_map(|l| l.split_once('\t'))
    .map(|(name, what)| (name.to_owned(), what.to_owned()))
    .collect();
    let rows = CATALOGUE.iter().map(|image| {
        let name = format!("{prefix}{PREFIX}{}", image.name);
        let here = built.iter().find(|(n, _)| *n == name).map(|(_, w)| w);
        (name, image, here)
    });
    if json {
        let images: Vec<serde_json::Value> = rows
            .map(|(name, image, here)| {
                serde_json::json!({
                    "name": name, "what": image.what, "from": image.from, "built": here,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&images).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    for (name, image, here) in rows {
        let mark = match here {
            Some(_) => paint.ok("✓"),
            None => paint.dim("·"),
        };
        println!("{mark} {name} · {}", image.what);
        if let Some(here) = here {
            println!("  {}", paint.dim(&format!("built here: {here}")));
        }
    }
    println!("runix images build NAME… builds them, each on the official image of its tools");
    ExitCode::SUCCESS
}

/// `runix images dockerfile NAME`: its Dockerfile, to make another of it.
pub fn dockerfile(name: &str, paint: &Paint) -> ExitCode {
    match of(name) {
        Ok(image) => {
            print!("{}", image.dockerfile());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// What to build, and how.
#[derive(Default)]
pub struct Build {
    pub names: Vec<String>,
    pub all: bool,
    pub prefix: String,
    pub program: Option<PathBuf>,
    pub pull: bool,
    pub push: bool,
}

/// `runix images build NAME…`.
pub fn build(asked: &Build, paint: &Paint) -> ExitCode {
    let made = (|| {
        let images: Vec<&Image> = if asked.all {
            CATALOGUE.iter().collect()
        } else {
            asked
                .names
                .iter()
                .map(|n| of(n))
                .collect::<Result<_, _>>()?
        };
        if images.is_empty() {
            return Err("which one? `runix images list` says them, --all builds them all".into());
        }
        for image in images {
            let tag = make(image, asked)?;
            println!("{} {tag} · {}", paint.ok("✓"), image.what);
            if asked.push {
                docker(&["push", &tag])?;
                println!("{} {tag} pushed", paint.ok("✓"));
            }
        }
        Ok(())
    })();
    match made {
        Ok(()) => ExitCode::SUCCESS,
        Err::<(), String>(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// Builds `image`, when it is one of the catalogue that is not here yet: whether it did.
pub fn ready(image: &str) -> Result<bool, String> {
    if !image.starts_with(PREFIX) || docker(&["image", "inspect", image]).is_ok() {
        return Ok(false);
    }
    let Ok(known) = of(image) else {
        return Ok(false);
    };
    eprintln!(
        "the image {image} is not here yet: built once, on {}",
        known.from
    );
    make(known, &Build::default()).map(|_| true)
}

/// Builds `image` in an empty folder of its own; its name.
fn make(image: &Image, asked: &Build) -> Result<String, String> {
    let program = program(asked.program.as_deref())?;
    let folder =
        std::env::temp_dir().join(format!("runix-image-{}-{}", image.name, std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let failed = |e: std::io::Error| format!("{}: {e}", folder.display());
    std::fs::create_dir_all(&folder).map_err(failed)?;
    let made = (|| {
        std::fs::copy(&program, folder.join("runix"))
            .map_err(|e| format!("{}: {e}", program.display()))?;
        std::fs::write(folder.join("Dockerfile"), image.dockerfile()).map_err(failed)?;
        let tag = format!("{}{PREFIX}{}", asked.prefix, image.name);
        let mut command = Command::new("docker");
        command.args(["build", "--tag", &tag]);
        if asked.pull {
            command.arg("--pull");
        }
        // What this machine goes out through, for what the image downloads.
        let mut host = false;
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY"] {
            for name in [name.to_owned(), name.to_lowercase()] {
                if let Some(value) = std::env::var(&name).ok().filter(|v| !v.is_empty()) {
                    let here = ["127.0.0.1", "localhost", "[::1]"];
                    host |= !name.eq_ignore_ascii_case("no_proxy")
                        && here.iter().any(|h| value.contains(h));
                    // Its value is read by Docker from the environment: a password in it is
                    // on no command line.
                    command.args(["--build-arg", &name]);
                }
            }
        }
        if host {
            command.args(["--network", "host"]);
        }
        let authorities = std::env::var_os("SSL_CERT_FILE").map(PathBuf::from);
        if let Some(file) = authorities.filter(|f| f.is_file()) {
            let secret = format!("id=authorities,src={}", file.display());
            command.args(["--secret", &secret]);
        }
        let status = command
            .env("DOCKER_BUILDKIT", "1")
            .arg(&folder)
            .stdin(Stdio::null())
            // What it says is not the answer of the command.
            .stdout(std::io::stderr())
            .status()
            .map_err(|e| format!("docker cannot run: {e}"))?;
        if status.success() {
            Ok(tag)
        } else {
            Err(format!(
                "{tag} is not built: docker build ended with {status}"
            ))
        }
    })();
    let _ = std::fs::remove_dir_all(&folder);
    made
}

/// The `runix` of the containers: the one given, the one for every Linux that came with
/// this RUNIX (`RUNIX_PROGRAMS`), or this very program where it is one of Linux.
fn program(given: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(given) = given {
        return Ok(given.to_owned());
    }
    let arch = match docker(&["version", "--format", "{{.Server.Arch}}"])?.as_str() {
        "arm64" => "aarch64",
        "amd64" => "x86_64",
        other => return Err(format!("no image for the processor {other}")),
    };
    let name = format!("runix-linux-{arch}");
    let with_it = std::env::var_os("RUNIX_PROGRAMS")
        .map(|folder| PathBuf::from(folder).join(&name))
        .filter(|f| f.is_file());
    if let Some(program) = with_it {
        return Ok(program);
    }
    if cfg!(target_os = "linux") && std::env::consts::ARCH == arch {
        return std::env::current_exe().map_err(|e| e.to_string());
    }
    Err(format!(
        "the containers need the `runix` of Linux: give it with --program (a server gives it at /install/{name})"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_image_says_what_it_is_built_from() {
        for image in &CATALOGUE {
            let text = image.dockerfile();
            assert!(text.contains(&format!("\nFROM {}\n", image.from)), "{text}");
            assert!(text.contains(" ca-certificates git"), "{text}");
            assert!(text.ends_with("ENTRYPOINT [\"runix\"]\nCMD [\"--help\"]\n"));
            assert!(!text.contains("\n\n"), "{text}");
        }
        assert_eq!(of("runix-linux-go").unwrap().name, "go");
        assert_eq!(of("go").unwrap().name, "go");
        assert!(of("cobol").err().unwrap().contains("base, rust"));
        assert!(of(DEFAULT).is_ok());
    }
}
