//! The whole site through Paquets' in-memory test client: every page of every
//! language, the redirections, the stylesheet, the sitemap and the installable app.

use std::sync::Arc;

use paquets::test::TestClient;
use runix_site::routes::{Lang, Route};
use runix_site::server::content::SAME_AUTHOR;
use runix_site::server::pages::INSTALL;
use runix_site::server::pwa::ICONS;
use runix_site::server::{Site, app};

async fn client() -> TestClient {
    app(Arc::new(Site::new(None))).test().await
}

#[tokio::test]
async fn every_page_renders_in_every_language() {
    let client = client().await;
    let routes = Route::all();
    assert_eq!(routes.len(), 24);
    for route in routes {
        let path = route.path();
        let res = client.get(&path).header("host", "example.com").await;
        assert_eq!(res.status(), 200, "{path}");
        let html = res.text();
        let code = route.lang.code();
        assert!(
            html.starts_with(&format!("<!DOCTYPE html><html lang=\"{code}\">")),
            "{path}"
        );
        assert!(
            html.contains(&format!(
                r#"<link rel="canonical" href="http://example.com{path}"/>"#
            )),
            "{path}"
        );
        for lang in Lang::ALL {
            let alternate = route.with_lang(lang).path();
            assert!(
                html.contains(&format!(
                    r#"hreflang="{}" href="http://example.com{alternate}""#,
                    lang.code()
                )),
                "{path}: {alternate}"
            );
        }
        // Every page has an island (the menu), so the browser bundle starts the page
        // motion everywhere.
        assert!(
            html.contains(r#"<active-island data-island="menu""#),
            "{path}"
        );
        assert!(html.contains("/site.css?v="), "{path}");
        the_footer_is_complete(&html, route.lang, &path);
        assert!(html.contains("name=\"viewport\""), "{path}");
        // The installable app: the manifest of the language and the touch icon.
        assert!(
            html.contains(&format!("href=\"/{code}/manifest.webmanifest\"")),
            "{path}"
        );
        assert!(html.contains("rel=\"apple-touch-icon\""), "{path}");
        // The page's own policy: nothing from another site, hashes for what is inline.
        let csp = res
            .header("content-security-policy")
            .unwrap_or_default()
            .to_owned();
        assert!(csp.contains("default-src 'self'"), "{path}: {csp}");
        assert!(csp.contains("'sha256-"), "{path}: {csp}");
        assert!(!html.contains("http://fonts."), "{path}");
        assert!(!html.contains("https://fonts."), "{path}");
    }
}

/// What the footer says and links, on every page.
fn the_footer_is_complete(html: &str, lang: Lang, path: &str) {
    let footer = html.split_once("<footer class=\"foot\"").expect(path).1;
    let (rights, notice, signature, top) = match lang {
        Lang::En => (
            "All rights reserved.",
            "RUNIX is an independent project, not affiliated with GitHub, Docker or Apple.",
            "Designed and developed by",
            "Back to top",
        ),
        Lang::Fr => (
            "Tous droits réservés.",
            "RUNIX est un projet indépendant, sans lien avec GitHub, Docker ni Apple.",
            "Conçu et développé par",
            "Retour en haut de la page",
        ),
        Lang::Es => (
            "Todos los derechos reservados.",
            "RUNIX es un proyecto independiente, sin relación con GitHub, Docker ni Apple.",
            "Diseñado y desarrollado por",
            "Volver arriba",
        ),
    };
    for text in [
        format!("© 2026 Maxime Nathan Lestage. {rights}"),
        notice.to_owned(),
        format!("{signature} Maxime Nathan Lestage"),
        format!("href=\"#top\" aria-label=\"{top}\""),
    ] {
        assert_eq!(footer.matches(&text).count(), 1, "{path}: {text}");
    }
    // The installation of the app, on each device.
    assert_eq!(footer.matches("<details").count(), 1, "{path}");
    for (device, how) in INSTALL {
        for text in [device.get(lang), how.get(lang)] {
            assert!(
                footer.contains(&text.replace('\'', "&#x27;")),
                "{path}: {text}"
            );
        }
    }
    let code = lang.code();
    let repository = "https://github.com/maxlestage/RUNIX";
    let mut links = vec![
        repository.to_owned(),
        format!("{repository}/issues"),
        format!("{repository}/commits/master"),
        format!("/{code}/legal/"),
        format!("/{code}/legal/#privacy"),
        format!("/{code}/legal/#licence"),
        "/sitemap.xml".to_owned(),
    ];
    links.extend(SAME_AUTHOR.map(|(_, href)| href.to_owned()));
    // The same page in each language.
    links.extend(Lang::ALL.map(|l| path.replacen(code, l.code(), 1)));
    for link in links {
        assert!(
            footer.contains(&format!("href=\"{link}\"")),
            "{path}: {link}"
        );
    }
}

/// Every link to a section leads to one that exists, in every language.
#[tokio::test]
async fn the_anchors_of_the_footer_exist() {
    let client = client().await;
    for lang in Lang::ALL {
        let html = client.get(&format!("/{}/", lang.code())).await.text();
        let footer = html.split_once("<footer class=\"foot\"").unwrap().1;
        let mut anchors = 0;
        for link in footer.split("href=\"").skip(1) {
            let link = link.split('"').next().unwrap();
            let Some((page, id)) = link.split_once('#') else {
                continue;
            };
            if page.is_empty() {
                continue;
            }
            let target = client.get(page).await.text();
            assert!(target.contains(&format!("id=\"{id}\"")), "{link}");
            anchors += 1;
        }
        assert!(anchors > 25, "{lang:?}: {anchors}");
    }
}

#[tokio::test]
async fn the_legal_page_says_who_publishes_hosts_and_keeps_what() {
    let client = client().await;
    for lang in Lang::ALL {
        let html = client.get(&format!("/{}/legal/", lang.code())).await.text();
        for id in [
            "publisher",
            "hosting",
            "privacy",
            "device",
            "licence",
            "trademarks",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "{lang:?}: {id}");
        }
        assert!(html.contains("Maxime Nathan Lestage"), "{lang:?}");
        assert!(html.contains("88 Colin P. Kelly Jr. Street"), "{lang:?}");
    }
}

