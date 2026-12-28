//! The NuGet feed against the official client: `dotnet pack`, then `dotnet nuget push` to a
//! real server; `dotnet add package`, `dotnet run`, `dotnet package search`, `dotnet tool
//! install` from it; a version hidden (`dotnet nuget delete`), the refusals (a version
//! pushed twice, a token without the `release` permission, no token), and the packages
//! kept across a restart on PostgreSQL. `dotnet` is the one of this machine, else that of
//! Microsoft's image in Docker; skipped where neither is there.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry};
use serde_json::{Value, json};

const OWNER: &str = "nuget-owner-token-0123456789";
const IMAGE: &str = "mcr.microsoft.com/dotnet/sdk:10.0";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-nuget-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(data: PathBuf) -> runix_api::Config {
    runix_api::Config {
        tokens: vec![OWNER.to_owned()],
        offline_after: Duration::from_secs(30),
        webhook_secret: None,
        data,
        lab: false,
        limits: runix_api::Limits::NONE,
        retention: runix_api::Retention::default(),
        otlp: None,
        policy: runix_api::Policy::default(),
        forge: runix_api::Forge::default(),
        notify: runix_notifications::Settings::default(),
        oidc: None,
        github: None,
        bucket: None,
    }
}

/// Serves what `app` makes; its address, `http://127.0.0.1:PORT`.
fn serve(app: impl FnOnce() -> axum::Router + Send + 'static) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (ready, started) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let app = app();
                ready.send(()).unwrap();
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                runix_api::serve(listener, app).await
            })
    });
    started.recv_timeout(Duration::from_secs(60)).unwrap();
    address
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn run(command: &mut Command) -> (bool, String) {
    let out = command.output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

/// Where `dotnet` is: its major version, and whether it is in Docker.
fn dotnet_here() -> Option<(u32, bool)> {
    static FOUND: OnceLock<Option<(u32, bool)>> = OnceLock::new();
    *FOUND.get_or_init(|| {
        let major = |command: &mut Command| {
            let out = command.output().ok().filter(|o| o.status.success())?;
            let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            // `dotnet package search` came with 8.
            (version.split('.').next()?.parse().ok()).filter(|major| *major >= 8)
        };
        if let Some(major) = major(Command::new("dotnet").arg("--version")) {
            return Some((major, false));
        }
        let found =
            major(Command::new("docker").args(["run", "--rm", IMAGE, "dotnet", "--version"]));
        if found.is_none() {
            eprintln!("skipped: no dotnet here, nor in Docker");
        }
        found.map(|major| (major, true))
    })
}

/// `dotnet` in `dir`, alone: neither the configuration nor the packages of the user. The
/// folder of the test is where it was, in Docker too.
fn dotnet(root: &Path, dir: &Path, args: &[&str]) -> (bool, String) {
    let own = root.join("home").display().to_string();
    std::fs::create_dir_all(&own).unwrap();
    let packages = format!("{own}/packages");
    let variables = [
        ("HOME", own.as_str()),
        ("DOTNET_CLI_HOME", own.as_str()),
        ("NUGET_PACKAGES", packages.as_str()),
        ("DOTNET_CLI_TELEMETRY_OPTOUT", "1"),
        ("DOTNET_NOLOGO", "1"),
        ("DOTNET_CLI_UI_LANGUAGE", "en"),
        // Nothing of it runs after the command.
        ("MSBUILDDISABLENODEREUSE", "1"),
        ("NO_PROXY", "127.0.0.1"),
    ];
    let mut command = if dotnet_here().is_some_and(|(_, docker)| docker) {
        let mut docker = Command::new("docker");
        docker
            .args(["run", "--rm", "--network", "host", "-w"])
            .arg(dir);
        docker.arg("-v").arg(format!("{0}:{0}", root.display()));
        for (name, value) in variables {
            docker.args(["-e", &format!("{name}={value}")]);
        }
        docker.args([IMAGE, "dotnet"]);
        docker
    } else {
        let mut dotnet = Command::new("dotnet");
        dotnet.current_dir(dir).envs(variables);
        dotnet
    };
    run(command.args(args))
}

/// The configuration `dotnet` reads from the folders above a project: the feed of the
/// server alone, with this token.
fn source(root: &Path, server: &str, token: Option<&str>) {
    let credentials = token.map_or(String::new(), |t| {
        format!(
            "  <packageSourceCredentials><runix><add key=\"Username\" value=\"token\"/><add key=\"ClearTextPassword\" value=\"{t}\"/></runix></packageSourceCredentials>\n"
        )
    });
    let text = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<configuration>\n  <packageSources><clear/><add key=\"runix\" value=\"{server}/registry/nuget/index.json\" protocolVersion=\"3\" allowInsecureConnections=\"true\"/></packageSources>\n{credentials}</configuration>\n"
    );
    std::fs::write(root.join("nuget.config"), text).unwrap();
}

