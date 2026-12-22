//! What the site says about RUNIX: the bricks, the modules, the signature features, the
//! stack, the principles and the roadmap, in English, French and Spanish.

use crate::i18n::{L, same};

/// Who designs and develops RUNIX.
pub const AUTHOR: &str = "Maxime Nathan Lestage";

// ----- Positioning ----------------------------------------------------------------------

/// The identity card of the project: label, value.
pub const POSITIONING: [(L, L); 8] = [
    (L("Name", "Nom", "Nombre"), same("RUNIX")),
    (
        L("Category", "Catégorie", "Categoría"),
        same("CI/CD & Software Delivery Platform"),
    ),
    (
        L("Language", "Langage", "Lenguaje"),
        L(
            "Rust only, for every proprietary component",
            "Rust exclusivement, pour tout le code propriétaire",
            "Solo Rust, para todo el código propio",
        ),
    ),
    (
        L("Interface", "Interface", "Interfaz"),
        L(
            "Modern, responsive web app",
            "Web moderne et responsive",
            "Web moderna y adaptable",
        ),
    ),
    (
        L("Architecture", "Architecture", "Arquitectura"),
        L(
            "Distributed, modular, scalable",
            "Distribuée, modulaire, scalable",
            "Distribuida, modular, escalable",
        ),
    ),
    (
        L("Hosting", "Hébergement", "Alojamiento"),
        L(
            "Cloud, self-hosted, hybrid",
            "Cloud, auto-hébergé, hybride",
            "Nube, autoalojado, híbrido",
        ),
    ),
    (
        L("Execution", "Exécution", "Ejecución"),
        same("Linux · macOS · Windows"),
    ),
    (
        L("Built for", "Cible", "Pensado para"),
        L(
            "Individuals, teams, companies, open source projects",
            "Individuels, équipes, entreprises, projets open source",
            "Particulares, equipos, empresas, proyectos open source",
        ),
    ),
];

// ----- The five bricks ------------------------------------------------------------------

pub struct Brick {
    pub icon: &'static str,
    pub name: &'static str,
    pub text: L,
}

pub const BRICKS: [Brick; 5] = [
    Brick {
        icon: "engine",
        name: "Pipeline Engine",
        text: L(
            "The central engine: it defines, plans, orders, runs and supervises every pipeline.",
            "Le moteur central : il définit, planifie, ordonne, exécute et supervise chaque pipeline.",
            "El motor central: define, planifica, ordena, ejecuta y supervisa cada pipeline.",
        ),
    },
    Brick {
        icon: "runner",
        name: "Runner",
        text: L(
            "Autonomous agents that run jobs on machines, in containers or in isolated environments.",
            "Des agents autonomes qui exécutent les jobs sur des machines, dans des conteneurs ou des environnements isolés.",
            "Agentes autónomos que ejecutan los jobs en máquinas, contenedores o entornos aislados.",
        ),
    },
    Brick {
        icon: "source",
        name: "Source",
        text: L(
            "The link to your code: repositories, commits, branches, tags, pull requests and Git events.",
            "Le lien avec votre code : dépôts, commits, branches, tags, pull requests et événements Git.",
            "El vínculo con tu código: repositorios, commits, ramas, tags, pull requests y eventos Git.",
        ),
    },
    Brick {
        icon: "registry",
        name: "Registry",
        text: L(
            "Storage and management of artifacts, images, packages and deliverables.",
            "Gestion et stockage des artefacts, images, packages et livrables.",
            "Gestión y almacenamiento de artefactos, imágenes, paquetes y entregables.",
        ),
    },
    Brick {
        icon: "security",
        name: "Security",
        text: L(
            "Dependency, secret and vulnerability analysis, SBOM, security policies and signatures.",
            "Analyse des dépendances, secrets et vulnérabilités, SBOM, politiques de sécurité et signatures.",
            "Análisis de dependencias, secretos y vulnerabilidades, SBOM, políticas de seguridad y firmas.",
        ),
    },
];

// ----- Words that scroll by -------------------------------------------------------------

/// What starts a pipeline.
pub const TRIGGERS: [&str; 14] = [
    "push",
    "pull request",
    "merge request",
    "tag",
    "release",
    "webhook",
    "cron",
    "manual",
    "API",
    "pipeline → pipeline",
    "file change",
    "monorepo change",
    "branch created",
    "internal event",
];

/// What a workflow file can express.
pub const WORKFLOW_WORDS: [&str; 18] = [
    "variables",
    "secrets",
    "conditions",
    "expressions",
    "matrix",
    "depends_on",
    "environments",
    "steps",
    "plugins",
    "cache",
    "artifacts",
    "services",
    "containers",
    "timeout",
    "retry",
    "permissions",
    "approvals",
    "templates",
];

// ----- Engine, runners, sandbox, cache, security ----------------------------------------

pub const ENGINE_POINTS: [L; 6] = [
    L(
        "Declarative pipelines planned as a DAG, with an optimised schedule",
        "Pipelines déclaratifs planifiés en DAG, avec un ordonnancement optimisé",
        "Pipelines declarativos planificados como DAG, con una planificación optimizada",
    ),
    L(
        "Independent jobs in parallel, sequential steps, concurrency limits and priorities",
        "Jobs indépendants en parallèle, étapes séquentielles, limites de concurrence et priorités",
        "Jobs independientes en paralelo, pasos secuenciales, límites de concurrencia y prioridades",
    ),
    L(
        "Conditions, manual jobs and approvals before sensitive steps",
        "Conditions, jobs manuels et approbations avant les étapes sensibles",
        "Condiciones, jobs manuales y aprobaciones antes de los pasos sensibles",
    ),
    L(
        "Timeouts, configurable and selective retries, resume after an interruption",
        "Timeouts, retries configurables et sélectifs, reprise après interruption",
        "Timeouts, reintentos configurables y selectivos, reanudación tras una interrupción",
    ),
    L(
        "Reusable jobs and workflows, nested and multi-project pipelines",
        "Jobs et workflows réutilisables, pipelines imbriqués et multi-projets",
        "Jobs y workflows reutilizables, pipelines anidados y multiproyecto",
    ),
    L(
        "Pause, resume and cancel a single job or the whole pipeline",
        "Suspension, reprise et annulation d'un job ou du pipeline entier",
        "Pausa, reanudación y cancelación de un job o del pipeline entero",
    ),
];

/// Operating systems of the runners: name, architecture, first-class support.
pub const RUNNER_TARGETS: [(&str, &str, bool); 6] = [
    ("Linux", "x86_64", true),
    ("Linux", "ARM64", true),
    ("macOS", "Apple Silicon", true),
    ("Windows", "x86_64", true),
    ("macOS", "Intel", false),
    ("Windows", "ARM64", false),
];

/// What the scheduler weighs before it places a job.
pub const SCHEDULER_CRITERIA: [L; 12] = [
    L("Available CPU", "CPU disponibles", "CPU disponible"),
    L("Available RAM", "RAM disponible", "RAM disponible"),
    L("Disk space", "Espace disque", "Espacio en disco"),
    L("GPU capacity", "Capacités GPU", "Capacidad GPU"),
    L(
        "Operating system",
        "Système d'exploitation",
        "Sistema operativo",
    ),
    L("CPU architecture", "Architecture CPU", "Arquitectura CPU"),
    L("Runner tags", "Tags du runner", "Etiquetas del runner"),
    L("Region", "Région", "Región"),
    L("Current load", "Charge actuelle", "Carga actual"),
    L("Warm cache", "Cache disponible", "Caché disponible"),
    L(
        "Job duration history",
        "Historique des durées",
        "Historial de duraciones",
    ),
    L(
        "Pipeline priority",
        "Priorité du pipeline",
        "Prioridad del pipeline",
    ),
];

/// The layers of isolation around a job, from the outside in.
pub const SANDBOX_LAYERS: [L; 5] = [
    L(
        "Ephemeral machine or VM",
        "Machine éphémère ou VM",
        "Máquina efímera o VM",
    ),
    L(
        "Container · namespaces",
        "Conteneur · namespaces",
        "Contenedor · namespaces",
    ),
    L(
        "cgroups · CPU, RAM, disk, processes",
        "cgroups · CPU, RAM, disque, processus",
        "cgroups · CPU, RAM, disco, procesos",
    ),
    L(
        "seccomp · AppArmor",
        "seccomp · AppArmor",
        "seccomp · AppArmor",
    ),
    L(
        "Network policy · controlled DNS",
        "Politique réseau · DNS contrôlé",
        "Política de red · DNS controlado",
    ),
];

pub const SANDBOX_POINTS: [L; 5] = [
    L(
        "Hostile by default: a CI job runs code that may be malicious",
        "Hostile par défaut : un job CI exécute du code qui peut être malveillant",
        "Hostil por defecto: un job de CI ejecuta código que puede ser malicioso",
    ),
    L(
        "Network off, restricted, or behind allow and deny lists",
        "Réseau désactivé, limité, ou filtré par listes blanche et noire",
        "Red desactivada, restringida o filtrada por listas de permitidos y denegados",
    ),
    L(
        "No access to internal services or to cloud metadata endpoints",
        "Aucun accès aux services internes ni aux métadonnées cloud",
        "Sin acceso a los servicios internos ni a los metadatos de la nube",
    ),
    L(
        "Native isolation on Windows and macOS, within the real limits of each system",
        "Isolation native sous Windows et macOS, dans les contraintes réelles de chaque système",
        "Aislamiento nativo en Windows y macOS, dentro de los límites reales de cada sistema",
    ),
    L(
        "Everything is destroyed after the run",
        "Tout est détruit après l'exécution",
        "Todo se destruye tras la ejecución",
    ),
];

/// The cache explainer: task, hit, reason.
pub const CACHE_LINES: [(&str, bool, L); 5] = [
    (
        "fmt",
        true,
        L(
            "inputs unchanged since #1041",
            "entrées inchangées depuis #1041",
            "entradas sin cambios desde #1041",
        ),
    ),
    (
        "clippy",
        true,
        L(
            "same task signature",
            "même signature de tâche",
            "misma firma de tarea",
        ),
    ),
    (
        "test · api",
        false,
        L(
            "src/api/routes.rs changed",
            "src/api/routes.rs a changé",
            "src/api/routes.rs ha cambiado",
        ),
    ),
    (
        "test · web",
        true,
        L(
            "module not affected by the change",
            "module non affecté par le changement",
            "módulo no afectado por el cambio",
        ),
    ),
    (
        "build",
        false,
        L(
            "Cargo.lock: one dependency updated",
            "Cargo.lock : une dépendance mise à jour",
            "Cargo.lock: una dependencia actualizada",
        ),
    ),
];

pub const CACHE_POINTS: [L; 4] = [
    L(
        "Local, shared, remote and distributed caches, compressed, deduplicated and encrypted",
        "Caches local, partagé, distant et distribué, compressés, dédupliqués et chiffrés",
        "Cachés local, compartida, remota y distribuida, comprimidas, deduplicadas y cifradas",
    ),
    L(
        "Keys by branch, commit, system, architecture and environment, with expiry and quotas",
        "Clés par branche, commit, système, architecture et environnement, avec expiration et quotas",
        "Claves por rama, commit, sistema, arquitectura y entorno, con caducidad y cuotas",
    ),
    L(
        "Identical steps are detected and their results reused",
        "Les étapes identiques sont détectées et leurs résultats réutilisés",
        "Los pasos idénticos se detectan y sus resultados se reutilizan",
    ),
    L(
        "Every hit, miss and invalidation is explained, with the time it saved",
        "Chaque hit, miss et invalidation est expliqué, avec le temps économisé",
        "Cada hit, miss e invalidación se explica, con el tiempo ahorrado",
    ),
];

