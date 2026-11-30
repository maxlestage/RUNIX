//! What the site says about RUNIX LAB: what is real and what is simulated, the Docker
//! machine engine, the Mac simulation, the faults, the stress tests and the plan, in
//! English, French and Spanish.

use crate::i18n::{L, same};

/// How a part of the lab exists: really, in a container, as a simulation, or both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Real,
    Docker,
    Simulated,
    Mixed,
}

impl Kind {
    pub fn key(self) -> &'static str {
        match self {
            Kind::Real => "real",
            Kind::Docker => "docker",
            Kind::Simulated => "sim",
            Kind::Mixed => "mixed",
        }
    }

    pub fn label(self) -> L {
        match self {
            Kind::Real => L("Real", "Réel", "Real"),
            Kind::Docker => same("Docker"),
            Kind::Simulated => L("Simulated", "Simulé", "Simulado"),
            Kind::Mixed => L("Real + simulated", "Réel + simulé", "Real + simulado"),
        }
    }
}

/// The lab, part by part: what it is, how it exists, a detail.
pub const REALITY: [(L, Kind, L); 20] = [
    (same("RUNIX Server"), Kind::Real, same("")),
    (same("RUNIX API"), Kind::Real, same("")),
    (same("Workflow Engine"), Kind::Real, same("")),
    (same("Scheduler"), Kind::Real, same("")),
    (L("Queue", "File d'attente", "Cola"), Kind::Real, same("")),
    (
        L("Linux machine", "Machine Linux", "Máquina Linux"),
        Kind::Docker,
        L(
            "A real Docker container",
            "Un vrai conteneur Docker",
            "Un contenedor Docker real",
        ),
    ),
    (
        L("Mac machine", "Machine Mac", "Máquina Mac"),
        Kind::Simulated,
        L(
            "A logical machine",
            "Une machine logique",
            "Una máquina lógica",
        ),
    ),
    (
        L("ARM64 machine", "Machine ARM64", "Máquina ARM64"),
        Kind::Mixed,
        L(
            "Simulated, or a real container, depending on the host",
            "Simulée, ou un vrai conteneur, selon l'hôte",
            "Simulada, o un contenedor real, según el host",
        ),
    ),
    (
        L("Runner agent", "Agent runner", "Agente runner"),
        Kind::Real,
        L(
            "In the Linux containers",
            "Dans les conteneurs Linux",
            "En los contenedores Linux",
        ),
    ),
    (
        L("Mac runner", "Runner Mac", "Runner Mac"),
        Kind::Simulated,
        L("A simulated agent", "Un agent simulé", "Un agente simulado"),
    ),
    (
        L("Linux build", "Build Linux", "Build Linux"),
        Kind::Real,
        same(""),
    ),
    (
        L("Mac build", "Build Mac", "Build Mac"),
        Kind::Simulated,
        L(
            "A simulation of capacity",
            "Une simulation de capacité",
            "Una simulación de capacidad",
        ),
    ),
    (L("Cache", "Cache", "Caché"), Kind::Real, same("")),
    (
        L("Artifacts", "Artefacts", "Artefactos"),
        Kind::Real,
        same(""),
    ),
    (
        same("Tests"),
        Kind::Real,
        L("In Linux", "Sous Linux", "En Linux"),
    ),
    (
        L(
            "Security scanners",
            "Scanners de sécurité",
            "Escáneres de seguridad",
        ),
        Kind::Real,
        L(
            "Depending on the scanner installed",
            "Selon le scanner installé",
            "Según el escáner instalado",
        ),
    ),
    (
        L("Deployments", "Déploiements", "Despliegues"),
        Kind::Real,
        L(
            "On local test environments",
            "Sur des environnements locaux de test",
            "En entornos locales de prueba",
        ),
    ),
    (
        L(
            "Machine health",
            "Santé des machines",
            "Salud de las máquinas",
        ),
        Kind::Mixed,
        same(""),
    ),
    (
        L("Network failures", "Pannes réseau", "Fallos de red"),
        Kind::Simulated,
        L("On demand", "À la demande", "A demanda"),
    ),
    (
        L(
            "Machine outages",
            "Pannes de machines",
            "Caídas de máquinas",
        ),
        Kind::Simulated,
        L("On demand", "À la demande", "A demanda"),
    ),
];

