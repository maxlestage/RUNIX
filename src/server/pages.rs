//! The layout shared by every page (head tags, header, footer) and the pages besides
//! the home page: the platform, the architecture, the roadmap and "not found".

use paquets::prelude::*;

use super::Site;
use super::content::{
    AUTHOR, BUILT_WITH, CRATES, GROUPS, MULTI_NODE, PRINCIPLES, ROADMAP, SAME_AUTHOR, SINGLE_NODE,
    STACK,
};
use crate::i18n::{L, Lang, same};
use crate::icons::{icon, mark};
use crate::islands::{self, REPO, page_label};
use crate::routes::{Page as PageKind, Route, base, link};

/// What a request needs to render a page.
pub struct Ctx<'a> {
    pub site: &'a Site,
    pub route: Route,
    /// Absolute origin of the site (with the base path), for canonical and Open
    /// Graph URLs, e.g. `https://maxlestage.github.io/RUNIX`.
    pub origin: String,
}

impl Ctx<'_> {
    pub fn lang(&self) -> Lang {
        self.route.lang
    }

    /// A text, in the language of the page.
    pub fn t(&self, text: L) -> &'static str {
        text.get(self.lang())
    }

    /// A page of the site, in the language of the page.
    pub fn page(&self, page: PageKind) -> Route {
        Route::new(self.lang(), page)
    }
}

// ----- Small pieces ---------------------------------------------------------------------

/// A button-like link. `magnetic`: it leans towards the pointer.
pub fn button_link(href: String, class: &'static str, children: Vec<Node>) -> Element {
    let link = a()
        .class("btn")
        .class(class)
        .href(href.clone())
        .attr("data-magnetic", "")
        .children(children);
    if href.starts_with("http") {
        link.attr("rel", "noopener")
    } else {
        link
    }
}

/// The head of a section: number, label, title and an optional lead.
pub fn head(
    num: &'static str,
    label: &'static str,
    title: &'static str,
    lead: &'static str,
) -> Element {
    let head = header()
        .class("head")
        .child(
            p().class("eyebrow")
                .attr("data-reveal", "")
                .child(span().class("eyebrow__num").text(num))
                .child(
                    span()
                        .attr("data-reveal", "")
                        .attr("data-scramble", "")
                        .text(label),
                ),
        )
        .child(h2().class("title").attr("data-reveal", "").text(title));
    if lead.is_empty() {
        head
    } else {
        head.child(
            p().class("lead")
                .attr("data-reveal", "")
                .style("--d:90ms")
                .text(lead),
        )
    }
}

/// A list with a check mark before each line.
pub fn checks(items: impl IntoIterator<Item = &'static str>) -> Element {
    ul().class("checks")
        .children(items.into_iter().enumerate().map(|(i, text)| {
            li().attr("data-reveal", "")
                .style(format!("--d:{}ms", i * 60))
                .child(icon("check"))
                .child(span().text(text))
        }))
}

/// Words in small pills.
pub fn chips(class: &'static str, items: impl IntoIterator<Item = &'static str>) -> Element {
    ul().class("chips").class(class).children(
        items
            .into_iter()
            .enumerate()
            .map(|(i, text)| li().style(format!("--i:{i}")).text(text)),
    )
}