/// What the security engine checks: short name, what it is.
pub const SECURITY_CHECKS: [(&str, L); 8] = [
    (
        "SAST",
        L(
            "Static analysis of the code",
            "Analyse statique du code",
            "Análisis estático del código",
        ),
    ),
    (
        "SCA",
        L(
            "Dependencies and licences",
            "Dépendances et licences",
            "Dependencias y licencias",
        ),
    ),
    (
        "Secrets",
        L(
            "Leaks in Git, logs and artifacts",
            "Fuites dans Git, les logs et les artefacts",
            "Fugas en Git, logs y artefactos",
        ),
    ),
    (
        "DAST",
        L(
            "Dynamic analysis, in a controlled environment",
            "Analyse dynamique, en environnement contrôlé",
            "Análisis dinámico, en un entorno controlado",
        ),
    ),
    (
        "IaC",
        L(
            "Dockerfiles, manifests and infrastructure files",
            "Dockerfiles, manifests et fichiers d'infrastructure",
            "Dockerfiles, manifests y archivos de infraestructura",
        ),
    ),
    (
        "OCI",
        L(
            "Vulnerabilities in images",
            "Vulnérabilités des images",
            "Vulnerabilidades de las imágenes",
        ),
    ),
    (
        "SBOM",
        L(
            "SPDX and CycloneDX, per job, artifact and release",
            "SPDX et CycloneDX, par job, artefact et release",
            "SPDX y CycloneDX, por job, artefacto y release",
        ),
    ),
    (
        "Sign",
        L(
            "Signatures and provenance verified",
            "Signatures et provenance vérifiées",
            "Firmas y procedencia verificadas",
        ),
    ),
];

pub const POLICIES: [L; 6] = [
    L(
        "Block the release when a critical vulnerability is found",
        "Interdire la publication si une vulnérabilité critique est détectée",
        "Bloquear la publicación si se detecta una vulnerabilidad crítica",
    ),
    L(
        "Refuse unsigned artifacts",
        "Refuser les artefacts non signés",
        "Rechazar los artefactos sin firmar",
    ),
    L(
        "Require an SBOM for every release",
        "Imposer une SBOM pour chaque release",
        "Exigir un SBOM para cada release",
    ),
    L(
        "Require an approval before a deployment",
        "Exiger une approbation avant un déploiement",
        "Exigir una aprobación antes de un despliegue",
    ),
    L(
        "Require isolated runners for forks",
        "Exiger des runners isolés pour les forks",
        "Exigir runners aislados para los forks",
    ),
    L(
        "Forbid network access to chosen jobs",
        "Interdire l'accès réseau à certains jobs",
        "Prohibir el acceso a la red a ciertos jobs",
    ),
];

// ----- The ten signature features -------------------------------------------------------

pub struct Signature {
    pub name: &'static str,
    pub text: L,
}

pub const SIGNATURES: [Signature; 10] = [
    Signature {
        name: "Pipeline Replay Engine",
        text: L(
            "Replay a past pipeline with the same declared inputs, tool versions and artifacts, when the environment allows that reproducibility.",
            "Rejouer un pipeline historique avec les mêmes inputs déclarés, les mêmes versions d'outils et les mêmes artefacts, lorsque l'environnement permet cette reproductibilité.",
            "Reproducir un pipeline pasado con los mismos inputs declarados, versiones de herramientas y artefactos, cuando el entorno permite esa reproducibilidad.",
        ),
    },
    Signature {
        name: "Cache Explainer",
        text: L(
            "Explains why each task was rebuilt or reused, and pinpoints the source of the invalidation.",
            "Explique pourquoi chaque tâche a été reconstruite ou réutilisée, et identifie précisément la source de l'invalidation.",
            "Explica por qué cada tarea se reconstruyó o se reutilizó, e identifica con precisión el origen de la invalidación.",
        ),
    },
    Signature {
        name: "Adaptive Scheduler",
        text: L(
            "Places jobs according to capacity, load, constraints and historical data.",
            "Ajuste le placement des jobs selon les capacités, la charge, les contraintes et les données historiques.",
            "Ajusta la ubicación de los jobs según la capacidad, la carga, las restricciones y los datos históricos.",
        ),
    },
    Signature {
        name: "Trust-Aware Execution",
        text: L(
            "Adapts permissions, isolation and access to secrets to the origin of the code: forks, branches and validations.",
            "Adapte les permissions, l'isolation et l'accès aux secrets selon l'origine du code : forks, branches et validations.",
            "Adapta los permisos, el aislamiento y el acceso a los secretos según el origen del código: forks, ramas y validaciones.",
        ),
    },
    Signature {
        name: "Impact Graph",
        text: L(
            "Understands how a change affects modules, tests, builds and projects.",
            "Comprend les impacts d'un changement sur les modules, tests, builds et projets.",
            "Comprende el impacto de un cambio en módulos, tests, builds y proyectos.",
        ),
    },
    Signature {
        name: "Pipeline Simulation",
        text: L(
            "Simulates a workflow before it runs: dependencies, placement, estimated resources and configuration errors.",
            "Simule un workflow avant son exécution : dépendances, placement, ressources estimées et erreurs de configuration.",
            "Simula un workflow antes de ejecutarlo: dependencias, ubicación, recursos estimados y errores de configuración.",
        ),
    },
    Signature {
        name: "Flaky Test Intelligence",
        text: L(
            "Identifies unstable tests and how they evolve, without hiding failures or turning a failure into a success.",
            "Identifie les tests instables et leur évolution, sans masquer les échecs ni transformer un échec en réussite.",
            "Identifica los tests inestables y su evolución, sin ocultar los fallos ni convertir un fallo en un éxito.",
        ),
    },
    Signature {
        name: "Release Lineage",
        text: L(
            "Links commit, pipeline, tests, artifacts, SBOM, signatures and deployment to trace where a version comes from.",
            "Relie commit, pipeline, tests, artefacts, SBOM, signatures et déploiement pour retracer l'origine d'une version.",
            "Enlaza commit, pipeline, tests, artefactos, SBOM, firmas y despliegue para rastrear el origen de una versión.",
        ),
    },
    Signature {
        name: "Runner Cost & Efficiency",
        text: L(
            "Measures time, resources, queues and estimated costs, and shows where capacity is lost.",
            "Mesure le temps consommé, les ressources, les files d'attente et les coûts estimés, et identifie les pertes de capacité.",
            "Mide el tiempo consumido, los recursos, las colas y los costes estimados, e identifica las pérdidas de capacidad.",
        ),
    },
    Signature {
        name: "Pipeline Federation",
        text: L(
            "Lets independent RUNIX instances coordinate chosen pipelines, artifacts and runs, under explicit permissions.",
            "Permet à plusieurs instances RUNIX indépendantes de coordonner certains pipelines, artefacts et exécutions, selon des permissions explicites.",
            "Permite que varias instancias RUNIX independientes coordinen ciertos pipelines, artefactos y ejecuciones, con permisos explícitos.",
        ),
    },
];

// ----- Deployment -----------------------------------------------------------------------

/// Deployment strategies: key (for the animation), name, what it does.
pub const STRATEGIES: [(&str, &str, L); 4] = [
    (
        "rolling",
        "Rolling",
        L(
            "Instances are replaced one after the other",
            "Les instances sont remplacées l'une après l'autre",
            "Las instancias se sustituyen una tras otra",
        ),
    ),
    (
        "bluegreen",
        "Blue / Green",
        L(
            "Two environments, traffic switches at once",
            "Deux environnements, le trafic bascule d'un coup",
            "Dos entornos, el tráfico cambia de golpe",
        ),
    ),
    (
        "canary",
        "Canary",
        L(
            "A share of the traffic first, then everyone",
            "Une part du trafic d'abord, puis tout le monde",
            "Primero una parte del tráfico, luego todos",
        ),
    ),
    (
        "recreate",
        "Recreate",
        L(
            "Everything stops, then the new version starts",
            "Tout s'arrête, puis la nouvelle version démarre",
            "Todo se detiene y luego arranca la nueva versión",
        ),
    ),
];

/// A pull request and its preview environment, step by step.
pub const PREVIEW_STEPS: [L; 7] = [
    L(
        "RUNIX receives the webhook",
        "RUNIX reçoit le webhook",
        "RUNIX recibe el webhook",
    ),
    L(
        "It builds the application",
        "Il construit l'application",
        "Compila la aplicación",
    ),
    L(
        "It runs the tests",
        "Il lance les tests",
        "Ejecuta los tests",
    ),
    L(
        "It deploys a preview",
        "Il déploie une preview",
        "Despliega una preview",
    ),
    L(
        "It generates a temporary URL",
        "Il génère une URL temporaire",
        "Genera una URL temporal",
    ),
    L(
        "It publishes the result on the pull request",
        "Il publie le résultat sur la pull request",
        "Publica el resultado en la pull request",
    ),
    L(
        "It destroys the environment when the PR is closed",
        "Il détruit l'environnement à la fermeture de la PR",
        "Destruye el entorno al cerrar la PR",
    ),
];

// ----- Engineering commitments ----------------------------------------------------------

/// Rules the design holds itself to: short title, the rule.
pub const COMMITMENTS: [(L, L); 6] = [
    (
        L(
            "A skipped test never passes",
            "Un test omis ne passe jamais",
            "Un test omitido nunca pasa",
        ),
        L(
            "Predictive prioritisation stays an optimisation: RUNIX never counts a test it did not run as passed.",
            "La priorisation prédictive reste une optimisation : RUNIX ne considère jamais qu'un test non exécuté est passé.",
            "La priorización predictiva sigue siendo una optimización: RUNIX nunca da por superado un test que no ejecutó.",
        ),
    ),
    (
        L(
            "Limits are enforced",
            "Les limites sont appliquées",
            "Los límites se aplican",
        ),
        L(
            "CPU, memory, disk and network limits apply on the runner and in the execution environment, not only in the interface.",
            "Les limites CPU, mémoire, disque et réseau s'appliquent au niveau du runner et de l'environnement d'exécution, pas seulement dans l'interface.",
            "Los límites de CPU, memoria, disco y red se aplican en el runner y en el entorno de ejecución, no solo en la interfaz.",
        ),
    ),
    (
        L(
            "Compatible means tested",
            "Compatible veut dire testé",
            "Compatible significa probado",
        ),
        L(
            "No registry is announced as compatible without integration tests against the official clients, protocol by protocol.",
            "Aucun registre n'est annoncé compatible sans tests d'intégration avec les clients officiels, protocole par protocole.",
            "Ningún registro se anuncia como compatible sin tests de integración con los clientes oficiales, protocolo por protocolo.",
        ),
    ),
    (
        L(
            "When in doubt, run more",
            "Dans le doute, exécuter plus",
            "Ante la duda, ejecutar más",
        ),
        L(
            "Monorepo optimisation is conservative: when the impact of a change is uncertain, the broader checks run.",
            "L'optimisation monorepo est conservatrice : si l'impact d'un changement est incertain, les contrôles plus larges s'exécutent.",
            "La optimización de monorepos es conservadora: si el impacto de un cambio es incierto, se ejecutan los controles más amplios.",
        ),
    ),
    (
        L(
            "AI is optional and fenced",
            "L'IA est facultative et encadrée",
            "La IA es opcional y acotada",
        ),
        L(
            "RUNIX never depends on a model to work, and the assistant never reaches secrets, private data or full logs without an explicit policy.",
            "RUNIX ne dépend jamais d'un modèle pour fonctionner, et l'assistant n'accède jamais aux secrets, aux données privées ou aux logs complets sans politique explicite.",
            "RUNIX nunca depende de un modelo para funcionar, y el asistente nunca accede a secretos, datos privados o logs completos sin una política explícita.",
        ),
    ),
    (
        L(
            "Failures stay visible",
            "Les échecs restent visibles",
            "Los fallos siguen visibles",
        ),
        L(
            "Flaky tests are tracked and explained, never hidden: a failure is not turned into a success.",
            "Les tests instables sont suivis et expliqués, jamais masqués : un échec n'est pas transformé en réussite.",
            "Los tests inestables se siguen y se explican, nunca se ocultan: un fallo no se convierte en un éxito.",
        ),
    ),
];

// ----- The platform, module by module ---------------------------------------------------

pub struct Module {
    pub id: &'static str,
    pub icon: &'static str,
    pub name: &'static str,
    pub tagline: L,
    pub items: &'static [L],
}

pub struct Group {
    pub id: &'static str,
    pub title: L,
    pub lead: L,
    pub modules: &'static [Module],
}

