//! The URLs of the site: `/{lang}/`, `/{lang}/platform/`, `/{lang}/lab/`,
//! `/{lang}/apple/`, `/{lang}/mac/`, `/{lang}/architecture/`,
//! `/{lang}/roadmap/` and `/{lang}/legal/` (and `/{lang}/offline/`, shown without network),
//! behind an optional base path (`/RUNIX` on GitHub Pages).

use std::sync::OnceLock;

pub use crate::i18n::Lang;

static BASE: OnceLock<String> = OnceLock::new();

/// Sets the base path once, before anything is rendered: `""` (the default) or
/// `/RUNIX`. The server takes it from `BASE_PATH`, the browser from `data-base`.
pub fn set_base(base: &str) {
    let _ = BASE.set(normalize_base(base));
}

/// `""`, or `/something` without a trailing slash.
pub fn normalize_base(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    match base {
        "" => String::new(),
        b if b.starts_with('/') => b.to_owned(),
        b => format!("/{b}"),
    }
}

/// The base path, without trailing slash (empty by default).
pub fn base() -> &'static str {
    BASE.get().map_or("", String::as_str)
}

/// A link to `path` (which starts with `/`), behind the base path.
pub fn link(path: &str) -> String {
    format!("{}{path}", base())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Platform,
    Lab,
    Apple,
    Mac,
    Architecture,
    Roadmap,
    Legal,
    /// What the installed app shows without network, for a page never opened.
    Offline,
    NotFound,
}

impl Page {
    /// The pages of the menu, in order.
    pub const MAIN: [Page; 7] = [
        Page::Home,
        Page::Platform,
        Page::Lab,
        Page::Apple,
        Page::Mac,
        Page::Architecture,
        Page::Roadmap,
    ];

    fn slug(self) -> &'static str {
        match self {
            Page::Home => "",
            Page::Platform => "platform/",
            Page::Lab => "lab/",
            Page::Apple => "apple/",
            Page::Mac => "mac/",
            Page::Architecture => "architecture/",
            Page::Roadmap => "roadmap/",
            Page::Legal => "legal/",
            Page::Offline => "offline/",
            Page::NotFound => "404/",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub lang: Lang,
    pub page: Page,
}

impl Route {
    pub fn new(lang: Lang, page: Page) -> Route {
        Route { lang, page }
    }

    /// The route of a path (without the base path); `None` when it does not start
    /// with a language.
    pub fn parse(path: &str) -> Option<Route> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let lang = Lang::parse(parts.first()?)?;
        let page = match parts[1..] {
            [] => Page::Home,
            ["platform"] => Page::Platform,
            ["lab"] => Page::Lab,
            ["apple"] => Page::Apple,
            ["mac"] => Page::Mac,
            ["architecture"] => Page::Architecture,
            ["roadmap"] => Page::Roadmap,
            ["legal"] => Page::Legal,
            ["offline"] => Page::Offline,
            _ => Page::NotFound,
        };
        Some(Route { lang, page })
    }

    /// The path of the page, without the base path.
    pub fn path(&self) -> String {
        format!("/{}/{}", self.lang.code(), self.page.slug())
    }

    /// A link to the page, behind the base path.
    pub fn href(&self) -> String {
        link(&self.path())
    }

    /// A link to a section of the page.
    pub fn anchor(&self, id: &str) -> String {
        format!("{}#{id}", self.href())
    }

    /// The same page in another language.
    pub fn with_lang(&self, lang: Lang) -> Route {
        Route { lang, ..*self }
    }

    /// Every page of the site, in every language (what the static export writes).
    pub fn all() -> Vec<Route> {
        Lang::ALL
            .into_iter()
            .flat_map(|lang| {
                Page::MAIN
                    .into_iter()
                    .chain([Page::Legal])
                    .map(move |page| Route::new(lang, page))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_builds_urls() {
        let page = Route::parse("/fr/roadmap/").unwrap();
        assert_eq!(page, Route::new(Lang::Fr, Page::Roadmap));
        assert_eq!(page.path(), "/fr/roadmap/");
        assert_eq!(page.with_lang(Lang::Es).path(), "/es/roadmap/");
        assert_eq!(Route::parse("/en").unwrap().page, Page::Home);
        assert_eq!(Route::parse("/es/platform").unwrap().page, Page::Platform);
        assert_eq!(Route::parse("/en/nope/").unwrap().page, Page::NotFound);
        assert_eq!(Route::parse("/de/"), None);
        assert_eq!(Route::parse("/"), None);
        assert_eq!(Route::parse("/fr/lab/").unwrap().page, Page::Lab);
        assert_eq!(Route::parse("/es/apple").unwrap().page, Page::Apple);
        assert_eq!(Route::parse("/en/mac/").unwrap().page, Page::Mac);
        assert_eq!(Route::parse("/fr/legal/").unwrap().page, Page::Legal);
        assert_eq!(Route::parse("/es/offline/").unwrap().path(), "/es/offline/");
        assert_eq!(Route::all().len(), 24);
    }

    #[test]
    fn normalizes_the_base_path() {
        assert_eq!(normalize_base(""), "");
        assert_eq!(normalize_base("/"), "");
        assert_eq!(normalize_base("RUNIX/"), "/RUNIX");
        assert_eq!(normalize_base(" /RUNIX "), "/RUNIX");
        // The base is not set in unit tests.
        assert_eq!(link("/en/"), "/en/");
    }
}
