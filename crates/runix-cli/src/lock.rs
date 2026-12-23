//! `runix lock`: writes `.runix/lock.toml`, the very toolchains and images the workflow of
//! the project is built with. What is locked already stays as it is, until `--update`.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use runix_executor::again;
use runix_toolchains::lock::{self, FILE, Image, Lock, Locked};
use runix_workflow::Context;

use crate::{DEFAULT_FILE, Paint, load, plural};

/// What the workflow asks for: its toolchains, then its images.
type Asked = (BTreeSet<(String, String)>, BTreeSet<String>);

/// `check`: writes nothing, fails when the lock is not that of the workflow. `update`:
/// moves everything to the versions of the day, or what is named only.
pub fn run(check: bool, update: Option<Option<String>>, paint: &Paint) -> ExitCode {
    let Ok(workflow) = load(Path::new(DEFAULT_FILE), paint) else {
        return ExitCode::FAILURE;
    };
    // Every job, whatever the branch.
    let plan = runix_workflow::plan(&workflow, &Context::default());
    let mut asked = Asked::default();
    for job in &plan.jobs {
        for (language, version) in &job.toolchains {
            asked
                .0
                .insert((language.clone(), lock::wanted(version).to_owned()));
        }
        let images = job
            .container
            .iter()
            .chain(job.services.iter().map(|s| &s.image));
        asked.1.extend(images.filter(|i| !lock::pinned(i)).cloned());
    }
    let done = if check {
        checked(&asked, paint)
    } else {
        write(&asked, update, paint)
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{} {e}", paint.err("✗"));
            ExitCode::FAILURE
        }
    }
}

/// The lock of the project, if it has one.
fn present() -> Result<Option<Lock>, String> {
    match std::fs::read_to_string(FILE) {
        Ok(text) => Lock::parse(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{FILE}: {e}")),
    }
}

fn checked((toolchains, images): &Asked, paint: &Paint) -> Result<(), String> {
    let lock = present()?.ok_or_else(|| format!("there is no {FILE}: run `runix lock`"))?;
    let mut wrong: Vec<String> = toolchains
        .iter()
        .filter_map(|(language, version)| lock.toolchain(language, version).err())
        .chain(images.iter().filter_map(|i| lock.image(i).err()))
        .collect();
    for t in &lock.toolchains {
        if !toolchains.contains(&(t.language.clone(), t.wanted.clone())) {
            let (language, wanted) = (&t.language, &t.wanted);
            wrong.push(format!(
                "toolchain {language} {wanted} is in {FILE}, and no job asks for it"
            ));
        }
    }
    for i in lock.images.iter().filter(|i| !images.contains(&i.name)) {
        wrong.push(format!(
            "image {} is in {FILE}, and no job asks for it",
            i.name
        ));
    }
    if wrong.is_empty() {
        println!(
            "{} {FILE} is that of the workflow · {} · {}",
            paint.ok("✓"),
            plural(toolchains.len(), "toolchain"),
            plural(images.len(), "image")
        );
        return Ok(());
    }
    Err(wrong.join("\n  "))
}

fn write(
    (toolchains, images): &Asked,
    update: Option<Option<String>>,
    paint: &Paint,
) -> Result<(), String> {
    let before = present()?.unwrap_or_default();
    if let Some(Some(name)) = &update
        && !toolchains.iter().any(|(language, _)| language == name)
        && !images.contains(name)
    {
        return Err(format!(
            "no job asks for `{name}`: neither a language nor an image"
        ));
    }
    let moves = |name: &str| match &update {
        None => false,
        Some(None) => true,
        Some(Some(only)) => only == name,
    };
    let home = runix_toolchains::home();
    let mut locked: Vec<Locked> = Vec::new();
    for (language, wanted) in toolchains {
        let old = before.toolchain(language, wanted).ok();
        let new = match old.filter(|_| !moves(language)) {
            Some(old) => old.clone(),
            None => runix_toolchains::locked(&home, language, wanted)?,
        };
        let says = |t: &Locked| runix_toolchains::precise(&t.version, t.build.as_deref());
        if old != Some(&new) {
            println!(
                "{} {language} {wanted} → {}{} · {}",
                paint.ok("✓"),
                says(&new),
                old.map_or(String::new(), |o| format!(" (was {})", says(o))),
                new.sha256.keys().cloned().collect::<Vec<_>>().join(", ")
            );
        }
        locked.push(new);
    }
    let mut kept: Vec<Image> = Vec::new();
    for name in images {
        let old = before.images.iter().find(|i| i.name == *name);
        let new = match old.filter(|_| !moves(name)) {
            Some(old) => old.clone(),
            None => Image {
                name: name.clone(),
                digest: digest(name)?,
            },
        };
        if old != Some(&new) {
            println!("{} {name} → {}", paint.ok("✓"), new.digest);
        }
        kept.push(new);
    }
    let lock = Lock::new(locked, kept);
    // Read again before it is kept: the agents refuse one that is not whole.
    let text = lock.text();
    Lock::parse(&text)?;
    if std::fs::read_to_string(FILE).is_ok_and(|now| now == text) {
        println!("{} {FILE} is up to date", paint.ok("✓"));
        return Ok(());
    }
    std::fs::write(FILE, text).map_err(|e| format!("{FILE}: {e}"))?;
    println!("{} wrote {FILE}: commit it", paint.ok("✓"));
    Ok(())
}

/// The digest of an image in its registry, for all its platforms: asked by Docker, with
/// its sign-ins.
fn digest(image: &str) -> Result<String, String> {
    if !lock::is_image(image) {
        return Err(format!("`{image}` is not the name of an image"));
    }
    // Asked again while its registry fails.
    let docker = |args: &[&str]| {
        let mut tries = 0;
        loop {
            let out = Command::new("docker")
                .args(args)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| {
                    format!("image {image}: its digest is asked with Docker, not here ({e})")
                })?;
            let again = (!out.status.success())
                .then(|| again::wait(&String::from_utf8_lossy(&out.stderr), tries))
                .flatten();
            let Some(wait) = again else {
                return Ok::<_, String>(out);
            };
            std::thread::sleep(wait);
            tries += 1;
        }
    };
    let found = |text: &[u8]| {
        String::from_utf8_lossy(text)
            .split_whitespace()
            .map(|w| w.rsplit('@').next().unwrap_or(w).to_owned())
            .find(|w| lock::pinned(&format!("x@{w}")))
    };
    let out = docker(&[
        "buildx",
        "imagetools",
        "inspect",
        "--format",
        "{{.Manifest.Digest}}",
        image,
    ])?;
    if let Some(digest) = found(&out.stdout).filter(|_| out.status.success()) {
        return Ok(digest);
    }
    // Without buildx, the image itself.
    let pulled = docker(&["pull", "--quiet", image])?;
    if !pulled.status.success() {
        let why = String::from_utf8_lossy(&pulled.stderr);
        return Err(format!("image {image}: {}", why.trim()));
    }
    let out = docker(&[
        "image",
        "inspect",
        "--format",
        "{{join .RepoDigests \" \"}}",
        image,
    ])?;
    found(&out.stdout).ok_or_else(|| format!("image {image}: its registry gives it no digest"))
}
