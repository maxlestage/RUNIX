//! What a job signs with on a Mac (`signing:`): its certificate and its provisioning
//! profiles, given by its secrets, in a keychain made for it and removed with it.
//!
//! The keychain has a password of its own, that nobody reads, and is put before those of
//! the user in the list the tools of Apple search: theirs are neither opened nor changed.
//! No password is on a command line, which every user of the machine can read. The steps
//! are given the name of the keychain and of the identity, not the certificate.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine;
use runix_workflow::model;

/// Before the name of its folder, which holds the process of its agent.
const PREFIX: &str = "runix-signing-";

/// Where Xcode looks for provisioning profiles: since its version 16, and before.
const PROFILES: [&str; 2] = [
    "Library/Developer/Xcode/UserData/Provisioning Profiles",
    "Library/MobileDevice/Provisioning Profiles",
];

/// An identity of a keychain: a certificate, with its private key.
#[derive(Debug, PartialEq)]
struct Identity {
    fingerprint: String,
    name: String,
    /// What the system reproaches it: expired, not trusted…
    wrong: Option<String>,
}

/// The folder of the keychain, in that of the job: the job reads and changes it, and
/// nothing beside it.
const GIVEN: &str = "given";

/// The keychain of a job, until it is dropped.
pub(crate) struct Signing {
    folder: PathBuf,
    keychain: PathBuf,
    identity: Identity,
}

