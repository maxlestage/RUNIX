//! The three languages of the site. Every text is an [`L`]: English, French and
//! Spanish side by side, so a missing translation does not compile.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    En,
    Fr,
    Es,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::En, Lang::Fr, Lang::Es];

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Fr => "fr",
            Lang::Es => "es",
        }
    }

    /// The name of the language, in that language.
    pub fn name(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Fr => "Français",
            Lang::Es => "Español",
        }
    }

    /// Open Graph locale.
    pub fn locale(self) -> &'static str {
        match self {
            Lang::En => "en_US",
            Lang::Fr => "fr_FR",
            Lang::Es => "es_ES",
        }
    }

    pub fn parse(code: &str) -> Option<Lang> {
        match code {
            "en" => Some(Lang::En),
            "fr" => Some(Lang::Fr),
            "es" => Some(Lang::Es),
            _ => None,
        }
    }
}

/// A text in English, French and Spanish.
#[derive(Clone, Copy, Debug)]
pub struct L(pub &'static str, pub &'static str, pub &'static str);

impl L {
    pub const fn get(&self, lang: Lang) -> &'static str {
        match lang {
            Lang::En => self.0,
            Lang::Fr => self.1,
            Lang::Es => self.2,
        }
    }
}

/// A word that is the same in the three languages (a product or protocol name).
pub const fn same(text: &'static str) -> L {
    L(text, text, text)
}

/// The language a browser prefers (`Accept-Language`), English by default.
pub fn pick_lang(accept_language: &str) -> Lang {
    let mut best: Option<(f32, Lang)> = None;
    for part in accept_language.split(',') {
        let mut pieces = part.trim().split(';');
        let tag = pieces.next().unwrap_or("").trim().to_ascii_lowercase();
        let quality = pieces
            .find_map(|p| p.trim().strip_prefix("q=")?.parse::<f32>().ok())
            .unwrap_or(1.0);
        let Some(lang) = Lang::parse(tag.split('-').next().unwrap_or("")) else {
            continue;
        };
        if quality > 0.0 && best.is_none_or(|(q, _)| quality > q) {
            best = Some((quality, lang));
        }
    }
    best.map_or(Lang::En, |(_, lang)| lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_preferred_language() {
        assert_eq!(pick_lang(""), Lang::En);
        assert_eq!(pick_lang("fr-FR,fr;q=0.9,en;q=0.8"), Lang::Fr);
        assert_eq!(pick_lang("de,es;q=0.7,en;q=0.9"), Lang::En);
        assert_eq!(pick_lang("es-MX"), Lang::Es);
        assert_eq!(pick_lang("fr;q=0,es;q=0.2"), Lang::Es);
    }

    #[test]
    fn codes_round_trip() {
        for lang in Lang::ALL {
            assert_eq!(Lang::parse(lang.code()), Some(lang));
        }
        assert_eq!(same("SBOM").get(Lang::Fr), "SBOM");
        assert_eq!(L("a", "b", "c").get(Lang::Es), "c");
    }
}