/// The three modes RUNIX runs in: name, what it is, what it covers.
pub const MODES: [(&str, Kind, L, &[L]); 3] = [
    (
        "REAL",
        Kind::Real,
        L(
            "Machines that really exist",
            "Des machines réellement disponibles",
            "Máquinas que existen de verdad",
        ),
        &[
            L("Linux in Docker", "Linux dans Docker", "Linux en Docker"),
            L("Linux agents", "Agents Linux", "Agentes Linux"),
            L("Builds and tests", "Builds et tests", "Builds y tests"),
            L(
                "Cache and artifacts",
                "Cache et artefacts",
                "Caché y artefactos",
            ),
            L(
                "Local deployments",
                "Déploiements locaux",
                "Despliegues locales",
            ),
            L("Real scanners", "Scanners réels", "Escáneres reales"),
        ],
    ),
    (
        "SIMULATED",
        Kind::Simulated,
        L(
            "Logical machines",
            "Des machines logiques",
            "Máquinas lógicas",
        ),
        &[
            same("Mac · ARM"),
            L(
                "Hardware profiles",
                "Profils matériels",
                "Perfiles de hardware",
            ),
            same("Xcode · iOS"),
            L(
                "Signing and releases",
                "Signature et releases",
                "Firma y releases",
            ),
            L("Faults", "Pannes", "Fallos"),
            L(
                "Fictitious resources",
                "Ressources fictives",
                "Recursos ficticios",
            ),
        ],
    ),
    (
        "HYBRID",
        Kind::Mixed,
        L(
            "Real and simulated machines together",
            "Des machines réelles et simulées ensemble",
            "Máquinas reales y simuladas juntas",
        ),
        &[
            L(
                "Real Linux in Docker",
                "Linux Docker réel",
                "Linux real en Docker",
            ),
            L("Simulated Mac", "Mac simulé", "Mac simulado"),
            L("Simulated ARM", "ARM simulé", "ARM simulado"),
            L(
                "Jobs spread over both",
                "Jobs répartis sur les deux",
                "Jobs repartidos entre ambos",
            ),
            L(
                "Scheduler tests",
                "Tests du Scheduler",
                "Tests del Scheduler",
            ),
            L("Comparisons", "Comparaisons", "Comparaciones"),
        ],
    ),
];

/// A pipeline that mixes real and simulated machines.
pub const HYBRID_PIPELINE: &str = r#"version: "1"
name: Cross Platform Simulation
jobs:
  linux:
    machine:
      os: linux
      execution: real
    steps:
      - checkout
      - run: cargo test
  macos:
    machine:
      os: macos
      execution: simulated
    steps:
      - checkout
      - run: swift test
  release:
    needs:
      - linux
      - macos
    machine:
      os: linux
      execution: real
    steps:
      - run: runix release simulate"#;

/// The profile of a simulated machine.
pub const MACHINE_PROFILE: &str = r#"machine:
  name: macos-simulator-01
  type: simulated
  os:
    name: macOS
    version: "15.5"
  architecture: arm64
  resources:
    cpu: 8
    memory: 16GB
    disk: 100GB
  capabilities:
    - swift
    - xcode
    - ios
    - xctest
  labels:
    - macos
    - apple
    - simulator"#;

