//! The home page: the whole presentation of RUNIX, section after section.

use paquets::prelude::*;

use super::content::{
    BRICKS, CACHE_LINES, CACHE_POINTS, COMMITMENTS, ENGINE_POINTS, POLICIES, POSITIONING,
    PREVIEW_STEPS, ROADMAP, RUNNER_TARGETS, SANDBOX_LAYERS, SANDBOX_POINTS, SCHEDULER_CRITERIA,
    SECURITY_CHECKS, SIGNATURES, STRATEGIES, TRIGGERS, WORKFLOW_WORDS,
};
use super::pages::{Ctx, button_link, checks, chips, cta, head, layout, marquee};
use crate::i18n::L;
use crate::icons::icon;
use crate::islands::{self, REPO, page_label};
use crate::routes::Page as PageKind;

pub fn home(ctx: &Ctx<'_>) -> Page {
    let description = ctx.t(L(
        "RUNIX is a complete CI/CD platform, 100% Rust: pipelines, autonomous runners, sandboxing, smart cache, security, registry and deployment. An independent alternative to GitHub Actions and GitLab CI.",
        "RUNIX est une plateforme CI/CD complète, 100 % Rust : pipelines, runners autonomes, sandbox, cache intelligent, sécurité, registre et déploiement. Une alternative indépendante à GitHub Actions et GitLab CI.",
        "RUNIX es una plataforma CI/CD completa, 100 % Rust: pipelines, runners autónomos, sandbox, caché inteligente, seguridad, registro y despliegue. Una alternativa independiente a GitHub Actions y GitLab CI.",
    ));
    let title = ctx.t(L(
        "RUNIX — BUILD. TEST. SHIP. The Rust-native CI/CD platform",
        "RUNIX — BUILD. TEST. SHIP. La plateforme CI/CD 100 % Rust",
        "RUNIX — BUILD. TEST. SHIP. La plataforma CI/CD 100 % Rust",
    ));
    let content = html::main()
        .class("home")
        .child(hero(ctx))
        .child(
            div()
                .class("bands")
                .attr("aria-hidden", "true")
                .child(marquee(&TRIGGERS, false))
                .child(marquee(&WORKFLOW_WORDS, true)),
        )
        .child(vision(ctx))
        .child(bricks(ctx))
        .child(engine(ctx))
        .child(workflows(ctx))
        .child(runners(ctx))
        .child(sandbox(ctx))
        .child(cache(ctx))
        .child(security(ctx))
        .child(signature(ctx))
        .child(cli(ctx))
        .child(deploy(ctx))
        .child(lab(ctx))
        .child(commitments(ctx))
        .child(roadmap(ctx))
        .child(cta(ctx));
    layout(ctx, title, description, content)
}

// ----- Hero -----------------------------------------------------------------------------

/// Each letter rises in turn (CSS); `offset` chains the words.
fn split(word: &'static str, offset: usize, class: &'static str) -> Element {
    span()
        .class("word")
        .class(class)
        .children(word.chars().enumerate().map(|(i, c)| {
            span()
                .class("ch")
                .style(format!("--i:{}", offset + i))
                .text(c.to_string())
        }))
}

/// A small pipeline that runs forever, drawn in SVG and animated without any script:
/// the edges carry packets (SMIL), the nodes go from queued to running to passed (CSS).
fn hero_dag() -> String {
    const NODES: [(&str, u32, u32, u8); 7] = [
        ("commit", 6, 110, 0),
        ("fmt", 100, 30, 1),
        ("test", 100, 110, 1),
        ("scan", 100, 190, 1),
        ("build", 194, 70, 2),
        ("sbom", 194, 150, 2),
        ("ship", 282, 110, 3),
    ];
    // Path, then when its packet travels (start and end, as fractions of the cycle).
    const EDGES: [(&str, &str, &str); 9] = [
        ("M80 125C90 125 90 45 100 45", "0.06", "0.18"),
        ("M80 125L100 125", "0.06", "0.18"),
        ("M80 125C90 125 90 205 100 205", "0.06", "0.18"),
        ("M174 45C184 45 184 85 194 85", "0.40", "0.52"),
        ("M174 125C184 125 184 85 194 85", "0.40", "0.52"),
        ("M174 125C184 125 184 165 194 165", "0.40", "0.52"),
        ("M174 205C184 205 184 165 194 165", "0.40", "0.52"),
        ("M268 85C276 85 274 125 282 125", "0.70", "0.80"),
        ("M268 165C276 165 274 125 282 125", "0.70", "0.80"),
    ];
    let mut svg = String::from(
        r#"<svg class="dag" viewBox="0 0 360 250" fill="none" role="img" aria-label="commit → fmt, test, scan → build, sbom → ship">"#,
    );
    for (i, (d, from, to)) in EDGES.iter().enumerate() {
        let stage = match i {
            0..=2 => 0,
            3..=6 => 1,
            _ => 2,
        };
        svg.push_str(&format!(
            r#"<path class="dag__edge dag__edge--s{stage}" d="{d}"/><circle class="dag__packet" r="3"><animateMotion dur="6s" repeatCount="indefinite" calcMode="linear" keyPoints="0;0;1;1" keyTimes="0;{from};{to};1" path="{d}"/><animate attributeName="opacity" dur="6s" repeatCount="indefinite" calcMode="discrete" values="0;1;0" keyTimes="0;{from};{to}"/></circle>"#
        ));
    }
    for (name, x, y, column) in NODES {
        svg.push_str(&format!(
            r#"<g class="dag__node dag__node--c{column}" transform="translate({x} {y})"><rect width="74" height="30" rx="9"/><circle cx="14" cy="15" r="3.6"/><text x="25" y="19.5">{name}</text></g>"#
        ));
    }
    svg.push_str("</svg>");
    svg
}