pub const GROUPS: [Group; 6] = [
    Group {
        id: "build",
        title: L(
            "Build & run",
            "Construire et exécuter",
            "Compilar y ejecutar",
        ),
        lead: L(
            "From the commit to the job running in its sandbox.",
            "Du commit au job qui tourne dans sa sandbox.",
            "Del commit al job que corre en su sandbox.",
        ),
        modules: &[
            Module {
                id: "engine",
                icon: "engine",
                name: "Pipeline Engine",
                tagline: L(
                    "The heart of RUNIX: workflows planned as a DAG.",
                    "Le cœur de RUNIX : des workflows planifiés en DAG.",
                    "El corazón de RUNIX: workflows planificados como DAG.",
                ),
                items: &[
                    L(
                        "Declarative pipelines",
                        "Pipelines déclaratifs",
                        "Pipelines declarativos",
                    ),
                    L(
                        "Parallel jobs, sequential steps",
                        "Jobs parallèles, étapes séquentielles",
                        "Jobs paralelos, pasos secuenciales",
                    ),
                    L(
                        "Conditional and manual jobs, approvals",
                        "Jobs conditionnels et manuels, approbations",
                        "Jobs condicionales y manuales, aprobaciones",
                    ),
                    L(
                        "Reusable jobs and workflows",
                        "Jobs et workflows réutilisables",
                        "Jobs y workflows reutilizables",
                    ),
                    L(
                        "Nested and multi-project pipelines",
                        "Pipelines imbriqués et multi-projets",
                        "Pipelines anidados y multiproyecto",
                    ),
                    L(
                        "Pause, resume, cancel",
                        "Suspension, reprise, annulation",
                        "Pausa, reanudación, cancelación",
                    ),
                    L(
                        "Timeouts and selective retries",
                        "Timeouts et retries sélectifs",
                        "Timeouts y reintentos selectivos",
                    ),
                    L(
                        "Priorities and concurrency limits",
                        "Priorités et limites de concurrence",
                        "Prioridades y límites de concurrencia",
                    ),
                    L(
                        "Detection of useless jobs",
                        "Détection des jobs inutiles",
                        "Detección de jobs inútiles",
                    ),
                ],
            },
            Module {
                id: "workflows",
                icon: "workflow",
                name: "Workflows",
                tagline: L(
                    "A YAML format that is easy to read and to change.",
                    "Un format YAML facile à lire et à modifier.",
                    "Un formato YAML fácil de leer y de modificar.",
                ),
                items: &[
                    L(
                        "Variables, secrets, expressions",
                        "Variables, secrets, expressions",
                        "Variables, secretos, expresiones",
                    ),
                    L(
                        "Build matrices",
                        "Matrices de compilation",
                        "Matrices de compilación",
                    ),
                    L(
                        "Services, containers, volumes",
                        "Services, conteneurs, volumes",
                        "Servicios, contenedores, volúmenes",
                    ),
                    L(
                        "Cache and artifacts",
                        "Cache et artefacts",
                        "Caché y artefactos",
                    ),
                    L(
                        "Permissions and approvals",
                        "Permissions et approbations",
                        "Permisos y aprobaciones",
                    ),
                    L(
                        "Includes, imports and templates",
                        "Inclusions, imports et templates",
                        "Inclusiones, imports y plantillas",
                    ),
                    L(
                        "Actions and plugins",
                        "Actions et plugins",
                        "Acciones y plugins",
                    ),
                    L(
                        "Defaults per organisation and project",
                        "Défauts par organisation et par projet",
                        "Valores por defecto por organización y proyecto",
                    ),
                ],
            },
            Module {
                id: "runner",
                icon: "runner",
                name: "Runner",
                tagline: L(
                    "One Rust binary that connects, receives jobs and runs them.",
                    "Un binaire Rust qui se connecte, reçoit des jobs et les exécute.",
                    "Un binario Rust que se conecta, recibe jobs y los ejecuta.",
                ),
                items: &[
                    L(
                        "Linux, macOS and Windows",
                        "Linux, macOS et Windows",
                        "Linux, macOS y Windows",
                    ),
                    L(
                        "Self-hosted, shared, private, ephemeral",
                        "Auto-hébergé, partagé, privé, éphémère",
                        "Autoalojado, compartido, privado, efímero",
                    ),
                    L(
                        "Containers, bare metal, GPU",
                        "Conteneurs, bare-metal, GPU",
                        "Contenedores, bare metal, GPU",
                    ),
                    L(
                        "Per project, group or organisation",
                        "Par projet, groupe ou organisation",
                        "Por proyecto, grupo u organización",
                    ),
                    L(
                        "Mutual TLS and registration tokens",
                        "TLS mutuel et jetons d'enregistrement",
                        "TLS mutuo y tokens de registro",
                    ),
                    L(
                        "Credential rotation and revocation",
                        "Rotation et révocation des credentials",
                        "Rotación y revocación de credenciales",
                    ),
                    L(
                        "Heartbeat, health check, statistics",
                        "Heartbeat, health check, statistiques",
                        "Heartbeat, health check, estadísticas",
                    ),
                    L(
                        "Offline queue when the policy allows it",
                        "File d'attente hors ligne si la politique le permet",
                        "Cola sin conexión si la política lo permite",
                    ),
                ],
            },
            Module {
                id: "scheduler",
                icon: "scheduler",
                name: "Scheduler",
                tagline: L(
                    "A job does not go to the first free runner, but to the right one.",
                    "Un job ne part pas sur le premier runner libre, mais sur le bon.",
                    "Un job no va al primer runner libre, sino al adecuado.",
                ),
                items: &[
                    L(
                        "CPU, RAM, disk and GPU available",
                        "CPU, RAM, disque et GPU disponibles",
                        "CPU, RAM, disco y GPU disponibles",
                    ),
                    L(
                        "System, architecture and tags",
                        "Système, architecture et tags",
                        "Sistema, arquitectura y etiquetas",
                    ),
                    L(
                        "Region and current load",
                        "Région et charge actuelle",
                        "Región y carga actual",
                    ),
                    L(
                        "Cache already on the runner",
                        "Cache déjà présent sur le runner",
                        "Caché ya presente en el runner",
                    ),
                    L(
                        "History of job durations",
                        "Historique de durée des jobs",
                        "Historial de duración de los jobs",
                    ),
                    L(
                        "Security constraints",
                        "Contraintes de sécurité",
                        "Restricciones de seguridad",
                    ),
                ],
            },
            Module {
                id: "sandbox",
                icon: "sandbox",
                name: "Sandbox",
                tagline: L(
                    "Every run is isolated: the environment is hostile by default.",
                    "Chaque exécution est isolée : l'environnement est hostile par défaut.",
                    "Cada ejecución está aislada: el entorno es hostil por defecto.",
                ),
                items: &[
                    L(
                        "Linux containers and namespaces",
                        "Conteneurs et namespaces Linux",
                        "Contenedores y namespaces de Linux",
                    ),
                    L(
                        "cgroups, seccomp, AppArmor",
                        "cgroups, seccomp, AppArmor",
                        "cgroups, seccomp, AppArmor",
                    ),
                    L(
                        "VMs for strong isolation",
                        "VM pour une isolation forte",
                        "VM para un aislamiento fuerte",
                    ),
                    L(
                        "CPU, RAM, disk and process limits",
                        "Limites CPU, RAM, disque et processus",
                        "Límites de CPU, RAM, disco y procesos",
                    ),
                    L(
                        "Network off, restricted or filtered",
                        "Réseau désactivé, limité ou filtré",
                        "Red desactivada, restringida o filtrada",
                    ),
                    L(
                        "Controlled DNS, ports and outbound traffic",
                        "DNS, ports et sorties contrôlés",
                        "DNS, puertos y salidas controlados",
                    ),
                    L(
                        "Destroyed after the run",
                        "Détruit après exécution",
                        "Destruido tras la ejecución",
                    ),
                ],
            },
            Module {
                id: "cache",
                icon: "cache",
                name: "Cache",
                tagline: L(
                    "A cache that explains itself.",
                    "Un cache qui s'explique.",
                    "Una caché que se explica.",
                ),
                items: &[
                    L(
                        "Local, shared, remote, distributed",
                        "Local, partagé, distant, distribué",
                        "Local, compartida, remota, distribuida",
                    ),
                    L(
                        "Dependencies, builds, tools, images",
                        "Dépendances, compilation, outils, images",
                        "Dependencias, compilación, herramientas, imágenes",
                    ),
                    L(
                        "Tests, once their determinism is established",
                        "Tests, lorsque leur déterminisme est établi",
                        "Tests, cuando su determinismo está establecido",
                    ),
                    L(
                        "Compressed, deduplicated, encrypted",
                        "Compressé, dédupliqué, chiffré",
                        "Comprimida, deduplicada, cifrada",
                    ),
                    L(
                        "Expiry and quotas",
                        "Expiration et quotas",
                        "Caducidad y cuotas",
                    ),
                    L(
                        "Preloading and miss analysis",
                        "Préchargement et analyse des miss",
                        "Precarga y análisis de los miss",
                    ),
                    L(
                        "Explains every hit and every miss",
                        "Explique chaque hit et chaque miss",
                        "Explica cada hit y cada miss",
                    ),
                ],
            },
        ],
    },
    Group {
        id: "deliver",
        title: L("Deliver", "Livrer", "Entregar"),
        lead: L(
            "Artifacts, packages and deployments, traced end to end.",
            "Artefacts, packages et déploiements, tracés de bout en bout.",
            "Artefactos, paquetes y despliegues, trazados de principio a fin.",
        ),
        modules: &[
            Module {
                id: "artifacts",
                icon: "artifacts",
                name: "Artifacts",
                tagline: L(
                    "Deliverables that are versioned, hashed and signed.",
                    "Des livrables versionnés, hachés et signés.",
                    "Entregables versionados, con hash y firmados.",
                ),
                items: &[
                    L(
                        "Upload, download, versioning",
                        "Upload, download, versionnement",
                        "Subida, descarga, versionado",
                    ),
                    L(
                        "SHA-256 and signatures",
                        "SHA-256 et signatures",
                        "SHA-256 y firmas",
                    ),
                    L(
                        "Compression and deduplication",
                        "Compression et déduplication",
                        "Compresión y deduplicación",
                    ),
                    L(
                        "Retention policies and expiry",
                        "Politiques de rétention et expiration",
                        "Políticas de retención y caducidad",
                    ),
                    L(
                        "Controlled access and history",
                        "Accès contrôlé et historique",
                        "Acceso controlado e historial",
                    ),
                    L(
                        "Releases: notes, checksums, provenance",
                        "Releases : notes, checksums, provenance",
                        "Releases: notas, checksums, procedencia",
                    ),
                    L(
                        "Draft, publish, unpublish",
                        "Brouillon, publication, dépublication",
                        "Borrador, publicación, despublicación",
                    ),
                ],
            },
            Module {
                id: "registry",
                icon: "registry",
                name: "Registry",
                tagline: L(
                    "One multi-format registry, verified protocol by protocol.",
                    "Un registre multi-format, vérifié protocole par protocole.",
                    "Un registro multiformato, verificado protocolo por protocolo.",
                ),
                items: &[
                    same("Cargo"),
                    L("OCI containers", "Conteneurs OCI", "Contenedores OCI"),
                    same("npm"),
                    same("PyPI"),
                    L(
                        "Generic packages",
                        "Packages génériques",
                        "Paquetes genéricos",
                    ),
                    same("Git releases"),
                    same("Maven"),
                    same("RubyGems"),
                    L(
                        "Planned: NuGet, Helm",
                        "À prévoir : NuGet, Helm",
                        "Previstos: NuGet, Helm",
                    ),
                ],
            },
            Module {
                id: "deployment",
                icon: "deploy",
                name: "Deployment",
                tagline: L(
                    "From staging to production, with a way back.",
                    "Du staging à la production, avec un retour arrière.",
                    "Del staging a producción, con vuelta atrás.",
                ),
                items: &[
                    L(
                        "SSH, scripts, Docker, OCI",
                        "SSH, scripts, Docker, OCI",
                        "SSH, scripts, Docker, OCI",
                    ),
                    same("Kubernetes · Helm"),
                    L(
                        "Rolling, blue/green, canary, recreate",
                        "Rolling, blue/green, canary, recreate",
                        "Rolling, blue/green, canary, recreate",
                    ),
                    L(
                        "Checks before and after",
                        "Vérifications avant et après",
                        "Verificaciones antes y después",
                    ),
                    L(
                        "Approvals and locked environments",
                        "Approbations et environnements verrouillés",
                        "Aprobaciones y entornos bloqueados",
                    ),
                    L(
                        "Rollback and version comparison",
                        "Rollback et comparaison de versions",
                        "Rollback y comparación de versiones",
                    ),
                    L(
                        "Health checks and deployment journal",
                        "Contrôle de santé et journal de déploiement",
                        "Control de salud y diario de despliegue",
                    ),
                ],
            },
            Module {
                id: "environments",
                icon: "environments",
                name: "Environments",
                tagline: L(
                    "An ephemeral environment for every pull request.",
                    "Un environnement éphémère pour chaque pull request.",
                    "Un entorno efímero para cada pull request.",
                ),
                items: &[
                    L(
                        "Isolated preview, temporary URL",
                        "Preview isolée, URL temporaire",
                        "Preview aislada, URL temporal",
                    ),
                    L(
                        "Variables of its own",
                        "Variables spécifiques",
                        "Variables propias",
                    ),
                    L(
                        "Temporary database and services",
                        "Base de données et services temporaires",
                        "Base de datos y servicios temporales",
                    ),
                    same("PostgreSQL · MySQL · Redis"),
                    same("RabbitMQ · Elasticsearch"),
                    L(
                        "End-to-end tests on the preview",
                        "Tests E2E sur la preview",
                        "Tests E2E sobre la preview",
                    ),
                    L(
                        "Expires and is destroyed with the PR",
                        "Expire et se détruit avec la PR",
                        "Caduca y se destruye con la PR",
                    ),
                ],
            },
            Module {
                id: "git",
                icon: "git",
                name: "Git Integration",
                tagline: L(
                    "Works with the main code hosts, and with yours.",
                    "Fonctionne avec les principaux hébergeurs de code, et le vôtre.",
                    "Funciona con los principales alojamientos de código, y con el tuyo.",
                ),
                items: &[
                    same("GitHub · GitLab · Bitbucket"),
                    same("Gitea · Forgejo"),
                    L(
                        "Self-hosted Git, over SSH or HTTPS",
                        "Git auto-hébergé, en SSH ou HTTPS",
                        "Git autoalojado, por SSH o HTTPS",
                    ),
                    L(
                        "Webhooks and automatic triggers",
                        "Webhooks et déclenchement automatique",
                        "Webhooks y disparo automático",
                    ),
                    L(
                        "Status checks on pull requests",
                        "Status checks sur les pull requests",
                        "Status checks en las pull requests",
                    ),
                    L(
                        "Automatic comment: tests, coverage, scans",
                        "Commentaire automatique : tests, couverture, scans",
                        "Comentario automático: tests, cobertura, escaneos",
                    ),
                    L(
                        "Forks and private repositories",
                        "Forks et dépôts privés",
                        "Forks y repositorios privados",
                    ),
                ],
            },
        ],
    },
    Group {
        id: "trust",
        title: L(
            "Secure & govern",
            "Sécuriser et gouverner",
            "Proteger y gobernar",
        ),
        lead: L(
            "Security inside the pipelines, and a trace of every action.",
            "La sécurité au cœur des pipelines, et une trace de chaque action.",
            "La seguridad dentro de los pipelines, y un rastro de cada acción.",
        ),
        modules: &[
            Module {
                id: "security",
                icon: "security",
                name: "Security",
                tagline: L(
                    "A security suite built into the pipelines.",
                    "Une suite de sécurité intégrée aux pipelines.",
                    "Una suite de seguridad integrada en los pipelines.",
                ),
                items: &[
                    same("SAST · DAST · SCA"),
                    L(
                        "Secret detection, Git history included",
                        "Détection de secrets, historique Git compris",
                        "Detección de secretos, historial de Git incluido",
                    ),
                    L(
                        "Dockerfiles, OCI images, IaC, manifests",
                        "Dockerfiles, images OCI, IaC, manifests",
                        "Dockerfiles, imágenes OCI, IaC, manifests",
                    ),
                    L(
                        "Vulnerabilities and licences",
                        "Vulnérabilités et licences",
                        "Vulnerabilidades y licencias",
                    ),
                    L(
                        "Outdated and risky packages",
                        "Packages obsolètes et à risque",
                        "Paquetes obsoletos y de riesgo",
                    ),
                    L(
                        "SBOM in SPDX and CycloneDX",
                        "SBOM en SPDX et CycloneDX",
                        "SBOM en SPDX y CycloneDX",
                    ),
                    L(
                        "Signatures and provenance",
                        "Signatures et provenance",
                        "Firmas y procedencia",
                    ),
                    L(
                        "Policies that block a release",
                        "Politiques qui bloquent une publication",
                        "Políticas que bloquean una publicación",
                    ),
                ],
            },
            Module {
                id: "secrets",
                icon: "lock",
                name: "Secrets",
                tagline: L(
                    "Encrypted, scoped, masked and rotated.",
                    "Chiffrés, cloisonnés, masqués et renouvelés.",
                    "Cifrados, acotados, enmascarados y rotados.",
                ),
                items: &[
                    L(
                        "Encrypted at rest",
                        "Chiffrés au repos",
                        "Cifrados en reposo",
                    ),
                    L(
                        "Per organisation, project, environment, pipeline",
                        "Par organisation, projet, environnement, pipeline",
                        "Por organización, proyecto, entorno, pipeline",
                    ),
                    L(
                        "Temporary and dynamic secrets",
                        "Secrets temporaires et dynamiques",
                        "Secretos temporales y dinámicos",
                    ),
                    L(
                        "Masked in the logs",
                        "Masqués dans les logs",
                        "Enmascarados en los logs",
                    ),
                    L(
                        "Rotation and revocation",
                        "Rotation et révocation",
                        "Rotación y revocación",
                    ),
                    L(
                        "Leak detection in logs and artifacts",
                        "Détection des fuites dans les logs et artefacts",
                        "Detección de fugas en logs y artefactos",
                    ),
                    L(
                        "Access tied to the trust of the commit",
                        "Accès selon la confiance du commit",
                        "Acceso según la confianza del commit",
                    ),
                    L(
                        "External secret managers",
                        "Gestionnaires de secrets externes",
                        "Gestores de secretos externos",
                    ),
                ],
            },
            Module {
                id: "governance",
                icon: "governance",
                name: "Governance",
                tagline: L(
                    "Organisations, teams, roles and quotas.",
                    "Organisations, équipes, rôles et quotas.",
                    "Organizaciones, equipos, roles y cuotas.",
                ),
                items: &[
                    L(
                        "Organisations, teams, groups, projects",
                        "Organisations, équipes, groupes, projets",
                        "Organizaciones, equipos, grupos, proyectos",
                    ),
                    same("Owner · Admin · Maintainer"),
                    same("Developer · Viewer"),
                    L(
                        "Runner and security administrators",
                        "Administrateurs runners et sécurité",
                        "Administradores de runners y de seguridad",
                    ),
                    L(
                        "Invitations and members",
                        "Invitations et membres",
                        "Invitaciones y miembros",
                    ),
                    L(
                        "Tokens and permissions",
                        "Tokens et permissions",
                        "Tokens y permisos",
                    ),
                    L(
                        "Policies and quotas",
                        "Politiques et quotas",
                        "Políticas y cuotas",
                    ),
                ],
            },
            Module {
                id: "audit",
                icon: "audit",
                name: "Audit",
                tagline: L(
                    "Who did what, when, from where, and with what result.",
                    "Qui a fait quoi, quand, d'où, et avec quel résultat.",
                    "Quién hizo qué, cuándo, desde dónde y con qué resultado.",
                ),
                items: &[
                    L(
                        "Workflow changes",
                        "Modifications de workflow",
                        "Cambios de workflow",
                    ),
                    L(
                        "Runs, cancellations, retries",
                        "Exécutions, annulations, retries",
                        "Ejecuciones, cancelaciones, reintentos",
                    ),
                    L(
                        "Deployments and approvals",
                        "Déploiements et approbations",
                        "Despliegues y aprobaciones",
                    ),
                    L(
                        "Secrets, permissions, policies",
                        "Secrets, permissions, politiques",
                        "Secretos, permisos, políticas",
                    ),
                    L(
                        "Runners and tokens: created, revoked",
                        "Runners et tokens : créés, révoqués",
                        "Runners y tokens: creados, revocados",
                    ),
                    L(
                        "Artifact and release publications",
                        "Publications d'artefacts et de releases",
                        "Publicaciones de artefactos y releases",
                    ),
                    L(
                        "Export and retention",
                        "Export et rétention",
                        "Exportación y retención",
                    ),
                ],
            },
        ],
    },
    Group {
        id: "observe",
        title: L("Test & observe", "Tester et observer", "Probar y observar"),
        lead: L(
            "Results, trends and live logs, in one place.",
            "Résultats, tendances et logs en direct, au même endroit.",
            "Resultados, tendencias y logs en directo, en un solo lugar.",
        ),
        modules: &[
            Module {
                id: "testing",
                icon: "testing",
                name: "Testing",
                tagline: L(
                    "Every kind of test, and a memory of their results.",
                    "Tous les types de tests, et la mémoire de leurs résultats.",
                    "Todo tipo de tests, y la memoria de sus resultados.",
                ),
                items: &[
                    L(
                        "Unit, integration, end-to-end",
                        "Unitaires, intégration, end-to-end",
                        "Unitarios, integración, end-to-end",
                    ),
                    L(
                        "Performance, load, stress",
                        "Performance, charge, stress",
                        "Rendimiento, carga, estrés",
                    ),
                    L(
                        "Multi-platform and parallel",
                        "Multi-plateformes et parallèles",
                        "Multiplataforma y en paralelo",
                    ),
                    L(
                        "Coverage, snapshots, mutation",
                        "Couverture, snapshots, mutation",
                        "Cobertura, snapshots, mutación",
                    ),
                    L(
                        "History by branch, commit, platform, runner",
                        "Historique par branche, commit, plateforme, runner",
                        "Historial por rama, commit, plataforma, runner",
                    ),
                    L(
                        "Slow and flaky tests detected",
                        "Tests lents et flaky détectés",
                        "Tests lentos e inestables detectados",
                    ),
                    L(
                        "Duration and coverage regressions",
                        "Régressions de durée et de couverture",
                        "Regresiones de duración y de cobertura",
                    ),
                ],
            },
            Module {
                id: "dashboard",
                icon: "dashboard",
                name: "Dashboard",
                tagline: L(
                    "The pipeline as an interactive graph, the job in real time.",
                    "Le pipeline en graphe interactif, le job en temps réel.",
                    "El pipeline como grafo interactivo, el job en tiempo real.",
                ),
                items: &[
                    L(
                        "Zoomable, navigable DAG",
                        "DAG zoomable et navigable",
                        "DAG con zoom y navegable",
                    ),
                    L(
                        "Live logs: search, filters, ANSI",
                        "Logs en direct : recherche, filtres, ANSI",
                        "Logs en directo: búsqueda, filtros, ANSI",
                    ),
                    L(
                        "CPU, RAM and disk of each job",
                        "CPU, RAM et disque de chaque job",
                        "CPU, RAM y disco de cada job",
                    ),
                    L(
                        "Retry and cancel from the graph",
                        "Retry et annulation depuis le graphe",
                        "Reintento y cancelación desde el grafo",
                    ),
                    L(
                        "Active and unavailable runners",
                        "Runners actifs et indisponibles",
                        "Runners activos y no disponibles",
                    ),
                    L(
                        "Recent deployments and alerts",
                        "Déploiements récents et alertes",
                        "Despliegues recientes y alertas",
                    ),
                    L(
                        "Secrets masked everywhere",
                        "Secrets masqués partout",
                        "Secretos enmascarados en todas partes",
                    ),
                ],
            },
            Module {
                id: "analytics",
                icon: "analytics",
                name: "Analytics",
                tagline: L(
                    "Where the time goes, and where it is lost.",
                    "Où part le temps, et où il se perd.",
                    "Adónde va el tiempo, y dónde se pierde.",
                ),
                items: &[
                    L(
                        "Pipeline and job durations",
                        "Durée des pipelines et des jobs",
                        "Duración de pipelines y jobs",
                    ),
                    L(
                        "Queue time and run time",
                        "Temps d'attente et d'exécution",
                        "Tiempo de espera y de ejecución",
                    ),
                    L(
                        "Cache hit and miss rates",
                        "Taux de cache hit et miss",
                        "Tasas de cache hit y miss",
                    ),
                    L(
                        "Runner usage and availability",
                        "Utilisation et disponibilité des runners",
                        "Uso y disponibilidad de los runners",
                    ),
                    L(
                        "Success and failure rates",
                        "Taux de succès et d'échec",
                        "Tasas de éxito y de fallo",
                    ),
                    L(
                        "Compare branches, commits, periods",
                        "Comparer branches, commits, périodes",
                        "Comparar ramas, commits, periodos",
                    ),
                    L(
                        "Release, deployment and rollback frequency",
                        "Fréquence des releases, déploiements et rollbacks",
                        "Frecuencia de releases, despliegues y rollbacks",
                    ),
                ],
            },
            Module {
                id: "notifications",
                icon: "bell",
                name: "Notifications",
                tagline: L(
                    "Only what matters, where you already are.",
                    "Seulement l'essentiel, là où vous êtes déjà.",
                    "Solo lo que importa, donde ya estás.",
                ),
                items: &[
                    L(
                        "Web, email, webhooks",
                        "Web, email, webhooks",
                        "Web, correo, webhooks",
                    ),
                    same("Slack · Discord · Teams · Matrix"),
                    L(
                        "Failures only, or key pipelines",
                        "Uniquement les échecs, ou les pipelines importants",
                        "Solo los fallos, o los pipelines importantes",
                    ),
                    L(
                        "Security and deployment alerts",
                        "Alertes de sécurité et de déploiement",
                        "Alertas de seguridad y de despliegue",
                    ),
                    L(
                        "Stuck or slow pipelines",
                        "Pipelines bloqués ou lents",
                        "Pipelines bloqueados o lentos",
                    ),
                    L(
                        "Manual validations waiting",
                        "Validations manuelles en attente",
                        "Validaciones manuales pendientes",
                    ),
                    L(
                        "Daily or weekly digest",
                        "Résumé quotidien ou hebdomadaire",
                        "Resumen diario o semanal",
                    ),
                ],
            },
            Module {
                id: "observability",
                icon: "observability",
                name: "Observability",
                tagline: L(
                    "Metrics, logs and traces of the platform itself.",
                    "Métriques, logs et traces de la plateforme elle-même.",
                    "Métricas, logs y trazas de la propia plataforma.",
                ),
                items: &[
                    same("Prometheus"),
                    same("OpenTelemetry"),
                    L(
                        "Health checks of every service",
                        "Health checks de chaque service",
                        "Health checks de cada servicio",
                    ),
                    L(
                        "Server, runner and pipeline metrics",
                        "Métriques serveur, runners et pipelines",
                        "Métricas de servidor, runners y pipelines",
                    ),
                    L(
                        "Scheduler, cache and registry metrics",
                        "Métriques scheduler, cache et registry",
                        "Métricas de scheduler, caché y registry",
                    ),
                    L("Alerts", "Alertes", "Alertas"),
                ],
            },
        ],
    },
    Group {
        id: "apple",
        title: L("Apple & Mac", "Apple et Mac", "Apple y Mac"),
        lead: L(
            "Real Apple builds on your own Mac, and a lab for the fleet you do not have.",
            "De vrais builds Apple sur votre propre Mac, et un laboratoire pour le parc que vous n'avez pas.",
            "Builds reales de Apple en tu propio Mac, y un laboratorio para el parque que no tienes.",
        ),
        modules: &[
            Module {
                id: "mac-runner",
                icon: "deploy",
                name: "Mac Native Runner",
                tagline: L(
                    "Your Mac becomes a real build machine, through a native agent.",
                    "Votre Mac devient une vraie machine de build, par un agent natif.",
                    "Tu Mac se convierte en una máquina de build real, mediante un agente nativo.",
                ),
                items: &[
                    L(
                        "Native macOS agent, in Rust",
                        "Agent macOS natif, en Rust",
                        "Agente macOS nativo, en Rust",
                    ),
                    L(
                        "Detects Xcode, the SDKs, the simulators and signing",
                        "Détecte Xcode, les SDK, les simulateurs et la signature",
                        "Detecta Xcode, los SDK, los simuladores y la firma",
                    ),
                    same("Xcode · XCTest · XCUITest"),
                    L(
                        "Archives, IPA and App Store export",
                        "Archives, IPA et export App Store",
                        "Archivos, IPA y exportación App Store",
                    ),
                    L(
                        "Notarization, with the Apple configuration it requires",
                        "Notarisation, avec la configuration Apple requise",
                        "Notarización, con la configuración de Apple necesaria",
                    ),
                    L(
                        "Pools mac-native, mac-ios, mac-release",
                        "Pools mac-native, mac-ios, mac-release",
                        "Pools mac-native, mac-ios, mac-release",
                    ),
                    L(
                        "Immediate stop and quarantine",
                        "Arrêt immédiat et quarantaine",
                        "Parada inmediata y cuarentena",
                    ),
                ],
            },
            Module {
                id: "apple-analyzer",
                icon: "audit",
                name: "Apple Project Analyzer",
                tagline: L(
                    "Really reads Apple projects, on Linux.",
                    "Lit réellement les projets Apple, sous Linux.",
                    "Lee de verdad los proyectos de Apple, en Linux.",
                ),
                items: &[
                    same(".xcodeproj · .xcworkspace · Package.swift"),
                    same(".pbxproj · Info.plist · .entitlements"),
                    L(
                        "Targets, schemes and configurations",
                        "Targets, schemes et configurations",
                        "Targets, schemes y configuraciones",
                    ),
                    L(
                        "Signing configuration and entitlements",
                        "Configuration de signature et entitlements",
                        "Configuración de firma y entitlements",
                    ),
                    L(
                        "Assets, resources and missing files",
                        "Assets, ressources et fichiers manquants",
                        "Assets, recursos y archivos que faltan",
                    ),
                    L("Build settings", "Paramètres de build", "Ajustes de build"),
                    L(
                        "RUNIX's own checks, not a copy of Xcode",
                        "Des contrôles propres à RUNIX, pas une copie de Xcode",
                        "Controles propios de RUNIX, no una copia de Xcode",
                    ),
                ],
            },
            Module {
                id: "apple-simulation",
                icon: "layers",
                name: "Apple Simulation Engine",
                tagline: L(
                    "Simulates only what cannot run without macOS, and says so.",
                    "Ne simule que ce qui est impossible sans macOS, et le dit.",
                    "Solo simula lo que es imposible sin macOS, y lo dice.",
                ),
                items: &[
                    L(
                        "Build, test, export and release simulation",
                        "Simulation du build, des tests, de l'export et de la release",
                        "Simulación del build, los tests, la exportación y la release",
                    ),
                    L(
                        "Realistic logs, marked as simulated",
                        "Des logs réalistes, marqués comme simulés",
                        "Logs realistas, marcados como simulados",
                    ),
                    L(
                        "Configurable failures and exit codes",
                        "Échecs et exit codes configurables",
                        "Fallos y códigos de salida configurables",
                    ),
                    L(
                        "Swift tools that work on Linux really run",
                        "Les outils Swift compatibles Linux tournent réellement",
                        "Las herramientas de Swift compatibles con Linux se ejecutan de verdad",
                    ),
                    L(
                        "Results marked real, simulated or hybrid",
                        "Résultats marqués réels, simulés ou hybrides",
                        "Resultados marcados como reales, simulados o híbridos",
                    ),
                    L(
                        "The same workflow as on a real Mac",
                        "Le même workflow que sur un vrai Mac",
                        "El mismo workflow que en un Mac real",
                    ),
                ],
            },
            Module {
                id: "lab",
                icon: "dashboard",
                name: "RUNIX LAB",
                tagline: L(
                    "A whole CI infrastructure on one computer.",
                    "Toute une infrastructure CI sur un seul ordinateur.",
                    "Toda una infraestructura de CI en un solo ordenador.",
                ),
                items: &[
                    L(
                        "Real Linux machines, in Docker",
                        "Des machines Linux réelles, dans Docker",
                        "Máquinas Linux reales, en Docker",
                    ),
                    L(
                        "Simulated Mac and ARM machines",
                        "Des machines Mac et ARM simulées",
                        "Máquinas Mac y ARM simuladas",
                    ),
                    L(
                        "Faults: machines, network, jobs, infrastructure",
                        "Pannes : machines, réseau, jobs, infrastructure",
                        "Fallos: máquinas, red, jobs, infraestructura",
                    ),
                    L(
                        "Stress tests and benchmarks",
                        "Tests de charge et benchmarks",
                        "Tests de carga y benchmarks",
                    ),
                    L(
                        "Virtual hardware profiles",
                        "Profils matériels virtuels",
                        "Perfiles de hardware virtuales",
                    ),
                    L(
                        "From 1 to 100+ logical machines",
                        "De 1 à plus de 100 machines logiques",
                        "De 1 a más de 100 máquinas lógicas",
                    ),
                ],
            },
        ],
    },
    Group {
        id: "extend",
        title: L("Operate & extend", "Opérer et étendre", "Operar y ampliar"),
        lead: L(
            "A CLI, an API, your own servers, and an optional assistant.",
            "Un CLI, une API, vos propres serveurs, et un assistant facultatif.",
            "Una CLI, una API, tus propios servidores y un asistente opcional.",
        ),
        modules: &[
            Module {
                id: "cli",
                icon: "terminal",
                name: "CLI",
                tagline: L(
                    "One fast binary, with no extra runtime to install.",
                    "Un binaire unique et rapide, sans runtime supplémentaire à installer.",
                    "Un binario único y rápido, sin runtime adicional que instalar.",
                ),
                items: &[
                    same("Bash · Zsh · Fish · PowerShell"),
                    L(
                        "Profiles and several servers",
                        "Profils et multi-serveurs",
                        "Perfiles y varios servidores",
                    ),
                    L(
                        "JSON, machine-readable output",
                        "Sortie JSON, lisible par les machines",
                        "Salida JSON, legible por máquinas",
                    ),
                    L(
                        "Interactive, non-interactive and CI modes",
                        "Modes interactif, non interactif et CI",
                        "Modos interactivo, no interactivo y CI",
                    ),
                    L("Coloured logs", "Logs colorés", "Logs en color"),
                    L(
                        "Composable commands",
                        "Commandes composables",
                        "Comandos componibles",
                    ),
                    L(
                        "Diagnosis with runix doctor",
                        "Diagnostic avec runix doctor",
                        "Diagnóstico con runix doctor",
                    ),
                ],
            },
            Module {
                id: "api",
                icon: "api",
                name: "API",
                tagline: L(
                    "API-first: every important feature is reachable by API.",
                    "API-first : chaque fonctionnalité importante est accessible par API.",
                    "API-first: cada función importante es accesible por API.",
                ),
                items: &[
                    same("REST · OpenAPI"),
                    L(
                        "WebSocket and streaming, live",
                        "WebSocket et streaming, en direct",
                        "WebSocket y streaming, en directo",
                    ),
                    same("Webhooks"),
                    same("OAuth2 · OIDC"),
                    L(
                        "Tokens and API keys",
                        "Tokens et clés d'API",
                        "Tokens y claves de API",
                    ),
                    L(
                        "Versioned, paginated, filterable",
                        "Versionnée, paginée, filtrable",
                        "Versionada, paginada, filtrable",
                    ),
                    L(
                        "Rate limiting and audit",
                        "Rate limiting et audit",
                        "Rate limiting y auditoría",
                    ),
                    L(
                        "Event-driven architecture",
                        "Architecture orientée événements",
                        "Arquitectura orientada a eventos",
                    ),
                ],
            },
            Module {
                id: "monorepo",
                icon: "monorepo",
                name: "Monorepo Intelligence",
                tagline: L(
                    "Build and test what a change really touches.",
                    "Compiler et tester ce qu'un changement touche vraiment.",
                    "Compilar y probar lo que un cambio toca de verdad.",
                ),
                items: &[
                    L(
                        "Changed files and affected packages",
                        "Fichiers modifiés et packages affectés",
                        "Archivos modificados y paquetes afectados",
                    ),
                    L(
                        "Transitive dependencies",
                        "Dépendances transitives",
                        "Dependencias transitivas",
                    ),
                    L(
                        "Targeted builds, tests and caches",
                        "Builds, tests et caches ciblés",
                        "Builds, tests y cachés dirigidos",
                    ),
                    L(
                        "Dependency graphs",
                        "Graphes de dépendances",
                        "Grafos de dependencias",
                    ),
                    L(
                        "Useless jobs left out",
                        "Jobs inutiles écartés",
                        "Jobs inútiles descartados",
                    ),
                    L(
                        "Conservative: broader checks when unsure",
                        "Conservateur : contrôles larges en cas de doute",
                        "Conservador: controles amplios en caso de duda",
                    ),
                ],
            },
            Module {
                id: "selfhosted",
                icon: "selfhosted",
                name: "Self-hosted",
                tagline: L(
                    "Easy to install on your own server, from one node to many.",
                    "Facile à installer sur votre serveur, d'un nœud à plusieurs.",
                    "Fácil de instalar en tu servidor, de un nodo a muchos.",
                ),
                items: &[
                    L(
                        "Single node to start",
                        "Un seul nœud pour commencer",
                        "Un solo nodo para empezar",
                    ),
                    L(
                        "Multi-node for large infrastructures",
                        "Multi-nœuds pour les grandes infrastructures",
                        "Multinodo para grandes infraestructuras",
                    ),
                    same("Docker · OCI · Kubernetes"),
                    L(
                        "Bare metal, cloud, hybrid",
                        "Bare-metal, cloud, hybride",
                        "Bare metal, nube, híbrido",
                    ),
                    L(
                        "Migrations and backups",
                        "Migrations et sauvegardes",
                        "Migraciones y copias de seguridad",
                    ),
                    L(
                        "Upgrades and diagnostics",
                        "Mises à niveau et diagnostics",
                        "Actualizaciones y diagnósticos",
                    ),
                ],
            },
            Module {
                id: "ai",
                icon: "ai",
                name: "AI assistant",
                tagline: L(
                    "Optional. RUNIX never needs a model to work.",
                    "Facultatif. RUNIX n'a jamais besoin d'un modèle pour fonctionner.",
                    "Opcional. RUNIX nunca necesita un modelo para funcionar.",
                ),
                items: &[
                    L(
                        "Explains an error or a failed build",
                        "Explique une erreur ou un échec de compilation",
                        "Explica un error o un fallo de compilación",
                    ),
                    L(
                        "Summarises a pipeline, a PR, a release",
                        "Résume un pipeline, une PR, une release",
                        "Resume un pipeline, una PR, una release",
                    ),
                    L(
                        "Analyses logs and failed tests",
                        "Analyse les logs et les tests échoués",
                        "Analiza los logs y los tests fallidos",
                    ),
                    L(
                        "Suggests optimisations",
                        "Suggère des optimisations",
                        "Sugiere optimizaciones",
                    ),
                    L(
                        "Generates workflows and matrices",
                        "Génère des workflows et des matrices",
                        "Genera workflows y matrices",
                    ),
                    L(
                        "Local models, or providers you choose",
                        "Modèles locaux, ou fournisseurs de votre choix",
                        "Modelos locales, o proveedores de tu elección",
                    ),
                    L(
                        "No access to secrets without a policy",
                        "Aucun accès aux secrets sans politique",
                        "Sin acceso a secretos sin una política",
                    ),
                ],
            },
        ],
    },
];