/// The life of an ephemeral container, step by step.
pub const LIFECYCLE: [L; 8] = [
    L("Job queued", "Job en file", "Job en cola"),
    L(
        "Create the container",
        "Créer le conteneur",
        "Crear el contenedor",
    ),
    L(
        "Prepare the environment",
        "Préparer l'environnement",
        "Preparar el entorno",
    ),
    L(
        "Check out the source",
        "Récupérer le code",
        "Obtener el código",
    ),
    L("Run the steps", "Exécuter les étapes", "Ejecutar los pasos"),
    L(
        "Collect logs and results",
        "Collecter logs et résultats",
        "Recoger logs y resultados",
    ),
    L(
        "Upload the artifacts",
        "Envoyer les artefacts",
        "Subir los artefactos",
    ),
    L(
        "Destroy the container",
        "Détruire le conteneur",
        "Destruir el contenedor",
    ),
];

/// How a job gets its machine: mode, what happens.
pub const EXECUTION_MODES: [(&str, L); 6] = [
    (
        "Ephemeral",
        L(
            "A new container for each job",
            "Un nouveau conteneur par job",
            "Un contenedor nuevo por job",
        ),
    ),
    (
        "Persistent",
        L(
            "The container is reused",
            "Le conteneur est réutilisé",
            "El contenedor se reutiliza",
        ),
    ),
    (
        "Warm pool",
        L(
            "Containers ready to work",
            "Des conteneurs prêts à l'emploi",
            "Contenedores listos para usar",
        ),
    ),
    (
        "Disposable",
        L(
            "Destroyed after the job",
            "Détruit après le job",
            "Destruido tras el job",
        ),
    ),
    (
        "Isolated",
        L(
            "A dedicated container",
            "Un conteneur dédié",
            "Un contenedor dedicado",
        ),
    ),
    (
        "Shared",
        L(
            "A logical machine shared under quotas",
            "Une machine logique partagée avec quotas",
            "Una máquina lógica compartida con cuotas",
        ),
    ),
];

/// What the Docker machine engine does.
pub const DOCKER_FUNCTIONS: [L; 14] = [
    L(
        "Create and remove",
        "Création et suppression",
        "Creación y eliminación",
    ),
    L(
        "Start, stop, restart",
        "Démarrage, arrêt, restart",
        "Arranque, parada, reinicio",
    ),
    L("Inspection", "Inspection", "Inspección"),
    same("Health check"),
    L(
        "Resource limits",
        "Limites de ressources",
        "Límites de recursos",
    ),
    L(
        "Environment variables",
        "Variables d'environnement",
        "Variables de entorno",
    ),
    L("Volumes", "Volumes", "Volúmenes"),
    L("Networks", "Réseaux", "Redes"),
    L("Log collection", "Collecte des logs", "Recogida de logs"),
    L("Job execution", "Exécution des jobs", "Ejecución de jobs"),
    L("Cleanup", "Nettoyage", "Limpieza"),
    L(
        "Image management",
        "Gestion des images",
        "Gestión de imágenes",
    ),
    L(
        "Container timeout",
        "Timeout des conteneurs",
        "Timeout de contenedores",
    ),
    L(
        "Machine recreation",
        "Recréation de machine",
        "Recreación de máquina",
    ),
];

/// The catalogue of Linux images: name, what is inside.
pub const IMAGES: [(&str, L); 14] = [
    (
        "base",
        L(
            "System tools, agent, shell, git, diagnostics",
            "Outils système, agent, shell, git, diagnostics",
            "Herramientas de sistema, agente, shell, git, diagnósticos",
        ),
    ),
    ("rust", same("Rust · Cargo · rustfmt · Clippy")),
    ("node", same("Node.js · npm · pnpm · Yarn")),
    ("python", same("Python · pip · uv · Poetry")),
    ("go", same("Go")),
    ("java", same("Java")),
    ("cpp", same("C · C++ · CMake")),
    ("dotnet", same(".NET")),
    ("swift", same("Swift Linux")),
    (
        "docker",
        L(
            "Container tooling, under control",
            "Outils de conteneurs, configuration contrôlée",
            "Herramientas de contenedores, bajo control",
        ),
    ),
    (
        "security",
        L(
            "Security tools",
            "Outils de sécurité",
            "Herramientas de seguridad",
        ),
    ),
    (
        "test",
        L("Testing tools", "Outils de test", "Herramientas de test"),
    ),
    ("heavy", L("Heavy jobs", "Jobs lourds", "Jobs pesados")),
    (
        "minimal",
        L(
            "Minimal execution",
            "Exécution minimale",
            "Ejecución mínima",
        ),
    ),
];