fn hero(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    let stats: [(&str, &str, &str); 4] = [
        ("100", "%", "Rust"),
        ("29", "", t(L("modules", "modules", "módulos"))),
        ("29", "", "crates"),
        ("12", "", t(L("phases", "phases", "fases"))),
    ];
    section()
        .class("hero")
        .child(
            canvas()
                .class("hero__flow")
                .attr("data-flow", "")
                .attr("aria-hidden", "true"),
        )
        .child(div().class("hero__grid").attr("aria-hidden", "true"))
        .child(div().class("hero__glow").attr("aria-hidden", "true"))
        .child(
            div()
                .class("wrap hero__in")
                .child(
                    div()
                        .class("hero__copy")
                        .child(
                            p().class("badge hero__badge")
                                .child(span().class("badge__dot"))
                                .child(span().text(t(L(
                                    "CI/CD & software delivery platform · 100% Rust",
                                    "Plateforme CI/CD et de livraison logicielle · 100 % Rust",
                                    "Plataforma CI/CD y de entrega de software · 100 % Rust",
                                )))),
                        )
                        .child(
                            h1().class("hero__title")
                                .attr("aria-label", "BUILD. TEST. SHIP.")
                                .child(split("BUILD.", 0, "word--a"))
                                .child(split("TEST.", 6, "word--b"))
                                .child(split("SHIP.", 11, "word--c")),
                        )
                        .child(p().class("hero__tag").text("The Rust-native delivery engine."))
                        .child(p().class("hero__lead").text(t(L(
                            "RUNIX automates the whole life of your software: from the commit to the build, the tests, the security checks, the artifacts and the deployment. An independent alternative to GitHub Actions and GitLab CI, with an engine written entirely in Rust.",
                            "RUNIX automatise tout le cycle de vie de votre logiciel : du commit à la compilation, aux tests, à la sécurité, aux artefacts et au déploiement. Une alternative indépendante à GitHub Actions et GitLab CI, avec un moteur entièrement écrit en Rust.",
                            "RUNIX automatiza todo el ciclo de vida de tu software: del commit a la compilación, los tests, la seguridad, los artefactos y el despliegue. Una alternativa independiente a GitHub Actions y GitLab CI, con un motor escrito íntegramente en Rust.",
                        ))))
                        .child(
                            div()
                                .class("hero__cta")
                                .child(button_link(
                                    ctx.page(PageKind::Platform).href(),
                                    "btn--primary btn--lg",
                                    vec![
                                        span()
                                            .text(t(L(
                                                "Explore the platform",
                                                "Explorer la plateforme",
                                                "Explorar la plataforma",
                                            )))
                                            .into(),
                                        icon("arrow").into(),
                                    ],
                                ))
                                .child(button_link(
                                    ctx.page(PageKind::Home).anchor("engine"),
                                    "btn--ghost btn--lg",
                                    vec![
                                        icon("play").into(),
                                        span()
                                            .text(t(L(
                                                "Run a pipeline",
                                                "Lancer un pipeline",
                                                "Ejecutar un pipeline",
                                            )))
                                            .into(),
                                    ],
                                )),
                        ),
                )
                .child(
                    div()
                        .class("hero__visual")
                        .attr("data-speed", "0.06")
                        .child(
                            div()
                                .class("hero__panel")
                                .child(
                                    div()
                                        .class("window__bar")
                                        .child(span())
                                        .child(span())
                                        .child(span())
                                        .child(em().text("pipeline · main")),
                                )
                                .child(div().class("hero__dag").html(hero_dag())),
                        ),
                )
                .child(ul().class("stats").children(stats.iter().enumerate().map(
                    |(i, (value, unit, label))| {
                        li().style(format!("--i:{i}"))
                            .child(
                                strong()
                                    .child(
                                        span()
                                            .attr("data-reveal", "")
                                            .attr("data-count", *value)
                                            .text(*value),
                                    )
                                    .child(span().text(*unit)),
                            )
                            .child(span().text(*label))
                    },
                ))),
        )
}