#[tokio::test]
async fn the_home_page_says_the_same_thing_in_three_languages() {
    let client = client().await;
    let mut sizes = Vec::new();
    for (lang, words) in [
        (Lang::En, ["Explore the platform", "Signature features"]),
        (
            Lang::Fr,
            ["Explorer la plateforme", "Fonctionnalités phares"],
        ),
        (Lang::Es, ["Explorar la plataforma", "Funciones estrella"]),
    ] {
        let html = client.get(&format!("/{}/", lang.code())).await.text();
        for word in words {
            assert!(html.contains(word), "{lang:?}: {word}");
        }
        for island in ["menu", "pipeline", "workflow", "terminal"] {
            assert!(
                html.contains(&format!("data-island=\"{island}\"")),
                "{lang:?}: {island}"
            );
        }
        assert!(html.contains("BUILD. TEST. SHIP."), "{lang:?}");
        assert_eq!(html.matches("class=\"signature spot\"").count(), 10);
        sizes.push(html.matches("<section").count());
    }
    assert!(sizes.iter().all(|&s| s == sizes[0] && s >= 14), "{sizes:?}");
}

#[tokio::test]
async fn the_platform_page_lists_every_module() {
    let client = client().await;
    let html = client.get("/fr/platform/").await.text();
    assert_eq!(html.matches("<article class=\"module spot\"").count(), 29);
    for id in ["mac-runner", "apple-analyzer", "apple-simulation", "lab"] {
        assert!(html.contains(&format!("id=\"{id}\"")), "{id}");
    }
    for id in ["engine", "sandbox", "registry", "security", "selfhosted"] {
        assert!(html.contains(&format!("id=\"{id}\"")), "{id}");
    }
}

#[tokio::test]
async fn the_lab_page_says_what_is_real_and_what_is_simulated() {
    let client = client().await;
    for (lang, simulated) in [
        (Lang::En, "Simulated"),
        (Lang::Fr, "Simulé"),
        (Lang::Es, "Simulado"),
    ] {
        let html = client.get(&format!("/{}/lab/", lang.code())).await.text();
        assert!(html.contains("data-island=\"lab\""), "{lang:?}");
        assert!(html.contains("RUNIX LAB"), "{lang:?}");
        // The fleet: sixteen machines, the real ones and the simulated ones marked.
        assert_eq!(html.matches("class=\"machine\"").count(), 16, "{lang:?}");
        assert_eq!(html.matches("data-real=\"true\"").count(), 8, "{lang:?}");
        assert_eq!(html.matches("data-real=\"false\"").count(), 8, "{lang:?}");
        assert_eq!(html.matches("class=\"reality__row\"").count(), 20);
        assert!(
            html.contains(&format!("data-kind=\"sim\">{simulated}<")),
            "{lang:?}"
        );
        // The thirty steps of the plan.
        assert_eq!(html.matches("class=\"plan__num\"").count(), 30, "{lang:?}");
        for id in [
            "live", "reality", "modes", "docker", "mac", "faults", "stress", "plan",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "{lang:?}: {id}");
        }
    }
    // The home page leads to it.
    let home = client.get("/fr/").await.text();
    assert!(home.contains("href=\"/fr/lab/\""));
}