/// What the Mac simulation engine knows how to stand for.
pub const MAC_SIMULATES: [&str; 17] = [
    "Apple Silicon",
    "macOS",
    "Xcode",
    "Swift",
    "iOS SDK",
    "macOS SDK",
    "watchOS SDK",
    "tvOS SDK",
    "visionOS SDK",
    "Simulator devices",
    "Signing",
    "Archive",
    "IPA export",
    "XCTest",
    "XCUITest",
    "Notarization",
    "App Store Connect",
];

/// What a simulated job does.
pub const MAC_JOB: [L; 6] = [
    L(
        "Validates the parameters of the job",
        "Valide les paramètres du job",
        "Valida los parámetros del job",
    ),
    L(
        "Plays its steps, with deterministic or configurable durations",
        "Joue ses étapes, avec des durées déterministes ou configurables",
        "Reproduce sus pasos, con duraciones deterministas o configurables",
    ),
    L(
        "Writes realistic logs, explicitly marked as simulated",
        "Écrit des logs réalistes, explicitement marqués comme simulés",
        "Escribe logs realistas, marcados explícitamente como simulados",
    ),
    L(
        "Simulates failures and exit codes",
        "Simule des échecs et des exit codes",
        "Simula fallos y códigos de salida",
    ),
    L(
        "Simulates tests, artifacts, signatures and exports",
        "Simule tests, artefacts, signatures et exports",
        "Simula tests, artefactos, firmas y exportaciones",
    ),
    L(
        "Simulates a whole release",
        "Simule une release complète",
        "Simula una release completa",
    ),
];

/// The two ways a Mac job runs: name, when, what.
pub const MAC_MODES: [(L, L, &[L]); 2] = [
    (
        L("Mac Simulation", "Mac Simulation", "Mac Simulation"),
        L(
            "Today, without Apple hardware",
            "Aujourd'hui, sans matériel Apple",
            "Hoy, sin hardware de Apple",
        ),
        &[
            L("Real pipeline", "Pipeline réel", "Pipeline real"),
            L("Real scheduler", "Scheduler réel", "Scheduler real"),
            L("Logical machine", "Machine logique", "Máquina lógica"),
            L(
                "Simulated jobs, logs and tests",
                "Jobs, logs et tests simulés",
                "Jobs, logs y tests simulados",
            ),
            L(
                "Simulated artifacts",
                "Artefacts simulés",
                "Artefactos simulados",
            ),
            L(
                "Failure simulation",
                "Simulation de pannes",
                "Simulación de fallos",
            ),
        ],
    ),
    (
        L("Mac Native", "Mac Native", "Mac Native"),
        L(
            "On your own Mac, through the native agent",
            "Sur votre propre Mac, par l'agent natif",
            "En tu propio Mac, mediante el agente nativo",
        ),
        &[
            L("Real macOS agent", "Agent macOS réel", "Agente macOS real"),
            L("Real Xcode", "Xcode réel", "Xcode real"),
            L(
                "Real Swift compilation",
                "Compilation Swift réelle",
                "Compilación Swift real",
            ),
            L("Real XCTest", "XCTest réel", "XCTest real"),
            L(
                "Real iOS simulators",
                "Simulateurs iOS réels",
                "Simuladores iOS reales",
            ),
            L("Real signatures", "Signatures réelles", "Firmas reales"),
        ],
    ),
];

