//! The RUNIX LAB page: a whole CI infrastructure on one computer, with real Linux
//! containers and simulated machines, and what is real and what is not said plainly.

use paquets::prelude::*;

use super::lab_content::{
    BENCHMARK_COMMANDS, CONTROL_COMMANDS, DOCKER_FUNCTIONS, ENGINES, EXECUTION_MODES,
    FAULT_COMMANDS, FAULTS, HYBRID_PIPELINE, IMAGES, Kind, LIFECYCLE, MAC_JOB, MAC_MODES,
    MAC_SIMULATES, MACHINE_PROFILE, MODES, PLAN, PROFILES, REALITY, REPORT, RESOURCES, SCALES,
    SERVICES, STRESS, STRESS_TARGETS,
};
use super::pages::{Ctx, button_link, checks, chips, cta, head, layout, page_hero};
use super::yaml;
use crate::i18n::L;
use crate::icons::icon;
use crate::islands;
use crate::routes::Page as PageKind;

/// The words of the lab, lit one after the other.
pub const MOTTO: [&str; 5] = ["Simulate.", "Execute.", "Break.", "Recover.", "Benchmark."];

/// A pill saying how something exists: real, Docker, simulated, or both.
pub fn kind_badge(ctx: &Ctx<'_>, kind: Kind) -> Element {
    span()
        .class("kind")
        .attr("data-kind", kind.key())
        .text(ctx.t(kind.label()))
}

/// The motto of the lab.
pub fn motto() -> Element {
    p().class("motto")
        .attr("data-reveal", "")
        .style("--d:140ms")
        .children(
            MOTTO
                .iter()
                .enumerate()
                .map(|(i, word)| span().style(format!("--i:{i}")).text(*word)),
        )
}

/// A plain warning: what the lab does not do.
pub fn callout(text: &'static str) -> Element {
    p().class("callout")
        .attr("data-reveal", "")
        .child(icon("lock"))
        .child(span().text(text))
}