// ----- Architecture ---------------------------------------------------------------------

/// The proposed stack: component, technology.
pub const STACK: [(L, &str); 22] = [
    (L("Backend", "Backend", "Backend"), "Rust"),
    (same("API"), "Axum"),
    (
        L("Async runtime", "Runtime async", "Runtime async"),
        "Tokio",
    ),
    (same("CLI"), "Rust + Clap"),
    (same("Frontend"), "Rust + Leptos"),
    (
        L("In the browser", "Dans le navigateur", "En el navegador"),
        "WebAssembly",
    ),
    (
        L("Serialisation", "Sérialisation", "Serialización"),
        "Serde",
    ),
    (
        L("Database", "Base de données", "Base de datos"),
        "PostgreSQL",
    ),
    (same("SQL"), "SQLx"),
    (L("Cache", "Cache", "Caché"), "Redis-compatible · Rust"),
    (
        L(
            "Object storage",
            "Stockage objet",
            "Almacenamiento de objetos",
        ),
        "S3-compatible",
    ),
    (same("Streaming"), "WebSocket · SSE"),
    (
        L("Observability", "Observabilité", "Observabilidad"),
        "OpenTelemetry",
    ),
    (same("Logs"), "Tracing"),
    (
        L("Cryptography", "Cryptographie", "Criptografía"),
        "RustCrypto",
    ),
    (
        L("Linux sandbox", "Sandbox Linux", "Sandbox Linux"),
        "cgroups · namespaces · seccomp",
    ),
    (
        L("Windows sandbox", "Sandbox Windows", "Sandbox Windows"),
        "Windows APIs",
    ),
    (
        L("macOS sandbox", "Sandbox macOS", "Sandbox macOS"),
        "macOS APIs",
    ),
    (L("Containers", "Conteneurs", "Contenedores"), "OCI"),
    (
        L("macOS agent", "Agent macOS", "Agente macOS"),
        "Rust · LaunchAgent",
    ),
    (
        L("On the Mac", "Sur le Mac", "En el Mac"),
        "Xcode · Swift · SwiftPM",
    ),
    (same("Build"), "Cargo"),
];