/// The faults the lab can inject: family, icon, faults.
pub const FAULTS: [(L, &str, &[L]); 4] = [
    (
        L("Machines", "Machines", "Máquinas"),
        "runner",
        &[
            L(
                "Machine offline",
                "Machine hors ligne",
                "Máquina sin conexión",
            ),
            L("Agent crash", "Crash de l'agent", "Caída del agente"),
            L("Agent timeout", "Timeout de l'agent", "Timeout del agente"),
            L(
                "Unhealthy machine",
                "Machine en mauvaise santé",
                "Máquina en mal estado",
            ),
            L("Quarantine", "Quarantaine", "Cuarentena"),
            L("Reboot", "Redémarrage", "Reinicio"),
            L("Maintenance", "Maintenance", "Mantenimiento"),
            L("Saturation", "Saturation", "Saturación"),
        ],
    ),
    (
        L("Network", "Réseau", "Red"),
        "observability",
        &[
            L("Latency", "Latence", "Latencia"),
            L("Packet loss", "Perte de paquets", "Pérdida de paquetes"),
            L("Disconnection", "Déconnexion", "Desconexión"),
            L("DNS failure", "Panne DNS", "Fallo de DNS"),
            L("API timeout", "Timeout de l'API", "Timeout de la API"),
            L("Network partition", "Partition réseau", "Partición de red"),
            L(
                "Failed downloads and uploads",
                "Téléchargements et envois en échec",
                "Descargas y subidas fallidas",
            ),
        ],
    ),
    (
        same("Jobs"),
        "bug",
        &[
            L(
                "Compilation failure",
                "Échec de compilation",
                "Fallo de compilación",
            ),
            L("Test failure", "Échec de test", "Fallo de test"),
            same("Timeout"),
            L("Out of memory", "Mémoire épuisée", "Memoria agotada"),
            L("Disk full", "Disque plein", "Disco lleno"),
            L(
                "Permission denied",
                "Permission refusée",
                "Permiso denegado",
            ),
            L(
                "Custom exit code",
                "Exit code personnalisé",
                "Código de salida personalizado",
            ),
            L(
                "Dependency unavailable",
                "Dépendance indisponible",
                "Dependencia no disponible",
            ),
        ],
    ),
    (
        L("Infrastructure", "Infrastructure", "Infraestructura"),
        "layers",
        &[
            L(
                "Database unavailable",
                "Base de données indisponible",
                "Base de datos no disponible",
            ),
            L(
                "Cache unavailable",
                "Cache indisponible",
                "Caché no disponible",
            ),
            L(
                "Registry unavailable",
                "Registry indisponible",
                "Registry no disponible",
            ),
            L(
                "Object storage unavailable",
                "Stockage objet indisponible",
                "Almacenamiento de objetos no disponible",
            ),
            L(
                "Scheduler failure",
                "Panne du Scheduler",
                "Fallo del Scheduler",
            ),
            L("Queue failure", "Panne de la file", "Fallo de la cola"),
            L("API failure", "Panne de l'API", "Fallo de la API"),
        ],
    ),
];

pub const FAULT_COMMANDS: [&str; 6] = [
    "runix lab fault machine offline macos-01",
    "runix lab fault machine unhealthy linux-03",
    "runix lab fault network latency --duration 30s",
    "runix lab fault job timeout --job test",
    "runix lab fault storage disk-full",
    "runix lab fault clear",
];

/// What a stress test throws at RUNIX on one computer: how many, of what.
pub const STRESS: [(&str, L); 4] = [
    ("1000", L("pipelines", "pipelines", "pipelines")),
    ("10000", L("logical jobs", "jobs logiques", "jobs lógicos")),
    (
        "1000",
        L(
            "simulated machines",
            "machines simulées",
            "máquinas simuladas",
        ),
    ),
    (
        "7",
        L(
            "subsystems under load",
            "sous-systèmes sous charge",
            "subsistemas bajo carga",
        ),
    ),
];