/// A project `name` in its folder: its properties, its references, its code.
fn project(root: &Path, name: &str, properties: &str, code: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let (major, _) = dotnet_here().unwrap();
    let text = format!(
        "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <PropertyGroup><TargetFramework>net{major}.0</TargetFramework><UseAppHost>false</UseAppHost><Authors>RUNIX</Authors>{properties}</PropertyGroup>\n</Project>\n"
    );
    std::fs::write(dir.join(format!("{name}.csproj")), text).unwrap();
    std::fs::write(dir.join("Program.cs"), code).unwrap();
    dir
}

/// `Acme.Hello` at `version`, made with `dotnet pack`: its path.
fn hello(root: &Path, version: &str) -> String {
    let dir = project(
        root,
        "Acme.Hello",
        "<Description>Says hello from the RUNIX feed</Description><PackageTags>greet</PackageTags>",
        &format!(
            "namespace Acme;\npublic static class Hello {{ public static string Greet() => \"hello {version}\"; }}\n"
        ),
    );
    pack(root, &dir, "Acme.Hello", version)
}

fn pack(root: &Path, dir: &Path, name: &str, version: &str) -> String {
    let out = root.join("made").display().to_string();
    let version_is = format!("-p:Version={version}");
    let (ok, said) = dotnet(root, dir, &["pack", "-o", &out, &version_is]);
    assert!(ok, "{said}");
    format!("{out}/{name}.{version}.nupkg")
}

fn push(root: &Path, token: &str, file: &str, more: &[&str]) -> (bool, String) {
    let mut args = vec![
        "nuget",
        "push",
        file,
        "--source",
        "runix",
        "--api-key",
        token,
    ];
    args.extend(more);
    dotnet(root, root, &args)
}

fn token(server: &str, name: &str, role: &str) -> String {
    http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {OWNER}"))
        .send_json(json!({ "name": name, "role": role }))
        .unwrap()
        .body_mut()
        .read_json::<Value>()
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn dotnet_pushes_to_the_feed_and_builds_from_it() {
    if dotnet_here().is_none() {
        return;
    }
    let root = temp("clients");
    let data = temp("clients-data");
    let kept = data.clone();
    let server = serve(move || runix_api::router(config(data)));
    let viewer = token(&server, "dashboard", "viewer");
    // The sources are read with the token of someone who only reads.
    source(&root, &server, Some(&viewer));

    let (old, new) = (hello(&root, "1.0.0"), hello(&root, "1.1.0"));
    for file in [&old, &new] {
        let (ok, said) = push(&root, OWNER, file, &[]);
        assert!(ok && said.contains("Your package was pushed"), "{said}");
    }

    // Never twice the same version; never by a viewer.
    let (ok, said) = push(&root, OWNER, &new, &[]);
    assert!(!ok && said.contains("409"), "{said}");
    let (ok, said) = push(&root, OWNER, &new, &["--skip-duplicate"]);
    assert!(ok, "{said}");
    let beta = hello(&root, "2.0.0-beta.1");
    let (ok, said) = push(&root, &viewer, &beta, &[]);
    assert!(!ok && said.contains("403"), "{said}");
    let (ok, said) = push(&root, OWNER, &beta, &[]);
    assert!(ok, "{said}");

    // An application that needs it: the latest that is not a preview.
    let app = project(
        &root,
        "App",
        "<OutputType>Exe</OutputType>",
        "System.Console.WriteLine(Acme.Hello.Greet());\n",
    );
    let (ok, said) = dotnet(&root, &app, &["add", "package", "acme.hello"]);
    assert!(ok, "{said}");
    let (ok, said) = dotnet(&root, &app, &["run"]);
    assert!(ok && said.trim().ends_with("hello 1.1.0"), "{said}");

    // Found by its words, with its versions; then hidden, and still there for whoever has
    // its version.
    let search = |more: &[&str]| {
        let mut args = vec![
            "package",
            "search",
            "hello greet",
            "--source",
            "runix",
            "--format",
            "json",
        ];
        args.extend(more);
        let (ok, said) = dotnet(&root, &root, &args);
        assert!(ok, "{said}");
        said
    };
    let said = search(&[]);
    assert!(
        said.contains("Acme.Hello") && said.contains("1.1.0"),
        "{said}"
    );
    assert!(search(&["--prerelease"]).contains("2.0.0-beta.1"));
    let delete = |token: &str| {
        let args = [
            "nuget",
            "delete",
            "Acme.Hello",
            "1.1.0",
            "--source",
            "runix",
            "--api-key",
            token,
            "--non-interactive",
        ];
        dotnet(&root, &root, &args)
    };
    let (ok, said) = delete(&viewer);
    assert!(!ok && said.contains("403"), "{said}");
    let (ok, said) = delete(OWNER);
    assert!(ok, "{said}");
    let said = search(&[]);
    assert!(said.contains("1.0.0") && !said.contains("1.1.0"), "{said}");
    std::fs::remove_dir_all(root.join("home/packages")).unwrap();
    let (ok, said) = dotnet(&root, &app, &["run"]);
    assert!(ok && said.trim().ends_with("hello 1.1.0"), "{said}");

    // A tool.
    let tool = project(
        &root,
        "Acme.Tool",
        "<OutputType>Exe</OutputType><PackAsTool>true</PackAsTool><ToolCommandName>acme</ToolCommandName>",
        "System.Console.WriteLine(\"a tool\");\n",
    );
    let (ok, said) = push(&root, OWNER, &pack(&root, &tool, "Acme.Tool", "1.0.0"), &[]);
    assert!(ok, "{said}");
    let bin = root.join("bin").display().to_string();
    let (ok, said) = dotnet(
        &root,
        &root,
        &["tool", "install", "acme.tool", "--tool-path", &bin],
    );
    assert!(ok && said.contains("was successfully installed"), "{said}");

    // Without a token: nothing but where the feed is.
    source(&root, &server, None);
    std::fs::remove_dir_all(root.join("home/packages")).unwrap();
    let (ok, said) = dotnet(&root, &app, &["restore", "--force", "--no-cache"]);
    assert!(!ok && said.contains("401"), "{said}");
    for (path, code) in [
        ("index.json", 200),
        ("v3-flatcontainer/acme.hello/index.json", 401),
        ("registration/acme.hello/index.json", 401),
        ("query?q=acme", 401),
        ("autocomplete?q=acme", 401),
    ] {
        let answer = http()
            .get(format!("{server}/registry/nuget/{path}"))
            .call()
            .unwrap();
        assert_eq!(answer.status(), code, "{path}");
    }

    // The audit trail says who pushed what.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?limit=200", protocol::AUDIT))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let seen = |action: &str, actor: &str, object: Option<&str>, status: u16| {
        trail.iter().any(|e| {
            e.action == action
                && e.actor.starts_with(actor)
                && e.object.as_deref() == object
                && e.status == status
        })
    };
    let pushed = "package.publish";
    assert!(
        seen(pushed, "token:", Some("nuget Acme.Hello 1.0.0"), 201),
        "{trail:#?}"
    );
    assert!(
        seen(pushed, "token:", Some("nuget Acme.Hello 1.1.0"), 409),
        "{trail:#?}"
    );
    assert!(seen(pushed, "token:dashboard", None, 403), "{trail:#?}");
    assert!(
        seen(
            "package.unlist",
            "token:",
            Some("nuget Acme.Hello 1.1.0"),
            204
        ),
        "{trail:#?}"
    );
    clean(&root);
    let _ = std::fs::remove_dir_all(&kept);
}