impl Signing {
    /// Makes the keychain of a job, `secret` giving the values of its secrets; what it
    /// did, for the log.
    pub(crate) fn prepare(
        asked: &model::Signing,
        secret: impl Fn(&str) -> Option<String>,
    ) -> Result<(Signing, Vec<String>), String> {
        if !cfg!(target_os = "macos") {
            return Err("only a Mac signs for Apple".into());
        }
        let value = |name: &String| secret(name).ok_or(format!("the secret {name} is not given"));
        let bytes = |name: &String| {
            decoded(&value(name)?).ok_or(format!("the secret {name} is not a file in Base64"))
        };
        let certificate = bytes(&asked.certificate)?;
        let password = asked.password.as_ref().map(value).transpose()?;
        let password = password.unwrap_or_default();

        static COUNT: AtomicU64 = AtomicU64::new(0);
        let folder = std::env::temp_dir().join(format!(
            "{PREFIX}{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        let failed = |e: std::io::Error| format!("{}: {e}", folder.display());
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut made = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut made, 0o700);
        made.create(&folder).map_err(failed)?;
        made.create(folder.join(GIVEN)).map_err(failed)?;
        let mut this = Signing {
            keychain: folder.join(GIVEN).join("job.keychain-db"),
            folder: folder.clone(),
            identity: Identity {
                fingerprint: String::new(),
                name: String::new(),
                wrong: None,
            },
        };
        // After it: given back before it is dropped, which takes it again.
        let _alone = alone()?;
        let left = sweep();
        let mut own = [0u8; 24];
        getrandom::fill(&mut own).map_err(|e| format!("no random number: {e}"))?;
        let own = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(own);
        let file = folder.join("certificate.p12");
        std::fs::write(&file, certificate).map_err(failed)?;
        let keychain = quoted(&this.keychain.to_string_lossy())?;
        let said = security(&[
            format!("create-keychain -p {own} {keychain}"),
            // Neither after a while, nor when the Mac sleeps.
            format!("set-keychain-settings {keychain}"),
            format!("unlock-keychain -p {own} {keychain}"),
            // `-x`: used to sign, the key is never given back.
            format!(
                "import {} -k {keychain} -f pkcs12 -P {} -x -T /usr/bin/codesign -T /usr/bin/productsign",
                quoted(&file.to_string_lossy())?,
                quoted(&password)?
            ),
            // Or a window asks whoever sits at the Mac to let codesign use the key.
            format!(
                "set-key-partition-list -S apple-tool:,apple:,codesign: -s -k {own} {keychain}"
            ),
        ])?;
        let _ = std::fs::remove_file(&file);
        let listed = ask(
            &["find-identity", "-p", "codesigning"],
            Some(&this.keychain),
        )?;
        let mut found = identities(&listed);
        if found.is_empty() {
            return Err(format!(
                "the secret {} has no certificate to sign code with, and its key{}",
                asked.certificate,
                reproach(&said)
            ));
        }
        let mut lines = Vec::new();
        if left > 0 {
            lines.push(format!(
                "signing: {left} keychain(s) left by an agent that was killed removed"
            ));
        }
        for identity in &found {
            let but = identity.wrong.as_ref();
            lines.push(format!(
                "signing: {}{}",
                identity.name,
                but.map_or(String::new(), |w| format!(" (macOS says {w})"))
            ));
        }
        // The first that nothing is wrong with.
        let best = found.iter().position(|i| i.wrong.is_none()).unwrap_or(0);
        this.identity = found.swap_remove(best);
        let mut searched = vec![this.keychain.clone()];
        searched.extend(keychains()?);
        search(&searched, None)?;
        for name in &asked.profiles {
            let profile = bytes(name)?;
            let (id, title) = this.profile(&profile).map_err(|e| format!("{name}: {e}"))?;
            lines.push(format!("signing: provisioning profile {title} ({id})"));
        }
        lines.push("signing: in a keychain of this job alone, removed with it".into());
        Ok((this, lines))
    }

    /// Puts a provisioning profile where Xcode looks for it: its identifier, its name.
    fn profile(&self, bytes: &[u8]) -> Result<(String, String), String> {
        let file = self.folder.join("profile");
        let write =
            |to: &Path| std::fs::write(to, bytes).map_err(|e| format!("{}: {e}", to.display()));
        write(&file)?;
        let plist = ask(&["cms", "-D", "-i"], Some(&file))
            .map_err(|_| "not a provisioning profile".to_owned())?;
        let (Some(id), Some(title)) = (text_of(&plist, "UUID"), text_of(&plist, "Name")) else {
            return Err("a provisioning profile without a UUID".into());
        };
        // It names a file.
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err("a provisioning profile without a UUID".into());
        }
        let extension = if plist.contains("<string>OSX</string>") {
            "provisionprofile"
        } else {
            "mobileprovision"
        };
        let home = std::env::home_dir().ok_or("no home folder")?;
        for folder in PROFILES {
            let folder = home.join(folder);
            let to = folder.join(format!("{id}.{extension}"));
            let there = to.exists();
            // One that was on the machine before is not RUNIX's to remove.
            if there && !others(&self.folder).contains(&to) {
                continue;
            }
            // Said before it is done: whatever ends this agent, it is found.
            noted(&self.folder, &to)?;
            if !there {
                std::fs::create_dir_all(&folder)
                    .map_err(|e| format!("{}: {e}", folder.display()))?;
                write(&to)?;
            }
        }
        Ok((id, title))
    }

    /// Has the tools of Apple find its keychain in a job whose home is `home`: which ones they
    /// search is kept there, by user but for `HOME`.
    pub(crate) fn searched_in(&self, home: &Path) -> Result<(), String> {
        let kept = home.join("Library/Preferences");
        std::fs::create_dir_all(&kept).map_err(|e| format!("{}: {e}", kept.display()))?;
        let _alone = alone()?;
        let before = keychains()?;
        let done = search(std::slice::from_ref(&self.keychain), Some(home));
        // Those of the user stay as they are, whatever this macOS makes of `HOME`.
        if keychains()? != before {
            search(&before, None)?;
        }
        done
    }

    /// Where its keychain is, alone.
    pub(crate) fn given(&self) -> PathBuf {
        self.folder.join(GIVEN)
    }

    /// What its steps are told.
    pub(crate) fn env(&self) -> [(String, String); 2] {
        [
            (
                "RUNIX_SIGNING_KEYCHAIN".into(),
                self.keychain.display().to_string(),
            ),
            (
                "RUNIX_SIGNING_IDENTITY".into(),
                self.identity.fingerprint.clone(),
            ),
        ]
    }
}

