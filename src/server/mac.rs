//! The Mac page: the Mac Native Runner. A Mac becomes a real RUNIX machine through a
//! native agent, with the same rank as a Linux runner and all of Apple's native tools.

use paquets::prelude::*;

use super::apple::{need_badge, need_table};
use super::lab::{callout, command_window, yaml_window};
use super::mac_content::{
    AGENT_COMMANDS, AGENT_ENGINES, AGENT_MODES, CAPABILITIES, DETECTS, JOBS, ON_MAC, POOLS,
    PRIORITIES, SECURITY, SERVER, WORKFLOW,
};
use super::pages::{Ctx, button_link, checks, chips, cta, head, layout, page_hero};
use crate::i18n::L;
use crate::icons::icon;
use crate::islands;
use crate::routes::Page as PageKind;

pub fn mac(ctx: &Ctx<'_>) -> Page {
    let t = |text: L| ctx.t(text);
    let title = t(L(
        "Your Mac becomes a real RUNIX build machine",
        "Votre Mac devient une vraie machine de build RUNIX",
        "Tu Mac se convierte en una máquina de build real de RUNIX",
    ));
    let lead = t(L(
        "Mac Native Runner: RUNIX uses your Mac directly as a CI/CD machine in its own right, with the same rank as a Linux runner and all of Apple's native tools. Not a picture of a Mac in the lab: a machine that compiles, tests, signs and exports, driven by RUNIX.",
        "Mac Native Runner : RUNIX utilise directement votre Mac comme une machine de CI/CD à part entière, au même titre qu'un runner Linux, avec toutes les capacités natives d'Apple. Pas une représentation de Mac dans le laboratoire : une machine qui compile, teste, signe et exporte, pilotée par RUNIX.",
        "Mac Native Runner: RUNIX usa directamente tu Mac como una máquina de CI/CD de pleno derecho, al mismo nivel que un runner Linux, con todas las capacidades nativas de Apple. No una representación de un Mac en el laboratorio: una máquina que compila, prueba, firma y exporta, dirigida por RUNIX.",
    ));

    let live = section().class("section").id("agent").child(
        div()
            .class("wrap")
            .child(head(
                "01",
                "RUNIX Mac Agent",
                t(L(
                    "A native agent, not a container",
                    "Un agent natif, pas un conteneur",
                    "Un agente nativo, no un contenedor",
                )),
                t(L(
                    "Start the agent: it detects what the Mac can do, sends those capabilities to the scheduler, joins its pools and receives its first job. Then quarantine the machine: the job stops at once.",
                    "Démarrez l'agent : il détecte ce que le Mac sait faire, transmet ces capacités au scheduler, rejoint ses pools et reçoit son premier job. Mettez ensuite la machine en quarantaine : le job s'arrête immédiatement.",
                    "Inicia el agente: detecta lo que el Mac sabe hacer, envía esas capacidades al scheduler, entra en sus pools y recibe su primer job. Luego pon la máquina en cuarentena: el job se detiene de inmediato.",
                )),
            ))
            .child(
                div()
                    .class("engine")
                    .child(
                        div()
                            .class("engine__demo")
                            .attr("data-reveal", "zoom")
                            .child(island("agent", ctx.lang().code(), islands::agent))
                            .child(p().class("note").text(t(L(
                                "Design preview: a simulation in your browser, with example values. No Mac is driven from this page.",
                                "Aperçu de conception : une simulation dans votre navigateur, avec des valeurs d'exemple. Aucun Mac n'est piloté depuis cette page.",
                                "Vista previa de diseño: una simulación en tu navegador, con valores de ejemplo. Ningún Mac se controla desde esta página.",
                            )))),
                    )
                    .child(
                        div()
                            .class("engine__side")
                            .child(checks([
                                t(L(
                                    "A Rust component installed directly on macOS",
                                    "Un composant Rust installé directement sur macOS",
                                    "Un componente Rust instalado directamente en macOS",
                                )),
                                t(L(
                                    "Connected to the RUNIX server, with secure authentication",
                                    "Connecté au serveur RUNIX, avec une authentification sécurisée",
                                    "Conectado al servidor RUNIX, con autenticación segura",
                                )),
                                t(L(
                                    "The scheduler gives it jobs; the Mac runs them with Apple's tools",
                                    "Le scheduler lui attribue des jobs ; le Mac les exécute avec les outils Apple",
                                    "El scheduler le asigna jobs; el Mac los ejecuta con las herramientas de Apple",
                                )),
                                t(L(
                                    "Logs, tests, archives and artifacts go back to the server",
                                    "Les logs, les tests, les archives et les artefacts reviennent au serveur",
                                    "Los logs, los tests, los archivos y los artefactos vuelven al servidor",
                                )),
                            ]))
                            .child(callout(t(L(
                                "One Mac is enough: RUNIX is developed without a fleet of machines, and your own Mac does the real iOS builds, the simulators and the exports.",
                                "Un seul Mac suffit : RUNIX se développe sans flotte de machines, et votre propre Mac fait les véritables builds iOS, les simulateurs et les exports.",
                                "Un solo Mac basta: RUNIX se desarrolla sin flota de máquinas, y tu propio Mac hace los builds reales de iOS, los simuladores y las exportaciones.",
                            )))),
                    ),
            ),
    );

    let real = section().class("section section--alt").id("real").child(
        div()
            .class("wrap")
            .child(head(
                "02",
                t(L("On your Mac", "Sur votre Mac", "En tu Mac")),
                t(L(
                    "What RUNIX really does on your Mac",
                    "Ce que RUNIX fait réellement sur votre Mac",
                    "Lo que RUNIX hace de verdad en tu Mac",
                )),
                "",
            ))
            .child(need_table(ctx, &ON_MAC)),
    );

    let architecture = section().class("section").id("architecture").child(
        div()
            .class("wrap")
            .child(head(
                "03",
                t(L("Architecture", "Architecture", "Arquitectura")),
                t(L(
                    "One server, one native agent, four engines",
                    "Un serveur, un agent natif, quatre moteurs",
                    "Un servidor, un agente nativo, cuatro motores",
                )),
                "",
            ))
            .child(
                div()
                    .class("arch")
                    .child(
                        div()
                            .class("arch__layer")
                            .attr("data-reveal", "")
                            .style("--i:0")
                            .child(span().class("arch__label").text("RUNIX Server"))
                            .child(div().class("arch__nodes").children(
                                SERVER.map(|part| {
                                    span().class("arch__node").child(span().text(part))
                                }),
                            )),
                    )
                    .child(
                        div()
                            .class("arch__link")
                            .attr("aria-hidden", "true")
                            .children([span(), span(), span()]),
                    )
                    .child(
                        div()
                            .class("arch__layer arch__layer--mac")
                            .attr("data-reveal", "")
                            .style("--i:1;--d:80ms")
                            .child(span().class("arch__label").text("RUNIX Mac Agent"))
                            .child(
                                div()
                                    .class("arch__nodes")
                                    .child(span().class("arch__node").child(icon("runner")).child(
                                        span().text(t(L(
                                            "Native macOS agent · Rust",
                                            "Agent natif macOS · Rust",
                                            "Agente nativo de macOS · Rust",
                                        ))),
                                    ))
                                    .child(span().class("arch__node").child(icon("lock")).child(
                                        span().text(t(L(
                                            "Secure authentication",
                                            "Authentification sécurisée",
                                            "Autenticación segura",
                                        ))),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .class("arch__link")
                            .attr("aria-hidden", "true")
                            .children([span(), span(), span(), span()]),
                    ),
            )
            .child(
                div().class("grid grid--4 agent-engines").children(
                    AGENT_ENGINES
                        .iter()
                        .enumerate()
                        .map(|(i, (name, glyph, drives))| {
                            div()
                                .class("card card--line spot")
                                .attr("data-reveal", "")
                                .style(format!("--d:{}ms;--i:{i}", i * 70))
                                .child(span().class("brick__icon").child(icon(glyph)))
                                .child(h3().text(*name))
                                .child(chips("chips--mono", drives.iter().copied()))
                        }),
                ),
            ),
    );

    let agent = section().class("section section--alt").id("install").child(
        div()
            .class("wrap")
            .child(
                div()
                    .class("split")
                    .child(
                        div()
                            .child(head(
                                "04",
                                t(L("Installation", "Installation", "Instalación")),
                                t(L(
                                    "Three commands, then the Mac describes itself",
                                    "Trois commandes, puis le Mac se décrit lui-même",
                                    "Tres comandos, y luego el Mac se describe a sí mismo",
                                )),
                                t(L(
                                    "When it starts, the agent detects the machine and sends its capabilities to the RUNIX scheduler. Nothing is declared by hand: capabilities are detected, then validated on the machine.",
                                    "Au démarrage, l'agent détecte la machine et transmet ses capacités au scheduler RUNIX. Rien n'est déclaré à la main : les capacités sont détectées, puis validées sur la machine.",
                                    "Al arrancar, el agente detecta la máquina y envía sus capacidades al scheduler de RUNIX. Nada se declara a mano: las capacidades se detectan y luego se validan en la máquina.",
                                )),
                            ))
                            .child(chips("", AGENT_MODES.map(t)).attr("data-reveal", "")),
                    )
                    .child(command_window(ctx, "runix agent", &AGENT_COMMANDS)),
            )
            .child(
                h3().class("sub")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "What the agent detects by itself",
                        "Ce que l'agent détecte tout seul",
                        "Lo que el agente detecta por sí solo",
                    ))),
            )
            .child(ul().class("audit").children(DETECTS.iter().enumerate().map(|(i, what)| {
                li().attr("data-reveal", "")
                    .style(format!("--d:{}ms;--i:{i}", (i % 3) * 50))
                    .child(span().class("audit__beam").attr("aria-hidden", "true"))
                    .child(icon("check"))
                    .child(span().text(t(*what)))
            })))
            .child(
                div()
                    .class("split split--top")
                    .child(
                        div()
                            .child(
                                h3().class("sub sub--first")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "A capability system",
                                        "Un système de capacités",
                                        "Un sistema de capacidades",
                                    ))),
                            )
                            .child(
                                p().class("lead lead--sm")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "This is how RUNIX would identify your Mac. An illustrative configuration: the real one is detected and validated on the machine.",
                                        "Voici comment RUNIX identifierait votre Mac. Une configuration illustrative : la vraie est détectée et validée sur la machine.",
                                        "Así identificaría RUNIX tu Mac. Una configuración ilustrativa: la real se detecta y se valida en la máquina.",
                                    ))),
                            ),
                    )
                    .child(yaml_window("mac-native-01.yml", CAPABILITIES)),
            ),
    );

    let jobs = section().class("section").id("jobs").child(
        div()
            .class("wrap")
            .child(head(
                "05",
                "Jobs",
                t(L(
                    "The jobs RUNIX sends to your Mac",
                    "Les jobs que RUNIX envoie à votre Mac",
                    "Los jobs que RUNIX envía a tu Mac",
                )),
                "",
            ))
            .child(div().class("grid grid--bricks").children(JOBS.iter().enumerate().map(
                |(i, (name, glyph, what))| {
                    article()
                        .class("card brick spot")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", i * 70))
                        .child(span().class("brick__icon").child(icon(glyph)))
                        .child(h3().text(*name))
                        .child(p().text(t(*what)))
                },
            )))
            .child(
                div()
                    .class("split split--top")
                    .child(
                        div()
                            .child(
                                h3().class("sub sub--first")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "A workflow with nothing simulated",
                                        "Un workflow sans rien de simulé",
                                        "Un workflow sin nada simulado",
                                    ))),
                            )
                            .child(
                                p().class("lead lead--sm")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "The checks run on Linux, then the build, the tests and the archive run on the Mac, in the mac-native pool. Every job is real.",
                                        "Les contrôles tournent sous Linux, puis le build, les tests et l'archive tournent sur le Mac, dans le pool mac-native. Chaque job est réel.",
                                        "Las comprobaciones corren en Linux, y luego el build, los tests y el archivo corren en el Mac, en el pool mac-native. Cada job es real.",
                                    ))),
                            )
                            .child(
                                ul().class("verdict")
                                    .attr("data-reveal", "")
                                    .children(
                                        [
                                            ("checks", super::apple_content::Need::Linux),
                                            ("ios_build", super::apple_content::Need::MacNative),
                                            ("ios_tests", super::apple_content::Need::MacNative),
                                            ("archive", super::apple_content::Need::MacNative),
                                        ]
                                        .map(|(job, need)| {
                                            li().child(code().text(job))
                                                .child(span().class("verdict__line"))
                                                .child(need_badge(ctx, need))
                                        }),
                                    ),
                            )
                            .child(callout(t(L(
                                "An example to adapt to the versions of Xcode, the schemes and the simulators installed. It is not an operational workflow at this stage.",
                                "Un exemple à adapter aux versions de Xcode, aux schemes et aux simulateurs installés. Ce n'est pas un workflow opérationnel à ce stade.",
                                "Un ejemplo que hay que adaptar a las versiones de Xcode, a los schemes y a los simuladores instalados. No es un workflow operativo en esta fase.",
                            )))),
                    )
                    .child(yaml_window("ios.yml", WORKFLOW)),
            ),
    );

    let pools = section().class("section section--alt").id("pools").child(
        div()
            .class("wrap")
            .child(head(
                "06",
                "Pools",
                t(L(
                    "Pools of machines, even with a single Mac",
                    "Des pools de machines, même avec un seul Mac",
                    "Pools de máquinas, incluso con un solo Mac",
                )),
                t(L(
                    "Your Mac can belong to mac-native and mac-ios at the same time, within its capabilities and its permissions. No Mac joins mac-release yet: it needs signing, which no agent looks for.",
                    "Votre Mac peut appartenir en même temps à mac-native et mac-ios, sous réserve de ses capacités et de ses permissions. Aucun Mac ne rejoint encore mac-release : il faut la signature, qu'aucun agent ne cherche.",
                    "Tu Mac puede pertenecer a la vez a mac-native y mac-ios, según sus capacidades y sus permisos. Ningún Mac se une aún a mac-release: requiere la firma, que ningún agente busca.",
                )),
            ))
            .child(ul().class("plan pools").children(POOLS.iter().enumerate().map(
                |(i, (name, need, what))| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 3) * 50))
                        .child(
                            span()
                                .class("pools__text")
                                .child(code().text(*name))
                                .child(small().text(t(*what))),
                        )
                        .child(need_badge(ctx, *need))
                },
            ))),
    );

    let security = section().class("section").id("security").child(
        div()
            .class("wrap")
            .child(head(
                "07",
                t(L("Security", "Sécurité", "Seguridad")),
                t(L(
                    "Your Mac stays yours",
                    "Votre Mac reste le vôtre",
                    "Tu Mac sigue siendo tuyo",
                )),
                t(L(
                    "A CI job can run arbitrary code. RUNIX must not let any pipeline reach your Apple certificates, your personal files or your SSH keys.",
                    "Un job CI peut exécuter du code arbitraire. RUNIX ne doit pas laisser n'importe quel pipeline accéder à vos certificats Apple, à vos fichiers personnels ou à vos clés SSH.",
                    "Un job de CI puede ejecutar código arbitrario. RUNIX no debe dejar que cualquier pipeline acceda a tus certificados de Apple, a tus archivos personales o a tus claves SSH.",
                )),
            ))
            .child(ul().class("policies__list").children(SECURITY.iter().enumerate().map(
                |(i, rule)| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 2) * 70))
                        .child(icon("lock"))
                        .child(span().text(t(*rule)))
                },
            ))),
    );

    let priorities = section().class("section section--alt").id("priorities").child(
        div()
            .class("wrap")
            .child(head(
                "08",
                t(L("Priorities", "Priorités", "Prioridades")),
                t(L(
                    "Official from the first phases, not added at the end",
                    "Officiel dès les premières phases, pas ajouté à la fin",
                    "Oficial desde las primeras fases, no añadido al final",
                )),
                "",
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
                p().class("lead lead--goal")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "The goal: the RUNIX server runs locally or on a server, your Mac connects as a real build machine, RUNIX gives it jobs, and your Mac runs them with Apple's tools.",
                        "L'objectif : le serveur RUNIX fonctionne en local ou sur un serveur, votre Mac se connecte comme une véritable machine de build, RUNIX lui attribue des jobs, et votre Mac les exécute avec les outils Apple.",
                        "El objetivo: el servidor RUNIX funciona en local o en un servidor, tu Mac se conecta como una verdadera máquina de build, RUNIX le asigna jobs, y tu Mac los ejecuta con las herramientas de Apple.",
                    ))),
            )
            .child(
                div()
                    .class("more more--actions")
                    .attr("data-reveal", "")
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
                    ))
                    .child(button_link(
                        ctx.page(PageKind::Lab).href(),
                        "btn--ghost",
                        vec![span().text("RUNIX LAB").into(), icon("arrow").into()],
                    )),
            ),
    );

    let content = main()
        .class("page")
        .child(page_hero(ctx, PageKind::Mac, title, lead))
        .child(live)
        .child(real)
        .child(architecture)
        .child(agent)
        .child(jobs)
        .child(pools)
        .child(security)
        .child(priorities)
        .child(cta(ctx));
    layout(ctx, &format!("{title} — RUNIX"), lead, content)
}