/// What is stressed.
pub const STRESS_TARGETS: [&str; 7] = [
    "Queue",
    "Scheduler",
    "API",
    "Events",
    "Log streaming",
    "Database",
    "Artifacts",
];

pub const BENCHMARK_COMMANDS: [&str; 5] = [
    "runix lab benchmark scheduler",
    "runix lab benchmark queue",
    "runix lab benchmark pipeline",
    "runix lab benchmark api",
    "runix lab benchmark machine",
];

/// What a benchmark report holds.
pub const REPORT: [L; 10] = [
    L("Number of jobs", "Nombre de jobs", "Número de jobs"),
    L("Duration", "Durée", "Duración"),
    same("Throughput"),
    L("Median latency", "Latence médiane", "Latencia mediana"),
    L("p95 latency", "Latence p95", "Latencia p95"),
    L("p99 latency", "Latence p99", "Latencia p99"),
    L("Memory and CPU", "Mémoire et CPU", "Memoria y CPU"),
    L("Failures", "Échecs", "Fallos"),
    L("Saturation", "Saturation", "Saturación"),
    L(
        "Comparison between versions",
        "Comparaison des versions",
        "Comparación entre versiones",
    ),
];

/// Virtual hardware profiles: name, logical CPUs, simulated memory (GB), kind.
pub const PROFILES: [(&str, u32, u32, Kind); 8] = [
    ("Tiny", 2, 2, Kind::Docker),
    ("Small", 2, 4, Kind::Docker),
    ("Medium", 4, 8, Kind::Docker),
    ("Large", 8, 16, Kind::Docker),
    ("Heavy", 16, 32, Kind::Docker),
    ("Mac Mini", 8, 16, Kind::Simulated),
    ("Mac Pro", 16, 64, Kind::Simulated),
    ("ARM", 8, 16, Kind::Simulated),
];

/// Four numbers RUNIX never mixes up: name, what it is.
pub const RESOURCES: [(L, L); 4] = [
    (
        L(
            "Virtual resources",
            "Ressources virtuelles",
            "Recursos virtuales",
        ),
        L(
            "What the profile announces",
            "Ce que le profil annonce",
            "Lo que anuncia el perfil",
        ),
    ),
    (
        L(
            "Physical resources",
            "Ressources physiques",
            "Recursos físicos",
        ),
        L(
            "What is really consumed",
            "Ce qui est réellement consommé",
            "Lo que se consume de verdad",
        ),
    ),
    (
        L(
            "Resource limits",
            "Limites de ressources",
            "Límites de recursos",
        ),
        L(
            "What Docker enforces",
            "Ce que Docker impose",
            "Lo que Docker impone",
        ),
    ),
    (
        L("Telemetry", "Télémétrie", "Telemetría"),
        L(
            "What is really measured",
            "Ce qui est réellement mesuré",
            "Lo que se mide de verdad",
        ),
    ),
];

pub const CONTROL_COMMANDS: [&str; 9] = [
    "runix lab start",
    "runix lab status",
    "runix lab scale linux --count 6",
    "runix lab scale macos --count 4",
    "runix lab inspect",
    "runix lab logs",
    "runix lab restart",
    "runix lab reset",
    "runix lab destroy",
];

/// The sizes of a lab: mode, what it holds.
pub const SCALES: [(&str, L); 6] = [
    (
        "Tiny",
        L("1 to 2 machines", "1 à 2 machines", "1 a 2 máquinas"),
    ),
    (
        "Developer",
        L("4 to 8 machines", "4 à 8 machines", "4 a 8 máquinas"),
    ),
    (
        "Standard",
        L(
            "10 to 20 logical machines",
            "10 à 20 machines logiques",
            "10 a 20 máquinas lógicas",
        ),
    ),
    (
        "Large",
        L(
            "50 logical machines",
            "50 machines logiques",
            "50 máquinas lógicas",
        ),
    ),
    (
        "Stress",
        L(
            "100+ logical machines",
            "100+ machines logiques",
            "100+ máquinas lógicas",
        ),
    ),
    (
        "Custom",
        L(
            "Your own configuration",
            "Votre propre configuration",
            "Tu propia configuración",
        ),
    ),
];