/// What `dotnet` made in Docker is root's: removed there too.
fn clean(root: &Path) {
    if dotnet_here().is_some_and(|(_, docker)| docker) {
        let mount = format!("{0}:{0}", root.display());
        let own = format!("rm -rf {}/*", root.display());
        let _ = run(
            Command::new("docker").args(["run", "--rm", "-v", &mount, IMAGE, "sh", "-c", &own])
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pushed_packages_outlive_their_server() {
    if dotnet_here().is_none() {
        return;
    }
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let (root, data) = (temp("restart"), temp("restart-data"));
    let on_db = || {
        let (url, data) = (postgres.url.clone(), data.clone());
        serve(move || {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    let db = runix_db::Db::connect(&url).await.unwrap();
                    runix_api::open(config(data), db).await.unwrap()
                })
            })
        })
    };
    let first = on_db();
    source(&root, &first, Some(OWNER));
    let (old, new) = (hello(&root, "1.0.0"), hello(&root, "2.0.0"));
    for file in [&old, &new] {
        let (ok, said) = push(&root, OWNER, file, &[]);
        assert!(ok, "{said}");
    }
    let hidden = http()
        .delete(format!("{first}/registry/nuget/package/acme.hello/1.0"))
        .header("X-NuGet-ApiKey", OWNER)
        .call()
        .unwrap();
    assert_eq!(hidden.status(), 204);

    let second = on_db();
    source(&root, &second, Some(OWNER));
    let known: Value = http()
        .get(format!(
            "{second}/registry/nuget/registration/acme.hello/index.json"
        ))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let versions = known["items"][0]["items"].as_array().unwrap();
    let listed: Vec<&Value> = versions
        .iter()
        .map(|v| &v["catalogEntry"]["listed"])
        .collect();
    assert_eq!(listed, [false, true], "{known}");
    let (ok, said) = push(&root, OWNER, &new, &[]);
    assert!(!ok && said.contains("409"), "{said}");
    let app = project(
        &root,
        "App",
        "<OutputType>Exe</OutputType>",
        "System.Console.WriteLine(Acme.Hello.Greet());\n",
    );
    let (ok, said) = dotnet(&root, &app, &["add", "package", "Acme.Hello"]);
    assert!(ok, "{said}");
    let (ok, said) = dotnet(&root, &app, &["run"]);
    assert!(ok && said.trim().ends_with("hello 2.0.0"), "{said}");
    clean(&root);
    let _ = std::fs::remove_dir_all(&data);
}