// ----- Vision ---------------------------------------------------------------------------

fn vision(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    let steps = [
        same("commit"),
        L("build", "compilation", "compilación"),
        same("tests"),
        L("security", "sécurité", "seguridad"),
        L("artifacts", "artefacts", "artefactos"),
        L("deployment", "déploiement", "despliegue"),
    ];
    section().class("section").id("vision").child(
        div()
            .class("wrap")
            .child(head(
                "01",
                t(L("Vision", "Vision", "Visión")),
                t(L(
                    "Not just a CI: an operating system for software delivery",
                    "Pas une simple CI : un système d'exploitation pour la livraison logicielle",
                    "No una simple CI: un sistema operativo para la entrega de software",
                )),
                t(L(
                    "A distributed architecture, autonomous runners and a professional interface, built as a real platform, not as a small build tool.",
                    "Une architecture distribuée, des runners autonomes et une interface professionnelle, pensés comme une véritable plateforme, pas comme un petit outil de compilation.",
                    "Una arquitectura distribuida, runners autónomos y una interfaz profesional, pensados como una verdadera plataforma, no como una pequeña herramienta de compilación.",
                )),
            ))
            .child(
                ol().class("flowline")
                    .attr("data-reveal", "")
                    .children(steps.iter().enumerate().map(|(i, step)| {
                        li().style(format!("--i:{i}"))
                            .child(span().class("flowline__dot"))
                            .child(span().text(t(*step)))
                    })),
            )
            .child(dl().class("facts").children(POSITIONING.iter().enumerate().map(
                |(i, (label, value))| {
                    div()
                        .class("facts__row")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 2) * 70))
                        .child(dt().text(t(*label)))
                        .child(dd().text(t(*value)))
                },
            ))),
    )
}

const fn same(text: &'static str) -> L {
    crate::i18n::same(text)
}

// ----- The five bricks ------------------------------------------------------------------

fn bricks(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section().class("section").id("bricks").child(
        div()
            .class("wrap")
            .child(head(
                "02",
                t(L(
                    "Building blocks",
                    "Les grandes briques",
                    "Los grandes bloques",
                )),
                t(L(
                    "Five bricks, one platform",
                    "Cinq briques, une plateforme",
                    "Cinco bloques, una plataforma",
                )),
                "",
            ))
            .child(
                div()
                    .class("grid grid--bricks")
                    .children(BRICKS.iter().enumerate().map(|(i, brick)| {
                        article()
                            .class("card brick spot")
                            .attr("data-reveal", "")
                            .style(format!("--d:{}ms;--i:{i}", i * 70))
                            .child(span().class("brick__icon").child(icon(brick.icon)))
                            .child(
                                h3().child(small().text("RUNIX"))
                                    .child(span().text(brick.name)),
                            )
                            .child(p().text(t(brick.text)))
                    })),
            )
            .child(
                p().class("more").attr("data-reveal", "").child(
                    a().class("link")
                        .href(ctx.page(PageKind::Platform).href())
                        .child(span().text(t(L(
                            "See the twenty-nine modules",
                            "Voir les vingt-neuf modules",
                            "Ver los veintinueve módulos",
                        ))))
                        .child(icon("arrow")),
                ),
            ),
    )
}

// ----- Pipeline engine ------------------------------------------------------------------

