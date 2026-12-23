//! The server: a `paquets::App` with the pages in three languages, the stylesheet, the
//! sitemap and the installable app (PWA). Static files come from `public/` and the
//! browser bundle from `pkg/` (both found by Paquets in the current directory).

pub mod apple;
pub mod apple_content;
pub mod content;
pub mod export;
pub mod home;
pub mod lab;
pub mod lab_content;
pub mod legal;
pub mod mac;
pub mod mac_content;
pub mod pages;
pub mod pwa;
pub mod style;
pub mod yaml;

use std::io;
use std::sync::Arc;

use paquets::prelude::*;

use crate::i18n::{Lang, pick_lang};
use crate::routes::{self, Page as PageKind, Route, base, link};

pub struct Site {
    /// The public address, with the base path (`SITE_URL`); `None`: taken from each
    /// request.
    pub site_url: Option<String>,
    /// Short hash of the stylesheet, for `?v=` in its link.
    pub css_version: String,
    /// The browser bundle (`pkg/`), at the addresses Paquets writes in the pages.
    pub bundle: Option<(String, String)>,
    /// The static export: a page at the root, instead of a redirection.
    pub is_static: bool,
}

/// `pkg/runix_site.js` and its binary, as written by `wasm-bindgen --target web`.
fn find_bundle() -> Option<(String, String)> {
    let js = std::fs::read("pkg/runix_site.js").ok()?;
    let wasm = std::fs::read("pkg/runix_site_bg.wasm").ok()?;
    let v = paquets::active::pwa::version([js, wasm]);
    Some((
        format!("/pkg/runix_site.js?v={v}"),
        format!("/pkg/runix_site_bg.wasm?v={v}"),
    ))
}

/// FNV-1a, enough to tell versions of a file apart.
pub fn version(bytes: &[u8]) -> String {
    let h = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{h:016x}")[..10].to_owned()
}

impl Site {
    /// Call [`routes::set_base`] before.
    pub fn new(site_url: Option<String>) -> Site {
        Site {
            site_url: site_url
                .map(|u| u.trim().trim_end_matches('/').to_owned())
                .filter(|u| !u.is_empty())
                .map(|u| {
                    if u.ends_with(base()) {
                        u
                    } else {
                        format!("{u}{}", base())
                    }
                }),
            css_version: version(style::css().as_bytes()),
            bundle: find_bundle(),
            is_static: false,
        }
    }

    /// The link of the stylesheet, with its version.
    pub fn stylesheet(&self) -> String {
        format!("{}?v={}", link("/site.css"), self.css_version)
    }

    /// The public address of the site, with the base path.
    fn origin(&self, req: &Request) -> String {
        if let Some(url) = &self.site_url {
            return url.clone();
        }
        let header = |name: &str| {
            req.header(name)
                .map(|v| v.split(',').next().unwrap_or("").trim().to_owned())
        };
        let host = header("x-forwarded-host")
            .or_else(|| header("host"))
            .unwrap_or_else(|| "localhost".into());
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
        {
            return format!("http://localhost{}", base());
        }
        let proto = if header("x-forwarded-proto").as_deref() == Some("https") {
            "https"
        } else {
            "http"
        };
        format!("{proto}://{host}{}", base())
    }
}

/// `/`: the home page of the preferred language of the browser.
fn root(req: &Request) -> Response {
    let lang = pick_lang(req.header("accept-language").unwrap_or(""));
    Redirect::to(link(&format!("/{}/", lang.code())))
        .into_response()
        .header("vary", "Accept-Language")
        .header("cache-control", "no-cache")
}

/// A page of the site: `/{lang}/`, `/{lang}/platform/`…
fn page(site: &Site, req: &Request) -> Response {
    let path = req.path();
    let Some(route) = Route::parse(path) else {
        return not_found(site, req);
    };
    if route.page == PageKind::NotFound {
        return not_found(site, req);
    }
    if !path.ends_with('/') {
        return Redirect::permanent(link(&route.path())).into_response();
    }
    let ctx = pages::Ctx {
        site,
        route,
        origin: site.origin(req),
    };
    pages::render(&ctx)
        .into_response()
        .header("cache-control", "no-cache")
}

/// The "not found" page, in the language of the URL or of the browser.
fn not_found(site: &Site, req: &Request) -> Response {
    let lang = Route::parse(req.path()).map_or_else(
        || pick_lang(req.header("accept-language").unwrap_or("")),
        |r| r.lang,
    );
    let ctx = pages::Ctx {
        site,
        route: Route::new(lang, PageKind::NotFound),
        origin: site.origin(req),
    };
    pages::not_found(&ctx).into_response()
}

