//! The dynamic analysis against two real HTTP applications on this machine: one with
//! the usual weaknesses, one hardened. Every weakness of the first is found, on the
//! page where it is; nothing is found on the second; no other origin is visited.

use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};

use runix_security::dast::{Options, PROBE_ORIGIN, scan};
use runix_security::vulns::Severity;

type Page = (u16, Vec<(&'static str, String)>, String);

/// An HTTP server answering `answer(path and query, origin)`; it keeps the paths asked.
fn serve(
    answer: impl Fn(&str, Option<&str>) -> Page + Send + 'static,
    asked: Arc<Mutex<Vec<String>>>,
) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let target = line.split(' ').nth(1).unwrap_or("/").to_owned();
            let mut origin = None;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = header.split_once(':')
                    && k.eq_ignore_ascii_case("origin")
                {
                    origin = Some(v.trim().to_owned());
                }
            }
            asked.lock().unwrap().push(target.clone());
            let (status, headers, body) = answer(&target, origin.as_deref());
            let mut text = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (k, v) in headers {
                text.push_str(&format!("{k}: {v}\r\n"));
            }
            text.push_str("\r\n");
            text.push_str(&body);
            let _ = stream.write_all(text.as_bytes());
        }
    });
    address
}

fn html(body: &str) -> String {
    format!("<!doctype html><html><head><title>Shop</title></head><body>{body}</body></html>")
}

/// The value of parameter `q`, decoded.
fn q(target: &str) -> String {
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or_default();
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "q")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

#[test]
fn the_weaknesses_of_a_running_application_are_found() {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let app = serve(
        |target, origin| {
            let path = target.split('?').next().unwrap_or("/");
            let page = || {
                let mut headers = vec![
                    ("Content-Type", "text/html; charset=utf-8".to_owned()),
                    ("Server", "Apache/2.4.1 (Unix)".to_owned()),
                    ("X-Powered-By", "PHP/5.6.40".to_owned()),
                ];
                // CORS that answers anyone, with credentials.
                if let Some(origin) = origin {
                    headers.push(("Access-Control-Allow-Origin", origin.to_owned()));
                    headers.push(("Access-Control-Allow-Credentials", "true".to_owned()));
                }
                headers
            };
            match path {
                "/" => {
                    let mut headers = page();
                    headers.push(("Set-Cookie", "session=4f2a; Path=/".to_owned()));
                    (
                        200,
                        headers,
                        html(
                            r#"<a href="/search?q=shoes&amp;page=1">Search</a> <a href="about">About</a>
                               <a href="https://elsewhere.example/">Partner</a> <a href="/files/">Files</a>
                               <a href="/old">Old</a> <img src="/logo.png">"#,
                        ),
                    )
                }
                "/search" => (
                    200,
                    page(),
                    html(&format!("<h1>Results for {}</h1>", q(target))),
                ),
                "/about" => (
                    500,
                    page(),
                    "Traceback (most recent call last):\n  File \"app.py\", line 12\nKeyError: 'user'\n"
                        .to_owned(),
                ),
                "/files/" => (
                    200,
                    page(),
                    "<html><head><title>Index of /files</title></head><body><a href=\"a.zip\">a.zip</a></body></html>"
                        .to_owned(),
                ),
                "/old" => (301, vec![("Location", "/search?q=old".to_owned())], String::new()),
                "/.git/config" => (
                    200,
                    vec![("Content-Type", "text/plain".to_owned())],
                    "[core]\n\trepositoryformatversion = 0\n".to_owned(),
                ),
                "/.env" => (
                    200,
                    vec![("Content-Type", "application/octet-stream".to_owned())],
                    "DATABASE_URL=postgres://shop:secret@db/shop\nDEBUG=1\n".to_owned(),
                ),
                _ => (404, vec![("Content-Type", "text/plain".to_owned())], "not found".to_owned()),
            }
        },
        asked.clone(),
    );
    let report = scan(&app, &Options::default()).unwrap();
    let pages: Vec<(&str, u16)> = report
        .pages
        .iter()
        .map(|(u, s)| (u.strip_prefix(&app).unwrap(), *s))
        .collect();
    assert_eq!(
        pages,
        [
            ("/", 200),
            ("/search?q=shoes&page=1", 200),
            ("/about", 500),
            ("/files/", 200),
            ("/old", 301),
            ("/logo.png", 404),
            ("/files/a.zip", 404),
            ("/search?q=old", 200),
        ]
    );
    let found: Vec<(&str, Severity, String, &str, usize)> = report
        .findings
        .iter()
        .map(|f| {
            (
                f.rule,
                f.severity,
                f.url.strip_prefix(&app).unwrap().to_owned(),
                f.detail.as_str(),
                f.also,
            )
        })
        .collect();
    let at = |rule: &str| {
        found
            .iter()
            .find(|f| f.0 == rule)
            .unwrap_or_else(|| panic!("{rule} in {found:#?}"))
    };
    assert_eq!(
        at("cors-origin-reflected").3,
        format!("any origin is allowed (it answered {PROBE_ORIGIN}), with credentials")
    );
    assert_eq!(at("cors-origin-reflected").1, Severity::High);
    assert_eq!(
        (at("git-exposed").2.as_str(), at("git-exposed").3),
        (
            "/.git/config",
            "/.git/config is served: what it holds is readable by anyone"
        )
    );
    assert_eq!(at("env-exposed").2, "/.env");
    assert_eq!(
        (at("xss-reflected").2.as_str(), at("xss-reflected").3),
        ("/search", "parameter q comes back unescaped")
    );
    assert_eq!(
        (at("error-disclosed").2.as_str(), at("error-disclosed").3),
        ("/about", "a Python traceback is shown (status 500)")
    );
    assert_eq!(at("directory-listing").2, "/files/");
    assert_eq!(
        (
            at("cookie-without-httponly").3,
            at("cookie-without-samesite").1
        ),
        ("cookie session: scripts can read it", Severity::Low)
    );
    // The same weakness on four pages: once, with the count of the others.
    assert_eq!(at("csp-missing").2, "/");
    assert_eq!(at("csp-missing").4, 3);
    assert!(
        found
            .iter()
            .any(|f| f.0 == "version-disclosed" && f.3 == "server: Apache/2.4.1 (Unix)")
    );
    assert!(
        found
            .iter()
            .any(|f| f.0 == "version-disclosed" && f.3 == "x-powered-by: PHP/5.6.40")
    );
    // Over plain HTTP, no HSTS nor Secure is asked for.
    assert!(
        !found
            .iter()
            .any(|f| f.0 == "hsts-missing" || f.0 == "cookie-without-secure")
    );
    // The most serious first.
    assert!(
        report
            .findings
            .windows(2)
            .all(|w| w[0].severity >= w[1].severity)
    );
    // Only GET on this origin: the partner was never asked.
    assert!(
        !asked
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("elsewhere"))
    );
}