/// A band of words that scrolls forever; `reverse` scrolls the other way.
pub fn marquee(words: &[&'static str], reverse: bool) -> Element {
    let row = |hidden: bool| {
        let row = ul()
            .class("marquee__row")
            .children(words.iter().map(|word| {
                li().child(span().class("marquee__dot"))
                    .child(span().text(*word))
            }));
        if hidden {
            row.attr("aria-hidden", "true")
        } else {
            row
        }
    };
    div()
        .class(if reverse {
            "marquee marquee--reverse"
        } else {
            "marquee"
        })
        .child(
            div()
                .class("marquee__track")
                .child(row(false))
                .child(row(true)),
        )
}

/// The language links, as a segmented control.
fn lang_switch(ctx: &Ctx<'_>, class: &'static str) -> Element {
    let index = Lang::ALL.iter().position(|&l| l == ctx.lang()).unwrap_or(0);
    div()
        .class("langs")
        .class(class)
        .attr("role", "group")
        .attr("aria-label", ctx.t(L("Language", "Langue", "Idioma")))
        .style(format!("--idx:{index}"))
        .child(span().class("langs__pill").attr("aria-hidden", "true"))
        .children(Lang::ALL.map(|l| {
            let route = if ctx.route.page == PageKind::NotFound {
                Route::new(l, PageKind::Home)
            } else {
                ctx.route.with_lang(l)
            };
            let link = a()
                .href(route.href())
                .attr("hreflang", l.code())
                .attr("lang", l.code())
                .attr("title", l.name())
                .text(l.code().to_uppercase());
            if l == ctx.lang() {
                link.class("is-current").attr("aria-current", "true")
            } else {
                link
            }
        }))
}

// ----- Layout ---------------------------------------------------------------------------

/// The page around `content`: head tags, header, footer.
pub fn layout(ctx: &Ctx<'_>, title: &str, description: &str, content: Element) -> Page {
    let lang = ctx.lang();
    let route = ctx.route;
    let mut seo = Seo::new()
        .site_name("RUNIX")
        .base_url(ctx.origin.clone())
        .image("/og-image.png")
        .meta_property("og:image:width", "1200")
        .meta_property("og:image:height", "630")
        .meta_property(
            "og:image:alt",
            "RUNIX — BUILD. TEST. SHIP. The Rust-native delivery engine.",
        )
        .og_type("website")
        .locale(lang.locale())
        .meta_name("author", AUTHOR);
    if matches!(route.page, PageKind::NotFound | PageKind::Offline) {
        seo = seo.noindex(true);
    } else {
        seo = seo.canonical(route.path());
        for l in Lang::ALL {
            seo = seo.alternate(l.code(), route.with_lang(l).path());
        }
        seo = seo.alternate("x-default", route.with_lang(Lang::En).path());
    }
    if route.page == PageKind::Home {
        seo = seo.json_ld(format!(
            r#"{{"@context":"https://schema.org","@type":"SoftwareApplication","name":"RUNIX","applicationCategory":"DeveloperApplication","operatingSystem":"Linux, macOS, Windows","description":"{}","url":"{}{}","author":{{"@type":"Person","name":"{AUTHOR}"}},"codeRepository":"{REPO}","programmingLanguage":"Rust"}}"#,
            description.replace('\\', "").replace('"', "'"),
            ctx.origin,
            route.path(),
        ));
    }
    let head = format!(
        r##"<meta name="color-scheme" content="dark"/><link rel="icon" href="{icon}" type="image/svg+xml"/><link rel="preload" href="{inter}" as="font" type="font/woff2" crossorigin=""/><link rel="preload" href="{grotesk}" as="font" type="font/woff2" crossorigin=""/>"##,
        icon = link("/favicon.svg"),
        inter = link("/fonts/inter.woff2"),
        grotesk = link("/fonts/space-grotesk.woff2"),
    );
    let root = div()
        .class("site")
        .id("top")
        .attr("data-base", base())
        .child(a().class("skip").href("#main").text(ctx.t(L(
            "Skip to content",
            "Aller au contenu",
            "Ir al contenido",
        ))))
        .child(div().class("progress").attr("aria-hidden", "true"))
        .child(top(ctx))
        .child(content.id("main"))
        .child(site_footer(ctx));
    Page::new(title)
        .lang(lang.code())
        .description(description)
        .seo(seo)
        .plain()
        .stylesheet(ctx.site.stylesheet())
        .head(head)
        .head(super::pwa::head(lang))
        .view_transitions()
        .prefetch(Prefetch::Hover)
        .body(root)
}

/// The brand: the mark and the name.
fn brand(ctx: &Ctx<'_>) -> Element {
    a().class("brand")
        .href(ctx.page(PageKind::Home).href())
        .attr("aria-label", "RUNIX")
        .child(mark())
        .child(span().class("brand__name").text("RUNIX"))
}

fn top(ctx: &Ctx<'_>) -> Element {
    header().class("top").child(
        div()
            .class("top__in")
            .child(brand(ctx))
            .child(
                nav()
                    .class("top__nav")
                    .attr("aria-label", ctx.t(L("Main", "Principale", "Principal")))
                    .children(PageKind::MAIN.map(|page| {
                        let link = a()
                            .href(ctx.page(page).href())
                            .child(span().text(ctx.t(page_label(page))));
                        if page == ctx.route.page {
                            link.class("is-current").attr("aria-current", "page")
                        } else {
                            link
                        }
                    })),
            )
            .child(
                div()
                    .class("top__tools")
                    .child(lang_switch(ctx, "langs--top"))
                    .child(
                        a().class("btn btn--ghost btn--sm top__repo")
                            .href(REPO)
                            .attr("rel", "noopener")
                            .child(icon("github"))
                            .child(span().text("GitHub")),
                    )
                    .child(island(
                        "menu",
                        islands::menu_props(ctx.route),
                        islands::menu,
                    )),
            ),
    )
}

// ----- Footer ---------------------------------------------------------------------------

/// What RUNIX is, in one sentence.
pub const PITCH: L = L(
    "A complete CI/CD platform, 100% Rust: from the commit to the build, the tests, the security checks, the artifacts and the deployment.",
    "Une plateforme CI/CD complète, 100 % Rust : du commit à la compilation, aux tests, à la sécurité, aux artefacts et au déploiement.",
    "Una plataforma CI/CD completa, 100 % Rust: del commit a la compilación, los tests, la seguridad, los artefactos y el despliegue.",
);

/// How to install the site as an app: each device, and what to do.
pub const INSTALL: [(L, L); 3] = [
    (
        L("iPhone and iPad", "iPhone et iPad", "iPhone y iPad"),
        L(
            "In Safari, tap Share, then “Add to Home Screen”.",
            "Dans Safari, touchez Partager, puis « Sur l'écran d'accueil ».",
            "En Safari, toca Compartir y luego «Añadir a pantalla de inicio».",
        ),
    ),
    (
        same("Android"),
        L(
            "In Chrome, open the ⋮ menu, then “Install app”.",
            "Dans Chrome, ouvrez le menu ⋮, puis « Installer l'application ».",
            "En Chrome, abre el menú ⋮ y luego «Instalar aplicación».",
        ),
    ),
    (
        L("Computer", "Ordinateur", "Ordenador"),
        L(
            "In Chrome or Edge, click the install icon in the address bar.",
            "Dans Chrome ou Edge, cliquez sur l'icône d'installation dans la barre d'adresse.",
            "En Chrome o Edge, haz clic en el icono de instalación de la barra de direcciones.",
        ),
    ),
];

/// The site as an app: the steps open without script. Hidden in the installed app.
fn install_app(ctx: &Ctx<'_>) -> Element {
    div()
        .class("foot__app")
        .attr("data-reveal", "")
        .child(
            h3().child(icon("phone"))
                .child(span().text(ctx.t(L("Application", "Application", "Aplicación")))),
        )
        .child(p().text(ctx.t(L(
            "Once installed, this site opens in its own window, like an app. It also works offline.",
            "Une fois installé, ce site s'ouvre dans sa propre fenêtre, comme une application. Il fonctionne aussi hors ligne.",
            "Una vez instalado, este sitio se abre en su propia ventana, como una aplicación. También funciona sin conexión.",
        ))))
        .child(
            details()
                .class("howto")
                .child(
                    summary()
                        .child(span().text(ctx.t(L(
                            "Install the app",
                            "Installer l'application",
                            "Instalar la aplicación",
                        ))))
                        .child(span().class("howto__sign").attr("aria-hidden", "true")),
                )
                .child(dl().children(INSTALL.map(|(device, how)| {
                    div()
                        .child(dt().text(ctx.t(device)))
                        .child(dd().text(ctx.t(how)))
                }))),
        )
}

/// The sites of the author, this one included, share this origin.
const SITES: &str = "https://maxlestage.github.io/";

/// A column of the footer: a title and links (text, address).
fn foot_column(title: &'static str, links: Vec<(String, String)>) -> Element {
    nav()
        .class("foot__col")
        .attr("aria-label", title)
        .attr("data-reveal", "")
        .child(h3().text(title))
        .child(ul().children(links.into_iter().map(|(text, href)| {
            let external = href.starts_with("http") && !href.starts_with(SITES);
            let link = a().href(href).child(span().text(text));
            li().child(if external {
                link.attr("rel", "noopener").child(icon("external"))
            } else {
                link
            })
        })))
}

fn site_footer(ctx: &Ctx<'_>) -> Element {
    let home = ctx.page(PageKind::Home);
    let platform = ctx.page(PageKind::Platform);
    let lab = ctx.page(PageKind::Lab);
    let apple = ctx.page(PageKind::Apple);
    let mac = ctx.page(PageKind::Mac);
    let architecture = ctx.page(PageKind::Architecture);
    let roadmap = ctx.page(PageKind::Roadmap);
    let t = |text: L| ctx.t(text).to_owned();

    let product = vec![
        (t(L("Vision", "Vision", "Visión")), home.anchor("vision")),
        (
            t(L(
                "The five bricks",
                "Les cinq briques",
                "Los cinco bloques",
            )),
            home.anchor("bricks"),
        ),
        (
            t(L(
                "Live pipeline",
                "Pipeline en direct",
                "Pipeline en directo",
            )),
            home.anchor("engine"),
        ),
        (same_text("Workflows"), home.anchor("workflows")),
        (
            t(L(
                "Runners & scheduler",
                "Runners et scheduler",
                "Runners y scheduler",
            )),
            home.anchor("runners"),
        ),
        (
            t(L(
                "Signature features",
                "Fonctionnalités phares",
                "Funciones estrella",
            )),
            home.anchor("signature"),
        ),
        (
            t(L("Command line", "Ligne de commande", "Línea de comandos")),
            home.anchor("cli"),
        ),
        (
            t(L("Deployment", "Déploiement", "Despliegue")),
            home.anchor("deploy"),
        ),
    ];
    let laboratory = vec![
        (same_text("RUNIX LAB"), lab.href()),
        (
            t(L(
                "Live lab",
                "Laboratoire en direct",
                "Laboratorio en directo",
            )),
            lab.anchor("live"),
        ),
        (same_text("Docker Machine Engine"), lab.anchor("docker")),
        (same_text("Failure Simulator"), lab.anchor("faults")),
        (
            t(L(
                "Zero-budget plan",
                "Plan à zéro budget",
                "Plan de presupuesto cero",
            )),
            lab.anchor("plan"),
        ),
        (
            t(L("Apple pipeline", "Pipeline Apple", "Pipeline de Apple")),
            apple.href(),
        ),
        (
            same_text("Apple Project Analyzer"),
            apple.anchor("analyzer"),
        ),
        (same_text("Mac Native Runner"), mac.href()),
        (
            t(L(
                "Security of the Mac",
                "Sécurité du Mac",
                "Seguridad del Mac",
            )),
            mac.anchor("security"),
        ),
    ];
    let modules = GROUPS
        .iter()
        .map(|group| (t(group.title), platform.anchor(group.id)))
        .chain([
            (same_text("Pipeline Engine"), platform.anchor("engine")),
            (same_text("Sandbox"), platform.anchor("sandbox")),
            (same_text("Security"), platform.anchor("security")),
            (same_text("Registry"), platform.anchor("registry")),
        ])
        .collect();
    let project = vec![
        (t(page_label(PageKind::Architecture)), architecture.href()),
        (
            t(L("The stack", "La stack", "El stack")),
            architecture.anchor("stack"),
        ),
        (same_text("Monorepo"), architecture.anchor("monorepo")),
        (
            t(L("Principles", "Principes", "Principios")),
            architecture.anchor("principles"),
        ),
        (t(page_label(PageKind::Roadmap)), roadmap.href()),
        (
            same_text("Documentation"),
            format!("{REPO}/blob/master/docs/README.md"),
        ),
        (
            t(L("Source code", "Code source", "Código fuente")),
            REPO.to_owned(),
        ),
        (
            t(L("What's new", "Nouveautés", "Novedades")),
            format!("{REPO}/commits/master"),
        ),
        (
            t(L(
                "Report a problem",
                "Signaler un problème",
                "Informar de un problema",
            )),
            format!("{REPO}/issues"),
        ),
        (
            t(L("Sitemap", "Plan du site", "Mapa del sitio")),
            link("/sitemap.xml"),
        ),
    ];
    let author = SAME_AUTHOR
        .iter()
        .map(|(name, href)| ((*name).to_owned(), (*href).to_owned()))
        .collect();
    let legal = ctx.page(PageKind::Legal);
    let legal_links = vec![
        (t(page_label(PageKind::Legal)), legal.href()),
        (
            t(L("Hosting", "Hébergement", "Alojamiento")),
            legal.anchor("hosting"),
        ),
        (
            t(L("Privacy", "Confidentialité", "Privacidad")),
            legal.anchor("privacy"),
        ),
        (
            t(L(
                "On your device",
                "Sur votre appareil",
                "En tu dispositivo",
            )),
            legal.anchor("device"),
        ),
        (
            t(L("Licence", "Licence", "Licencia")),
            legal.anchor("licence"),
        ),
    ];

    footer()
        .class("foot")
        .child(div().class("foot__glow").attr("aria-hidden", "true"))
        .child(
            div()
                .class("wrap")
                .child(
                    div()
                        .class("foot__lead")
                        .child(
                            div()
                                .class("foot__brand")
                                .attr("data-reveal", "")
                                .child(brand(ctx))
                                .child(p().class("foot__tag").text("BUILD. TEST. SHIP."))
                                .child(p().class("foot__text").text(ctx.t(PITCH)))
                                .child(
                                    p().class("badge")
                                        .child(span().class("badge__dot"))
                                        .child(span().text(ctx.t(L(
                                            "In development · 20 phases under way",
                                            "En développement · 20 phases en cours",
                                            "En desarrollo · 20 fases en curso",
                                        )))),
                                ),
                        )
                        .child(
                            div()
                                .class("foot__side")
                                .child(install_app(ctx))
                                .child(
                                    div()
                                        .class("foot__langs")
                                        .attr("data-reveal", "")
                                        .child(h3().text(ctx.t(L("Languages", "Langues", "Idiomas"))))
                                        .child(lang_switch(ctx, "langs--foot")),
                                ),
                        ),
                )
                .child(
                    div()
                        .class("foot__cols")
                        .child(foot_column(ctx.t(L("Overview", "Présentation", "Presentación")), product))
                        .child(foot_column(ctx.t(L("Platform", "Plateforme", "Plataforma")), modules))
                        .child(foot_column("Lab · Apple · Mac", laboratory))
                        .child(foot_column(
                            ctx.t(L("Resources", "Ressources", "Recursos")),
                            project,
                        ))
                        .child(foot_column(
                            ctx.t(L("By the same author", "Du même auteur", "Del mismo autor")),
                            author,
                        ))
                        .child(foot_column(
                            ctx.t(L("Legal", "Informations légales", "Información legal")),
                            legal_links,
                        )),
                )
                .child(
                    div()
                        .class("foot__stack")
                        .attr("data-reveal", "")
                        .child(span().text(ctx.t(L("Built with", "Construit avec", "Hecho con"))))
                        .child(chips("chips--mono", BUILT_WITH))
                        .child(p().class("foot__zero").text(ctx.t(L(
                            "This site: 100% Rust, zero tracker, zero cookie.",
                            "Ce site : 100 % Rust, zéro traceur, zéro cookie.",
                            "Este sitio: 100 % Rust, cero rastreadores, cero cookies.",
                        )))),
                ),
        )
        .child(
            div()
                .class("foot__word")
                .attr("aria-hidden", "true")
                .attr("data-reveal", "")
                .children("RUNIX".chars().enumerate().map(|(i, c)| {
                    span().style(format!("--i:{i}")).text(c.to_string())
                })),
        )
        .child(
            div()
                .class("wrap foot__end")
                .child(p().class("foot__copy").text(format!(
                    "© 2026 {AUTHOR}. {}",
                    ctx.t(L(
                        "All rights reserved.",
                        "Tous droits réservés.",
                        "Todos los derechos reservados.",
                    ))
                )))
                .child(p().class("foot__notice").text(ctx.t(L(
                    "RUNIX is an independent project, not affiliated with GitHub, Docker or Apple. The names and trademarks quoted belong to their owners.",
                    "RUNIX est un projet indépendant, sans lien avec GitHub, Docker ni Apple. Les noms et marques cités appartiennent à leurs propriétaires.",
                    "RUNIX es un proyecto independiente, sin relación con GitHub, Docker ni Apple. Los nombres y marcas citados pertenecen a sus propietarios.",
                ))))
                .child(p().class("foot__sign").text(format!(
                    "{} {AUTHOR}",
                    ctx.t(L(
                        "Designed and developed by",
                        "Conçu et développé par",
                        "Diseñado y desarrollado por",
                    ))
                )))
                .child(
                    a().class("foot__up")
                        .href("#top")
                        .attr(
                            "aria-label",
                            ctx.t(L(
                                "Back to top",
                                "Retour en haut de la page",
                                "Volver arriba",
                            )),
                        )
                        .child(icon("up")),
                ),
        )
}

fn same_text(text: &str) -> String {
    text.to_owned()
}

// ----- Shared sections ------------------------------------------------------------------

/// The top of an inner page.
pub fn page_hero(
    ctx: &Ctx<'_>,
    page: PageKind,
    title: &'static str,
    lead: &'static str,
) -> Element {
    section()
        .class("phero")
        .child(div().class("phero__grid").attr("aria-hidden", "true"))
        .child(
            div()
                .class("wrap")
                // Above the fold: animated by CSS from the first paint, never hidden
                // while the browser bundle loads.
                .child(
                    p().class("eyebrow")
                        .child(span().class("eyebrow__num").text("RUNIX"))
                        .child(
                            span()
                                .attr("data-reveal", "")
                                .attr("data-scramble", "")
                                .text(ctx.t(page_label(page))),
                        ),
                )
                .child(h1().class("phero__title").text(title))
                .child(p().class("lead phero__lead").text(lead)),
        )
}

/// The last section of every page: the motto and where to go next.
pub fn cta(ctx: &Ctx<'_>) -> Element {
    let next = match ctx.route.page {
        PageKind::Home | PageKind::Legal | PageKind::Offline | PageKind::NotFound => {
            PageKind::Platform
        }
        PageKind::Platform => PageKind::Lab,
        PageKind::Lab => PageKind::Apple,
        PageKind::Apple => PageKind::Mac,
        PageKind::Mac => PageKind::Architecture,
        PageKind::Architecture => PageKind::Roadmap,
        PageKind::Roadmap => PageKind::Platform,
    };
    section()
        .class("cta")
        .child(div().class("cta__rings").attr("aria-hidden", "true").children([span(), span(), span()]))
        .child(
            div()
                .class("wrap")
                .child(
                    h2().class("cta__title")
                        .attr("data-reveal", "")
                        .child(span().text("CI/CD."))
                        .child(span().class("grad").text(ctx.t(L(
                            "Without compromise.",
                            "Sans compromis.",
                            "Sin concesiones.",
                        )))),
                )
                .child(
                    p().class("lead")
                        .attr("data-reveal", "")
                        .style("--d:90ms")
                        .text(ctx.t(L(
                            "A reliable engine, a scheduler, secure runners and a fast cache first. The integrations come after.",
                            "D'abord un moteur fiable, un scheduler, des runners sécurisés et un cache performant. Les intégrations viennent ensuite.",
                            "Primero un motor fiable, un scheduler, runners seguros y una caché rápida. Las integraciones vienen después.",
                        ))),
                )
                .child(
                    div()
                        .class("cta__actions")
                        .attr("data-reveal", "")
                        .style("--d:160ms")
                        .child(button_link(
                            ctx.page(next).href(),
                            "btn--primary btn--lg",
                            vec![
                                span().text(ctx.t(page_label(next))).into(),
                                icon("arrow").into(),
                            ],
                        ))
                        .child(button_link(
                            REPO.to_owned(),
                            "btn--ghost btn--lg",
                            vec![
                                icon("github").into(),
                                span()
                                    .text(ctx.t(L(
                                        "Follow on GitHub",
                                        "Suivre sur GitHub",
                                        "Seguir en GitHub",
                                    )))
                                    .into(),
                            ],
                        )),
                ),
        )
}

/// The twelve principles.
fn principles(ctx: &Ctx<'_>) -> Element {
    section().class("section").id("principles").child(
        div()
            .class("wrap")
            .child(head(
                "04",
                ctx.t(L("Principles", "Principes", "Principios")),
                ctx.t(L(
                    "What is never traded away",
                    "Ce qui ne sera jamais sacrifié",
                    "Lo que nunca se sacrifica",
                )),
                ctx.t(L(
                    "Twelve requirements that make a CI truly professional.",
                    "Douze exigences qui font une CI réellement professionnelle.",
                    "Doce exigencias que hacen una CI realmente profesional.",
                )),
            ))
            .child(
                div()
                    .class("grid grid--3")
                    .children(PRINCIPLES.iter().enumerate().map(|(i, (name, text))| {
                        div()
                            .class("card card--line spot")
                            .attr("data-reveal", "")
                            .style(format!("--d:{}ms", (i % 3) * 80))
                            .child(span().class("card__num").text(format!("{:02}", i + 1)))
                            .child(h3().text(ctx.t(*name)))
                            .child(p().text(ctx.t(*text)))
                    })),
            ),
    )
}

// ----- Platform -------------------------------------------------------------------------

pub fn platform(ctx: &Ctx<'_>) -> Page {
    let title = ctx.t(L(
        "Twenty-nine modules, one platform",
        "Vingt-neuf modules, une plateforme",
        "Veintinueve módulos, una plataforma",
    ));
    let lead = ctx.t(L(
        "RUNIX automates the whole life of a piece of software. Here is everything it is designed to do, module by module.",
        "RUNIX automatise tout le cycle de vie d'un logiciel. Voici tout ce qu'il est conçu pour faire, module par module.",
        "RUNIX automatiza todo el ciclo de vida de un software. Esto es todo lo que está diseñado para hacer, módulo a módulo.",
    ));
    let mut content = main().class("page").child(
        page_hero(ctx, PageKind::Platform, title, lead).child(
            div().class("wrap").child(
                nav()
                    .class("jump")
                    .attr("data-reveal", "")
                    .style("--d:160ms")
                    .attr("aria-label", ctx.t(L("Sections", "Sections", "Secciones")))
                    .children(GROUPS.iter().enumerate().map(|(i, group)| {
                        a().href(format!("#{}", group.id))
                            .child(span().class("jump__num").text(format!("0{}", i + 1)))
                            .child(span().text(ctx.t(group.title)))
                            .child(small().text(group.modules.len().to_string()))
                    })),
            ),
        ),
    );
    for (g, group) in GROUPS.iter().enumerate() {
        content = content.child(
            section().class("section").id(group.id).child(
                div()
                    .class("wrap")
                    .child(head(
                        ["01", "02", "03", "04", "05", "06"][g],
                        ctx.t(group.title),
                        ctx.t(group.lead),
                        "",
                    ))
                    .child(div().class("grid grid--2").children(
                        group.modules.iter().enumerate().map(|(i, module)| {
                            article()
                                .class("module spot")
                                .id(module.id)
                                .attr("data-reveal", "")
                                .style(format!("--d:{}ms", (i % 2) * 90))
                                .child(
                                    div()
                                        .class("module__top")
                                        .child(
                                            span().class("module__icon").child(icon(module.icon)),
                                        )
                                        .child(
                                            h3().child(small().text("RUNIX"))
                                                .child(span().text(module.name)),
                                        ),
                                )
                                .child(p().class("module__tag").text(ctx.t(module.tagline)))
                                .child(ul().class("module__items").children(
                                    module.items.iter().map(|item| {
                                        li().child(icon("check")).child(span().text(ctx.t(*item)))
                                    }),
                                ))
                        }),
                    )),
            ),
        );
    }
    content = content.child(cta(ctx));
    layout(ctx, &format!("{title} — RUNIX"), lead, content)
}

// ----- Architecture ---------------------------------------------------------------------

/// A layer of the services diagram: a label and its services.
fn layer(label: &'static str, services: &[(&'static str, &'static str)], index: usize) -> Element {
    div()
        .class("arch__layer")
        .attr("data-reveal", "")
        .style(format!("--d:{}ms;--i:{index}", index * 70))
        .child(span().class("arch__label").text(label))
        .child(
            div()
                .class("arch__nodes")
                .children(services.iter().map(|(name, kind)| {
                    span()
                        .class("arch__node")
                        .child(icon(kind))
                        .child(span().text(*name))
                })),
        )
}

/// The animated link between two layers.
fn layer_link() -> Element {
    div()
        .class("arch__link")
        .attr("aria-hidden", "true")
        .children([span(), span(), span()])
}

pub fn architecture(ctx: &Ctx<'_>) -> Page {
    let title = ctx.t(L(
        "100% Rust, from the engine to the browser",
        "100 % Rust, du moteur au navigateur",
        "100 % Rust, del motor al navegador",
    ));
    let lead = ctx.t(L(
        "The engine, the backend, the CLI, the runners and the web interface are written in Rust. The tools your jobs run, the databases and the operating systems stay what they are.",
        "Le moteur, le backend, le CLI, les runners et l'interface web sont écrits en Rust. Les outils exécutés par vos jobs, les bases de données et les systèmes d'exploitation restent ce qu'ils sont.",
        "El motor, el backend, la CLI, los runners y la interfaz web están escritos en Rust. Las herramientas que ejecutan tus jobs, las bases de datos y los sistemas operativos siguen siendo lo que son.",
    ));
    let t = |text: L| ctx.t(text);

    let services = section().class("section").id("services").child(
        div()
            .class("wrap")
            .child(head(
                "01",
                t(L("Services", "Services", "Servicios")),
                t(L(
                    "A distributed, modular architecture",
                    "Une architecture distribuée et modulaire",
                    "Una arquitectura distribuida y modular",
                )),
                t(L(
                    "Every request enters through the API. The engine plans, the scheduler places, the runners execute.",
                    "Chaque requête entre par l'API. Le moteur planifie, le scheduler place, les runners exécutent.",
                    "Cada petición entra por la API. El motor planifica, el scheduler ubica, los runners ejecutan.",
                )),
            ))
            .child(
                div()
                    .class("arch")
                    .child(layer(
                        t(L("Entry points", "Points d'entrée", "Puntos de entrada")),
                        &[
                            ("RUNIX Web · WASM", "dashboard"),
                            ("RUNIX CLI", "terminal"),
                            ("Git webhooks", "git"),
                        ],
                        0,
                    ))
                    .child(layer_link())
                    .child(layer("API", &[("RUNIX API · Axum", "api")], 1))
                    .child(layer_link())
                    .child(layer(
                        t(L("Core", "Cœur", "Núcleo")),
                        &[
                            ("Pipeline Engine", "engine"),
                            ("Security Engine", "security"),
                            ("Artifact Manager", "artifacts"),
                            ("Registry", "registry"),
                            ("Deployment Engine", "deploy"),
                        ],
                        2,
                    ))
                    .child(layer_link())
                    .child(layer(
                        t(L("Orchestration", "Orchestration", "Orquestación")),
                        &[
                            ("Scheduler", "scheduler"),
                            ("Event System", "observability"),
                            ("Notifications", "bell"),
                        ],
                        3,
                    ))
                    .child(layer_link())
                    .child(layer(
                        t(L(
                            "Execution engines",
                            "Moteurs d'exécution",
                            "Motores de ejecución",
                        )),
                        &[
                            ("Linux Docker Engine", "runner"),
                            ("Mac Native Runner", "deploy"),
                            ("Apple Simulation Engine", "layers"),
                            ("Windows Runner", "runner"),
                        ],
                        4,
                    ))
                    .child(layer_link())
                    .child(layer(
                        t(L("Data", "Données", "Datos")),
                        &[
                            ("PostgreSQL", "layers"),
                            ("Object Storage", "registry"),
                            ("Cache", "cache"),
                        ],
                        5,
                    )),
            ),
    );

    let stack = section().class("section").id("stack").child(
        div()
            .class("wrap")
            .child(head(
                "02",
                t(L("Stack", "Stack", "Stack")),
                t(L("The proposed stack", "La stack proposée", "El stack propuesto")),
                t(L(
                    "Every crate, API and sandbox mechanism will be verified when it is implemented: some security functions rely on the system interfaces of each OS, not on pure Rust.",
                    "Chaque crate, API et mécanisme de sandbox sera vérifié au moment de l'implémentation : certaines fonctions de sécurité reposent sur les interfaces système de chaque OS, pas sur du Rust pur.",
                    "Cada crate, API y mecanismo de sandbox se verificará al implementarlo: algunas funciones de seguridad dependen de las interfaces del sistema de cada SO, no de Rust puro.",
                )),
            ))
            .child(dl().class("stack").children(STACK.iter().enumerate().map(|(i, (what, tech))| {
                div()
                    .class("stack__row")
                    .attr("data-reveal", "")
                    .style(format!("--d:{}ms", (i % 4) * 50))
                    .child(dt().text(t(*what)))
                    .child(dd().text(*tech))
            }))),
    );

    let tree = section().class("section").id("monorepo").child(
        div()
            .class("wrap split")
            .child(
                div()
                    .child(head(
                        "03",
                        same_static("Monorepo"),
                        t(L(
                            "One Rust monorepo, many binaries",
                            "Un monorepo Rust, plusieurs binaires",
                            "Un monorepo Rust, varios binarios",
                        )),
                        t(L(
                            "A monorepo does not mean one binary: each component keeps its own binary and its own interfaces.",
                            "Un monorepo ne veut pas dire un seul binaire : chaque composant garde son binaire et ses interfaces.",
                            "Un monorepo no significa un solo binario: cada componente conserva su binario y sus interfaces.",
                        )),
                    ))
                    .child(
                        div()
                            .class("modes")
                            .child(
                                div()
                                    .class("card spot")
                                    .attr("data-reveal", "")
                                    .child(h3().text("Single-node"))
                                    .child(p().text(t(L(
                                        "A simple installation to start.",
                                        "Une installation simple pour commencer.",
                                        "Una instalación sencilla para empezar.",
                                    ))))
                                    .child(chips("", SINGLE_NODE.map(|item| ctx.t(item)))),
                            )
                            .child(
                                div()
                                    .class("card spot")
                                    .attr("data-reveal", "")
                                    .style("--d:90ms")
                                    .child(h3().text("Multi-node"))
                                    .child(p().text(t(L(
                                        "For large infrastructures.",
                                        "Pour les grandes infrastructures.",
                                        "Para grandes infraestructuras.",
                                    ))))
                                    .child(chips("", MULTI_NODE)),
                            ),
                    ),
            )
            .child(
                div()
                    .class("window tree")
                    .attr("data-reveal", "right")
                    .child(
                        div()
                            .class("window__bar")
                            .child(span())
                            .child(span())
                            .child(span())
                            .child(em().text("runix/")),
                    )
                    .child(
                        ul().class("tree__list")
                            .child(li().class("tree__file").text("Cargo.toml"))
                            .child(li().class("tree__file").text("rust-toolchain.toml"))
                            .child(li().class("tree__dir").text("crates/"))
                            .children(CRATES.iter().enumerate().map(|(i, name)| {
                                li().class("tree__crate")
                                    .style(format!("--i:{i}"))
                                    .text(format!("{name}/"))
                            }))
                            .children(
                                ["docs/", "migrations/", "tests/", "examples/", "packaging/"]
                                    .map(|dir| li().class("tree__dir").text(dir)),
                            ),
                    ),
            ),
    );

    let content = main()
        .class("page")
        .child(page_hero(ctx, PageKind::Architecture, title, lead))
        .child(services)
        .child(stack)
        .child(tree)
        .child(principles(ctx))
        .child(cta(ctx));
    layout(ctx, &format!("{title} — RUNIX"), lead, content)
}

fn same_static(text: &'static str) -> &'static str {
    text
}

// ----- Roadmap --------------------------------------------------------------------------

pub fn roadmap(ctx: &Ctx<'_>) -> Page {
    let title = ctx.t(L(
        "Twenty phases, built block by block",
        "Vingt phases, bâties bloc par bloc",
        "Veinte fases, construidas bloque a bloque",
    ));
    let lead = ctx.t(L(
        "RUNIX does not ship a hundred features at once. Each phase is a block that can be verified before the next one starts: all twenty are under way, the last eight to make it ready for production.",
        "RUNIX ne livre pas cent fonctionnalités d'un coup. Chaque phase est un bloc vérifiable avant de commencer le suivant : les vingt sont en cours, les huit dernières pour la rendre prête pour la production.",
        "RUNIX no entrega cien funciones de golpe. Cada fase es un bloque verificable antes de empezar el siguiente: las veinte están en curso, las ocho últimas para dejarla lista para producción.",
    ));
    let phases = ROADMAP.iter().enumerate().map(|(i, phase)| {
        // Each phase is under way: none is said to be finished.
        li().class("phase is-current")
            .attr("data-reveal", if i % 2 == 0 { "left" } else { "right" })
            .child(span().class("phase__dot").attr("aria-hidden", "true"))
            .child(
                div()
                    .class("phase__card spot")
                    .child(span().class("phase__num").text(format!("{:02}", i + 1)))
                    .child(h2().text(ctx.t(phase.title)))
                    .child(chips("", phase.items.iter().map(|item| ctx.t(*item)))),
            )
            .child(
                p().class("badge phase__now")
                    .child(span().class("badge__dot"))
                    .child(span().text(ctx.t(L("In progress", "En cours", "En curso")))),
            )
    });
    let content = main()
        .class("page")
        .child(page_hero(ctx, PageKind::Roadmap, title, lead))
        .child(
            section().class("section").id("phases").child(
                div()
                    .class("wrap")
                    .child(head(
                        "01",
                        ctx.t(L("Twelve phases", "Douze phases", "Doce fases")),
                        ctx.t(L(
                            "The platform, block by block",
                            "La plateforme, bloc par bloc",
                            "La plataforma, bloque a bloque",
                        )),
                        "",
                    ))
                    .child(
                        ol().class("timeline")
                            .attr("data-track", "")
                            .child(li().class("timeline__line").attr("aria-hidden", "true"))
                            .children(phases),
                    ),
            ),
        )
        .child(runix_two(ctx))
        .child(zero_budget_plan(ctx))
        .child(mac_priorities(ctx))
        .child(cta(ctx));
    layout(ctx, &format!("{title} — RUNIX"), lead, content)
}

/// The thirty steps of the plan without a budget, with a filter by kind made of radio
/// buttons and CSS (`:has`): it works without any script.
fn zero_budget_plan(ctx: &Ctx<'_>) -> Element {
    use super::lab_content::{Kind, PLAN};
    let t = |text: L| ctx.t(text);
    let all = t(L("All", "Tout", "Todo"));
    let mut filters = div()
        .class("planf__filters")
        .attr("role", "radiogroup")
        .attr(
            "aria-label",
            t(L(
                "Filter the steps",
                "Filtrer les étapes",
                "Filtrar los pasos",
            )),
        )
        .child(
            input()
                .attr("type", "radio")
                .attr("name", "plan-filter")
                .id("pf-all")
                .attr("checked", ""),
        )
        .child(
            label()
                .attr("for", "pf-all")
                .child(span().text(all))
                .child(small().text(PLAN.len().to_string())),
        );
    for kind in [Kind::Real, Kind::Docker, Kind::Simulated, Kind::Mixed] {
        let count = PLAN.iter().filter(|(_, k)| *k == kind).count();
        let id = format!("pf-{}", kind.key());
        filters = filters
            .child(
                input()
                    .attr("type", "radio")
                    .attr("name", "plan-filter")
                    .id(id.clone()),
            )
            .child(
                label()
                    .attr("for", id)
                    .attr("data-kind", kind.key())
                    .child(span().text(t(kind.label())))
                    .child(small().text(count.to_string())),
            );
    }
    section().class("section section--alt").id("zero-budget").child(
        div()
            .class("wrap")
            .child(head(
                "03",
                t(L("Zero-budget plan", "Plan à zéro budget", "Plan de presupuesto cero")),
                t(L(
                    "Thirty steps, each one testable on one computer",
                    "Trente étapes, toutes testables sur un seul ordinateur",
                    "Treinta pasos, todos comprobables en un solo ordenador",
                )),
                t(L(
                    "How the twelve phases are built without a fleet of machines: what really runs, what runs in Docker, and the little that is simulated.",
                    "Comment les douze phases se construisent sans parc de machines : ce qui tourne réellement, ce qui tourne dans Docker, et le peu qui est simulé.",
                    "Cómo se construyen las doce fases sin un parque de máquinas: lo que se ejecuta de verdad, lo que corre en Docker, y lo poco que se simula.",
                )),
            ))
            .child(
                div()
                    .class("planf")
                    .attr("data-reveal", "")
                    .child(filters)
                    .child(ol().class("plan").children(PLAN.iter().enumerate().map(
                        |(i, (name, kind))| {
                            li().attr("data-kind", kind.key())
                                .style(format!("--i:{}", i % 10))
                                .child(span().class("plan__num").text(format!("{:02}", i + 1)))
                                .child(strong().text(t(*name)))
                                .child(super::lab::kind_badge(ctx, *kind))
                        },
                    ))),
            ),
    )
}

/// RUNIX 2.0: phases 13 to 20, from a platform rich in features to one ready for
/// production, then the tests it passes before it is called so.
fn runix_two(ctx: &Ctx<'_>) -> Element {
    use super::content::{PRODUCTION_TESTS, ROADMAP_NEXT};
    let t = |text: L| ctx.t(text);
    let phases = ROADMAP_NEXT.iter().enumerate().map(|(i, phase)| {
        let mut card = div()
            .class("phase__card spot")
            .child(span().class("phase__num").text(format!("{:02}", i + 13)))
            .child(h2().text(t(phase.title)));
        if let Some(goal) = phase.goal {
            card = card.child(p().class("phase__goal").text(t(goal)));
        }
        card = card.child(chips("", phase.items.iter().map(|item| t(*item))));
        if let Some(check) = phase.check {
            card = card.child(p().class("phase__check").text(t(check)));
        }
        li().class(if phase.started {
            "phase is-current"
        } else {
            "phase"
        })
        .attr("data-reveal", if i % 2 == 0 { "left" } else { "right" })
        .child(span().class("phase__dot").attr("aria-hidden", "true"))
        .child(card)
        .child(p().class("badge phase__now").child(span().text(format!(
            "{} · {}",
            if phase.started {
                t(L("In progress", "En cours", "En curso"))
            } else {
                t(L("Planned", "Prévue", "Prevista"))
            },
            phase.priority
        ))))
    });
    section().class("section").id("runix-2").child(
        div()
            .class("wrap")
            .child(head(
                "02",
                "RUNIX 2.0",
                t(L(
                    "Reliability, security and distributed execution",
                    "Fiabilité, sécurité et exécution distribuée",
                    "Fiabilidad, seguridad y ejecución distribuida",
                )),
                t(L(
                    "From a platform rich in features to a CI/CD platform that holds in production. The twelve phases stay its architecture, and nothing built is removed; phases 13 to 20 consolidate it, in this order: 100 % Rust, on one computer and Docker first, then Linux machines and native Macs.",
                    "D'une plateforme riche en fonctionnalités à une plateforme CI/CD qui tient en production. Les douze phases restent son architecture, et rien de ce qui est construit n'est retiré ; les phases 13 à 20 la consolident, dans cet ordre : 100 % Rust, sur un ordinateur et Docker d'abord, puis des machines Linux et des Mac natifs.",
                    "De una plataforma rica en funciones a una plataforma CI/CD que aguanta en producción. Las doce fases siguen siendo su arquitectura, y nada de lo construido se retira; las fases 13 a 20 la consolidan, en este orden: 100 % Rust, en un ordenador y Docker primero, luego máquinas Linux y Mac nativos.",
                )),
            ))
            .child(
                ol().class("timeline")
                    .attr("data-track", "")
                    .child(li().class("timeline__line").attr("aria-hidden", "true"))
                    .children(phases),
            )
            .child(
                h2().class("plan__title")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "Before it is called ready for production",
                        "Avant de la dire prête pour la production",
                        "Antes de llamarla lista para producción",
                    ))),
            )
            .child(ol().class("plan plan--tests").children(PRODUCTION_TESTS.iter().enumerate().map(
                |(i, (domain, test))| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 3) * 50))
                        .child(span().class("plan__num").text(t(*domain)))
                        .child(strong().text(t(*test)))
                },
            )))
            .child(p().class("plan__note").attr("data-reveal", "").text(t(L(
                "And a CI of its own that builds and tests RUNIX itself on every environment available.",
                "Et une CI interne qui compile et teste RUNIX lui-même sur les environnements disponibles.",
                "Y una CI propia que compila y prueba RUNIX en todos los entornos disponibles.",
            )))),
    )
}