fn engine(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section().class("section section--alt").id("engine").child(
        div()
            .class("wrap")
            .child(head(
                "03",
                same("Pipeline Engine").get(ctx.lang()),
                t(L(
                    "A pipeline is a graph. Watch one run.",
                    "Un pipeline est un graphe. Regardez-en un tourner.",
                    "Un pipeline es un grafo. Míralo ejecutarse.",
                )),
                t(L(
                    "Ten jobs, six stages. Jobs of a stage run in parallel, a failure blocks what depends on it, and the deployment waits for an approval. Try it: this demo runs in your browser, compiled from Rust to WebAssembly.",
                    "Dix jobs, six étapes. Les jobs d'une étape tournent en parallèle, un échec bloque ce qui en dépend, et le déploiement attend une approbation. Essayez : cette démo tourne dans votre navigateur, compilée de Rust vers WebAssembly.",
                    "Diez jobs, seis etapas. Los jobs de una etapa corren en paralelo, un fallo bloquea lo que depende de él, y el despliegue espera una aprobación. Pruébalo: esta demo corre en tu navegador, compilada de Rust a WebAssembly.",
                )),
            ))
            .child(
                div()
                    .class("engine")
                    .child(
                        div()
                            .class("engine__demo")
                            .attr("data-reveal", "zoom")
                            .child(island("pipeline", ctx.lang().code(), islands::pipeline))
                            .child(p().class("note").text(t(L(
                                "Design preview: a simulation, not a real run.",
                                "Aperçu de conception : une simulation, pas une exécution réelle.",
                                "Vista previa de diseño: una simulación, no una ejecución real.",
                            )))),
                    )
                    .child(
                        div()
                            .class("engine__side")
                            .child(checks(ENGINE_POINTS.map(t)))
                            .child(
                                h3().class("sub")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "What starts a pipeline",
                                        "Ce qui déclenche un pipeline",
                                        "Qué dispara un pipeline",
                                    ))),
                            )
                            .child(chips("chips--mono chips--wave", TRIGGERS).attr("data-reveal", "")),
                    ),
            ),
    )
}

// ----- Workflows ------------------------------------------------------------------------

fn workflows(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    let systems = ["linux", "macos", "windows"];
    let channels = ["stable", "beta"];
    let mut cells: Vec<Node> = vec![span().into()];
    cells.extend(channels.map(|c| span().class("matrix__head").text(c).into()));
    for (row, os) in systems.iter().enumerate() {
        cells.push(span().class("matrix__head").text(*os).into());
        for column in 0..channels.len() {
            cells.push(
                span()
                    .class("matrix__cell")
                    .style(format!("--i:{}", row * channels.len() + column))
                    .child(icon("check"))
                    .into(),
            );
        }
    }
    section().class("section").id("workflows").child(
        div()
            .class("wrap split")
            .child(
                div()
                    .child(head(
                        "04",
                        same("Workflows").get(ctx.lang()),
                        t(L(
                            "Workflows in YAML, easy to read and to change",
                            "Des workflows en YAML, faciles à lire et à modifier",
                            "Workflows en YAML, fáciles de leer y de modificar",
                        )),
                        t(L(
                            "Variables, conditions, matrices, services, cache, artifacts, permissions and approvals: one declarative file per pipeline, with imports and templates.",
                            "Variables, conditions, matrices, services, cache, artefacts, permissions et approbations : un fichier déclaratif par pipeline, avec imports et templates.",
                            "Variables, condiciones, matrices, servicios, caché, artefactos, permisos y aprobaciones: un archivo declarativo por pipeline, con imports y plantillas.",
                        )),
                    ))
                    .child(
                        div()
                            .class("matrix")
                            .attr("data-reveal", "")
                            .child(div().class("matrix__grid").children(cells))
                            .child(p().text(t(L(
                                "Two parameters, six jobs: RUNIX generates one job per combination of the matrix.",
                                "Deux paramètres, six jobs : RUNIX génère un job par combinaison de la matrice.",
                                "Dos parámetros, seis jobs: RUNIX genera un job por cada combinación de la matriz.",
                            )))),
                    ),
            )
            .child(
                div()
                    .attr("data-reveal", "right")
                    .child(island("workflow", ctx.lang().code(), islands::workflow)),
            ),
    )
}

// ----- Runners and scheduler ------------------------------------------------------------

