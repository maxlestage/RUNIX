//! The Maven repository against the official client: `mvn deploy` of two versions of a
//! library to a real server, then a project that depends on `[1.0,2.0)` built with
//! `mvn` from that repository (the metadata picks 1.1.0) and run; the refusals (a
//! release deployed again, a token without the `release` permission, a wrong checksum,
//! no token), and the files kept across a restart on PostgreSQL. Skipped where Maven or
//! Java is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use runix_runner::protocol::{self, AuditEntry};
use serde_json::{Value, json};

const OWNER: &str = "maven-owner-token-0123456789";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("runix-maven-{name}-{}", std::process::id()));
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

fn here(program: &str, flag: &str) -> bool {
    Command::new(program)
        .arg(flag)
        .output()
        .is_ok_and(|o| o.status.success())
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

/// Maven with a settings file of its own: the server `runix` with `token`, and a local
/// repository kept between runs for Maven's own plugins.
struct Maven {
    settings: PathBuf,
    local: PathBuf,
}

impl Maven {
    fn new(root: &Path, token: &str) -> Maven {
        let settings = root.join(format!("settings-{}.xml", token.len()));
        std::fs::write(
            &settings,
            format!(
                "<settings><servers><server><id>runix</id><username>__token__</username><password>{token}</password></server></servers></settings>\n"
            ),
        )
        .unwrap();
        Maven {
            settings,
            local: std::env::temp_dir().join("runix-maven-local-repository"),
        }
    }

    fn run(&self, dir: &Path, args: &[&str]) -> (bool, String) {
        run(Command::new("mvn")
            .args(["--batch-mode", "--no-transfer-progress", "-s"])
            .arg(&self.settings)
            .arg(format!("-Dmaven.repo.local={}", self.local.display()))
            .args(args)
            .current_dir(dir))
    }

    /// Forgets what this test put in the local repository: it is resolved from the
    /// server again.
    fn forget(&self) {
        let _ = std::fs::remove_dir_all(self.local.join("org/runix/test"));
    }
}

/// The library `org.runix.test:hello` at `version`, whose greeting says its version.
fn library(root: &Path, version: &str) -> PathBuf {
    let dir = root.join(format!("hello-{version}"));
    let src = dir.join("src/main/java/org/runix/test");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        dir.join("pom.xml"),
        format!(
            r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>org.runix.test</groupId>
  <artifactId>hello</artifactId>
  <version>{version}</version>
  <packaging>jar</packaging>
  <properties>
    <maven.compiler.release>17</maven.compiler.release>
    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>
  </properties>
</project>
"#
        ),
    )
    .unwrap();
    std::fs::write(
        src.join("Hello.java"),
        format!(
            "package org.runix.test;\npublic class Hello {{\n  public static String greet() {{ return \"hello from org.runix.test:hello {version}\"; }}\n}}\n"
        ),
    )
    .unwrap();
    dir
}

/// A project that depends on `org.runix.test:hello` as `wanted`, from `repository`.
fn consumer(root: &Path, repository: &str, wanted: &str) -> PathBuf {
    let dir = root.join("app");
    let src = dir.join("src/main/java/app");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        dir.join("pom.xml"),
        format!(
            r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <modelVersion>4.0.0</modelVersion>
  <groupId>app</groupId>
  <artifactId>app</artifactId>
  <version>0.0.0</version>
  <properties>
    <maven.compiler.release>17</maven.compiler.release>
    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>
  </properties>
  <repositories>
    <repository><id>runix</id><url>{repository}</url></repository>
  </repositories>
  <dependencies>
    <dependency><groupId>org.runix.test</groupId><artifactId>hello</artifactId><version>{wanted}</version></dependency>
  </dependencies>
</project>
"#
        ),
    )
    .unwrap();
    std::fs::write(
        src.join("Main.java"),
        "package app;\npublic class Main {\n  public static void main(String[] a) { System.out.println(org.runix.test.Hello.greet()); }\n}\n",
    )
    .unwrap();
    dir
}

fn maven_here() -> bool {
    if here("mvn", "--version") && here("java", "-version") {
        return true;
    }
    eprintln!("skipped: no mvn or java here");
    false
}