/// A window of commands, each with its copy button.
pub fn command_window(ctx: &Ctx<'_>, title: &'static str, commands: &[&'static str]) -> Element {
    div()
        .class("window")
        .attr("data-reveal", "right")
        .child(
            div()
                .class("window__bar")
                .child(span())
                .child(span())
                .child(span())
                .child(em().text(title)),
        )
        .child(ul().class("cmds").children(commands.iter().map(|command| {
            li().child(code().text(*command)).child(
                button()
                    .class("copy")
                    .attr("type", "button")
                    .attr("data-copy", *command)
                    .attr("aria-label", ctx.t(L("Copy", "Copier", "Copiar")))
                    .child(icon("copy"))
                    .child(icon("check")),
            )
        })))
        .child(p().class("note note--in").text(ctx.t(L(
            "Proposed commands: the design of the CLI, not commands that exist yet.",
            "Commandes proposées : la conception du CLI, pas des commandes déjà implémentées.",
            "Comandos propuestos: el diseño de la CLI, no comandos ya implementados.",
        ))))
}

/// A window showing a highlighted YAML file.
pub fn yaml_window(file: &'static str, source: &str) -> Element {
    div()
        .class("window")
        .attr("data-reveal", "right")
        .child(
            div()
                .class("window__bar")
                .child(span())
                .child(span())
                .child(span())
                .child(em().text(file)),
        )
        .child(
            div().class("window__panel").child(
                pre()
                    .class("code")
                    .child(code().html(yaml::highlight(source))),
            ),
        )
}

pub fn lab(ctx: &Ctx<'_>) -> Page {
    let t = |text: L| ctx.t(text);
    let title = "Build an entire CI infrastructure without owning it";
    let lead = t(L(
        "RUNIX LAB is a local CI/CD laboratory, powered by Docker: a fleet of machines, pipelines, agents, queues, faults and jobs, on a single computer. No Mac server, no build farm to buy.",
        "RUNIX LAB est un laboratoire local de CI/CD, propulsé par Docker : un parc de machines, des pipelines, des agents, des files, des pannes et des jobs, sur un seul ordinateur. Aucun serveur Mac, aucune ferme de compilation à acheter.",
        "RUNIX LAB es un laboratorio local de CI/CD, impulsado por Docker: un parque de máquinas, pipelines, agentes, colas, fallos y jobs, en un solo ordenador. Ningún servidor Mac, ninguna granja de compilación que comprar.",
    ));

    let live = section().class("section").id("live").child(
        div()
            .class("wrap")
            .child(head(
                "01",
                t(L("Live lab", "Laboratoire en direct", "Laboratorio en directo")),
                t(L(
                    "A fleet of machines in your browser",
                    "Un parc de machines dans votre navigateur",
                    "Un parque de máquinas en tu navegador",
                )),
                t(L(
                    "Jobs arrive, the scheduler places each one on a compatible machine: Linux jobs on real containers, Mac and ARM jobs on simulated agents. Change the size of the lab, take a machine offline, slow the network down, and watch the queue recover.",
                    "Des jobs arrivent, le scheduler place chacun sur une machine compatible : les jobs Linux sur de vrais conteneurs, les jobs Mac et ARM sur des agents simulés. Changez la taille du laboratoire, coupez une machine, ralentissez le réseau, et regardez la file se rétablir.",
                    "Llegan jobs y el scheduler coloca cada uno en una máquina compatible: los jobs Linux en contenedores reales, los jobs Mac y ARM en agentes simulados. Cambia el tamaño del laboratorio, desconecta una máquina, ralentiza la red y observa cómo se recupera la cola.",
                )),
            ))
            .child(
                div()
                    .class("engine")
                    .child(
                        div()
                            .class("engine__demo")
                            .attr("data-reveal", "zoom")
                            .child(island("lab", ctx.lang().code(), islands::lab))
                            .child(p().class("note").text(t(L(
                                "Design preview: this whole fleet is a simulation running in your browser, compiled from Rust to WebAssembly.",
                                "Aperçu de conception : tout ce parc est une simulation qui tourne dans votre navigateur, compilée de Rust vers WebAssembly.",
                                "Vista previa de diseño: todo este parque es una simulación que corre en tu navegador, compilada de Rust a WebAssembly.",
                            )))),
                    )
                    .child(
                        div()
                            .class("engine__side")
                            .child(checks([
                                t(L(
                                    "The server, the API, the workflow engine, the scheduler and the queue are the real ones",
                                    "Le serveur, l'API, le moteur de workflows, le scheduler et la file sont les vrais",
                                    "El servidor, la API, el motor de workflows, el scheduler y la cola son los reales",
                                )),
                                t(L(
                                    "Linux jobs really run, in Docker containers",
                                    "Les jobs Linux s'exécutent réellement, dans des conteneurs Docker",
                                    "Los jobs Linux se ejecutan de verdad, en contenedores Docker",
                                )),
                                t(L(
                                    "Mac and ARM machines are logical: status, capabilities and jobs are simulated",
                                    "Les machines Mac et ARM sont logiques : statut, capacités et jobs sont simulés",
                                    "Las máquinas Mac y ARM son lógicas: estado, capacidades y jobs son simulados",
                                )),
                                t(L(
                                    "10, 20, 50 or 100 logical machines; real containers stay within your memory and CPU",
                                    "10, 20, 50 ou 100 machines logiques ; les conteneurs réels restent ajustés à votre mémoire et à votre CPU",
                                    "10, 20, 50 o 100 máquinas lógicas; los contenedores reales se ajustan a tu memoria y tu CPU",
                                )),
                            ]))
                            .child(callout(t(L(
                                "The important limit: a Linux container is not macOS. Real Xcode builds, iOS simulators and Apple signing run on a real Mac: yours, through the RUNIX Mac agent.",
                                "La limite importante : un conteneur Linux ne reproduit pas macOS. Les vrais builds Xcode, les simulateurs iOS et la signature Apple tournent sur un vrai Mac : le vôtre, par l'agent Mac de RUNIX.",
                                "El límite importante: un contenedor Linux no es macOS. Los builds reales de Xcode, los simuladores de iOS y la firma de Apple corren en un Mac real: el tuyo, mediante el agente Mac de RUNIX.",
                            )))),
                    ),
            ),
    );

    let reality = section().class("section section--alt").id("reality").child(
        div()
            .class("wrap")
            .child(head(
                "02",
                t(L("Real or simulated", "Réel ou simulé", "Real o simulado")),
                t(L(
                    "What is real, what is simulated",
                    "Ce qui est réel, ce qui est simulé",
                    "Lo que es real, lo que es simulado",
                )),
                t(L(
                    "RUNIX never lets a simulation pass for the real thing: every result is marked in the interface, the logs and the reports.",
                    "RUNIX ne laisse jamais une simulation passer pour du réel : chaque résultat est marqué dans l'interface, les logs et les rapports.",
                    "RUNIX nunca deja que una simulación pase por real: cada resultado se marca en la interfaz, los logs y los informes.",
                )),
            ))
            .child(dl().class("reality").children(REALITY.iter().enumerate().map(
                |(i, (what, kind, detail))| {
                    let detail = t(*detail);
                    div()
                        .class("reality__row")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 4) * 50))
                        .child(dt().text(t(*what)))
                        .child(
                            dd().child(kind_badge(ctx, *kind))
                                .child((!detail.is_empty()).then(|| small().text(detail))),
                        )
                },
            ))),
    );

    let modes = section().class("section").id("modes").child(
        div()
            .class("wrap")
            .child(head(
                "03",
                t(L("Three modes", "Trois modes", "Tres modos")),
                t(L(
                    "Real, simulated, or both in one pipeline",
                    "Réel, simulé, ou les deux dans un même pipeline",
                    "Real, simulado, o ambos en un mismo pipeline",
                )),
                "",
            ))
            .child(div().class("grid grid--3").children(MODES.iter().enumerate().map(
                |(i, (name, kind, what, items))| {
                    div()
                        .class("card card--line spot mode")
                        .attr("data-reveal", "")
                        .attr("data-kind", kind.key())
                        .style(format!("--d:{}ms", i * 80))
                        .child(span().class("mode__name").text(*name))
                        .child(p().text(t(*what)))
                        .child(chips("", items.iter().map(|item| ctx.t(*item))))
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
                                        "A hybrid pipeline",
                                        "Un pipeline hybride",
                                        "Un pipeline híbrido",
                                    ))),
                            )
                            .child(
                                p().class("lead lead--sm")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "RUNIX really runs the Linux tests, simulates the macOS job, then really runs a Linux step that builds a test release folder. The result is explicitly marked as hybrid.",
                                        "RUNIX exécute réellement les tests Linux, simule le job macOS, puis exécute réellement une étape Linux qui génère un dossier de release de test. Le résultat est marqué explicitement comme hybride.",
                                        "RUNIX ejecuta de verdad los tests de Linux, simula el job de macOS y luego ejecuta de verdad un paso Linux que genera una carpeta de release de prueba. El resultado se marca explícitamente como híbrido.",
                                    ))),
                            )
                            .child(
                                ul().class("verdict")
                                    .attr("data-reveal", "")
                                    .children(
                                        [
                                            ("linux", Kind::Real),
                                            ("macos", Kind::Simulated),
                                            ("release", Kind::Mixed),
                                        ]
                                        .map(|(job, kind)| {
                                            li().child(code().text(job))
                                                .child(span().class("verdict__line"))
                                                .child(kind_badge(ctx, kind))
                                        }),
                                    ),
                            ),
                    )
                    .child(yaml_window("hybrid.yml", HYBRID_PIPELINE)),
            ),
    );

    let docker = section().class("section section--alt").id("docker").child(
        div()
            .class("wrap")
            .child(head(
                "04",
                "Docker Machine Engine",
                t(L(
                    "Real machines, made of containers",
                    "De vraies machines, faites de conteneurs",
                    "Máquinas reales, hechas de contenedores",
                )),
                t(L(
                    "A Docker executor written in Rust drives Docker through its API. Compose only starts the development environment: that separation is what will let RUNIX run on real machines later.",
                    "Un exécuteur Docker écrit en Rust pilote Docker par son API. Compose ne sert qu'à démarrer l'environnement de développement : c'est cette séparation qui permettra ensuite d'utiliser RUNIX sur de véritables machines.",
                    "Un ejecutor Docker escrito en Rust controla Docker mediante su API. Compose solo arranca el entorno de desarrollo: esa separación es la que permitirá usar RUNIX en máquinas reales más adelante.",
                )),
            ))
            .child(ol().class("steps steps--chain").children(LIFECYCLE.iter().enumerate().map(
                |(i, step)| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", i * 50))
                        .child(span().class("steps__num").text(format!("{}", i + 1)))
                        .child(span().text(t(*step)))
                },
            )))
            .child(
                h3().class("sub")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "Six ways to give a job its machine",
                        "Six façons de donner sa machine à un job",
                        "Seis formas de dar su máquina a un job",
                    ))),
            )
            .child(dl().class("stack").children(EXECUTION_MODES.iter().enumerate().map(
                |(i, (mode, what))| {
                    div()
                        .class("stack__row")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 3) * 60))
                        .child(dt().text(*mode))
                        .child(dd().text(t(*what)))
                },
            )))
            .child(callout(t(L(
                "Shared containers are not a strong isolation between users: RUNIX prefers ephemeral containers for sensitive jobs and for branches it does not trust.",
                "Des conteneurs partagés ne sont pas une isolation forte entre utilisateurs : RUNIX privilégie les conteneurs éphémères pour les jobs sensibles et les branches non fiables.",
                "Los contenedores compartidos no son un aislamiento fuerte entre usuarios: RUNIX prefiere contenedores efímeros para los jobs sensibles y las ramas no fiables.",
            ))))
            .child(
                h3().class("sub")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "What the engine does",
                        "Ce que fait le moteur",
                        "Lo que hace el motor",
                    ))),
            )
            .child(chips("chips--wave", DOCKER_FUNCTIONS.map(t)).attr("data-reveal", ""))
            .child(
                h3().class("sub")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "A catalogue of Linux images",
                        "Un catalogue d'images Linux",
                        "Un catálogo de imágenes Linux",
                    ))),
            )
            .child(ul().class("images").children(IMAGES.iter().enumerate().map(
                |(i, (name, what))| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 4) * 50))
                        .child(code().text(format!("runix-linux-{name}")))
                        .child(span().text(t(*what)))
                },
            ))),
    );

    let mac = section().class("section").id("mac").child(
        div()
            .class("wrap")
            .child(
                div()
                    .class("split")
                    .child(
                        div()
                            .child(head(
                                "05",
                                "Mac Simulation Engine",
                                t(L(
                                    "A Mac fleet, without a single Mac",
                                    "Un parc de Mac, sans un seul Mac",
                                    "Un parque de Mac, sin un solo Mac",
                                )),
                                t(L(
                                    "RUNIX does not try to install macOS in Docker. It simulates the Mac machine layer: the scheduler sees a machine and its capabilities, and a job simulator plays what cannot run without macOS. Swift tools that work on Linux are not simulated: they really run.",
                                    "RUNIX ne tente pas d'installer macOS dans Docker. Il simule la couche machine Mac : le scheduler voit une machine et ses capacités, et un simulateur de job joue ce qui est impossible sans macOS. Les outils Swift qui fonctionnent sous Linux ne sont pas simulés : ils tournent réellement.",
                                    "RUNIX no intenta instalar macOS en Docker. Simula la capa de máquina Mac: el scheduler ve una máquina y sus capacidades, y un simulador de jobs reproduce lo que es imposible sin macOS. Las herramientas de Swift que funcionan en Linux no se simulan: se ejecutan de verdad.",
                                )),
                            ))
                            .child(checks(MAC_JOB.map(t))),
                    )
                    .child(yaml_window("macos-simulator-01.yml", MACHINE_PROFILE)),
            )
            .child(callout(t(L(
                "The results of this engine are not Apple builds that were really compiled. This machine is a simulation object in RUNIX: it does not claim to be a real Mac.",
                "Les résultats de ce moteur ne sont pas des builds Apple réellement compilés. Cette machine est un objet de simulation dans RUNIX : elle ne prétend pas être un véritable Mac.",
                "Los resultados de este motor no son builds de Apple compilados de verdad. Esta máquina es un objeto de simulación en RUNIX: no pretende ser un Mac real.",
            ))))
            .child(chips("chips--mono chips--wave", MAC_SIMULATES).attr("data-reveal", ""))
            .child(div().class("grid grid--2 mac-modes").children(MAC_MODES.iter().enumerate().map(
                |(i, (name, when, items))| {
                    div()
                        .class("card card--line spot")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms", i * 90))
                        .child(
                            span()
                                .class("card__num")
                                .text(format!("MODE {}", i + 1)),
                        )
                        .child(h3().text(t(*name)))
                        .child(p().text(t(*when)))
                        .child(chips("", items.iter().map(|item| ctx.t(*item))))
                },
            )))
            .child(
                p().class("lead lead--sm")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "The workflows do not need to be rewritten to move from the simulated Mac to the real one.",
                        "Les workflows n'ont pas besoin d'être réécrits pour passer du Mac simulé au Mac réel.",
                        "Los workflows no necesitan reescribirse para pasar del Mac simulado al Mac real.",
                    ))),
            )
            .child(
                div()
                    .class("more more--actions")
                    .attr("data-reveal", "")
                    .child(button_link(
                        ctx.page(PageKind::Apple).href(),
                        "btn--primary",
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
    );

    let faults = section().class("section section--alt").id("faults").child(
        div()
            .class("wrap")
            .child(head(
                "06",
                "Failure Simulator",
                t(L(
                    "Break everything, on purpose",
                    "Tout casser, exprès",
                    "Romperlo todo, a propósito",
                )),
                t(L(
                    "No extra server is needed to test infrastructure problems: the lab injects them, and RUNIX has to recover.",
                    "Aucun serveur supplémentaire n'est nécessaire pour tester les problèmes d'infrastructure : le laboratoire les injecte, et RUNIX doit s'en remettre.",
                    "No hace falta ningún servidor adicional para probar los problemas de infraestructura: el laboratorio los inyecta, y RUNIX tiene que recuperarse.",
                )),
            ))
            .child(div().class("grid grid--4").children(FAULTS.iter().enumerate().map(
                |(i, (family, glyph, list))| {
                    div()
                        .class("card spot fault")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", i * 70))
                        .child(span().class("fault__icon").child(icon(glyph)))
                        .child(h3().text(t(*family)))
                        .child(ul().children(list.iter().map(|fault| li().text(t(*fault)))))
                },
            )))
            .child(
                div().class("split split--top").child(div().child(
                    p().class("lead lead--sm").attr("data-reveal", "").text(t(L(
                        "Each fault is a command: easy to script, to replay and to put in a scenario.",
                        "Chaque panne est une commande : facile à scripter, à rejouer et à mettre dans un scénario.",
                        "Cada fallo es un comando: fácil de automatizar, de repetir y de incluir en un escenario.",
                    ))),
                ))
                .child(command_window(ctx, "runix lab fault", &FAULT_COMMANDS)),
            ),
    );

    let stress = section().class("section").id("stress").child(
        div()
            .class("wrap")
            .child(head(
                "07",
                "Stress · Benchmark",
                t(L(
                    "RUNIX tests itself, on one computer",
                    "RUNIX se teste lui-même, sur un ordinateur",
                    "RUNIX se prueba a sí mismo, en un ordenador",
                )),
                t(L(
                    "Simulated agents cost almost nothing: a thousand of them are enough to push the queue, the scheduler and the API to their limits.",
                    "Les agents simulés ne coûtent presque rien : un millier suffit à pousser la file, le scheduler et l'API dans leurs retranchements.",
                    "Los agentes simulados no cuestan casi nada: un millar basta para llevar la cola, el scheduler y la API al límite.",
                )),
            ))
            .child(ul().class("stats stats--lab").children(STRESS.iter().enumerate().map(
                |(i, (value, label))| {
                    li().style(format!("--i:{i}"))
                        .child(
                            strong().child(
                                span()
                                    .attr("data-reveal", "")
                                    .attr("data-count", *value)
                                    .text(*value),
                            ),
                        )
                        .child(span().text(t(*label)))
                },
            )))
            .child(chips("chips--mono chips--wave", STRESS_TARGETS).attr("data-reveal", ""))
            .child(
                div()
                    .class("split split--top")
                    .child(
                        div()
                            .child(
                                h3().class("sub sub--first")
                                    .attr("data-reveal", "")
                                    .text(t(L(
                                        "What a report holds",
                                        "Ce que contient un rapport",
                                        "Lo que contiene un informe",
                                    ))),
                            )
                            .child(
                                div()
                                    .class("latency")
                                    .attr("data-reveal", "")
                                    .attr("aria-hidden", "true")
                                    .children(["p50", "p95", "p99"].map(|name| {
                                        div()
                                            .attr("data-kind", name)
                                            .child(span().text(name))
                                            .child(el("i"))
                                    })),
                            )
                            .child(chips("", REPORT.map(t)).attr("data-reveal", "")),
                    )
                    .child(command_window(ctx, "runix lab benchmark", &BENCHMARK_COMMANDS)),
            ),
    );

    let hardware = section().class("section section--alt").id("hardware").child(
        div()
            .class("wrap")
            .child(head(
                "08",
                "Virtual Hardware Profiles",
                t(L(
                    "Hardware you do not have to buy",
                    "Du matériel que vous n'avez pas à acheter",
                    "Hardware que no tienes que comprar",
                )),
                t(L(
                    "Profiles are logical: they are not the resources really given to the containers.",
                    "Les profils sont logiques : ils ne sont pas les ressources réellement allouées aux conteneurs.",
                    "Los perfiles son lógicos: no son los recursos que realmente se asignan a los contenedores.",
                )),
            ))
            .child(div().class("grid grid--4 profiles").children(PROFILES.iter().enumerate().map(
                |(i, (name, cpu, memory, kind))| {
                    div()
                        .class("runner spot profile")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms;--i:{i}", (i % 4) * 60))
                        .child(
                            div()
                                .class("runner__top")
                                .child(strong().text(*name))
                                .child(kind_badge(ctx, *kind)),
                        )
                        .child(
                            dl().child(dt().text("CPU"))
                                .child(dd().text(cpu.to_string()))
                                .child(dt().text("RAM"))
                                .child(dd().text(format!("{memory} GB"))),
                        )
                        .child(
                            div()
                                .class("profile__bars")
                                .attr("aria-hidden", "true")
                                .child(el("i").style(format!("--w:{}%", cpu * 100 / 16)))
                                .child(el("i").style(format!("--w:{}%", memory * 100 / 64))),
                        )
                },
            )))
            .child(
                h3().class("sub")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "Four numbers RUNIX never mixes up",
                        "Quatre chiffres que RUNIX ne confond jamais",
                        "Cuatro cifras que RUNIX nunca confunde",
                    ))),
            )
            .child(dl().class("stack").children(RESOURCES.iter().enumerate().map(
                |(i, (name, what))| {
                    div()
                        .class("stack__row")
                        .attr("data-reveal", "")
                        .style(format!("--d:{}ms", i * 60))
                        .child(dt().text(t(*name)))
                        .child(dd().text(t(*what)))
                },
            ))),
    );

    let control = section().class("section").id("control").child(
        div()
            .class("wrap")
            .child(
                div()
                    .class("split")
                    .child(
                        div()
                            .child(head(
                                "09",
                                "Simulation Controller",
                                t(L(
                                    "One command starts a whole fleet",
                                    "Une commande démarre tout un parc",
                                    "Un comando arranca todo un parque",
                                )),
                                t(L(
                                    "These sizes count logical machines. Real Docker machines are limited by your computer; simulated agents can be far more numerous.",
                                    "Ces tailles comptent des machines logiques. Les machines Docker réelles sont limitées par votre ordinateur ; les agents simulés peuvent être bien plus nombreux.",
                                    "Estos tamaños cuentan máquinas lógicas. Las máquinas Docker reales están limitadas por tu ordenador; los agentes simulados pueden ser muchos más.",
                                )),
                            ))
                            .child(dl().class("facts facts--one").children(SCALES.iter().map(
                                |(mode, what)| {
                                    div()
                                        .class("facts__row")
                                        .attr("data-reveal", "")
                                        .child(dt().text(*mode))
                                        .child(dd().text(t(*what)))
                                },
                            ))),
                    )
                    .child(command_window(ctx, "runix lab", &CONTROL_COMMANDS)),
            )
            .child(
                h3().class("sub")
                    .attr("data-reveal", "")
                    .text(t(L(
                        "The services of the local environment",
                        "Les services de l'environnement local",
                        "Los servicios del entorno local",
                    ))),
            )
            .child(ul().class("images").children(SERVICES.iter().enumerate().map(
                |(i, (name, role))| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 4) * 50))
                        .child(code().text(*name))
                        .child(span().text(t(*role)))
                },
            ))),
    );

    let plan = section().class("section section--alt").id("plan").child(
        div()
            .class("wrap")
            .child(head(
                "10",
                t(L("Zero-budget plan", "Plan à zéro budget", "Plan de presupuesto cero")),
                t(L(
                    "Thirty steps, each one testable on your computer",
                    "Trente étapes, toutes testables sur votre ordinateur",
                    "Treinta pasos, todos comprobables en tu ordenador",
                )),
                t(L(
                    "Almost the whole platform can be developed with one computer, without a fleet of hardware.",
                    "Presque toute la plateforme peut être développée avec un seul ordinateur, sans parc matériel.",
                    "Casi toda la plataforma puede desarrollarse con un solo ordenador, sin un parque de hardware.",
                )),
            ))
            .child(ol().class("plan").children(PLAN.iter().enumerate().map(|(i, (name, kind))| {
                li().attr("data-reveal", "")
                    .style(format!("--d:{}ms", (i % 5) * 40))
                    .child(span().class("plan__num").text(format!("{:02}", i + 1)))
                    .child(strong().text(t(*name)))
                    .child(kind_badge(ctx, *kind))
            }))),
    );

    let engines = section().class("section").id("engines").child(
        div()
            .class("wrap")
            .child(head(
                "11",
                t(L("Inside the lab", "Dans le laboratoire", "Dentro del laboratorio")),
                t(L(
                    "An official part of RUNIX, made of eleven engines",
                    "Une partie officielle de RUNIX, faite de onze moteurs",
                    "Una parte oficial de RUNIX, hecha de once motores",
                )),
                t(L(
                    "The lab is not a small external tool: it is also the platform that validates RUNIX.",
                    "Le laboratoire n'est pas un petit outil externe : c'est aussi la plateforme qui valide RUNIX.",
                    "El laboratorio no es una pequeña herramienta externa: también es la plataforma que valida RUNIX.",
                )),
            ))
            .child(ul().class("images images--engines").children(ENGINES.iter().enumerate().map(
                |(i, (name, what))| {
                    li().attr("data-reveal", "")
                        .style(format!("--d:{}ms", (i % 4) * 50))
                        .child(strong().text(*name))
                        .child(span().text(t(*what)))
                },
            ))),
    );

    let content = main()
        .class("page")
        .child(
            page_hero(ctx, PageKind::Lab, title, lead)
                .class("phero--lab")
                .child(div().class("wrap").child(motto())),
        )
        .child(live)
        .child(reality)
        .child(modes)
        .child(docker)
        .child(mac)
        .child(faults)
        .child(stress)
        .child(hardware)
        .child(control)
        .child(plan)
        .child(engines)
        .child(cta(ctx));
    layout(ctx, &format!("RUNIX LAB — {title}"), lead, content)
}