/// The Mac agent is built from the first phases, not added at the end.
fn mac_priorities(ctx: &Ctx<'_>) -> Element {
    use super::mac_content::PRIORITIES;
    let t = |text: L| ctx.t(text);
    section().class("section").id("mac-first").child(
        div()
            .class("wrap")
            .child(head(
                "04",
                "Mac Native Runner",
                t(L(
                    "The Mac agent, from the first phases",
                    "L'agent Mac, dès les premières phases",
                    "El agente Mac, desde las primeras fases",
                )),
                t(L(
                    "Real Apple builds run on your own Mac through a native agent: it is an official part of RUNIX from the start, not a feature added at the end.",
                    "Les vrais builds Apple tournent sur votre propre Mac par un agent natif : c'est un composant officiel de RUNIX dès le départ, pas une fonctionnalité ajoutée à la fin.",
                    "Los builds reales de Apple corren en tu propio Mac mediante un agente nativo: es un componente oficial de RUNIX desde el principio, no una función añadida al final.",
                )),
            ))
            .child(ol().class("plan").children(PRIORITIES.iter().enumerate().map(
                |(i, (name, when))| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 3) * 50))
                        .child(span().class("plan__num").text(format!("{:02}", i + 1)))
                        .child(strong().text(t(*name)))
                        .child(
                            span()
                                .class("kind")
                                .attr("data-kind", when.key())
                                .text(t(when.label())),
                        )
                },
            )))
            .child(
                div()
                    .class("more more--actions")
                    .attr("data-reveal", "")
                    .child(button_link(
                        ctx.page(PageKind::Mac).href(),
                        "btn--primary",
                        vec![
                            span().text("Mac Native Runner").into(),
                            icon("arrow").into(),
                        ],
                    ))
                    .child(button_link(
                        ctx.page(PageKind::Lab).href(),
                        "btn--ghost",
                        vec![span().text("RUNIX LAB").into(), icon("arrow").into()],
                    )),
            ),
    )
}