#[test]
fn a_hardened_application_shows_nothing() {
    let app = serve(
        |target, _| {
            let path = target.split('?').next().unwrap_or("/");
            let headers = vec![
                ("Content-Type", "text/html; charset=utf-8".to_owned()),
                (
                    "Content-Security-Policy",
                    "default-src 'self'; frame-ancestors 'none'".to_owned(),
                ),
                ("X-Content-Type-Options", "nosniff".to_owned()),
                ("Server", "shop".to_owned()),
                (
                    "Set-Cookie",
                    "session=4f2a; Path=/; HttpOnly; SameSite=Lax".to_owned(),
                ),
            ];
            match path {
                "/" => (
                    200,
                    headers,
                    html(r#"<a href="/search?q=shoes">Search</a>"#),
                ),
                "/search" => {
                    let escaped = q(target)
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                        .replace('"', "&quot;")
                        .replace('\'', "&#39;");
                    (
                        200,
                        headers,
                        html(&format!("<h1>Results for {escaped}</h1>")),
                    )
                }
                _ => (
                    404,
                    vec![("Content-Type", "text/html".to_owned())],
                    html("not found"),
                ),
            }
        },
        Arc::new(Mutex::new(Vec::new())),
    );
    let report = scan(&app, &Options::default()).unwrap();
    assert_eq!(report.pages.len(), 2, "{report:?}");
    assert_eq!(report.findings, [], "{report:#?}");
    // An address that does not answer is said.
    assert!(scan("http://127.0.0.1:9/", &Options::default()).is_err());
    assert!(
        scan("ftp://example.org/", &Options::default())
            .unwrap_err()
            .contains("http or https")
    );
}