#[tokio::test]
async fn the_apple_page_says_what_linux_runs_and_what_needs_a_mac() {
    let client = client().await;
    for (lang, on_linux, mac) in [
        (Lang::En, "Real on Linux", "Mac required"),
        (Lang::Fr, "Réel sous Linux", "Mac requis"),
        (Lang::Es, "Real en Linux", "Mac necesario"),
    ] {
        let html = client.get(&format!("/{}/apple/", lang.code())).await.text();
        assert!(html.contains("data-island=\"apple\""), "{lang:?}");
        // The ten steps of the pipeline; without a Mac, four of them are simulated.
        assert_eq!(html.matches("class=\"job\"").count(), 10, "{lang:?}");
        assert_eq!(html.matches("data-real=\"false\"").count(), 4, "{lang:?}");
        // The three engines, and the two tables.
        assert_eq!(html.matches("spot engine3\"").count(), 3, "{lang:?}");
        assert_eq!(
            html.matches("class=\"reality__row\"").count(),
            37,
            "{lang:?}"
        );
        assert!(
            html.contains(&format!("data-kind=\"real\">{on_linux}<")),
            "{lang:?}"
        );
        assert!(
            html.contains(&format!("data-kind=\"mac\">{mac}<")),
            "{lang:?}"
        );
        for id in [
            "pipeline",
            "engines",
            "linux",
            "analyzer",
            "simulator",
            "mac-runner",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "{lang:?}: {id}");
        }
    }
    // The lab and the home page lead to it.
    for page in ["/fr/lab/", "/fr/"] {
        assert!(
            client
                .get(page)
                .await
                .text()
                .contains("href=\"/fr/apple/\""),
            "{page}"
        );
    }
}

#[tokio::test]
async fn the_mac_page_presents_the_native_agent_and_its_security() {
    let client = client().await;
    for (lang, on_mac) in [
        (Lang::En, "Real on your Mac"),
        (Lang::Fr, "Réel sur votre Mac"),
        (Lang::Es, "Real en tu Mac"),
    ] {
        let html = client.get(&format!("/{}/mac/", lang.code())).await.text();
        assert!(html.contains("data-island=\"agent\""), "{lang:?}");
        assert!(html.contains("Mac Native Runner"), "{lang:?}");
        // What runs on the Mac, the seven pools, the fourteen rules and priorities.
        assert_eq!(
            html.matches("class=\"reality__row\"").count(),
            15,
            "{lang:?}"
        );
        assert!(
            html.contains(&format!("data-kind=\"native\">{on_mac}<")),
            "{lang:?}"
        );
        assert_eq!(html.matches("class=\"pools__text\"").count(), 7, "{lang:?}");
        assert_eq!(html.matches("class=\"plan__num\"").count(), 14, "{lang:?}");
        // The agent of the demo: five steps, on the Mac of the demo.
        let demo = html.split("data-island=\"agent\"").nth(1).unwrap();
        let demo = demo.split("</active-island>").next().unwrap();
        assert_eq!(demo.matches("class=\"job\"").count(), 5, "{lang:?}");
        assert!(demo.contains("mac-native-01"), "{lang:?}");
        for id in [
            "agent",
            "real",
            "architecture",
            "install",
            "jobs",
            "pools",
            "security",
        ] {
            assert!(html.contains(&format!("id=\"{id}\"")), "{lang:?}: {id}");
        }
    }
    // The Apple page and the home page no longer call the Mac optional.
    for page in ["/en/apple/", "/en/"] {
        let html = client.get(page).await.text();
        assert!(html.contains("href=\"/en/mac/\""), "{page}");
        assert!(!html.contains("Optional, later"), "{page}");
        assert!(!html.contains("Remote Mac Executor"), "{page}");
    }
}