fn runners(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    let commands = [
        "runix runner install",
        "runix runner register",
        "runix runner start",
        "runix runner status",
    ];
    section().class("section section--alt").id("runners").child(
        div()
            .class("wrap")
            .child(head(
                "05",
                same("Runner · Scheduler").get(ctx.lang()),
                t(L(
                    "Autonomous runners, placed by a scheduler that thinks",
                    "Des runners autonomes, placés par un scheduler qui réfléchit",
                    "Runners autónomos, ubicados por un scheduler que piensa",
                )),
                t(L(
                    "The runner is a standalone Rust program: it connects to the server, receives jobs and runs them. A job is not sent to the first free runner: RUNIX picks one by compatibility, resources, cache, load and security constraints.",
                    "Le runner est un programme Rust autonome : il se connecte au serveur, reçoit des jobs et les exécute. Un job n'est pas envoyé au premier runner disponible : RUNIX en choisit un selon la compatibilité, les ressources, le cache, la charge et les contraintes de sécurité.",
                    "El runner es un programa Rust autónomo: se conecta al servidor, recibe jobs y los ejecuta. Un job no se envía al primer runner libre: RUNIX elige uno según la compatibilidad, los recursos, la caché, la carga y las restricciones de seguridad.",
                )),
            ))
            .child(div().class("grid grid--3 pool").children(RUNNER_TARGETS.iter().enumerate().map(
                |(i, (os, arch, first))| {
                    div()
                        .class(if *first { "runner spot" } else { "runner runner--later spot" })
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", (i % 3) * 70))
                        .child(
                            div()
                                .class("runner__top")
                                .child(span().class("runner__led").attr("aria-hidden", "true"))
                                .child(strong().text(*os))
                                .child(span().class("runner__arch").text(*arch)),
                        )
                        .child(
                            div()
                                .class("runner__meters")
                                .attr("aria-hidden", "true")
                                .children(["cpu", "ram", "disk"].map(|kind| {
                                    span().class("meter").attr("data-kind", kind).child(i_tag())
                                })),
                        )
                        .child(span().class("runner__tag").text(if *first {
                            t(L("Priority", "Prioritaire", "Prioritario"))
                        } else {
                            t(L("Planned", "Souhaité", "Previsto"))
                        }))
                },
            )))
            .child(
                div()
                    .class("split split--top")
                    .child(
                        div()
                            .child(
                                h3().class("sub")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "What the scheduler weighs",
                                        "Ce que le scheduler pèse",
                                        "Lo que el scheduler sopesa",
                                    ))),
                            )
                            .child(
                                chips("chips--wave", SCHEDULER_CRITERIA.map(t))
                                    .attr("data-reveal", ""),
                            ),
                    )
                    .child(
                        div()
                            .class("window")
                            .attr("data-reveal", "right")
                            .child(
                                div()
                                    .class("window__bar")
                                    .child(span())
                                    .child(span())
                                    .child(span())
                                    .child(em().text(t(L(
                                        "Install a runner",
                                        "Installer un runner",
                                        "Instalar un runner",
                                    )))),
                            )
                            .child(ul().class("cmds").children(commands.map(|command| {
                                li().child(code().text(command)).child(
                                    button()
                                        .class("copy")
                                        .attr("type", "button")
                                        .attr("data-copy", command)
                                        .attr(
                                            "aria-label",
                                            t(L("Copy", "Copier", "Copiar")),
                                        )
                                        .child(icon("copy"))
                                        .child(icon("check")),
                                )
                            }))),
                    ),
            ),
    )
}

fn i_tag() -> Element {
    el("i")
}

// ----- Sandbox --------------------------------------------------------------------------

fn sandbox(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    // The layers, from the innermost (the job) to the outermost.
    let mut nest = div().class("layer layer--core").child(
        span()
            .class("layer__job")
            .child(icon("lock"))
            .child(span().text("job")),
    );
    for (i, label) in SANDBOX_LAYERS.iter().enumerate().rev() {
        nest = div()
            .class("layer")
            .style(format!("--i:{i}"))
            .child(span().class("layer__label").text(t(*label)))
            .child(nest);
    }
    section().class("section").id("sandbox").child(
        div()
            .class("wrap split")
            .child(
                div()
                    .child(head(
                        "06",
                        same("Sandbox").get(ctx.lang()),
                        t(L(
                            "Every job runs in a sandbox",
                            "Chaque job tourne dans une sandbox",
                            "Cada job corre en una sandbox",
                        )),
                        t(L(
                            "One of the most important parts of the platform: each run is isolated in several layers, and its limits are really enforced.",
                            "L'une des parties les plus importantes de la plateforme : chaque exécution est isolée en plusieurs couches, et ses limites sont réellement appliquées.",
                            "Una de las partes más importantes de la plataforma: cada ejecución se aísla en varias capas, y sus límites se aplican de verdad.",
                        )),
                    ))
                    .child(checks(SANDBOX_POINTS.map(t))),
            )
            .child(div().class("layers").attr("data-reveal", "zoom").attr("aria-hidden", "true").child(nest)),
    )
}

// ----- Cache ----------------------------------------------------------------------------