/// The crates of the monorepo.
pub const CRATES: [&str; 29] = [
    "runix-core",
    "runix-config",
    "runix-workflow",
    "runix-engine",
    "runix-scheduler",
    "runix-runner",
    "runix-runner-agent",
    "runix-executor",
    "runix-sandbox",
    "runix-cache",
    "runix-artifacts",
    "runix-registry",
    "runix-security",
    "runix-secrets",
    "runix-deploy",
    "runix-git",
    "runix-webhooks",
    "runix-notifications",
    "runix-analytics",
    "runix-audit",
    "runix-api",
    "runix-auth",
    "runix-db",
    "runix-storage",
    "runix-observability",
    "runix-cli",
    "runix-server",
    "runix-web",
    "runix-plugin",
];

/// What a single-node installation runs.
pub const SINGLE_NODE: [L; 4] = [
    L("RUNIX server", "Serveur RUNIX", "Servidor RUNIX"),
    L("Database", "Base de données", "Base de datos"),
    L("Storage", "Stockage", "Almacenamiento"),
    same("Runners"),
];

/// What a multi-node installation runs.
pub const MULTI_NODE: [&str; 10] = [
    "API nodes",
    "Scheduler",
    "Workers",
    "Runners",
    "Database",
    "Cache",
    "Object storage",
    "Event system",
    "Registry",
    "Observability",
];