#[tokio::test]
async fn the_roadmap_shows_the_phases_the_plan_and_the_mac_priorities() {
    let client = client().await;
    for lang in Lang::ALL {
        let html = client
            .get(&format!("/{}/roadmap/", lang.code()))
            .await
            .text();
        // Twelve phases under way, then the eight of RUNIX 2.0, each with its priority,
        // all under way; and the thirteen tests before production.
        assert_eq!(html.matches("<li class=\"phase").count(), 20, "{lang:?}");
        assert_eq!(
            html.matches("<li class=\"phase is-current").count(),
            20,
            "{lang:?}"
        );
        let next = html.split("id=\"runix-2\"").nth(1).unwrap();
        let next = next.split("id=\"zero-budget\"").next().unwrap();
        assert_eq!(next.matches("phase is-current").count(), 8, "{lang:?}");
        for (n, priority) in [(13, "P0"), (14, "P0"), (17, "P1"), (20, "P3")] {
            assert!(next.contains(&format!(">{n}</span>")), "{lang:?}: {n}");
            assert!(next.contains(&format!(" · {priority}</span>")), "{lang:?}");
        }
        assert_eq!(next.matches("class=\"plan__num\"").count(), 13, "{lang:?}");
        // Thirty steps, and one filter per kind with the number of its steps.
        let plan = html.split("id=\"zero-budget\"").nth(1).unwrap();
        let plan = plan.split("id=\"mac-first\"").next().unwrap();
        assert_eq!(plan.matches("class=\"plan__num\"").count(), 30, "{lang:?}");
        assert_eq!(plan.matches("name=\"plan-filter\"").count(), 5, "{lang:?}");
        for kind in ["real", "docker", "sim", "mixed"] {
            assert!(
                plan.contains(&format!("id=\"pf-{kind}\"")),
                "{lang:?}: {kind}"
            );
        }
        assert!(plan.contains("<small>30</small>"), "{lang:?}");
        // The fourteen priorities of the Mac agent.
        let mac = html.split("id=\"mac-first\"").nth(1).unwrap();
        assert_eq!(mac.matches("class=\"plan__num\"").count(), 14, "{lang:?}");
        assert!(
            mac.contains(&format!("href=\"/{}/mac/\"", lang.code())),
            "{lang:?}"
        );
    }
}

/// The text a visitor sees first is never hidden while the browser bundle loads: it is
/// animated by CSS from the first paint (it is also the largest contentful paint).
#[tokio::test]
async fn the_text_above_the_fold_does_not_wait_for_the_browser_bundle() {
    let client = client().await;
    for route in Route::all() {
        let html = client.get(&route.path()).await.text();
        let path = route.path();
        let hero = if html.contains("<section class=\"phero") {
            html.split("<section class=\"phero").nth(1).unwrap()
        } else {
            html.split("class=\"hero\"").nth(1).expect(&path)
        };
        let hero = hero.split("</h1>").next().unwrap();
        assert!(hero.contains("<h1"), "{path}");
        assert!(
            !hero.contains("<h1 class=\"phero__title\" data-reveal"),
            "{path}"
        );
        let lead = html
            .split("class=\"lead phero__lead\"")
            .nth(1)
            .or_else(|| html.split("class=\"hero__lead\"").nth(1))
            .expect(&path);
        // The element itself has no `data-reveal`.
        assert!(lead.starts_with('>'), "{path}");
    }
}

#[tokio::test]
async fn the_root_goes_to_the_language_of_the_browser() {
    let client = client().await;
    for (accept, target) in [
        ("fr-FR,fr;q=0.9,en;q=0.8", "/fr/"),
        ("es", "/es/"),
        ("de", "/en/"),
        ("", "/en/"),
    ] {
        let res = client.get("/").header("accept-language", accept).await;
        assert_eq!(res.status(), 302, "{accept}");
        assert_eq!(res.header("location"), Some(target), "{accept}");
    }
    let res = client.get("/fr/roadmap").await;
    assert_eq!(res.status(), 301);
    assert_eq!(res.header("location"), Some("/fr/roadmap/"));
}