fn cache(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section().class("section section--alt").id("cache").child(
        div()
            .class("wrap split split--flip")
            .child(
                div()
                    .class("window explainer")
                    .attr("data-reveal", "left")
                    .child(
                        div()
                            .class("window__bar")
                            .child(span())
                            .child(span())
                            .child(span())
                            .child(em().text("runix cache explain #1042")),
                    )
                    .child(ul().class("explainer__list").children(CACHE_LINES.iter().enumerate().map(
                        |(i, (task, hit, reason))| {
                            li().class(if *hit { "is-hit" } else { "is-miss" })
                                .style(format!("--i:{i}"))
                                .child(span().class("explainer__tag").text(if *hit {
                                    "HIT"
                                } else {
                                    "MISS"
                                }))
                                .child(strong().text(*task))
                                .child(span().class("explainer__why").text(t(*reason)))
                        },
                    )))
                    .child(
                        div()
                            .class("explainer__gauge")
                            .attr("aria-hidden", "true")
                            .child(i_tag()),
                    )
                    .child(p().class("note").text(t(L(
                        "Design preview: illustrative output.",
                        "Aperçu de conception : sortie illustrative.",
                        "Vista previa de diseño: salida ilustrativa.",
                    )))),
            )
            .child(
                div()
                    .child(head(
                        "07",
                        same("Cache Intelligence").get(ctx.lang()),
                        t(L(
                            "A cache that explains every hit and every miss",
                            "Un cache qui explique chaque hit et chaque miss",
                            "Una caché que explica cada hit y cada miss",
                        )),
                        t(L(
                            "The cache is more than stored files: it tells you why a task was rebuilt or reused, what invalidated it, and how much time it saved.",
                            "Le cache ne se limite pas à stocker des fichiers : il dit pourquoi une tâche a été reconstruite ou réutilisée, ce qui l'a invalidée, et le temps économisé.",
                            "La caché es más que archivos almacenados: dice por qué una tarea se reconstruyó o se reutilizó, qué la invalidó y cuánto tiempo ahorró.",
                        )),
                    ))
                    .child(checks(CACHE_POINTS.map(t))),
            ),
    )
}

// ----- Security -------------------------------------------------------------------------

fn security(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section().class("section").id("security").child(
        div()
            .class("wrap")
            .child(head(
                "08",
                same("Security").get(ctx.lang()),
                t(L(
                    "Security inside the pipeline, not after it",
                    "La sécurité dans le pipeline, pas après",
                    "La seguridad dentro del pipeline, no después",
                )),
                t(L(
                    "A complete suite runs with your jobs: code, dependencies, secrets, images, SBOM and signatures. Policies decide what may be released.",
                    "Une suite complète tourne avec vos jobs : code, dépendances, secrets, images, SBOM et signatures. Les politiques décident de ce qui peut être publié.",
                    "Una suite completa corre con tus jobs: código, dependencias, secretos, imágenes, SBOM y firmas. Las políticas deciden qué se puede publicar.",
                )),
            ))
            .child(div().class("grid grid--4 scans").children(SECURITY_CHECKS.iter().enumerate().map(
                |(i, (name, what))| {
                    div()
                        .class("scan spot")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", (i % 4) * 60))
                        .child(span().class("scan__beam").attr("aria-hidden", "true"))
                        .child(strong().text(*name))
                        .child(span().text(t(*what)))
                        .child(span().class("scan__ok").child(icon("check")))
                },
            )))
            .child(
                div()
                    .class("policies")
                    .child(
                        h3().class("sub")
                            .attr("data-reveal", "")
                            .text(t(L(
                                "Policies you can enforce",
                                "Des politiques que vous imposez",
                                "Políticas que tú impones",
                            ))),
                    )
                    .child(ul().class("policies__list").children(POLICIES.iter().enumerate().map(
                        |(i, policy)| {
                            li().attr("data-reveal", "")
                                .style(format!("--d:{}ms", (i % 2) * 70))
                                .child(icon("lock"))
                                .child(span().text(t(*policy)))
                        },
                    ))),
            ),
    )
}

// ----- The ten signature features -------------------------------------------------------

fn signature(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section()
        .class("section section--alt")
        .id("signature")
        .child(
            div()
                .class("wrap")
                .child(head(
                    "09",
                    t(L(
                        "Signature features",
                        "Fonctionnalités phares",
                        "Funciones estrella",
                    )),
                    t(L(
                        "Ten features that make RUNIX more than a copy",
                        "Dix fonctionnalités qui font de RUNIX plus qu'une copie",
                        "Diez funciones que hacen de RUNIX más que una copia",
                    )),
                    "",
                ))
                .child(ol().class("grid grid--2 signatures").children(
                    SIGNATURES.iter().enumerate().map(|(i, feature)| {
                        li().class("signature spot")
                            .attr("data-reveal", "")
                            .style(format!("--d:{}ms", (i % 2) * 90))
                            .child(span().class("signature__num").text(format!("{:02}", i + 1)))
                            .child(h3().text(feature.name))
                            .child(p().text(t(feature.text)))
                    }),
                )),
        )
}

// ----- Command line ---------------------------------------------------------------------

