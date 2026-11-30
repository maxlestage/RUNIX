//! The Apple page: how RUNIX gets to real iOS builds without owning a fleet of Macs.
//! What Linux can run is real, what needs macOS is simulated and said so until a Mac is
//! there, and the Mac plugs in as a native agent without changing the heart of the CI.

use paquets::prelude::*;

use super::apple_content::{
    ANALYZER_CHECKS, ANALYZER_FILES, BUILD_CHAIN, ENGINES, EXECUTOR, MAC_CHAIN, Need, ON_LINUX,
    REMOTE_MACS, WITHOUT_MAC,
};
use super::pages::{Ctx, button_link, checks, chips, cta, head, layout, page_hero};
use crate::i18n::L;
use crate::icons::icon;
use crate::islands;
use crate::routes::Page as PageKind;

/// A pill saying what something needs to exist for real.
pub fn need_badge(ctx: &Ctx<'_>, need: Need) -> Element {
    span()
        .class("kind")
        .attr("data-kind", need.key())
        .text(ctx.t(need.label()))
}

/// The promise of the page, in three lines.
pub const PROMISE: [&str; 3] = [
    "A real CI/CD platform.",
    "A simulated fleet.",
    "A future-ready Apple pipeline.",
];

/// A plain statement of what is not claimed.
fn callout(text: &'static str) -> Element {
    p().class("callout")
        .attr("data-reveal", "")
        .child(icon("lock"))
        .child(span().text(text))
}

/// A grid of rows: what, a badge, a detail.
pub fn need_table(ctx: &Ctx<'_>, rows: &[(L, Need, L)]) -> Element {
    dl().class("reality")
        .children(rows.iter().enumerate().map(|(i, (what, need, detail))| {
            let detail = ctx.t(*detail);
            div()
                .class("reality__row")
                .attr("data-reveal", "")
                .style(format!("--d:{}ms", (i % 4) * 50))
                .child(dt().text(ctx.t(*what)))
                .child(
                    dd().child(need_badge(ctx, *need))
                        .child((!detail.is_empty()).then(|| small().text(detail))),
                )
        }))
}

/// The three execution engines, as cards.
pub fn engines(ctx: &Ctx<'_>) -> Element {
    div()
        .class("grid grid--3 engines")
        .children(
            ENGINES
                .iter()
                .enumerate()
                .map(|(i, (name, glyph, need, what, cost, output))| {
                    div()
                        .class("card card--line spot engine3")
                        .attr("data-reveal", "")
                        .attr("data-kind", need.key())
                        .style(format!("--d:{}ms;--i:{i}", i * 90))
                        .child(span().class("engine3__icon").child(icon(glyph)))
                        .child(h3().text(*name))
                        .child(p().text(ctx.t(*what)))
                        .child(
                            dl().class("engine3__facts")
                                .child(dt().text(ctx.t(L(
                                    "While developing",
                                    "Pendant le développement",
                                    "Durante el desarrollo",
                                ))))
                                .child(dd().text(ctx.t(*cost)))
                                .child(dt().text(ctx.t(L("Gives", "Produit", "Produce"))))
                                .child(dd().text(ctx.t(*output))),
                        )
                        .child(need_badge(ctx, *need))
                }),
        )
}