/// What is never traded away: name, what it means.
pub const PRINCIPLES: [(L, L); 12] = [
    (
        L(
            "High availability",
            "Haute disponibilité",
            "Alta disponibilidad",
        ),
        L(
            "Resilient server, scheduler, queue and runners.",
            "Serveur, scheduler, queue et runners résilients.",
            "Servidor, scheduler, cola y runners resilientes.",
        ),
    ),
    (
        L("Resilience", "Résilience", "Resiliencia"),
        L(
            "Recovery after a failure, persistent jobs, idempotent processing.",
            "Reprise après panne, jobs persistants et traitement idempotent.",
            "Recuperación tras un fallo, jobs persistentes y procesamiento idempotente.",
        ),
    ),
    (
        L("Isolation", "Isolation", "Aislamiento"),
        L(
            "A hostile environment by default.",
            "Un environnement hostile par défaut.",
            "Un entorno hostil por defecto.",
        ),
    ),
    (
        L("Observability", "Observabilité", "Observabilidad"),
        L(
            "Metrics, logs and traces.",
            "Métriques, logs et traces.",
            "Métricas, logs y trazas.",
        ),
    ),
    (
        L("Performance", "Performance", "Rendimiento"),
        L(
            "Optimised scheduler, smart cache, parallel jobs.",
            "Scheduler optimisé, cache intelligent et jobs parallèles.",
            "Scheduler optimizado, caché inteligente y jobs paralelos.",
        ),
    ),
    (
        L("Scalability", "Scalabilité", "Escalabilidad"),
        L(
            "Tens, hundreds or thousands of runners.",
            "Des dizaines, des centaines ou des milliers de runners.",
            "Decenas, cientos o miles de runners.",
        ),
    ),
    (
        same("API-first"),
        L(
            "Every important feature is available through the API.",
            "Toutes les fonctionnalités importantes sont accessibles par API.",
            "Todas las funciones importantes son accesibles por API.",
        ),
    ),
    (
        same("Open source"),
        L(
            "Transparency, and the freedom to self-host.",
            "La transparence, et la possibilité de s'auto-héberger.",
            "Transparencia, y la posibilidad de autoalojarse.",
        ),
    ),
    (
        L("Multi-platform", "Multi-plateformes", "Multiplataforma"),
        same("Linux · macOS · Windows"),
    ),
    (
        L("Security", "Sécurité", "Seguridad"),
        L(
            "Secrets, permissions, policies, signatures and isolation.",
            "Secrets, permissions, politiques, signatures et isolation.",
            "Secretos, permisos, políticas, firmas y aislamiento.",
        ),
    ),
    (
        L("Compatibility", "Compatibilité", "Compatibilidad"),
        L(
            "Git integration and standard protocols.",
            "Intégration Git et protocoles standards.",
            "Integración con Git y protocolos estándar.",
        ),
    ),
    (
        L("Maintenance", "Maintenance", "Mantenimiento"),
        L(
            "Migrations, backups, upgrades and diagnostics.",
            "Migrations, sauvegardes, upgrades et diagnostics.",
            "Migraciones, copias de seguridad, actualizaciones y diagnósticos.",
        ),
    ),
];

// ----- Roadmap --------------------------------------------------------------------------

pub struct Phase {
    pub title: L,
    pub items: &'static [L],
}

pub const ROADMAP: [Phase; 12] = [
    Phase {
        title: L("Foundations", "Fondations", "Cimientos"),
        items: &[
            same("Monorepo"),
            L("Configuration", "Configuration", "Configuración"),
            same("API"),
            L("Database", "Base de données", "Base de datos"),
            L("Authentication", "Authentification", "Autenticación"),
            same("CLI"),
            same("Web"),
            L("Migrations", "Migrations", "Migraciones"),
            same("Tests"),
        ],
    },
    Phase {
        title: L("CI engine", "Moteur CI", "Motor de CI"),
        items: &[
            same("Workflow"),
            same("DAG"),
            L("Jobs and steps", "Jobs et étapes", "Jobs y pasos"),
            same("Logs"),
            same("Scheduler"),
            L("Retries", "Retries", "Reintentos"),
            L(
                "Pipeline status",
                "Statut des pipelines",
                "Estado de los pipelines",
            ),
        ],
    },
    Phase {
        title: same("Runners"),
        items: &[
            L("Agent", "Agent", "Agente"),
            L("Registration", "Enregistrement", "Registro"),
            same("Linux"),
            L("Local execution", "Exécution locale", "Ejecución local"),
            L("Isolation", "Isolation", "Aislamiento"),
            L("Resources", "Ressources", "Recursos"),
        ],
    },
    Phase {
        title: L(
            "Git & integrations",
            "Git et intégrations",
            "Git e integraciones",
        ),
        items: &[
            same("GitHub"),
            same("GitLab"),
            same("Gitea"),
            same("Webhooks"),
            L("PR/MR checks", "Checks PR/MR", "Checks de PR/MR"),
        ],
    },
    Phase {
        title: L(
            "Cache & artifacts",
            "Cache et artefacts",
            "Caché y artefactos",
        ),
        items: &[
            L("Local cache", "Cache local", "Caché local"),
            L("Shared cache", "Cache partagé", "Caché compartida"),
            L("Storage", "Stockage", "Almacenamiento"),
            L("Download", "Téléchargement", "Descarga"),
            L("History", "Historique", "Historial"),
        ],
    },
    Phase {
        title: L("Security", "Sécurité", "Seguridad"),
        items: &[
            L("Secrets", "Secrets", "Secretos"),
            L("Isolation", "Isolation", "Aislamiento"),
            same("SAST / SCA"),
            same("SBOM"),
            L("Policies", "Politiques", "Políticas"),
            L("Signatures", "Signatures", "Firmas"),
        ],
    },
    Phase {
        title: L("Advanced CI", "CI avancée", "CI avanzada"),
        items: &[
            L("Matrix", "Matrices", "Matrices"),
            same("Tests"),
            same("Monorepo"),
            L("Analytics", "Statistiques", "Analítica"),
            same("Cache intelligence"),
        ],
    },
    Phase {
        title: same("CD"),
        items: &[
            L("Environments", "Environnements", "Entornos"),
            same("Previews"),
            L("Deployment", "Déploiement", "Despliegue"),
            same("Rollback"),
            L("Approvals", "Approbations", "Aprobaciones"),
        ],
    },
    Phase {
        title: same("Registry"),
        items: &[
            L("Packages", "Packages", "Paquetes"),
            same("OCI"),
            same("Cargo"),
            same("npm"),
            same("PyPI"),
            L("Generic", "Générique", "Genérico"),
        ],
    },
    Phase {
        title: L("Distribution", "Distribution", "Distribución"),
        items: &[
            L("Multi-node", "Multi-nœuds", "Multinodo"),
            L(
                "High availability",
                "Haute disponibilité",
                "Alta disponibilidad",
            ),
            L("Installation", "Installation", "Instalación"),
            L("Upgrades", "Mises à niveau", "Actualizaciones"),
            same("Kubernetes"),
            L("Observability", "Observabilité", "Observabilidad"),
        ],
    },
    Phase {
        title: L("Intelligence", "Intelligence", "Inteligencia"),
        items: &[
            L("Simulation", "Simulation", "Simulación"),
            L(
                "Adaptive scheduler",
                "Scheduler adaptatif",
                "Scheduler adaptativo",
            ),
            L("Prediction", "Prédiction", "Predicción"),
            L(
                "Optional assistant",
                "Assistant facultatif",
                "Asistente opcional",
            ),
        ],
    },
    Phase {
        title: L("Ecosystem", "Écosystème", "Ecosistema"),
        items: &[
            same("Plugins"),
            L("Federation", "Fédération", "Federación"),
            same("Extensions"),
            L("Integrations", "Intégrations", "Integraciones"),
            L("Documentation", "Documentation", "Documentación"),
            L("Community", "Communauté", "Comunidad"),
        ],
    },
];