/// The services of the local environment: name, role.
pub const SERVICES: [(&str, L); 10] = [
    (
        "runix-server",
        L("Main server", "Serveur principal", "Servidor principal"),
    ),
    (
        "runix-scheduler",
        L("Places the jobs", "Alloue les jobs", "Asigna los jobs"),
    ),
    (
        "runix-lab-controller",
        L(
            "Controls the lab",
            "Contrôle le laboratoire",
            "Controla el laboratorio",
        ),
    ),
    (
        "runix-agent-linux",
        L("Linux agent", "Agent Linux", "Agente Linux"),
    ),
    (
        "runix-simulator",
        L("Simulated agents", "Agents simulés", "Agentes simulados"),
    ),
    (
        "postgres",
        L("Database", "Base de données", "Base de datos"),
    ),
    (
        "redis",
        L("Cache and queue", "Cache et file", "Caché y cola"),
    ),
    (
        "minio",
        L(
            "Artifact storage",
            "Stockage d'artefacts",
            "Almacenamiento de artefactos",
        ),
    ),
    ("runix-web", L("Interface", "Interface", "Interfaz")),
    (
        "runix-observability",
        L(
            "Metrics and diagnosis",
            "Métriques et diagnostic",
            "Métricas y diagnóstico",
        ),
    ),
];

/// The engines of the lab: name, what it gives.
pub const ENGINES: [(&str, L); 11] = [
    (
        "Virtual Machine Manager",
        L("Logical machines", "Machines logiques", "Máquinas lógicas"),
    ),
    (
        "Docker Machine Engine",
        L(
            "Real machines, in containers",
            "Machines réelles conteneurisées",
            "Máquinas reales en contenedores",
        ),
    ),
    (
        "Mac Simulation Engine",
        L(
            "Simulated Apple capabilities",
            "Capacités Apple simulées",
            "Capacidades de Apple simuladas",
        ),
    ),
    (
        "ARM Simulation Engine",
        L("ARM profiles", "Profils ARM", "Perfiles ARM"),
    ),
    ("Failure Engine", L("Faults", "Pannes", "Fallos")),
    ("Network Simulation Engine", L("Network", "Réseau", "Red")),
    (
        "Resource Simulation Engine",
        L("Resources", "Ressources", "Recursos"),
    ),
    ("Stress Engine", L("Load", "Charge", "Carga")),
    (
        "Benchmark Engine",
        L("Performance", "Performances", "Rendimiento"),
    ),
    (
        "Replay Engine",
        L(
            "Jobs played again",
            "Répétition de jobs",
            "Repetición de jobs",
        ),
    ),
    (
        "Scenario Engine",
        L(
            "Ready-made scenarios",
            "Scénarios prédéfinis",
            "Escenarios predefinidos",
        ),
    ),
];

