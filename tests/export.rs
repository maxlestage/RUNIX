//! The static export for GitHub Pages, behind the `/RUNIX` base path.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Every `href="…"` and `src="…"` of a page.
fn links(html: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for attribute in ["href=\"", "src=\""] {
        for part in html.split(attribute).skip(1) {
            if let Some(end) = part.find('"') {
                found.push(&part[..end]);
            }
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn exports_every_page_behind_the_base_path() {
    let out = std::env::temp_dir().join(format!("runix-site-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let written = runix_site::server::export::export(
        &out,
        "/RUNIX",
        Some("https://example.github.io/RUNIX".to_owned()),
    )
    .await
    .unwrap();
    let mut all = Vec::new();
    files(&out, &mut all);
    assert_eq!(all.len(), written);

    for file in [
        "index.html",
        "404.html",
        ".nojekyll",
        "site.css",
        "sitemap.xml",
        "robots.txt",
        "sw.js",
        "manifest.webmanifest",
        "favicon.svg",
        "og-image.png",
        "fonts/inter.woff2",
        "icons/icon-512.png",
        "en/index.html",
        "fr/platform/index.html",
        "en/lab/index.html",
        "es/apple/index.html",
        "fr/mac/index.html",
        "es/architecture/index.html",
        "fr/roadmap/index.html",
        "es/404/index.html",
        "fr/manifest.webmanifest",
        "fr/legal/index.html",
        "es/offline/index.html",
        "screens/en-wide.webp",
    ] {
        assert!(out.join(file).is_file(), "{file} is missing");
    }

    // Every link of every page stays behind the base path, and leads to a file.
    let mut checked = 0;
    for file in all
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "html"))
    {
        let html = std::fs::read_to_string(file).unwrap();
        for link in links(&html) {
            if link.starts_with("http") || link.starts_with('#') || link.starts_with("data:") {
                continue;
            }
            assert!(
                link.starts_with("/RUNIX/"),
                "{}: {link} is not behind /RUNIX",
                file.display()
            );
            let path = link["/RUNIX/".len()..]
                .split(['#', '?'])
                .next()
                .unwrap_or("");
            // The browser bundle is only there when it was built before the tests.
            if path.starts_with("pkg/") {
                continue;
            }
            let target = if path.is_empty() || path.ends_with('/') {
                out.join(path).join("index.html")
            } else {
                out.join(path)
            };
            assert!(target.is_file(), "{}: {link} leads nowhere", file.display());
            checked += 1;
        }
        assert!(
            html.contains("https://example.github.io/RUNIX/"),
            "{}",
            file.display()
        );
    }
    assert!(checked > 500, "{checked} links checked");

    let manifest = std::fs::read_to_string(out.join("fr/manifest.webmanifest")).unwrap();
    assert!(
        manifest.contains("\"start_url\":\"/RUNIX/fr/\""),
        "{manifest}"
    );
    assert!(
        manifest.contains("\"/RUNIX/icons/icon-192.png\""),
        "{manifest}"
    );
    assert!(manifest.contains("\"id\":\"/RUNIX/\""), "{manifest}");
    assert!(manifest.contains("\"scope\":\"/RUNIX/\""), "{manifest}");
    // The worker saves files that exist, all behind the base path.
    let worker = std::fs::read_to_string(out.join("sw.js")).unwrap();
    assert!(!worker.contains("__"), "every value is filled in");
    let saved = worker.split("const PRECACHE = [").nth(1).unwrap();
    let saved = saved.split("];").next().unwrap();
    for url in saved.split(',') {
        let url = url.trim_matches('"');
        let path = url.strip_prefix("/RUNIX/").expect(url);
        let path = path.split('?').next().unwrap();
        let file = if path.is_empty() || path.ends_with('/') {
            out.join(path).join("index.html")
        } else {
            out.join(path)
        };
        assert!(file.is_file(), "{url}");
    }
    let root = std::fs::read_to_string(out.join("index.html")).unwrap();
    // One viewport, that of the page.
    assert_eq!(root.matches("name=\"viewport\"").count(), 1);
    assert!(root.contains("viewport-fit=cover"));
    assert!(
        root.contains("location.replace"),
        "the root picks a language"
    );
    let _ = std::fs::remove_dir_all(&out);
}