impl Drop for Signing {
    fn drop(&mut self) {
        let _alone = alone();
        remove(&self.folder);
    }
}

/// The file of the folder of a job that names the provisioning profiles RUNIX put on the
/// machine and that this job uses, one a line. Not where the job writes: what it names is
/// removed.
const NOTED: &str = "profiles";

fn noted(folder: &Path, profile: &Path) -> Result<(), String> {
    let file = folder.join(NOTED);
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| writeln!(f, "{}", profile.display()))
        .map_err(|e| format!("{}: {e}", file.display()))
}

fn used(folder: &Path) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(folder.join(NOTED)).unwrap_or_default();
    let of_xcode = |p: &PathBuf| {
        let kind = p
            .extension()
            .is_some_and(|e| e == "mobileprovision" || e == "provisionprofile");
        kind && (p.parent()).is_some_and(|f| PROFILES.iter().any(|known| f.ends_with(known)))
    };
    (text.lines().map(PathBuf::from)).filter(of_xcode).collect()
}

/// Those the other jobs of this machine use.
fn others(folder: &Path) -> std::collections::HashSet<PathBuf> {
    let around = folder.parent().and_then(|f| std::fs::read_dir(f).ok());
    (around.into_iter().flatten().flatten())
        .filter(|f| f.file_name().to_string_lossy().starts_with(PREFIX))
        .map(|f| f.path())
        .filter(|f| f != folder)
        .flat_map(|f| used(&f))
        .collect()
}

/// Removes the keychain of `folder` from the list searched, the provisioning profiles
/// that nobody else uses, and the folder.
fn remove(folder: &Path) {
    let others = others(folder);
    for profile in used(folder) {
        if !others.contains(&profile) {
            let _ = std::fs::remove_file(profile);
        }
    }
    // The job may have put a link there, to a keychain of the user.
    let given = folder.join(GIVEN);
    let keychain = given.join("job.keychain-db");
    let is = |path: &Path, what: fn(&std::fs::FileType) -> bool| {
        std::fs::symlink_metadata(path).is_ok_and(|m| what(&m.file_type()))
    };
    if is(&given, std::fs::FileType::is_dir) && is(&keychain, std::fs::FileType::is_file) {
        let _ = ask(&["delete-keychain"], Some(&keychain));
    } else if let Ok(mut searched) = keychains()
        && searched.contains(&keychain)
    {
        searched.retain(|k| *k != keychain);
        let _ = search(&searched, None);
    }
    let _ = std::fs::remove_dir_all(folder);
}