// ----- The family of Rust projects ------------------------------------------------------

/// The other projects of the author: name, what it is, address.
pub const ECOSYSTEM: [(&str, L, &str); 6] = [
    (
        "Paquets",
        L(
            "Full-stack framework",
            "Framework full-stack",
            "Framework full-stack",
        ),
        "https://paquets.onrender.com/",
    ),
    (
        "Active",
        L(
            "Front-end and WebAssembly islands",
            "Front-end et îlots WebAssembly",
            "Front-end e islas WebAssembly",
        ),
        "https://active-w461.onrender.com/",
    ),
    (
        "Vitesse",
        L("HTTP server", "Serveur HTTP", "Servidor HTTP"),
        "https://vitesse-6iu6.onrender.com/",
    ),
    (
        "Securite",
        L(
            "Security middlewares",
            "Middlewares de sécurité",
            "Middlewares de seguridad",
        ),
        "https://securite-kzei.onrender.com/",
    ),
    (
        "Memoire",
        L(
            "Typed async ORM",
            "ORM asynchrone typé",
            "ORM asíncrono tipado",
        ),
        "https://memoire-fxo6.onrender.com/",
    ),
    (
        "Nuage DB",
        L(
            "Database in Rust",
            "Base de données en Rust",
            "Base de datos en Rust",
        ),
        "https://github.com/maxlestage/Nuage",
    ),
];

// ----- RUNIX 2.0: the phases that make it ready for production ------------------------

/// A phase of RUNIX 2.0: what it is for, how urgent, what it brings, and how it is proved.
pub struct NextPhase {
    pub title: L,
    /// P0 (critical) to P3.
    pub priority: &'static str,
    /// Some of it is built; the others are planned.
    pub started: bool,
    pub goal: Option<L>,
    pub items: &'static [L],
    /// The test that proves it, or what to know of it.
    pub check: Option<L>,
}

pub const ROADMAP_NEXT: [NextPhase; 8] = [
    NextPhase {
        title: L(
            "Server reliability and resilience",
            "Fiabilité et résilience du serveur",
            "Fiabilidad y resiliencia del servidor",
        ),
        priority: "P0",
        started: true,
        goal: Some(L(
            "Lose no data and no job.",
            "Empêcher toute perte de données ou de jobs.",
            "No perder ningún dato ni ningún job.",
        )),
        items: &[
            L(
                "Automatic recovery after a restart",
                "Reprise automatique après redémarrage",
                "Recuperación automática tras un reinicio",
            ),
            L(
                "Interrupted pipelines recovered",
                "Récupération des pipelines interrompus",
                "Pipelines interrumpidos recuperados",
            ),
            L(
                "Orphan jobs detected",
                "Détection des jobs orphelins",
                "Detección de jobs huérfanos",
            ),
            L(
                "Consistent PostgreSQL transactions",
                "Transactions PostgreSQL cohérentes",
                "Transacciones PostgreSQL coherentes",
            ),
            L(
                "Persistent queue",
                "File d'attente persistante",
                "Cola persistente",
            ),
            L(
                "Jobs locked, never run twice",
                "Verrouillage des jobs, sans double exécution",
                "Jobs bloqueados, nunca ejecutados dos veces",
            ),
            L(
                "Idempotent API operations",
                "Idempotence des opérations API",
                "Operaciones de la API idempotentes",
            ),
            L(
                "Migrations and rollbacks",
                "Migrations et retours arrière",
                "Migraciones y vueltas atrás",
            ),
            L(
                "Automatic backups",
                "Sauvegardes automatiques",
                "Copias de seguridad automáticas",
            ),
            L(
                "Backups verified and restored",
                "Sauvegardes vérifiées et restaurées",
                "Copias verificadas y restauradas",
            ),
            L(
                "PostgreSQL and artifact files reconciled",
                "Réconciliation de PostgreSQL et des fichiers d'artefacts",
                "PostgreSQL y archivos de artefactos conciliados",
            ),
        ],
        check: Some(L(
            "Kill the server during a pipeline, restart it, and check that every job comes back to a consistent state.",
            "Tuer le serveur pendant un pipeline, le redémarrer et vérifier que chaque job retrouve un état cohérent.",
            "Matar el servidor durante un pipeline, reiniciarlo y comprobar que cada job vuelve a un estado coherente.",
        )),
    },
    NextPhase {
        title: L(
            "Advanced runner security",
            "Sécurité avancée des runners",
            "Seguridad avanzada de los runners",
        ),
        priority: "P0",
        started: false,
        goal: Some(L(
            "The most important work for a public CI: protect the machines and the jobs from hostile code.",
            "Le chantier le plus important pour une CI publique : protéger les machines et les jobs du code hostile.",
            "La obra más importante para una CI pública: proteger las máquinas y los jobs del código hostil.",
        )),
        items: &[
            L(
                "Stronger process isolation",
                "Isolation renforcée des processus",
                "Aislamiento reforzado de los procesos",
            ),
            L(
                "Linux sandboxing",
                "Sandboxing Linux",
                "Sandboxing en Linux",
            ),
            L(
                "Namespaces and cgroups",
                "Namespaces et cgroups",
                "Namespaces y cgroups",
            ),
            L(
                "Strict CPU, memory, disk and process limits",
                "Limites strictes de CPU, RAM, disque et processus",
                "Límites estrictos de CPU, memoria, disco y procesos",
            ),
            L(
                "Filesystem isolation",
                "Isolation des systèmes de fichiers",
                "Aislamiento de los sistemas de archivos",
            ),
            L(
                "Protection against Docker escapes",
                "Protection contre les évasions Docker",
                "Protección contra las fugas de Docker",
            ),
            L(
                "Outbound network control",
                "Contrôle du réseau sortant",
                "Control de la red saliente",
            ),
            L(
                "Jobs of different repositories kept apart",
                "Séparation des jobs de dépôts différents",
                "Jobs de repositorios distintos separados",
            ),
            L(
                "Cleanup guaranteed after a run",
                "Nettoyage garanti après exécution",
                "Limpieza garantizada tras la ejecución",
            ),
            L(
                "Agent credentials rotated",
                "Rotation des identifiants des agents",
                "Rotación de las credenciales de los agentes",
            ),
            L(
                "A compromised runner revoked at once",
                "Révocation immédiate d'un runner compromis",
                "Revocación inmediata de un runner comprometido",
            ),
            L(
                "Protection against fork and pull request attacks",
                "Protection contre les attaques par fork et pull request",
                "Protección contra los ataques por fork y pull request",
            ),
            L(
                "Every sensitive operation audited",
                "Audit de toutes les opérations sensibles",
                "Auditoría de todas las operaciones sensibles",
            ),
        ],
        check: Some(L(
            "Run hostile workflows in a controlled environment and check that they cannot reach the data of other jobs.",
            "Exécuter des workflows hostiles dans un environnement contrôlé et vérifier qu'ils ne peuvent pas accéder aux données d'autres jobs.",
            "Ejecutar workflows hostiles en un entorno controlado y comprobar que no pueden acceder a los datos de otros jobs.",
        )),
    },
    NextPhase {
        title: L(
            "Universal cache and distributed storage",
            "Cache universel et stockage distribué",
            "Caché universal y almacenamiento distribuido",
        ),
        priority: "P1",
        started: false,
        goal: Some(L(
            "Turn the cache and the artifacts into a fast distributed system.",
            "Transformer le cache et les artefacts en système distribué performant.",
            "Convertir la caché y los artefactos en un sistema distribuido rápido.",
        )),
        items: &[
            L(
                "Cache shared between runners",
                "Cache partagé entre runners",
                "Caché compartida entre runners",
            ),
            L(
                "Content deduplication",
                "Déduplication par contenu",
                "Deduplicación por contenido",
            ),
            L(
                "Adaptive compression",
                "Compression adaptative",
                "Compresión adaptativa",
            ),
            L(
                "Incremental cache",
                "Cache incrémental",
                "Caché incremental",
            ),
            L(
                "Cargo, npm, Python, Maven and Swift caches",
                "Cache Cargo, npm, Python, Maven et Swift",
                "Caché de Cargo, npm, Python, Maven y Swift",
            ),
            L(
                "Cryptographic verification",
                "Vérification cryptographique",
                "Verificación criptográfica",
            ),
            L(
                "Smart invalidation",
                "Invalidation intelligente",
                "Invalidación inteligente",
            ),
            L(
                "Configurable expiry",
                "Expiration configurable",
                "Caducidad configurable",
            ),
            L("Quotas", "Gestion des quotas", "Gestión de cuotas"),
            L(
                "Objects replicated",
                "Réplication des objets",
                "Replicación de los objetos",
            ),
            L(
                "Recovery after corruption",
                "Restauration après corruption",
                "Restauración tras una corrupción",
            ),
            L(
                "Unused data cleaned up",
                "Nettoyage automatique des données inutilisées",
                "Limpieza automática de los datos sin uso",
            ),
        ],
        check: Some(L(
            "Build a project on Linux, then reuse its cache on another compatible runner.",
            "Compiler un projet sur Linux, puis réutiliser son cache sur un autre runner compatible.",
            "Compilar un proyecto en Linux y reutilizar su caché en otro runner compatible.",
        )),
    },
    NextPhase {
        title: L(
            "RUNIX FLEET: managing the machines",
            "RUNIX FLEET : gestion des machines",
            "RUNIX FLEET: gestión de las máquinas",
        ),
        priority: "P1",
        started: false,
        goal: Some(L(
            "Where RUNIX becomes a truly distributed platform.",
            "C'est ici que RUNIX devient réellement une plateforme distribuée.",
            "Aquí RUNIX se convierte en una plataforma realmente distribuida.",
        )),
        items: &[
            L(
                "Remote machines registered",
                "Enregistrement de machines distantes",
                "Registro de máquinas remotas",
            ),
            L(
                "Agents managed centrally",
                "Gestion centralisée des agents",
                "Gestión centralizada de los agentes",
            ),
            L("Runner groups", "Groupes de runners", "Grupos de runners"),
            L(
                "Linux x86_64 and ARM64 pools",
                "Pools Linux x86_64 et ARM64",
                "Pools Linux x86_64 y ARM64",
            ),
            L(
                "macOS Intel and Apple Silicon pools, as available",
                "Pools macOS Intel et Apple Silicon selon disponibilité",
                "Pools macOS Intel y Apple Silicon según disponibilidad",
            ),
            L(
                "Secure connection from behind a firewall",
                "Connexion sécurisée derrière un pare-feu",
                "Conexión segura detrás de un cortafuegos",
            ),
            L(
                "Heartbeats and monitoring",
                "Heartbeats et surveillance",
                "Heartbeats y supervisión",
            ),
            L(
                "Unavailable machines detected",
                "Détection des machines indisponibles",
                "Detección de las máquinas no disponibles",
            ),
            L(
                "Machines paused and resumed",
                "Mise en pause et reprise des machines",
                "Máquinas pausadas y reanudadas",
            ),
            L(
                "Dynamic resource allocation",
                "Allocation dynamique des ressources",
                "Asignación dinámica de recursos",
            ),
            L(
                "Available capacity managed",
                "Gestion des capacités disponibles",
                "Gestión de la capacidad disponible",
            ),
            L(
                "Scheduling by real load",
                "Planification selon la charge réelle",
                "Planificación según la carga real",
            ),
            L(
                "Several organisations",
                "Plusieurs organisations",
                "Varias organizaciones",
            ),
        ],
        check: Some(L(
            "Your own Mac becomes a real native runner, with no change to the core of RUNIX.",
            "Ton propre Mac devient un véritable runner natif, sans modification du cœur de RUNIX.",
            "Tu propio Mac se convierte en un verdadero runner nativo, sin cambiar el núcleo de RUNIX.",
        )),
    },
    NextPhase {
        title: L(
            "Reproducible builds and supply chain",
            "Builds reproductibles et supply chain",
            "Builds reproducibles y cadena de suministro",
        ),
        priority: "P1",
        started: false,
        goal: Some(L(
            "Guarantee that the software produced is verifiable and trustworthy.",
            "Garantir que les logiciels produits sont vérifiables et fiables.",
            "Garantizar que el software producido es verificable y fiable.",
        )),
        items: &[
            L(
                "Reproducible builds",
                "Builds reproductibles",
                "Builds reproducibles",
            ),
            L(
                "Toolchain versions pinned",
                "Verrouillage des versions des toolchains",
                "Versiones de las toolchains fijadas",
            ),
            L(
                "Dependencies verified",
                "Vérification des dépendances",
                "Verificación de las dependencias",
            ),
            L("SBOM", "Génération SBOM", "Generación de SBOM"),
            L("SLSA provenance", "Provenance SLSA", "Procedencia SLSA"),
            L(
                "Artifacts signed",
                "Signatures des artefacts",
                "Firmas de los artefactos",
            ),
            L(
                "Build attestations",
                "Attestations de compilation",
                "Atestaciones de compilación",
            ),
            L(
                "Signatures verified",
                "Vérification des signatures",
                "Verificación de las firmas",
            ),
            L(
                "Compromised dependencies detected",
                "Détection des dépendances compromises",
                "Detección de dependencias comprometidas",
            ),
            L(
                "Vulnerable versions blocked by policy",
                "Blocage des versions vulnérables par politique",
                "Bloqueo de versiones vulnerables por política",
            ),
            L(
                "Builds compared across machines",
                "Comparaison des builds entre machines",
                "Comparación de builds entre máquinas",
            ),
            L(
                "Every tool used traced",
                "Traçabilité complète des outils utilisés",
                "Trazabilidad completa de las herramientas",
            ),
        ],
        check: None,
    },
    NextPhase {
        title: L(
            "Observability and high availability",
            "Observabilité et haute disponibilité",
            "Observabilidad y alta disponibilidad",
        ),
        priority: "P2",
        started: false,
        goal: None,
        items: &[
            L(
                "Prometheus metrics",
                "Métriques Prometheus",
                "Métricas Prometheus",
            ),
            L(
                "Distributed traces",
                "Traces distribuées",
                "Trazas distribuidas",
            ),
            same("OpenTelemetry"),
            L(
                "Configurable alerts",
                "Alertes configurables",
                "Alertas configurables",
            ),
            L(
                "Incident history",
                "Historique des incidents",
                "Historial de incidentes",
            ),
            L(
                "Anomaly detection",
                "Détection des anomalies",
                "Detección de anomalías",
            ),
            L("Agent health", "Santé des agents", "Salud de los agentes"),
            L(
                "Service health",
                "Santé des services",
                "Salud de los servicios",
            ),
            L(
                "Queues monitored",
                "Surveillance des files d'attente",
                "Supervisión de las colas",
            ),
            L(
                "Storage monitored",
                "Surveillance des stockages",
                "Supervisión del almacenamiento",
            ),
            L("Log rotation", "Rotation des logs", "Rotación de los logs"),
            L(
                "Incident management",
                "Gestion des incidents",
                "Gestión de incidentes",
            ),
            L(
                "Server high availability",
                "Haute disponibilité du serveur",
                "Alta disponibilidad del servidor",
            ),
            L(
                "Data replicated and recovered",
                "Réplication et récupération des données",
                "Replicación y recuperación de los datos",
            ),
        ],
        check: Some(L(
            "Full high availability needs several real machines: it is tested in part with Docker first.",
            "La haute disponibilité complète demande plusieurs machines réelles : elle est d'abord testée en partie avec Docker.",
            "La alta disponibilidad completa requiere varias máquinas reales: primero se prueba en parte con Docker.",
        )),
    },
    NextPhase {
        title: L(
            "Intelligence of the CI engine",
            "Intelligence du moteur CI",
            "Inteligencia del motor de CI",
        ),
        priority: "P2",
        started: false,
        goal: Some(L(
            "Make RUNIX smarter than the usual CI platforms.",
            "Rendre RUNIX plus intelligent que les plateformes CI classiques.",
            "Hacer RUNIX más inteligente que las plataformas de CI clásicas.",
        )),
        items: &[
            L(
                "Pipeline time predicted",
                "Prédiction du temps des pipelines",
                "Predicción del tiempo de los pipelines",
            ),
            L(
                "Flaky tests detected",
                "Détection des tests instables",
                "Detección de tests inestables",
            ),
            L(
                "Regressions detected",
                "Détection des régressions",
                "Detección de regresiones",
            ),
            L(
                "Matrices optimised",
                "Optimisation des matrices",
                "Optimización de las matrices",
            ),
            L(
                "Parallelism optimised",
                "Optimisation du parallélisme",
                "Optimización del paralelismo",
            ),
            L(
                "Priority tests selected",
                "Sélection des tests prioritaires",
                "Selección de los tests prioritarios",
            ),
            L(
                "Predictive runner assignment",
                "Attribution prédictive des runners",
                "Asignación predictiva de los runners",
            ),
            L(
                "Abnormally long jobs detected",
                "Détection des jobs anormalement longs",
                "Detección de jobs anormalmente largos",
            ),
            L(
                "Cache optimised automatically",
                "Optimisation automatique du cache",
                "Optimización automática de la caché",
            ),
            L(
                "Optimisation advice",
                "Recommandations d'optimisation",
                "Recomendaciones de optimización",
            ),
        ],
        check: Some(L(
            "The assistant stays optional: the CI engine works entirely without AI.",
            "L'assistant reste facultatif : le moteur CI fonctionne intégralement sans IA.",
            "El asistente sigue siendo opcional: el motor de CI funciona por completo sin IA.",
        )),
    },
    NextPhase {
        title: L(
            "Ecosystem and developer experience",
            "Écosystème et expérience développeur",
            "Ecosistema y experiencia del desarrollador",
        ),
        priority: "P3",
        started: false,
        goal: None,
        items: &[
            L("Rust SDK", "SDK Rust", "SDK de Rust"),
            L(
                "Stable public API",
                "API publique stabilisée",
                "API pública estabilizada",
            ),
            L("Improved CLI", "CLI améliorée", "CLI mejorada"),
            same("Plugins"),
            L(
                "Complete technical documentation",
                "Documentation technique complète",
                "Documentación técnica completa",
            ),
            L(
                "Workflow templates",
                "Templates de workflows",
                "Plantillas de workflows",
            ),
            L(
                "More integrations",
                "Intégrations supplémentaires",
                "Más integraciones",
            ),
            L(
                "Custom webhooks",
                "Webhooks personnalisables",
                "Webhooks personalizables",
            ),
            same("Notifications"),
            L(
                "Organisation management interface",
                "Interface de gestion des organisations",
                "Interfaz de gestión de las organizaciones",
            ),
            L(
                "Quotas and billing, if sold",
                "Quotas et facturation en cas de commercialisation",
                "Cuotas y facturación si se comercializa",
            ),
            L(
                "Simpler agent installation",
                "Installation simplifiée des agents",
                "Instalación simplificada de los agentes",
            ),
        ],
        check: None,
    },
];

