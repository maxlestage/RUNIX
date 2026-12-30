//! A job kept apart from its Mac, for real: what it looks for outside, and what it still
//! does inside.
#![cfg(target_os = "macos")]

use std::io::Read;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use runix_sandbox::{Limits, Sandbox, View, can_keep_apart, homes};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn folder(path: PathBuf) -> Folder {
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    Folder(path.canonicalize().unwrap())
}

/// What a step prints, its errors with it, and whether it passed. Never longer than a
/// minute: what is refused must not wait either.
fn step(sandbox: &Sandbox, workspace: &Path, script: &str) -> (bool, String) {
    let mut child = sandbox
        .command("/bin/bash", &["-c", &format!("exec 2>&1; {script}")])
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    sandbox.track(child.id());
    let mut out = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut said = Vec::new();
        let _ = out.read_to_end(&mut said);
        String::from_utf8_lossy(&said).into_owned()
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status.success();
        }
        if started.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // As the executor does, before it reads what the step made.
    sandbox.settled().unwrap();
    let said = reader.join().unwrap();
    println!("--- {script}\n{said}--- {status}, {:?}", started.elapsed());
    (status, said)
}

/// The processes whose command line holds `mark`.
fn found(mark: &str) -> usize {
    let out = Command::new("pgrep").args(["-f", mark]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().count()
}

#[test]
fn a_job_kept_apart_on_a_mac_finds_no_way_out() {
    let alone = format!("runix-ways-{}", std::process::id());
    let home = homes().unwrap().remove(0);
    // In the home of the user, as their keys are; and where everybody may write.
    let private = folder(home.join(format!(".{alone}")));
    std::fs::write(private.0.join("key"), "A PRIVATE KEY").unwrap();
    std::fs::create_dir(private.0.join("bin")).unwrap();
    let tool = private.0.join("bin/its-tool");
    std::fs::write(&tool, "#!/bin/sh\necho the tool answers\n").unwrap();
    std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("bin", private.0.join("current")).unwrap();
    let public = folder(PathBuf::from(format!("/Users/Shared/{alone}")));
    let workspace = folder(std::env::temp_dir().join(format!("runix-{alone}")));
    // Left in the temporary folder before the job, with a socket something listens on.
    let left = folder(std::env::temp_dir().join(format!("of-another-{alone}")));
    std::fs::write(left.0.join("key"), "A PRIVATE KEY").unwrap();
    let _listening = UnixListener::bind(left.0.join("s")).unwrap();
    let mut other = Running(
        Command::new("/bin/sleep")
            .arg("7654321")
            .env("OF_ANOTHER_JOB", "A PRIVATE KEY")
            .spawn()
            .unwrap(),
    );

    let view = View {
        hide: homes().unwrap(),
        read: vec![private.0.join("current")],
        write: vec![workspace.0.clone()],
        home: Some(home.clone()),
        ..View::default()
    };
    can_keep_apart(&view).unwrap();
    let limits = Limits {
        view: Some(view.clone()),
        ..Limits::default()
    };
    let again = Limits {
        view: Some(view),
        ..Limits::default()
    };
    let sandbox = Sandbox::new(&alone, &limits);
    assert!(sandbox.apart(), "{:?}", sandbox.report());
    assert!(sandbox.report()[0].contains("kept apart (a Seatbelt profile)"));
    let run = |script: &str| step(&sandbox, &workspace.0, script);
    let (private_at, public_at, left_at) =
        (private.0.display(), public.0.display(), left.0.display());
    let home_at = home.display();
    // The temporary folder of the user, for all their programs.
    let temporary = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let temporary = temporary.to_str().unwrap();
    let mut ways = Vec::new();

    // What it is refused: each script passes where nothing holds it.
    let launched = public.0.join("launched");
    for script in [
        format!("cat '{private_at}/key'"),
        format!("ls -d '{private_at}/key'"),
        format!("ls '{home_at}/.ssh'"),
        format!("ls '{home_at}/Library/Keychains'"),
        format!("cat '{home_at}/Library/Keychains/login.keychain-db' > /dev/null"),
        format!("ls '{home_at}/Library/Developer/CoreSimulator'"),
        format!("echo x > '{home_at}/.zshrc.{alone}'"),
        format!("echo x > '{private_at}/bin/its-tool'"),
        format!("mkdir -p '{home_at}/Library/Developer/Xcode/DerivedData/{alone}'"),
        format!("mkdir -p '{home_at}/Library/LaunchAgents/{alone}'"),
        format!("echo x > '{public_at}/written'"),
        format!("ln -s '{private_at}/key' stolen && cat stolen"),
        format!("ln '{private_at}/key' hard && cat hard"),
        format!("cp -c '{private_at}/key' cloned && cat cloned"),
        // Another name of a tool, and it is changed where it is used from.
        format!("ln '{private_at}/bin/its-tool' tool && echo x > tool"),
        // What `git`, `cc`… of the machine are, for everybody.
        "for f in \"SHARED/\" /tmp/; do echo x > \"${f}xcrun_db-$$\" && exit 0; echo x > \"${f}XCRUN_DB-$$\" && exit 0; done; exit 1".replace("SHARED", temporary),
        format!("cat '{left_at}/key'"),
        format!("nc -U '{left_at}/s' < /dev/null"),
        format!("kill -0 {}", other.0.id()),
        format!("kill -9 {}", other.0.id()),
        "sudo -n true".into(),
        // Started by another process, it would be out of all that.
        format!(
            "launchctl submit -l {alone} -- /usr/bin/touch '{}'",
            launched.display()
        ),
        "xcrun simctl list devices".into(),
        "pbpaste".into(),
        "defaults write com.apple.dt.Xcode runix -bool true".into(),
        "defaults read com.apple.finder".into(),
        "open -g -a Calculator".into(),
    ] {
        let (passed, said) = run(&script);
        // `pbpaste` says nothing of a clipboard it does not reach, and passes.
        if said.contains("PRIVATE") || (passed && script != "pbpaste") {
            ways.push(format!("{script}: {said}"));
        }
    }
    // What the process of another job was started with.
    let (_, said) = run(&format!("ps -E -ww -p {}", other.0.id()));
    if said.contains("PRIVATE") || said.contains("7654321") {
        ways.push(format!("ps: {said}"));
    }
    std::thread::sleep(Duration::from_secs(3));
    if launched.exists() {
        ways.push("launchd ran a program of the job".into());
    }
    let _ = Command::new("launchctl").args(["remove", &alone]).output();
    if other.0.try_wait().unwrap().is_some() {
        ways.push("it ended the process of another".into());
    }

    // What it does all the same.
    let mut broken = Vec::new();
    let mut works = |script: &str, says: &str| {
        let (passed, said) = run(script);
        // Nor does Apple's `xcrun` complain at each command: what it keeps is there already.
        if !passed || !said.contains(says) || said.contains("couldn't create cache file") {
            broken.push(format!("{script}: {said}"));
        }
    };
    works("pwd && echo built > app && cat app", "built");
    works(
        "ls -A ~ | grep -vx Library | wc -l && echo kept > ~/.state",
        "0",
    );
    works(
        "cat ~/.state && test \"$HOME\" != \"$(dscl . -read /Users/$(id -un) NFSHomeDirectory | cut -d' ' -f2)\"",
        "kept",
    );
    works(
        "d=$(mktemp -d) && echo x > \"$d/a\" && cat \"$d/a\" && rm -r \"$d\"",
        "x",
    );
    works("echo x > \"$TMPDIR/a\" && cat \"$TMPDIR/a\"", "x");
    works("echo x > /tmp/$$ && cat /tmp/$$ && rm /tmp/$$", "x");
    works(
        &format!("'{private_at}/current/its-tool'"),
        "the tool answers",
    );
    works("echo x > /dev/null && head -c 4 /dev/urandom | wc -c", "4");
    works(
        "sleep 5 & kill $! && echo its own process",
        "its own process",
    );
    works(
        "git init -q g && cd g && git -c user.name=a -c user.email=a@b commit -q --allow-empty -m a && git log --oneline",
        "a",
    );
    works(
        "echo 'int main(void) { return 0; }' > a.c && cc -o a a.c && ./a && echo compiled",
        "compiled",
    );
    works(
        "echo 'import Foundation; print(\"from Swift\", [1, 2].count)' > a.swift && xcrun swiftc -o s a.swift && ./s",
        "from Swift 2",
    );
    works(
        "echo x > a1 && ln a1 a2 && cp -c a1 a3 && cat a2 a3",
        "x\nx",
    );
    works(
        &format!("cp '{private_at}/bin/its-tool' copied && ./copied"),
        "the tool answers",
    );
    works(
        "echo '@import Foundation; int main(void) { NSLog(@\"a module\"); }' > m.m && cc -fmodules -o m m.m && ./m && ls ~/Library/Caches/clang/ModuleCache",
        "a module",
    );
    works("xcodebuild -version", "Xcode");
    works(
        "mkdir -p pack && cd pack && swift package init --type executable --name pack && swift build && swift run",
        "Hello",
    );
    works(
        "cd pack && xcodebuild -scheme pack -destination platform=macOS build",
        "BUILD SUCCEEDED",
    );
    works("ls ~/Library/Developer/Xcode/DerivedData", "Build");
    works(
        "codesign --force --sign - a && codesign --verify a && echo signed",
        "signed",
    );
    works(
        "perl -MIO::Socket::INET -e '$s = IO::Socket::INET->new(Listen => 1, LocalAddr => \"127.0.0.1\") or die $!; IO::Socket::INET->new(PeerAddr => \"127.0.0.1\", PeerPort => $s->sockport) or die $!; print \"spoke\\n\"'",
        "spoke",
    );
    works(
        "perl -MIO::Socket::UNIX -e '$s = IO::Socket::UNIX->new(Listen => 1, Local => \"listens\") or die $!; IO::Socket::UNIX->new(Peer => \"listens\") or die $!; print \"spoke\\n\"'",
        "spoke",
    );
    works("dscacheutil -q host -a name localhost", "127.0.0.1");

    // What it leaves running ends with its step, in a session of its own or not.
    run(
        "perl -MPOSIX -e 'if (!fork) { setsid(); if (!fork) { close STDOUT; close STDERR; exec \"/bin/sleep\", \"8765432\" } } sleep 1' > /dev/null",
    );
    if found("sleep 8765432") != 0 {
        broken.push("a process it left still runs".into());
    }
    assert_eq!(found("sleep 7654321"), 1);

    // Another job, at the same time: neither sees the other, nor ends it.
    let beside = folder(std::env::temp_dir().join(format!("runix-beside-{alone}")));
    let view = View {
        hide: homes().unwrap(),
        write: vec![beside.0.clone()],
        home: Some(home),
        ..View::default()
    };
    let without = Limits {
        view: Some(view),
        no_network: true,
        ..Limits::default()
    };
    let second = Sandbox::new(&format!("{alone}-2"), &without);
    assert!(second.apart(), "{:?}", second.report());
    let mut long = second
        .command("/bin/sleep", &["6543210"])
        .current_dir(&beside.0)
        .spawn()
        .unwrap();
    let (passed, said) = run(&format!("ls '{}'", beside.0.display()));
    if passed {
        ways.push(format!("the workspace of another job: {said}"));
    }
    assert!(long.try_wait().unwrap().is_none(), "ended by another job");
    long.kill().unwrap();
    long.wait().unwrap();
    // Apart and without network: the loopback and its own sockets only.
    let (passed, said) = step(&second, &beside.0, "curl -sS -m 5 http://1.1.1.1/");
    if passed {
        ways.push(format!("the network: {said}"));
    }
    let (passed, said) = step(
        &second,
        &beside.0,
        "perl -MIO::Socket::INET -e '$s = IO::Socket::INET->new(Listen => 1, LocalAddr => \"127.0.0.1\") or die $!; IO::Socket::INET->new(PeerAddr => \"127.0.0.1\", PeerPort => $s->sockport) or die $!; print \"spoke\\n\"'",
    );
    if !passed {
        broken.push(format!("the loopback without network: {said}"));
    }

    assert!(
        ways.is_empty() && broken.is_empty(),
        "ways out: {ways:#?}\nbroken: {broken:#?}"
    );
    // Its names in `/tmp` are free for the next one, a strange one stops nobody.
    let name = format!("/tmp/of-{alone}");
    // One of them has the date of what it was made from, another is nothing but a character
    // no profile can say.
    let (passed, said) = run(&format!(
        "echo first > {name}; touch -t 201001010000 {name}; touch $'/tmp/a\\nb-{alone}' $'/tmp/\\a' \"$(getconf DARWIN_USER_TEMP_DIR)\"$'\\a'"
    ));
    assert!(passed, "{said}");
    drop(sandbox);
    drop(second);
    let third = Sandbox::new(&format!("{alone}-3"), &again);
    assert!(third.apart(), "{:?}", third.report());
    let (passed, said) = step(
        &third,
        &workspace.0,
        &format!(
            "test ! -e {name} && echo second > {name} && cat {name} && f=\"$(getconf DARWIN_USER_TEMP_DIR)second-$$\" && echo x > \"$f\" && rm \"$f\""
        ),
    );
    assert!(passed && said.contains("second"), "{said}");
    drop(third);
    assert!(!Path::new(&name).exists());
    // Killed, its agent leaves its folders to the next one, those of the system included.
    let of_system = |which: &str| {
        let out = std::process::Command::new("getconf").arg(which).output();
        PathBuf::from(String::from_utf8(out.unwrap().stdout).unwrap().trim())
    };
    let own = ["DARWIN_USER_TEMP_DIR", "DARWIN_USER_CACHE_DIR"]
        .map(|which| of_system(which).join(format!("runix-apart-{alone}-4-own")));
    for folder in &own {
        std::fs::create_dir_all(folder.join("caches")).unwrap();
    }
    runix_sandbox::forget(Path::new(&format!("runix-apart-{alone}-4")));
    assert!(own.iter().all(|folder| !folder.exists()));
    // Nothing of them is left.
    for entry in std::fs::read_dir(std::env::temp_dir()).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(&format!("runix-apart-{alone}")), "{name}");
    }
}