/// The list of keychains is one for all the jobs of a user: read, then written, by one at
/// a time.
fn alone() -> Result<std::fs::File, String> {
    let path = std::env::temp_dir().join("runix-signing.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.lock()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(file)
}

/// Removes the keychains of agents that were killed: how many.
fn sweep() -> usize {
    let Ok(folders) = std::fs::read_dir(std::env::temp_dir()) else {
        return 0;
    };
    folders
        .flatten()
        .filter(|f| {
            let name = f.file_name();
            let of = name.to_str().and_then(|n| n.strip_prefix(PREFIX));
            of.and_then(|n| n.split('-').next()?.parse().ok())
                .is_some_and(|pid: i32| !runs(pid))
        })
        .map(|f| remove(&f.path()))
        .count()
}

/// Whether a process of this machine has this number.
fn runs(pid: i32) -> bool {
    #[cfg(unix)]
    // SAFETY: a system call that takes two integers; the signal 0 is sent to nobody.
    let there = unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    #[cfg(not(unix))]
    let there = pid > 0;
    there
}

/// The file a secret holds in Base64, written on one line or several.
fn decoded(text: &str) -> Option<Vec<u8>> {
    let text: String = text.split_whitespace().collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text)
        .ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

/// A word of the commands `security` reads from its input.
fn quoted(word: &str) -> Result<String, String> {
    if word.contains(char::is_control) {
        return Err("a password or a path with a character that nobody types".into());
    }
    Ok(format!(
        "\"{}\"",
        word.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// Has `security` run commands it reads from its input, where nobody else sees them: what
/// it reproaches.
fn security(commands: &[String]) -> Result<String, String> {
    let cannot = |e: std::io::Error| format!("security cannot run: {e}");
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(cannot)?;
    if let Some(mut input) = child.stdin.take() {
        for command in commands {
            writeln!(input, "{command}").map_err(cannot)?;
        }
    }
    let out = child.wait_with_output().map_err(cannot)?;
    Ok(String::from_utf8_lossy(&out.stderr).trim().to_owned())
}

/// The first thing `security` reproached, to end a sentence.
fn reproach(said: &str) -> String {
    // What a command says, before that it failed (`import: returned 1`); the first that did
    // has the next ones fail too.
    let told = |l: &&str| !l.trim().is_empty() && !l.contains(": returned ");
    let told = said.lines().find(told).or(said.trim().lines().next_back());
    match told {
        None => String::new(),
        // What OpenSSL 3 writes unless it is asked otherwise. macOS says one or the other.
        Some(line)
            if said.contains("MAC verification failed")
                || line.contains("passphrase you entered is not correct") =>
        {
            ": its password is wrong, or it was written by OpenSSL 3 without `-legacy`, which macOS does not read"
                .into()
        }
        Some(line) => format!(": {}", line.trim()),
    }
}

/// What a command of `security` prints, with a path last.
fn ask(args: &[&str], path: Option<&Path>) -> Result<String, String> {
    let out = Command::new("/usr/bin/security")
        .args(args)
        .args(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("security cannot run: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "security {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// The keychains of the user the tools of Apple search, in order.
fn keychains() -> Result<Vec<PathBuf>, String> {
    Ok(paths(&ask(&["list-keychains", "-d", "user"], None)?))
}

/// Has them search these, for who has that `home` when it is not that of the user.
fn search(keychains: &[PathBuf], home: Option<&Path>) -> Result<(), String> {
    let mut command = Command::new("/usr/bin/security");
    if let Some(home) = home {
        command.env("HOME", home);
    }
    let out = command
        .args(["list-keychains", "-d", "user", "-s"])
        .args(keychains)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("security cannot run: {e}"))?;
    match out.status.success() {
        true => Ok(()),
        false => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
    }
}

/// The paths of `security list-keychains`, one a line, between quotes.
fn paths(listed: &str) -> Vec<PathBuf> {
    listed
        .lines()
        .map(|l| l.trim().trim_matches('"'))
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// The identities of `security find-identity`: those that match, valid or not.
fn identities(listed: &str) -> Vec<Identity> {
    let mut found: Vec<Identity> = Vec::new();
    for line in listed.lines() {
        // `  1) 3F…A0 "Apple Distribution: ACME (TEAM)" (CSSMERR_TP_CERT_EXPIRED)`
        let Some((number, rest)) = line.trim().split_once(") ") else {
            continue;
        };
        let Some((fingerprint, rest)) = rest.split_once(" \"") else {
            continue;
        };
        let Some((name, after)) = rest.rsplit_once('"') else {
            continue;
        };
        if number.parse::<u32>().is_err() || found.iter().any(|i| i.fingerprint == fingerprint) {
            continue;
        }
        let wrong = after.trim().trim_matches(['(', ')']);
        found.push(Identity {
            fingerprint: fingerprint.to_owned(),
            name: name.to_owned(),
            wrong: (!wrong.is_empty()).then(|| wrong.to_owned()),
        });
    }
    found
}

/// The text under `key` in a property list, at its first level or not: the first one.
fn text_of(plist: &str, key: &str) -> Option<String> {
    let (_, after) = plist.split_once(&format!("<key>{key}</key>"))?;
    let after = after.trim_start().strip_prefix("<string>")?;
    let (text, _) = after.split_once("</string>")?;
    Some(
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_security_says_is_read() {
        let listed = "\nPolicy: Code Signing\n  Matching identities\n  1) 0A1B \"Apple Distribution: \"ACME\" (TEAM01)\" (CSSMERR_TP_CERT_EXPIRED)\n  2) 2C3D \"Apple Development: b (TEAM02)\"\n     2 identities found\n\n  Valid identities only\n  1) 2C3D \"Apple Development: b (TEAM02)\"\n     1 valid identities found\n";
        let found = identities(listed);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "Apple Distribution: \"ACME\" (TEAM01)");
        assert_eq!(found[0].wrong.as_deref(), Some("CSSMERR_TP_CERT_EXPIRED"));
        assert_eq!(found[1].fingerprint, "2C3D");
        assert_eq!(found[1].wrong, None);
        assert!(identities("     0 identities found\n").is_empty());
        assert_eq!(
            paths("    \"/Users/a b/Library/Keychains/login.keychain-db\"\n    \"/x\"\n"),
            [
                PathBuf::from("/Users/a b/Library/Keychains/login.keychain-db"),
                PathBuf::from("/x")
            ]
        );
    }

    #[test]
    fn a_profile_stays_as_long_as_a_job_uses_it() {
        let root = std::env::temp_dir().join(format!("runix-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let [first, second] = ["1-0", "1-1"].map(|n| root.join(format!("{PREFIX}{n}")));
        let place = root.join(PROFILES[1]);
        std::fs::create_dir_all(&place).unwrap();
        let [both, one] = ["both", "one"].map(|n| place.join(format!("{n}.mobileprovision")));
        for folder in [&first, &second] {
            std::fs::create_dir_all(folder).unwrap();
            noted(folder, &both).unwrap();
        }
        noted(&first, &one).unwrap();
        // Whatever is written there, nothing else is removed.
        let [key, near] = ["key", "Library/near.mobileprovision"].map(|n| root.join(n));
        for other in [&key, &near, &place.join("key")] {
            std::fs::write(other, "").unwrap();
            noted(&first, other).unwrap();
        }
        std::fs::write(&both, "").unwrap();
        std::fs::write(&one, "").unwrap();
        assert!(others(&second).contains(&one) && !others(&first).contains(&one));
        remove(&first);
        assert!(!first.exists() && both.exists() && !one.exists());
        assert!(key.exists() && near.exists() && place.join("key").exists());
        remove(&second);
        assert!(!second.exists() && !both.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_profile_and_a_secret_are_read() {
        let plist = "<dict>\n\t<key>AppIDName</key>\n\t<string>x</string>\n\t<key>Name</key>\n\t<string>A &amp; B</string>\n\t<key>UUID</key>\n\t<string>12ab-34</string>\n</dict>";
        assert_eq!(text_of(plist, "Name").as_deref(), Some("A & B"));
        assert_eq!(text_of(plist, "UUID").as_deref(), Some("12ab-34"));
        assert_eq!(text_of(plist, "TeamName"), None);
        assert_eq!(decoded("aGVs\nbG8=\n").as_deref(), Some(&b"hello"[..]));
        assert_eq!(decoded("not-a-file"), None);
        assert_eq!(decoded(" "), None);
        assert_eq!(quoted(r#"a"b\c d"#).unwrap(), r#""a\"b\\c d""#);
        assert!(quoted("a\nb").is_err());
        assert_eq!(reproach("\n"), "");
        let said = "security: SecKeychainItemImport: The user name or passphrase you entered is not correct.\nset-key-partition-list: returned 1\n";
        assert!(reproach(said).starts_with(": its password is wrong"));
        let said = "security: unlock-keychain: no such file\nunlock-keychain: returned 50\nset-key-partition-list: returned 1\n";
        assert_eq!(reproach(said), ": security: unlock-keychain: no such file");
        assert_eq!(reproach("import: returned 1\n"), ": import: returned 1");
        assert!(reproach("security: SecKeychainItemImport: MAC verification failed during PKCS12 import (wrong password?)").contains("-legacy"));
        assert!(runs(std::process::id() as i32));
    }
}