/// The tests RUNIX passes before it is called ready for production: the domain, the test.
pub const PRODUCTION_TESTS: [(L, L); 13] = [
    (
        L("Server", "Serveur", "Servidor"),
        L(
            "Hard restart during a pipeline",
            "Redémarrage brutal pendant un pipeline",
            "Reinicio brusco durante un pipeline",
        ),
    ),
    (
        same("PostgreSQL"),
        L(
            "Corruption and restore",
            "Corruption et restauration",
            "Corrupción y restauración",
        ),
    ),
    (
        same("Scheduler"),
        L(
            "Several hundred concurrent jobs",
            "Plusieurs centaines de jobs concurrents",
            "Varios cientos de jobs concurrentes",
        ),
    ),
    (
        same("Runner"),
        L(
            "Connection lost mid-run",
            "Perte de connexion en cours d'exécution",
            "Conexión perdida en plena ejecución",
        ),
    ),
    (
        same("Docker"),
        L(
            "An attempt to get out of the sandbox",
            "Tentative d'accès hors sandbox",
            "Intento de salir del sandbox",
        ),
    ),
    (
        L("Secrets", "Secrets", "Secretos"),
        L(
            "Every possible leak checked",
            "Vérification de toutes les fuites possibles",
            "Comprobación de todas las fugas posibles",
        ),
    ),
    (
        L("Cache", "Cache", "Caché"),
        L(
            "Corruption, invalidation and restore",
            "Corruption, invalidation et restauration",
            "Corrupción, invalidación y restauración",
        ),
    ),
    (
        L("Artifacts", "Artefacts", "Artefactos"),
        L(
            "Checksums verified",
            "Vérification des empreintes",
            "Verificación de las huellas",
        ),
    ),
    (
        same("Linux"),
        L(
            "x86_64 and ARM64 builds",
            "Builds x86_64 et ARM64",
            "Builds x86_64 y ARM64",
        ),
    ),
    (
        same("macOS"),
        L(
            "Xcode builds really run",
            "Builds Xcode réellement exécutés",
            "Builds de Xcode ejecutados de verdad",
        ),
    ),
    (
        L("Network", "Réseau", "Red"),
        L(
            "Agents cut off and reconnected",
            "Coupure et reconnexion des agents",
            "Corte y reconexión de los agentes",
        ),
    ),
    (
        L("Load", "Charge", "Carga"),
        L(
            "Long runs and saturated resources",
            "Tests prolongés et saturation des ressources",
            "Pruebas prolongadas y recursos saturados",
        ),
    ),
    (
        L("Security", "Sécurité", "Seguridad"),
        L(
            "Intrusion tests and fuzzing of the exposed components",
            "Tests d'intrusion et fuzzing des composants exposés",
            "Pruebas de intrusión y fuzzing de los componentes expuestos",
        ),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn the_platform_has_twenty_nine_modules_with_unique_ids() {
        let mut ids: Vec<&str> = GROUPS
            .iter()
            .flat_map(|g| g.modules.iter().map(|m| m.id))
            .collect();
        assert_eq!(ids.len(), 29);
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 29);
    }

    #[test]
    fn every_text_is_filled_in_every_language() {
        let mut texts: Vec<L> = Vec::new();
        for group in &GROUPS {
            texts.extend([group.title, group.lead]);
            for module in group.modules {
                texts.push(module.tagline);
                texts.extend(module.items.iter().copied());
            }
        }
        texts.extend(SIGNATURES.iter().map(|s| s.text));
        texts.extend(BRICKS.iter().map(|b| b.text));
        texts.extend(PRINCIPLES.iter().flat_map(|p| [p.0, p.1]));
        texts.extend(COMMITMENTS.iter().flat_map(|c| [c.0, c.1]));
        for phase in &ROADMAP {
            texts.push(phase.title);
            texts.extend(phase.items.iter().copied());
        }
        for phase in &ROADMAP_NEXT {
            texts.push(phase.title);
            texts.extend(phase.goal);
            texts.extend(phase.items.iter().copied());
            texts.extend(phase.check);
            assert!(["P0", "P1", "P2", "P3"].contains(&phase.priority));
        }
        texts.extend(PRODUCTION_TESTS.iter().flat_map(|t| [t.0, t.1]));
        for text in texts {
            for lang in Lang::ALL {
                assert!(!text.get(lang).trim().is_empty(), "{text:?}");
            }
        }
    }
}