#[test]
fn mvn_deploys_and_resolves_with_the_repository() {
    if !maven_here() {
        return;
    }
    let root = temp("clients");
    let data = root.join("data");
    let server = serve(move || runix_api::router(config(data)));
    let repository = format!("{server}/registry/maven/");
    let viewer = http()
        .post(format!("{server}{}", protocol::TOKENS))
        .header("Authorization", format!("Bearer {OWNER}"))
        .send_json(json!({ "name": "dashboard", "role": "viewer" }))
        .unwrap()
        .body_mut()
        .read_json::<Value>()
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner = Maven::new(&root, OWNER);
    let reader = Maven::new(&root, &viewer);
    let deploy = format!("-DaltDeploymentRepository=runix::{repository}");

    for version in ["1.0.0", "1.1.0"] {
        let (ok, said) = owner.run(&library(&root, version), &["deploy", &deploy]);
        assert!(ok, "{said}");
    }
    // A release is never deployed again with other bytes (here, another greeting);
    // never by a viewer.
    let changed = library(&root, "1.0.0");
    let source = changed.join("src/main/java/org/runix/test/Hello.java");
    let text = std::fs::read_to_string(&source).unwrap();
    std::fs::write(&source, text.replace("hello from", "hello again from")).unwrap();
    let (ok, said) = owner.run(&changed, &["clean", "deploy", &deploy]);
    assert!(!ok, "{said}");
    assert!(said.contains("409"), "{said}");
    let (ok, said) = reader.run(&library(&root, "1.2.0"), &["deploy", &deploy]);
    assert!(!ok);
    assert!(said.contains("403"), "{said}");

    // The metadata lists both versions; the checksums are the files'.
    let get = |path: &str| {
        let mut r = http()
            .get(format!("{repository}{path}"))
            .header("Authorization", format!("Bearer {viewer}"))
            .call()
            .unwrap();
        (r.status().as_u16(), r.body_mut().read_to_vec().unwrap())
    };
    let (code, metadata) = get("org/runix/test/hello/maven-metadata.xml");
    assert_eq!(code, 200);
    let metadata = String::from_utf8(metadata).unwrap();
    for wanted in [
        "<version>1.0.0</version>",
        "<version>1.1.0</version>",
        "<release>1.1.0</release>",
    ] {
        assert!(metadata.contains(wanted), "{metadata}");
    }
    let (_, jar) = get("org/runix/test/hello/1.1.0/hello-1.1.0.jar");
    let (_, sha1) = get("org/runix/test/hello/1.1.0/hello-1.1.0.jar.sha1");
    assert_eq!(
        String::from_utf8(sha1).unwrap(),
        runix_registry::maven::Algorithm::Sha1.of(&jar)
    );

    // A project built from the repository: [1.0,2.0) is 1.1.0.
    owner.forget();
    let app = consumer(&root, &repository, "[1.0,2.0)");
    let (ok, said) = reader.run(&app, &["package"]);
    assert!(ok, "{said}");
    let resolved = owner
        .local
        .join("org/runix/test/hello/1.1.0/hello-1.1.0.jar");
    assert_eq!(std::fs::read(&resolved).unwrap(), jar);
    let classpath = format!(
        "{}:{}",
        app.join("target/classes").display(),
        resolved.display()
    );
    let (ok, said) = run(Command::new("java").args(["-cp", &classpath, "app.Main"]));
    assert!(ok, "{said}");
    assert!(
        said.contains("hello from org.runix.test:hello 1.1.0"),
        "{said}"
    );
    owner.forget();

    // A checksum that is not the file's; no token.
    let put = http()
        .put(format!(
            "{repository}org/runix/test/hello/1.1.0/hello-1.1.0.jar.sha1"
        ))
        .header("Authorization", format!("Bearer {OWNER}"))
        .send("0000000000000000000000000000000000000000")
        .unwrap()
        .status();
    assert_eq!(put, 400);
    let anonymous = http()
        .get(format!(
            "{repository}org/runix/test/hello/maven-metadata.xml"
        ))
        .call()
        .unwrap();
    assert_eq!(anonymous.status(), 401);
    assert_eq!(
        anonymous.headers()["www-authenticate"],
        "Basic realm=\"RUNIX\""
    );

    // The audit trail says who deployed what.
    let trail: Vec<AuditEntry> = http()
        .get(format!("{server}{}?limit=1000", protocol::AUDIT))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_json()
        .unwrap();
    let seen = |action: &str, actor: &str, object: &str, status: u16| {
        trail.iter().any(|e| {
            e.action == action
                && e.actor.starts_with(actor)
                && e.object.as_deref() == Some(object)
                && e.status == status
        })
    };
    let jar_path = "maven org/runix/test/hello/1.0.0/hello-1.0.0.jar";
    assert!(
        seen("package.publish", "token:", jar_path, 201),
        "{trail:#?}"
    );
    assert!(
        seen("package.publish", "token:", jar_path, 409),
        "{trail:#?}"
    );
    assert!(
        seen(
            "package.metadata",
            "token:",
            "maven org/runix/test/hello/maven-metadata.xml",
            201
        ),
        "{trail:#?}"
    );
    assert!(
        trail
            .iter()
            .any(|e| e.actor == "token:dashboard" && e.status == 403),
        "{trail:#?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deployed_files_outlive_their_server() {
    let postgres = match runix_db::scratch::Postgres::start() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("skipped: no PostgreSQL in Docker here ({e})");
            return;
        }
    };
    let root = temp("restart");
    let on_db = || {
        let url = postgres.url.clone();
        let data = root.join("data");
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
    let base = "registry/maven/org/runix/test/kept/1.0.0/kept-1.0.0";
    let put = |server: &str, path: &str, body: &[u8]| {
        http()
            .put(format!("{server}/{path}"))
            .header("Authorization", format!("Bearer {OWNER}"))
            .send(body)
            .unwrap()
            .status()
            .as_u16()
    };
    assert_eq!(put(&first, &format!("{base}.jar"), b"the jar"), 201);
    assert_eq!(put(&first, &format!("{base}.pom"), b"<project/>"), 201);

    let second = on_db();
    let mut r = http()
        .get(format!("{second}/{base}.jar"))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.body_mut().read_to_vec().unwrap(), b"the jar");
    let md5 = http()
        .get(format!("{second}/{base}.jar.md5"))
        .header("Authorization", format!("Bearer {OWNER}"))
        .call()
        .unwrap()
        .body_mut()
        .read_to_string()
        .unwrap();
    assert_eq!(md5, runix_registry::maven::Algorithm::Md5.of(b"the jar"));
    // The same bytes again: a deploy retried. Others: never.
    assert_eq!(put(&second, &format!("{base}.jar"), b"the jar"), 200);
    assert_eq!(put(&second, &format!("{base}.jar"), b"another jar"), 409);
    let _ = std::fs::remove_dir_all(&root);
}