pub fn apple(ctx: &Ctx<'_>) -> Page {
    let t = |text: L| ctx.t(text);
    let title = t(L(
        "Real iOS builds, without buying a fleet of Macs",
        "De vrais builds iOS, sans acheter un parc de Mac",
        "Builds reales de iOS, sin comprar un parque de Mac",
    ));
    let lead = t(L(
        "RUNIX is meant to really build, test, sign and deploy iOS apps. It can be developed without a single Mac, but Linux in Docker does not replace a Mac for Apple's toolchain. So RUNIX works without a Mac while it is being built, and your own Mac plugs in as a native agent, without changing the heart of the CI.",
        "RUNIX doit réellement compiler, tester, signer et déployer des applications iOS. Il peut être développé sans un seul Mac, mais Linux dans Docker ne remplace pas un Mac pour la chaîne Apple. RUNIX fonctionne donc sans Mac pendant son développement, et votre propre Mac s'y branche comme un agent natif, sans modifier le cœur de la CI.",
        "RUNIX debe compilar, probar, firmar y desplegar de verdad aplicaciones iOS. Puede desarrollarse sin un solo Mac, pero Linux en Docker no sustituye a un Mac para la cadena de Apple. Por eso RUNIX funciona sin Mac durante su desarrollo, y tu propio Mac se conecta como un agente nativo, sin modificar el corazón de la CI.",
    ));

    let live = section().class("section").id("pipeline").child(
        div()
            .class("wrap")
            .child(head(
                "01",
                t(L("One workflow", "Un seul workflow", "Un solo workflow")),
                t(L(
                    "Plug a Mac in: nothing else changes",
                    "Branchez un Mac : rien d'autre ne change",
                    "Conecta un Mac: nada más cambia",
                )),
                t(L(
                    "Run this iOS pipeline without a Mac: what Linux can do really runs, the Apple steps are simulated and marked as such, and there is nothing to publish. Then connect your Mac: the same workflow becomes real, from Xcode to App Store Connect.",
                    "Lancez ce pipeline iOS sans Mac : ce que Linux sait faire tourne réellement, les étapes Apple sont simulées et marquées comme telles, et il n'y a rien à publier. Branchez ensuite votre Mac : le même workflow devient réel, de Xcode à App Store Connect.",
                    "Ejecuta este pipeline de iOS sin Mac: lo que Linux sabe hacer se ejecuta de verdad, los pasos de Apple se simulan y se marcan como tales, y no hay nada que publicar. Luego conecta tu Mac: el mismo workflow se vuelve real, de Xcode a App Store Connect.",
                )),
            ))
            .child(
                div()
                    .class("engine")
                    .child(
                        div()
                            .class("engine__demo")
                            .attr("data-reveal", "zoom")
                            .child(island("apple", ctx.lang().code(), islands::apple))
                            .child(p().class("note").text(t(L(
                                "Design preview: both runs are a simulation in your browser. No Mac is connected and no app is built here.",
                                "Aperçu de conception : les deux exécutions sont une simulation dans votre navigateur. Aucun Mac n'est branché et aucune application n'est compilée ici.",
                                "Vista previa de diseño: ambas ejecuciones son una simulación en tu navegador. No hay ningún Mac conectado ni se compila ninguna aplicación aquí.",
                            )))),
                    )
                    .child(
                        div()
                            .class("engine__side")
                            .child(checks([
                                t(L(
                                    "The server, the scheduler and the pipelines are real",
                                    "Le serveur, le scheduler et les pipelines sont réels",
                                    "El servidor, el scheduler y los pipelines son reales",
                                )),
                                t(L(
                                    "Linux agents and Linux jobs really run, in Docker",
                                    "Les agents et les jobs Linux tournent réellement, dans Docker",
                                    "Los agentes y los jobs Linux se ejecutan de verdad, en Docker",
                                )),
                                t(L(
                                    "Swift tools that work on Linux are really run, not simulated",
                                    "Les outils Swift qui fonctionnent sous Linux sont réellement exécutés, pas simulés",
                                    "Las herramientas de Swift que funcionan en Linux se ejecutan de verdad, no se simulan",
                                )),
                                t(L(
                                    "Xcode builds, Apple signing and iOS publication need real macOS and Apple's tools",
                                    "Les builds Xcode, la signature Apple et la publication iOS exigent un vrai macOS et les outils Apple",
                                    "Los builds de Xcode, la firma de Apple y la publicación de iOS exigen un macOS real y las herramientas de Apple",
                                )),
                            ]))
                            .child(callout(t(L(
                                "The rule: a simulation never stands in for a feature that can really run on Linux. Only what is impossible without macOS is simulated.",
                                "La règle : la simulation n'est jamais un substitut à une fonctionnalité exécutable sous Linux. Seul ce qui est impossible sans macOS est simulé.",
                                "La regla: la simulación nunca sustituye a una función que puede ejecutarse en Linux. Solo se simula lo que es imposible sin macOS.",
                            )))),
                    ),
            ),
    );

    let three = section().class("section section--alt").id("engines").child(
        div()
            .class("wrap")
            .child(head(
                "02",
                t(L(
                    "Three execution engines",
                    "Trois moteurs d'exécution",
                    "Tres motores de ejecución",
                )),
                t(L(
                    "One scheduler, three ways to run a job",
                    "Un scheduler, trois façons d'exécuter un job",
                    "Un scheduler, tres formas de ejecutar un job",
                )),
                t(L(
                    "The Mac engine is an official part of RUNIX from the first phases, not a feature added at the end: the results of the three engines meet in the same pipeline.",
                    "Le moteur Mac est un composant officiel de RUNIX dès les premières phases, pas une fonctionnalité ajoutée à la fin : les résultats des trois moteurs se rejoignent dans le même pipeline.",
                    "El motor Mac es un componente oficial de RUNIX desde las primeras fases, no una función añadida al final: los resultados de los tres motores confluyen en el mismo pipeline.",
                )),
            ))
            .child(
                div()
                    .class("fan")
                    .attr("data-reveal", "")
                    .attr("aria-hidden", "true")
                    .child(span().class("fan__node").text("RUNIX CI"))
                    .child(span().class("fan__link"))
                    .child(span().class("fan__node").text("Scheduler"))
                    .child(div().class("fan__split").children([span(), span(), span()])),
            )
            .child(engines(ctx))
            .child(
                div()
                    .class("fan fan--end")
                    .attr("data-reveal", "")
                    .attr("aria-hidden", "true")
                    .child(div().class("fan__split").children([span(), span(), span()]))
                    .child(span().class("fan__node").text("Pipeline results")),
            ),
    );

    let linux = section().class("section").id("linux").child(
        div()
            .class("wrap")
            .child(head(
                "03",
                t(L("Swift on Linux", "Swift sous Linux", "Swift en Linux")),
                t(L(
                    "What Linux really runs, and what needs a Mac",
                    "Ce que Linux exécute vraiment, et ce qui exige un Mac",
                    "Lo que Linux ejecuta de verdad, y lo que exige un Mac",
                )),
                t(L(
                    "Not everything about Swift has to be simulated: part of its ecosystem works on Linux, official Docker images included.",
                    "Tout ce qui concerne Swift n'a pas à être simulé : une partie de son écosystème fonctionne sous Linux, images Docker officielles comprises.",
                    "No todo lo relacionado con Swift tiene que simularse: parte de su ecosistema funciona en Linux, imágenes Docker oficiales incluidas.",
                )),
            ))
            .child(need_table(ctx, &ON_LINUX))
            .child(callout(t(L(
                "What Swift can do on Linux depends on the package, its dependencies and the APIs it uses. Swift on Linux does not replace Swift and Xcode on macOS.",
                "Les capacités de Swift sous Linux dépendent du package, de ses dépendances et des API utilisées. Swift Linux ne remplace pas Swift et Xcode sur macOS.",
                "Lo que Swift puede hacer en Linux depende del paquete, de sus dependencias y de las API que usa. Swift en Linux no sustituye a Swift y Xcode en macOS.",
            ))))
            .child(
                div()
                    .class("more more--actions")
                    .attr("data-reveal", "")
                    .child(button_link(
                        "https://www.swift.org/install/linux/".to_owned(),
                        "btn--ghost",
                        vec![
                            span().text("Swift.org · Linux").into(),
                            icon("external").into(),
                        ],
                    ))
                    .child(button_link(
                        "https://developer.apple.com/documentation/xcode".to_owned(),
                        "btn--ghost",
                        vec![
                            span().text("Apple Developer · Xcode").into(),
                            icon("external").into(),
                        ],
                    )),
            ),
    );

    let analyzer = section().class("section section--alt").id("analyzer").child(
        div()
            .class("wrap")
            .child(head(
                "04",
                "Apple Project Analyzer",
                t(L(
                    "Not a fake engine that paints jobs green",
                    "Pas un faux moteur qui affiche des jobs verts",
                    "No un motor falso que pinta los jobs de verde",
                )),
                t(L(
                    "RUNIX really reads Apple projects on Linux: it analyses them, finds their configuration errors, and prepares a real run for the day a Mac is available.",
                    "RUNIX lit réellement les projets Apple sous Linux : il les analyse, trouve leurs erreurs de configuration, et prépare une exécution réelle pour le jour où un Mac sera accessible.",
                    "RUNIX lee de verdad los proyectos de Apple en Linux: los analiza, encuentra sus errores de configuración y prepara una ejecución real para el día en que haya un Mac disponible.",
                )),
            ))
            .child(chips("chips--mono chips--wave", ANALYZER_FILES).attr("data-reveal", ""))
            .child(
                h3().class("sub")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "Real checks, on Linux",
                        "Des contrôles réels, sous Linux",
                        "Controles reales, en Linux",
                    ))),
            )
            .child(ul().class("audit").children(ANALYZER_CHECKS.iter().enumerate().map(
                |(i, check)| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", (i % 4) * 50))
                        .child(span().class("audit__beam").attr("aria-hidden", "true"))
                        .child(icon("check"))
                        .child(span().text(t(*check)))
                },
            )))
            .child(callout(t(L(
                "These analyses are RUNIX's own checks: they do not claim to reproduce Xcode in full.",
                "Ces analyses sont des vérifications propres à RUNIX : elles ne prétendent pas reproduire intégralement Xcode.",
                "Estos análisis son comprobaciones propias de RUNIX: no pretenden reproducir Xcode por completo.",
            )))),
    );

    let simulator = section().class("section").id("simulator").child(
        div()
            .class("wrap")
            .child(head(
                "05",
                "Apple Build Simulator",
                t(L(
                    "A whole chain, each step with its own engine",
                    "Toute une chaîne, chaque étape avec son moteur",
                    "Toda una cadena, cada paso con su motor",
                )),
                t(L(
                    "Every step has its own rules, validations and results. The steps that analyse the project are real; the ones that would need Xcode are simulated.",
                    "Chaque étape a ses règles, ses validations et ses résultats. Les étapes qui analysent le projet sont réelles ; celles qui exigeraient Xcode sont simulées.",
                    "Cada paso tiene sus reglas, sus validaciones y sus resultados. Los pasos que analizan el proyecto son reales; los que exigirían Xcode se simulan.",
                )),
            ))
            .child(ol().class("chain").children(BUILD_CHAIN.iter().enumerate().map(
                |(i, (step, real))| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", i * 50))
                        .child(span().class("steps__num").text(format!("{}", i + 1)))
                        .child(strong().text(t(*step)))
                        .child(need_badge(
                            ctx,
                            if *real { Need::Linux } else { Need::Simulation },
                        ))
                },
            ))),
    );

    let remote = section().class("section section--alt").id("mac-runner").child(
        div()
            .class("wrap")
            .child(head(
                "06",
                "Mac Native Runner",
                t(L(
                    "The real Apple chain runs on your own Mac",
                    "La vraie chaîne Apple tourne sur votre propre Mac",
                    "La cadena real de Apple corre en tu propio Mac",
                )),
                t(L(
                    "A native agent turns your Mac into a RUNIX machine in its own right. A fleet of Macs is no longer a prerequisite: one Mac does the real builds, and the simulated fleet of the lab exercises everything else.",
                    "Un agent natif fait de votre Mac une machine RUNIX à part entière. Un parc de Mac n'est plus un prérequis : un seul Mac fait les vrais builds, et le parc simulé du laboratoire fait travailler tout le reste.",
                    "Un agente nativo convierte tu Mac en una máquina RUNIX de pleno derecho. Un parque de Mac deja de ser un requisito: un solo Mac hace los builds reales, y el parque simulado del laboratorio pone a prueba todo lo demás.",
                )),
            ))
            .child(
                div()
                    .class("arch")
                    .child(
                        div()
                            .class("arch__layer")
                            .attr("data-reveal", "")
                            .style("--i:0")
                            .child(span().class("arch__label").text("Linux"))
                            .child(
                                div()
                                    .class("arch__nodes")
                                    .child(
                                        span()
                                            .class("arch__node")
                                            .child(icon("layers"))
                                            .child(span().text("RUNIX Server")),
                                    )
                                    .child(
                                        span()
                                            .class("arch__node")
                                            .child(icon("scheduler"))
                                            .child(span().text("Scheduler")),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .class("arch__link")
                            .attr("aria-hidden", "true")
                            .children([span(), span()]),
                    )
                    .child(
                        div()
                            .class("arch__layer")
                            .attr("data-reveal", "")
                            .style("--i:1;--d:80ms")
                            .child(span().class("arch__label").text(t(L(
                                "Executors",
                                "Exécuteurs",
                                "Ejecutores",
                            ))))
                            .child(
                                div()
                                    .class("arch__nodes")
                                    .child(
                                        span()
                                            .class("arch__node")
                                            .child(icon("runner"))
                                            .child(span().text(t(L(
                                                "Docker Linux · real Linux jobs",
                                                "Docker Linux · jobs Linux réels",
                                                "Docker Linux · jobs Linux reales",
                                            )))),
                                    )
                                    .child(
                                        span()
                                            .class("arch__node arch__node--mac")
                                            .child(icon("deploy"))
                                            .child(span().text("RUNIX Mac Agent")),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .class("arch__link arch__link--right")
                            .attr("aria-hidden", "true")
                            .children([span()]),
                    )
                    .child(
                        div()
                            .class("arch__layer")
                            .attr("data-reveal", "")
                            .style("--i:2;--d:160ms")
                            .child(span().class("arch__label").text(t(L(
                                "On the Mac, for real",
                                "Sur le Mac, pour de vrai",
                                "En el Mac, de verdad",
                            ))))
                            .child(ol().class("flowline flowline--mac").children(
                                MAC_CHAIN.iter().skip(1).enumerate().map(|(i, step)| {
                                    li().style(format!("--i:{i}"))
                                        .child(span().class("flowline__dot"))
                                        .child(span().text(*step))
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .class("split split--top")
                    .child(
                        div()
                            .child(
                                h3().class("sub sub--first")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "The Macs RUNIX can connect",
                                        "Les Mac que RUNIX peut connecter",
                                        "Los Mac que RUNIX puede conectar",
                                    ))),
                            )
                            .child(chips("chips--wave", REMOTE_MACS.map(t)).attr("data-reveal", "")),
                    )
                    .child(
                        div()
                            .child(
                                h3().class("sub sub--first")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "A standard executor, from day one",
                                        "Un exécuteur standard, dès le départ",
                                        "Un ejecutor estándar, desde el primer día",
                                    ))),
                            )
                            .child(chips("", EXECUTOR.map(t)).attr("data-reveal", ""))
                            .child(
                                p().class("lead lead--sm")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "Its protocol is developed and tested on the Linux side too, so the agent is not the only thing that proves it.",
                                        "Son protocole est aussi développé et testé côté Linux : l'agent n'est pas le seul à le prouver.",
                                        "Su protocolo también se desarrolla y se prueba del lado Linux: el agente no es el único que lo demuestra.",
                                    ))),
                            ),
                    ),
            ),
    );

    let without = section().class("section").id("without-mac").child(
        div()
            .class("wrap")
            .child(head(
                "07",
                t(L("Without a Mac", "Sans Mac", "Sin Mac")),
                t(L(
                    "Developed locally, with no fleet of Macs",
                    "Développé en local, sans parc Mac",
                    "Desarrollado en local, sin parque de Mac",
                )),
                t(L(
                    "Seventeen of these twenty parts can be built and tested today, on one computer. The last three need a real Mac: yours, through the native agent.",
                    "Dix-sept de ces vingt parties peuvent être construites et testées dès aujourd'hui, sur un ordinateur. Les trois dernières exigent un vrai Mac : le vôtre, par l'agent natif.",
                    "Diecisiete de estas veinte partes pueden construirse y probarse hoy, en un ordenador. Las tres últimas exigen un Mac real: el tuyo, mediante el agente nativo.",
                )),
            ))
            .child(need_table(ctx, &WITHOUT_MAC))
            .child(
                p().class("promise")
                    .attr("data-reveal", "")
                    .children(PROMISE.iter().enumerate().map(|(i, line)| {
                        span().style(format!("--i:{i}")).text(*line)
                    })),
            )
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
                        vec![
                            span().text("RUNIX LAB").into(),
                            icon("arrow").into(),
                        ],
                    )),
            ),
    );

    let content = main()
        .class("page")
        .child(page_hero(ctx, PageKind::Apple, title, lead))
        .child(live)
        .child(three)
        .child(linux)
        .child(analyzer)
        .child(simulator)
        .child(remote)
        .child(without)
        .child(cta(ctx));
    layout(ctx, &format!("{title} — RUNIX"), lead, content)
}