fn cli(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    let commands = [
        "runix login",
        "runix init",
        "runix validate",
        "runix pipeline run",
        "runix pipeline retry",
        "runix job logs",
        "runix runner list",
        "runix cache inspect",
        "runix artifact download",
        "runix release create",
        "runix deploy",
        "runix secret list",
        "runix doctor",
        "runix update",
    ];
    section().class("section").id("cli").child(
        div()
            .class("wrap split")
            .child(
                div()
                    .child(head(
                        "10",
                        same("CLI · API").get(ctx.lang()),
                        t(L(
                            "One binary. Every command.",
                            "Un seul binaire. Toutes les commandes.",
                            "Un solo binario. Todos los comandos.",
                        )),
                        t(L(
                            "The CLI is written in Rust too: a single fast binary, with completions, profiles, JSON output and a CI mode. And everything it does goes through the public API: REST, WebSocket and webhooks.",
                            "Le CLI est lui aussi écrit en Rust : un binaire unique et rapide, avec autocomplétion, profils, sortie JSON et mode CI. Et tout ce qu'il fait passe par l'API publique : REST, WebSocket et webhooks.",
                            "La CLI también está escrita en Rust: un único binario rápido, con autocompletado, perfiles, salida JSON y modo CI. Y todo lo que hace pasa por la API pública: REST, WebSocket y webhooks.",
                        )),
                    ))
                    .child(chips("chips--mono chips--wave", commands).attr("data-reveal", "")),
            )
            .child(
                div()
                    .attr("data-reveal", "right")
                    .child(island("terminal", ctx.lang().code(), islands::terminal))
                    .child(p().class("note").text(t(L(
                        "Design preview: illustrative output.",
                        "Aperçu de conception : sortie illustrative.",
                        "Vista previa de diseño: salida ilustrativa.",
                    )))),
            ),
    )
}

// ----- Deployment -----------------------------------------------------------------------

fn deploy(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section().class("section section--alt").id("deploy").child(
        div()
            .class("wrap")
            .child(head(
                "11",
                same("Deployment · Environments").get(ctx.lang()),
                t(L(
                    "From the pull request to production",
                    "De la pull request à la production",
                    "De la pull request a producción",
                )),
                t(L(
                    "Preview environments for every pull request, then a deployment with the strategy you choose, approvals, health checks and a rollback.",
                    "Des environnements de preview pour chaque pull request, puis un déploiement avec la stratégie de votre choix, des approbations, des contrôles de santé et un rollback.",
                    "Entornos de preview para cada pull request, y luego un despliegue con la estrategia que elijas, aprobaciones, controles de salud y rollback.",
                )),
            ))
            .child(div().class("grid grid--4").children(STRATEGIES.iter().enumerate().map(
                |(i, (key, name, what))| {
                    div()
                        .class("strategy spot")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 4) * 70))
                        .child(
                            div()
                                .class("strategy__anim")
                                .attr("data-kind", *key)
                                .attr("aria-hidden", "true")
                                .children((0..6).map(|n| span().style(format!("--n:{n}")))),
                        )
                        .child(h3().text(*name))
                        .child(p().text(t(*what)))
                },
            )))
            .child(
                h3().class("sub")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "A developer opens a pull request",
                        "Un développeur ouvre une pull request",
                        "Un desarrollador abre una pull request",
                    ))),
            )
            .child(ol().class("steps").children(PREVIEW_STEPS.iter().enumerate().map(
                |(i, step)| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", i * 60))
                        .child(span().class("steps__num").text(format!("{}", i + 1)))
                        .child(span().text(t(*step)))
                },
            ))),
    )
}

// ----- RUNIX LAB and the Apple pipeline ---------------------------------------------------