// ----- Not found, language picker -------------------------------------------------------

pub fn not_found(ctx: &Ctx<'_>) -> Page {
    let title = ctx.t(L(
        "This job was never scheduled",
        "Ce job n'a jamais été planifié",
        "Este job nunca se planificó",
    ));
    let text = ctx.t(L(
        "The page you are looking for does not exist, or has moved. The pipeline goes on.",
        "La page que vous cherchez n'existe pas, ou a été déplacée. Le pipeline continue.",
        "La página que buscas no existe, o se ha movido. El pipeline continúa.",
    ));
    let content = main()
        .class("nf")
        .child(div().class("phero__grid").attr("aria-hidden", "true"))
        .child(
            div()
                .class("wrap")
                .child(
                    p().class("nf__code").attr("aria-hidden", "true").children(
                        "404"
                            .chars()
                            .enumerate()
                            .map(|(i, c)| span().style(format!("--i:{i}")).text(c.to_string())),
                    ),
                )
                .child(
                    p().class("sim__logs nf__log").child(
                        span()
                            .attr("data-kind", "err")
                            .text("exit code 404 · job skipped"),
                    ),
                )
                .child(h1().class("phero__title").text(title))
                .child(p().class("lead").text(text))
                .child(
                    div()
                        .class("cta__actions")
                        .child(button_link(
                            ctx.page(PageKind::Home).href(),
                            "btn--primary btn--lg",
                            vec![
                                span()
                                    .text(ctx.t(L(
                                        "Back to the overview",
                                        "Retour à la présentation",
                                        "Volver a la presentación",
                                    )))
                                    .into(),
                                icon("arrow").into(),
                            ],
                        ))
                        .child(button_link(
                            ctx.page(PageKind::Platform).href(),
                            "btn--ghost btn--lg",
                            vec![span().text(ctx.t(page_label(PageKind::Platform))).into()],
                        )),
                ),
        );
    layout(ctx, &format!("404 — {title}"), text, content).status(404)
}