#[tokio::test]
async fn unknown_pages_are_not_found_in_their_language() {
    let client = client().await;
    for (path, words) in [
        ("/fr/nope/", "jamais été planifié"),
        ("/es/a/b/c", "Este job nunca se planificó"),
        ("/en/404/", "This job was never scheduled"),
        ("/nothing-here", "This job was never scheduled"),
    ] {
        let res = client.get(path).await;
        assert_eq!(res.status(), 404, "{path}");
        let html = res.text();
        assert!(html.contains(words), "{path}");
        assert!(html.contains("noindex"), "{path}");
    }
}

#[tokio::test]
async fn the_stylesheet_the_sitemap_and_the_robots_file_are_served() {
    let client = client().await;
    let css = client.get("/site.css?v=1").await;
    assert_eq!(css.status(), 200);
    assert_eq!(css.header("content-type"), Some("text/css; charset=utf-8"));
    assert!(css.header("cache-control").unwrap().contains("immutable"));
    assert!(css.text().contains("@keyframes marquee"));
    assert_eq!(
        client.get("/site.css").await.header("cache-control"),
        Some("no-cache")
    );

    let sitemap = client
        .get("/sitemap.xml")
        .header("host", "example.com")
        .await;
    assert_eq!(sitemap.status(), 200);
    let xml = sitemap.text();
    assert_eq!(xml.matches("<url>").count(), 24);
    assert!(!xml.contains("/offline/"));
    assert!(xml.contains("<loc>http://example.com/es/architecture/</loc>"));

    let robots = client
        .get("/robots.txt")
        .header("host", "example.com")
        .await;
    assert!(
        robots
            .text()
            .contains("Sitemap: http://example.com/sitemap.xml")
    );
}

#[tokio::test]
async fn the_site_is_an_installable_app() {
    let client = client().await;
    for lang in Lang::ALL {
        let res = client
            .get(&format!("/{}/manifest.webmanifest", lang.code()))
            .await;
        assert_eq!(res.status(), 200);
        let json = res.text();
        assert!(json.contains("\"name\":\"RUNIX\""), "{json}");
        assert!(
            json.contains(&format!("\"start_url\":\"/{}/\"", lang.code())),
            "{json}"
        );
        assert!(json.contains("\"display\":\"standalone\""), "{json}");
        assert!(json.contains("\"purpose\":\"maskable\""), "{json}");
        // One app for the three languages, in the folder of the site.
        assert!(json.contains("\"id\":\"/\""), "{json}");
        assert!(json.contains("\"scope\":\"/\""), "{json}");
        let code = lang.code();
        assert!(json.contains(&format!("\"lang\":\"{code}\"")), "{json}");
        for page in ["platform", "lab", "roadmap"] {
            let url = format!("\"url\":\"/{code}/{page}/\"");
            assert!(json.contains(&url), "{json}");
        }
        for form in ["narrow", "wide"] {
            let picture = format!("/screens/{code}-{form}.webp");
            assert!(json.contains(&picture), "{json}");
            let file = std::fs::read(format!("public{picture}")).expect(&picture);
            assert_eq!(&file[8..12], b"WEBP", "{picture}");
            assert!(file.len() < 300_000, "{picture}");
        }
        // The offline page, in its language, out of search engines.
        let path = format!("/{code}/offline/");
        let res = client.get(&path).await;
        assert_eq!(res.status(), 200, "{path}");
        let html = res.text();
        let title = match lang {
            Lang::En => "You are offline",
            Lang::Fr => "Vous êtes hors ligne",
            Lang::Es => "Estás sin conexión",
        };
        assert!(html.contains(title), "{path}");
        assert!(html.contains("noindex"), "{path}");
        the_footer_is_complete(&html, lang, &path);
    }
    assert_eq!(client.get("/de/manifest.webmanifest").await.status(), 404);
    let worker = client.get("/sw.js").await;
    assert_eq!(worker.status(), 200);
    let script = worker.text();
    assert!(script.contains("fetch"));
    // The caches of the other sites of the same origin are left alone.
    assert!(script.contains("const PREFIX = \"runix-\";"), "{script}");
    assert!(script.contains("name.startsWith(PREFIX) && name !== CACHE"));
    for lang in Lang::ALL {
        assert!(script.contains(&format!("\"/{}/offline/\"", lang.code())));
    }
    // The icons the manifest lists exist, and are PNG files.
    let icons = ICONS.map(|(icon, ..)| icon);
    for icon in icons.iter().chain(&["/icons/apple-touch-icon.png"]) {
        let file = std::fs::read(format!("public{icon}")).unwrap();
        assert_eq!(&file[1..4], b"PNG", "{icon}");
    }
}