fn lab(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section().class("section").id("lab").child(
        div()
            .class("wrap")
            .child(head(
                "12",
                same("RUNIX LAB · Apple").get(ctx.lang()),
                t(L(
                    "A real platform, a simulated fleet, and your own Mac for the real Apple builds",
                    "Une vraie plateforme, un parc simulé, et votre propre Mac pour les vrais builds Apple",
                    "Una plataforma real, un parque simulado, y tu propio Mac para los builds reales de Apple",
                )),
                t(L(
                    "RUNIX is meant to really build, test, sign and deploy, iOS apps included, without a fleet of Macs to buy first. Docker really runs the Linux jobs, the Swift tools that work on Linux are real, and what is impossible without macOS runs on your own Mac, connected as a native RUNIX agent. Only the fleet you do not have is simulated.",
                    "RUNIX doit réellement compiler, tester, signer et déployer, applications iOS comprises, sans parc de Mac à acheter d'abord. Docker exécute réellement les jobs Linux, les outils Swift compatibles Linux sont réels, et ce qui est impossible sans macOS tourne sur votre propre Mac, connecté comme un agent RUNIX natif. Seul le parc que vous n'avez pas est simulé.",
                    "RUNIX debe compilar, probar, firmar y desplegar de verdad, aplicaciones iOS incluidas, sin un parque de Mac que comprar primero. Docker ejecuta de verdad los jobs Linux, las herramientas de Swift compatibles con Linux son reales, y lo que es imposible sin macOS corre en tu propio Mac, conectado como un agente nativo de RUNIX. Solo se simula el parque que no tienes.",
                )),
            ))
            .child(super::lab::motto())
            .child(div().class("lab-modes").child(super::apple::engines(ctx)))
            .child(
                div()
                    .class("more more--actions")
                    .attr("data-reveal", "")
                    .child(button_link(
                        ctx.page(PageKind::Lab).href(),
                        "btn--primary",
                        vec![
                            span()
                                .text(t(L(
                                    "Open the lab",
                                    "Ouvrir le laboratoire",
                                    "Abrir el laboratorio",
                                )))
                                .into(),
                            icon("arrow").into(),
                        ],
                    ))
                    .child(button_link(
                        ctx.page(PageKind::Mac).href(),
                        "btn--ghost",
                        vec![
                            span().text("Mac Native Runner").into(),
                            icon("arrow").into(),
                        ],
                    ))
                    .child(button_link(
                        ctx.page(PageKind::Apple).href(),
                        "btn--ghost",
                        vec![
                            span()
                                .text(t(L(
                                    "The Apple pipeline",
                                    "Le pipeline Apple",
                                    "El pipeline de Apple",
                                )))
                                .into(),
                            icon("arrow").into(),
                        ],
                    )),
            ),
    )
}

// ----- Commitments ----------------------------------------------------------------------

fn commitments(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section().class("section").id("commitments").child(
        div()
            .class("wrap")
            .child(head(
                "13",
                t(L("Engineering rules", "Règles d'ingénierie", "Reglas de ingeniería")),
                t(L(
                    "Optimisations never get to lie",
                    "Une optimisation n'a jamais le droit de mentir",
                    "Una optimización nunca tiene derecho a mentir",
                )),
                t(L(
                    "Six rules written into the design, because a CI you cannot trust is worse than a slow one.",
                    "Six règles inscrites dans la conception, parce qu'une CI en laquelle on ne peut pas avoir confiance est pire qu'une CI lente.",
                    "Seis reglas inscritas en el diseño, porque una CI en la que no se puede confiar es peor que una CI lenta.",
                )),
            ))
            .child(div().class("grid grid--3").children(COMMITMENTS.iter().enumerate().map(
                |(i, (name, text))| {
                    div()
                        .class("card card--line spot")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 3) * 80))
                        .child(span().class("card__num").text(format!("{:02}", i + 1)))
                        .child(h3().text(t(*name)))
                        .child(p().text(t(*text)))
                },
            ))),
    )
}

// ----- Roadmap --------------------------------------------------------------------------

fn roadmap(ctx: &Ctx<'_>) -> Element {
    let t = |text: L| ctx.t(text);
    section().class("section section--alt").id("roadmap").child(
        div()
            .class("wrap")
            .child(head(
                "14",
                t(page_label(PageKind::Roadmap)),
                t(L(
                    "Twelve phases, one verifiable block at a time",
                    "Douze phases, un bloc vérifiable à la fois",
                    "Doce fases, un bloque verificable cada vez",
                )),
                "",
            ))
            .child(
                ol().class("phases")
                    .children(ROADMAP.iter().enumerate().map(|(i, phase)| {
                        // Each phase is under way.
                        li().class("is-current")
                            .attr("data-reveal", "")
                            .style(format!("--d:{}ms;--i:{i}", (i % 4) * 60))
                            .child(span().text(format!("{:02}", i + 1)))
                            .child(strong().text(t(phase.title)))
                    })),
            )
            .child(
                div()
                    .class("more more--actions")
                    .attr("data-reveal", "")
                    .child(button_link(
                        ctx.page(PageKind::Roadmap).href(),
                        "btn--ghost",
                        vec![
                            span()
                                .text(t(L(
                                    "Read the roadmap",
                                    "Lire la feuille de route",
                                    "Leer la hoja de ruta",
                                )))
                                .into(),
                            icon("arrow").into(),
                        ],
                    ))
                    .child(button_link(
                        ctx.page(PageKind::Architecture).href(),
                        "btn--ghost",
                        vec![
                            span().text(t(page_label(PageKind::Architecture))).into(),
                            icon("arrow").into(),
                        ],
                    ))
                    .child(button_link(
                        REPO.to_owned(),
                        "btn--ghost",
                        vec![icon("github").into(), span().text("GitHub").into()],
                    )),
            ),
    )
}