/// `/site.css`: the stylesheet, written in Rust (see [`style`]). Its link carries its
/// version, so browsers may keep it for good.
fn stylesheet(_site: &Site, req: &Request) -> Response {
    let cache = if req.uri().query().is_some_and(|q| q.starts_with("v=")) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    Response::new()
        .header("content-type", "text/css; charset=utf-8")
        .header("cache-control", cache)
        .send(style::css())
}

fn sitemap(site: &Site, req: &Request) -> Response {
    let origin = site.origin(req);
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n",
    );
    for route in Route::all() {
        xml.push_str(&format!("<url><loc>{origin}{}</loc>", route.path()));
        for lang in Lang::ALL {
            xml.push_str(&format!(
                r#"<xhtml:link rel="alternate" hreflang="{}" href="{origin}{}"/>"#,
                lang.code(),
                route.with_lang(lang).path()
            ));
        }
        xml.push_str(&format!(
            r#"<xhtml:link rel="alternate" hreflang="x-default" href="{origin}{}"/></url>"#,
            route.with_lang(Lang::En).path()
        ));
        xml.push('\n');
    }
    xml.push_str("</urlset>\n");
    Response::new()
        .header("content-type", "application/xml; charset=utf-8")
        .send(xml)
}

fn robots(site: &Site, req: &Request) -> Response {
    let origin = site.origin(req);
    Response::new()
        .header("content-type", "text/plain; charset=utf-8")
        .send(format!(
            "User-agent: *\nAllow: /\n\nSitemap: {origin}/sitemap.xml\n"
        ))
}

/// `/{lang}/manifest.webmanifest`: the installable app, in the language of the page.
fn manifest(_: &Site, req: &Request) -> Response {
    match Lang::parse(req.param("lang").unwrap_or("en")) {
        Some(lang) => Response::new()
            .header("content-type", "application/manifest+json")
            .header("cache-control", "no-cache")
            .send(pwa::manifest(lang)),
        None => Response::new().status(404),
    }
}

/// `/sw.js`: its version changes with the style, the manifests and the bundle (the
/// static export counts every file).
fn worker(site: &Site, _: &Request) -> Response {
    let mut contents = vec![site.css_version.clone()];
    contents.extend(Lang::ALL.map(pwa::manifest));
    if let Some((js, wasm)) = &site.bundle {
        contents.extend([js.clone(), wasm.clone()]);
    }
    Response::new()
        .header("content-type", "text/javascript; charset=utf-8")
        .header("cache-control", "no-cache")
        .send(pwa::worker(site, &contents))
}

/// Routes a handler that only needs the site and the request.
fn route(app: &mut App, path: &str, site: &Arc<Site>, handler: fn(&Site, &Request) -> Response) {
    let site = site.clone();
    app.get(path, move |req: Request| {
        let site = site.clone();
        async move { handler(&site, &req) }
    });
}

/// The application, ready to run or to test.
pub fn app(site: Arc<Site>) -> App {
    let mut app = App::new();
    app.get("/", |req: Request| async move { root(&req) });
    route(&mut app, "/sitemap.xml", &site, sitemap);
    route(&mut app, "/robots.txt", &site, robots);
    route(&mut app, "/site.css", &site, stylesheet);
    for path in ["/:lang", "/:lang/:page"] {
        route(&mut app, path, &site, page);
    }
    // Installable on phones and computers, readable offline; one manifest per
    // language, so the installed app opens in the language it was installed from.
    for path in ["/manifest.webmanifest", "/:lang/manifest.webmanifest"] {
        route(&mut app, path, &site, manifest);
    }
    route(&mut app, "/sw.js", &site, worker);
    let fallback = site.clone();
    app.fallback(move |req: Request| {
        let site = fallback.clone();
        async move { not_found(&site, &req) }
    });
    app
}

/// `cargo run`: the server, on `PORT` or 3000.
pub fn run() -> io::Result<()> {
    routes::set_base(&std::env::var("BASE_PATH").unwrap_or_default());
    let site = Arc::new(Site::new(std::env::var("SITE_URL").ok()));
    app(site).run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_change_with_the_content() {
        assert_eq!(version(b"a").len(), 10);
        assert_ne!(version(b"a"), version(b"b"));
    }
}
