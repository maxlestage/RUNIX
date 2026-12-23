//! The installable app (PWA): a manifest per language, so that the installed app opens in
//! the language it was installed from, and the offline service worker (`worker.js`).
//!
//! Paquets has both (`App::pwa`), but this site needs more: one identity for the three
//! languages, screenshots, shortcuts, and an offline page in each language.

use paquets::active::pwa::{register_script, version};
use paquets::serde_json::{self, json};

use super::Site;
use super::pages::PITCH;
use crate::i18n::Lang;
use crate::islands::page_label;
use crate::routes::{Page, Route, link};

/// The background of the site, of its icons and of the status bar.
const THEME: &str = "#06090b";

/// The start of the name of every cache of the site.
const CACHE_PREFIX: &str = "runix-";

/// The icons of the manifest, in `public/icons/`: path, size, purpose.
pub const ICONS: [(&str, &str, &str); 3] = [
    ("/icons/icon-192.png", "192x192", "any"),
    ("/icons/icon-512.png", "512x512", "any"),
    ("/icons/icon-maskable-512.png", "512x512", "maskable"),
];

/// The files every page needs, in `public/`.
const FILES: [&str; 4] = [
    "/favicon.svg",
    "/fonts/inter.woff2",
    "/fonts/jetbrains-mono.woff2",
    "/fonts/space-grotesk.woff2",
];

/// `/{lang}/manifest.webmanifest`.
pub fn manifest(lang: Lang) -> String {
    let code = lang.code();
    let icons = ICONS.map(|(src, sizes, purpose)| {
        json!({ "src": link(src), "sizes": sizes, "type": "image/png", "purpose": purpose })
    });
    // Taken from the home page in each language (`public/screens/`).
    let screenshots = [("narrow", "780x1688"), ("wide", "1280x800")].map(|(form, sizes)| {
        json!({
            "src": link(&format!("/screens/{code}-{form}.webp")),
            "sizes": sizes,
            "type": "image/webp",
            "form_factor": form,
            "label": "RUNIX — BUILD. TEST. SHIP.",
        })
    });
    let shortcuts = [Page::Platform, Page::Lab, Page::Roadmap].map(|page| {
        json!({
            "name": page_label(page).get(lang),
            "url": Route::new(lang, page).href(),
            "icons": [{ "src": link(ICONS[0].0), "sizes": ICONS[0].1, "type": "image/png" }],
        })
    });
    json!({
        // The same app in the three languages.
        "id": link("/"),
        "name": "RUNIX",
        "short_name": "RUNIX",
        "description": PITCH.get(lang),
        "lang": code,
        "dir": "ltr",
        "start_url": Route::new(lang, Page::Home).href(),
        "scope": link("/"),
        "display": "standalone",
        "theme_color": THEME,
        "background_color": THEME,
        "categories": ["developer", "productivity"],
        "icons": icons,
        "screenshots": screenshots,
        "shortcuts": shortcuts,
    })
    .to_string()
}

/// The tags of the installable app in the `<head>` of a page. The page's policy allows
/// the inline script by its hash.
pub fn head(lang: Lang) -> String {
    let manifest = link(&format!("/{}/manifest.webmanifest", lang.code()));
    let touch = link("/icons/apple-touch-icon.png");
    let register = register_script(&link("/sw.js"));
    format!(
        r#"<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"/><link rel="manifest" href="{manifest}"/><link rel="apple-touch-icon" sizes="180x180" href="{touch}"/><meta name="theme-color" content="{THEME}"/><meta name="mobile-web-app-capable" content="yes"/><meta name="apple-mobile-web-app-capable" content="yes"/><meta name="apple-mobile-web-app-title" content="RUNIX"/><script>{register}</script>"#
    )
}

/// What is on the device from the first visit: the home page and the offline page of each
/// language, the stylesheet, the fonts, the browser bundle and the icons. The other pages
/// are kept when they are opened.
fn precache(site: &Site) -> Vec<String> {
    let mut urls = Vec::new();
    // A static host serves a page at the root; the server, a redirection, which a worker
    // cannot keep.
    if site.is_static {
        urls.push(link("/"));
    }
    for lang in Lang::ALL {
        urls.push(Route::new(lang, Page::Home).href());
        urls.push(Route::new(lang, Page::Offline).href());
        urls.push(link(&format!("/{}/manifest.webmanifest", lang.code())));
    }
    urls.push(site.stylesheet());
    if let Some((js, wasm)) = &site.bundle {
        urls.extend([link(js), link(wasm)]);
    }
    urls.extend(FILES.map(link));
    urls.extend(ICONS.map(|(src, ..)| link(src)));
    urls
}

/// `/sw.js`. Its cache is named after a hash of `contents`, everything the site publishes:
/// a new deployment installs a new worker, which replaces the old cache.
pub fn worker<B: AsRef<[u8]>>(site: &Site, contents: &[B]) -> String {
    let list = |value: &[String]| serde_json::to_string(value).expect("a list of texts");
    let text = |value: &str| serde_json::to_string(value).expect("a text");
    let script = include_str!("worker.js");
    let version = version(
        contents
            .iter()
            .map(AsRef::as_ref)
            .chain([script.as_bytes()]),
    );
    script
        .replace("__PREFIX__", &text(CACHE_PREFIX))
        .replace("__VERSION__", &text(&version))
        .replace("__LANGS__", &list(&Lang::ALL.map(|l| l.code().to_owned())))
        .replace("__PRECACHE__", &list(&precache(site)))
}