/// A JavaScript string literal that cannot close the `<script>` element.
fn js_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '<' => out.push_str("\\u003c"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What a static host needs at the root and for an unknown address: the page goes to
/// `/{lang}/{target}` by itself, for the language of the address (`/fr/…` on an unknown
/// page), else the one chosen at the last visit, else the browser's, else English. This
/// handful of lines is the only script of the site that is not compiled from Rust: it
/// must run before any bundle is known. Without scripts, a `<meta>` sends to English.
fn language_redirect(target: &str) -> String {
    let codes: Vec<String> = Lang::ALL.iter().map(|l| js_string(l.code())).collect();
    format!(
        concat!(
            "<script>(function(){{var b={base},L=[{codes}],c=null;",
            "var s=location.pathname.slice(b.length).split('/').filter(Boolean)[0];",
            "if(L.indexOf(s)>=0)c=s;",
            "try{{var m=localStorage.getItem('runix-lang');if(!c&&L.indexOf(m)>=0)c=m}}catch(e){{}}",
            "var l=navigator.languages||[navigator.language||''];",
            "for(var i=0;i<l.length&&!c;i++){{var x=String(l[i]).slice(0,2).toLowerCase();",
            "if(L.indexOf(x)>=0)c=x}}",
            "location.replace(b+'/'+(c||'en')+'/'+{target}+location.search+location.hash)}})()</script>",
            r#"<noscript><meta http-equiv="refresh" content="0; url={fallback}"/></noscript>"#,
        ),
        base = js_string(base()),
        codes = codes.join(","),
        target = js_string(target),
        fallback = link(&format!("/en/{target}")),
    )
}

/// The page a static host serves at the root (`target` empty) and for an unknown address
/// (`target` = `404/`): it goes to the visitor's language by itself and links every
/// language for the others.
pub fn language_picker(site: &Site, origin: &str, target: &str) -> Page {
    let ctx = Ctx {
        site,
        route: Route::new(Lang::En, PageKind::NotFound),
        origin: origin.to_owned(),
    };
    let content = main()
        .class("nf")
        .child(div().class("phero__grid").attr("aria-hidden", "true"))
        .child(
            div()
                .class("wrap")
                .child(h1().class("phero__title").text("RUNIX"))
                .child(p().class("lead").text("BUILD. TEST. SHIP."))
                .child(div().class("cta__actions").children(Lang::ALL.map(|l| {
                    button_link(
                        link(&format!("/{}/{target}", l.code())),
                        "btn--ghost btn--lg",
                        vec![span().text(l.name()).into(), icon("arrow").into()],
                    )
                    .attr("hreflang", l.code())
                    .attr("lang", l.code())
                }))),
        );
    layout(
        &ctx,
        "RUNIX — BUILD. TEST. SHIP.",
        "RUNIX: the Rust-native CI/CD platform.",
        content,
    )
    .head(language_redirect(target))
}

/// The page of a route.
pub fn render(ctx: &Ctx<'_>) -> Page {
    match ctx.route.page {
        PageKind::Home => super::home::home(ctx),
        PageKind::Platform => platform(ctx),
        PageKind::Lab => super::lab::lab(ctx),
        PageKind::Apple => super::apple::apple(ctx),
        PageKind::Mac => super::mac::mac(ctx),
        PageKind::Architecture => architecture(ctx),
        PageKind::Roadmap => roadmap(ctx),
        PageKind::Legal => super::legal::legal(ctx),
        PageKind::Offline => super::legal::offline(ctx),
        PageKind::NotFound => not_found(ctx),
    }
}