/// The plan with no budget: thirty steps, each one testable on one computer.
pub const PLAN: [(L, Kind); 30] = [
    (
        L(
            "Rust architecture",
            "Architecture Rust",
            "Arquitectura Rust",
        ),
        Kind::Real,
    ),
    (
        L("Database", "Base de données", "Base de datos"),
        Kind::Docker,
    ),
    (same("API"), Kind::Real),
    (same("Workflow parser"), Kind::Real),
    (same("DAG engine"), Kind::Real),
    (L("Queue", "File d'attente", "Cola"), Kind::Real),
    (same("Scheduler"), Kind::Real),
    (same("Docker executor"), Kind::Real),
    (
        L("Linux agent", "Agent Linux", "Agente Linux"),
        Kind::Docker,
    ),
    (
        L(
            "Machine simulator",
            "Simulateur de machines",
            "Simulador de máquinas",
        ),
        Kind::Simulated,
    ),
    (
        L("Mac simulator", "Simulateur Mac", "Simulador Mac"),
        Kind::Simulated,
    ),
    (L("Web UI", "Interface web", "Interfaz web"), Kind::Real),
    (same("CLI"), Kind::Real),
    (same("Git"), Kind::Real),
    (L("Cache", "Cache", "Caché"), Kind::Real),
    (L("Artifacts", "Artefacts", "Artefactos"), Kind::Real),
    (
        L("Testing engine", "Moteur de tests", "Motor de tests"),
        Kind::Real,
    ),
    (L("Security", "Sécurité", "Seguridad"), Kind::Real),
    (
        L("Apple simulation", "Simulation Apple", "Simulación Apple"),
        Kind::Simulated,
    ),
    (
        L("Release engine", "Moteur de release", "Motor de release"),
        Kind::Mixed,
    ),
    (
        L(
            "Deployment engine",
            "Moteur de déploiement",
            "Motor de despliegue",
        ),
        Kind::Real,
    ),
    (
        L("Monorepo engine", "Moteur monorepo", "Motor monorepo"),
        Kind::Real,
    ),
    (same("Replay"), Kind::Real),
    (
        L(
            "Failure simulator",
            "Simulateur de pannes",
            "Simulador de fallos",
        ),
        Kind::Real,
    ),
    (
        L("Stress tests", "Tests de charge", "Tests de carga"),
        Kind::Real,
    ),
    (
        L("Observability", "Observabilité", "Observabilidad"),
        Kind::Real,
    ),
    (L("Recovery", "Reprise", "Recuperación"), Kind::Real),
    (
        L(
            "Multi-node simulation",
            "Simulation multi-nœuds",
            "Simulación multinodo",
        ),
        Kind::Simulated,
    ),
    (L("Hardening", "Durcissement", "Endurecimiento"), Kind::Real),
    (
        L("Documentation", "Documentation", "Documentación"),
        Kind::Real,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn every_text_is_filled_in_every_language() {
        let mut texts: Vec<L> = Vec::new();
        texts.extend(REALITY.iter().map(|r| r.0));
        for (_, _, what, items) in &MODES {
            texts.push(*what);
            texts.extend(items.iter().copied());
        }
        texts.extend(LIFECYCLE);
        texts.extend(EXECUTION_MODES.iter().map(|m| m.1));
        texts.extend(DOCKER_FUNCTIONS);
        texts.extend(IMAGES.iter().map(|i| i.1));
        texts.extend(MAC_JOB);
        for (name, when, items) in &MAC_MODES {
            texts.extend([*name, *when]);
            texts.extend(items.iter().copied());
        }
        for (family, _, faults) in &FAULTS {
            texts.push(*family);
            texts.extend(faults.iter().copied());
        }
        texts.extend(REPORT);
        texts.extend(RESOURCES.iter().flat_map(|r| [r.0, r.1]));
        texts.extend(SCALES.iter().map(|s| s.1));
        texts.extend(SERVICES.iter().map(|s| s.1));
        texts.extend(ENGINES.iter().map(|e| e.1));
        texts.extend(PLAN.iter().map(|p| p.0));
        for text in texts {
            for lang in Lang::ALL {
                assert!(!text.get(lang).trim().is_empty(), "{text:?}");
            }
        }
    }

    #[test]
    fn the_plan_has_thirty_steps_and_mixes_real_and_simulated() {
        assert_eq!(PLAN.len(), 30);
        for kind in [Kind::Real, Kind::Docker, Kind::Simulated, Kind::Mixed] {
            assert!(PLAN.iter().any(|p| p.1 == kind), "{kind:?}");
            assert!(!kind.key().is_empty());
        }
    }
}
