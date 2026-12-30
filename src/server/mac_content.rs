//! What the site says about the Mac Native Runner: what really runs on the Mac, the
//! native agent and its engines, the pools, the security of the machine and the
//! priorities, in English, French and Spanish.

use super::apple_content::Need;
use crate::i18n::{L, same};

/// What RUNIX really does on the Mac: what, how, detail.
pub const ON_MAC: [(L, Need, L); 15] = [
    (
        L("macOS build", "Compilation macOS", "Compilación macOS"),
        Need::MacNative,
        same(""),
    ),
    (
        L("iOS build", "Compilation iOS", "Compilación iOS"),
        Need::MacNative,
        L("Through Xcode", "Via Xcode", "Mediante Xcode"),
    ),
    (same("Swift · SwiftPM"), Need::MacNative, same("")),
    (same("XCTest"), Need::MacNative, same("")),
    (
        L("iOS simulators", "Simulateurs iOS", "Simuladores de iOS"),
        Need::MacNative,
        same(""),
    ),
    (same("XCUITest"), Need::MacNative, same("")),
    (
        L(".ipa build", "Build .ipa", "Build .ipa"),
        Need::MacNative,
        same(""),
    ),
    (
        L(
            ".xcarchive archive",
            "Archive .xcarchive",
            "Archivo .xcarchive",
        ),
        Need::MacNative,
        same(""),
    ),
    (
        L("Apple signing", "Signature Apple", "Firma de Apple"),
        Need::MacNative,
        same(""),
    ),
    (
        L(
            "App Store export",
            "Export App Store",
            "Exportación App Store",
        ),
        Need::MacNative,
        same(""),
    ),
    (
        L(
            "Tests on connected devices",
            "Tests sur appareils connectés",
            "Tests en dispositivos conectados",
        ),
        Need::Depends,
        L(
            "Depending on the devices and their configuration",
            "Selon les appareils et leur configuration",
            "Según los dispositivos y su configuración",
        ),
    ),
    (same("macOS ARM64"), Need::MacNative, same("")),
    (
        same("macOS Intel"),
        Need::Depends,
        L(
            "Depending on the target and the configuration",
            "Selon la cible et la configuration",
            "Según el destino y la configuración",
        ),
    ),
    (
        L("Notarization", "Notarisation", "Notarización"),
        Need::MacNative,
        L(
            "With the Apple configuration it requires",
            "Avec la configuration Apple requise",
            "Con la configuración de Apple necesaria",
        ),
    ),
    (
        L(
            "Linux build tests",
            "Tests de builds Linux",
            "Tests de builds Linux",
        ),
        Need::Linux,
        L(
            "Through Docker or Linux agents",
            "Via Docker ou des agents Linux",
            "Mediante Docker o agentes Linux",
        ),
    ),
];

/// What the server is made of.
pub const SERVER: [&str; 5] = ["Workflow", "Scheduler", "API", "Dashboard", "Queue"];

/// The four engines of the agent: name, icon, what they drive.
pub const AGENT_ENGINES: [(&str, &str, &[&str]); 4] = [
    (
        "Build Engine",
        "engine",
        &["Xcode", "Swift", "SwiftPM", "Archive"],
    ),
    (
        "Simulator Engine",
        "phone",
        &["iOS", "iPadOS", "XCTest", "XCUITest"],
    ),
    (
        "Signing Engine",
        "lock",
        &["Certificates", "Provisioning", "Keychain"],
    ),
    (
        "Artifact Engine",
        "artifacts",
        &["IPA", "XCArchive", "DMG", "PKG"],
    ),
];

pub const AGENT_COMMANDS: [&str; 3] = [
    "runix agent install --server https://ci.example.org --start",
    "runix agent start",
    "runix agent status",
];

/// How the agent can run.
pub const AGENT_MODES: [L; 5] = [
    L(
        "As a LaunchAgent service",
        "En service LaunchAgent",
        "Como servicio LaunchAgent",
    ),
    L("By hand", "En mode manuel", "En modo manual"),
    L(
        "Developer mode",
        "En mode développeur",
        "En modo desarrollador",
    ),
    L(
        "Production CI machine",
        "Machine de production CI",
        "Máquina de producción de CI",
    ),
    L(
        "Dedicated to an organisation or a project",
        "Dédiée à une organisation ou un projet",
        "Dedicada a una organización o un proyecto",
    ),
];

/// What the agent detects when it starts.
pub const DETECTS: [L; 15] = [
    L("macOS version", "Version de macOS", "Versión de macOS"),
    L(
        "Apple Silicon or Intel",
        "Apple Silicon ou Intel",
        "Apple Silicon o Intel",
    ),
    same("CPU"),
    same("RAM"),
    L("Disk space", "Espace disque", "Espacio en disco"),
    L("Xcode version", "Version de Xcode", "Versión de Xcode"),
    L("SDK versions", "Versions des SDK", "Versiones de los SDK"),
    same("Swift"),
    L(
        "Installed simulators",
        "Simulateurs installés",
        "Simuladores instalados",
    ),
    L(
        "Connected physical devices",
        "Appareils physiques connectés",
        "Dispositivos físicos conectados",
    ),
    L(
        "Build tools",
        "Outils de compilation",
        "Herramientas de compilación",
    ),
    L(
        "Signing capacity",
        "Capacité de signature",
        "Capacidad de firma",
    ),
    L(
        "Available keychains",
        "Keychains disponibles",
        "Keychains disponibles",
    ),
    L(
        "Network availability",
        "Disponibilité du réseau",
        "Disponibilidad de la red",
    ),
    L(
        "Testing capacities",
        "Capacités de tests",
        "Capacidades de test",
    ),
];

/// How RUNIX identifies the Mac.
pub const CAPABILITIES: &str = r#"machine:
  name: mac-native-01
  platform: macos
  execution: real
  architecture: arm64
capabilities:
  xcode: true
  swift: true
  swiftpm: true
  ios_build: true
  ios_simulator: true
  xctest: true
  xcuitest: true
  archive: true
  ipa_export: true
  apple_signing: true
  notarization: true"#;

/// The jobs RUNIX sends to the Mac: name, icon, what happens.
pub const JOBS: [(&str, &str, L); 5] = [
    (
        "iOS BUILD",
        "engine",
        L(
            "Compile an iOS app and its dependencies, check the errors, write the reports.",
            "Compiler une application iOS et ses dépendances, vérifier les erreurs, générer les rapports.",
            "Compilar una aplicación iOS y sus dependencias, comprobar los errores, generar los informes.",
        ),
    ),
    (
        "iOS TEST",
        "testing",
        L(
            "Unit, integration and UI tests, on several simulators.",
            "Tests unitaires, d'intégration et d'interface, sur plusieurs simulateurs.",
            "Tests unitarios, de integración y de interfaz, en varios simuladores.",
        ),
    ),
    (
        "IPA EXPORT",
        "artifacts",
        L(
            "Archive, sign and export an iOS app with the settings of the project.",
            "Archiver, signer et exporter une application iOS selon les paramètres du projet.",
            "Archivar, firmar y exportar una aplicación iOS según los ajustes del proyecto.",
        ),
    ),
    (
        "APPLE SIGNING",
        "lock",
        L(
            "Use the certificates, provisioning profiles and configurations that are allowed.",
            "Utiliser les certificats, profils de provisioning et configurations autorisées.",
            "Usar los certificados, perfiles de aprovisionamiento y configuraciones autorizadas.",
        ),
    ),
    (
        "macOS BUILD",
        "dashboard",
        L(
            "Compile, test, archive and prepare macOS apps.",
            "Compiler, tester, archiver et préparer des applications macOS.",
            "Compilar, probar, archivar y preparar aplicaciones macOS.",
        ),
    ),
];

/// A workflow that mixes Linux checks and real Mac jobs.
pub const WORKFLOW: &str = r#"version: "1"
name: iOS Application
jobs:
  checks:
    machine:
      os: linux
      execution: real
    steps:
      - checkout
      - run: cargo test
      - run: cargo clippy
  ios_build:
    needs: [checks]
    machine:
      os: macos
      execution: real
      pool: mac-native
    steps:
      - checkout
      - run: xcodebuild -version
      - run: xcodebuild build
        with:
          destination: "generic/platform=iOS"
  ios_tests:
    needs: [ios_build]
    machine:
      os: macos
      execution: real
      pool: mac-native
    steps:
      - run: xcodebuild test
        with:
          destination: "platform=iOS Simulator,name=iPhone 17"
  archive:
    needs: [ios_tests]
    machine:
      os: macos
      execution: real
      pool: mac-native
    steps:
      - run: xcodebuild archive -archivePath build/App.xcarchive
      - run: runix artifact upload build/App.xcarchive"#;

/// The pools of machines: name, kind, what it is for.
pub const POOLS: [(&str, Need, L); 7] = [
    (
        "linux-general",
        Need::Linux,
        L(
            "Builds and tests",
            "Compilation, tests",
            "Compilación, tests",
        ),
    ),
    (
        "linux-security",
        Need::Linux,
        L(
            "Security scans",
            "Scans de sécurité",
            "Escaneos de seguridad",
        ),
    ),
    (
        "linux-heavy",
        Need::Linux,
        L("Heavy builds", "Compilation lourde", "Compilación pesada"),
    ),
    (
        "mac-native",
        Need::MacNative,
        L("Apple builds", "Build Apple", "Build de Apple"),
    ),
    (
        "mac-ios",
        Need::MacNative,
        L("iOS, simulators", "iOS, simulateurs", "iOS, simuladores"),
    ),
    (
        "mac-release",
        Need::MacNative,
        L(
            "Signing, archives, releases",
            "Signature, archives, releases",
            "Firma, archivos, releases",
        ),
    ),
    (
        "mac-simulation",
        Need::Simulation,
        L(
            "The LAB, without a real machine",
            "Le LAB, sans véritable machine",
            "El LAB, sin máquina real",
        ),
    ),
];

/// What protects the Mac: a CI job can run arbitrary code.
pub const SECURITY: [L; 14] = [
    L(
        "A macOS account dedicated to RUNIX, when possible",
        "Un compte macOS dédié à RUNIX, si possible",
        "Una cuenta de macOS dedicada a RUNIX, si es posible",
    ),
    L(
        "A separate working directory for each job",
        "Un répertoire de travail distinct par job",
        "Un directorio de trabajo distinto por job",
    ),
    L(
        "Ephemeral jobs when possible",
        "Des jobs éphémères lorsque possible",
        "Jobs efímeros cuando sea posible",
    ),
    L(
        "A cleanup after every job",
        "Un nettoyage après chaque job",
        "Una limpieza tras cada job",
    ),
    L(
        "Strict handling of secrets",
        "Une gestion stricte des secrets",
        "Una gestión estricta de los secretos",
    ),
    L(
        "Signing certificates reachable only by the jobs allowed to use them",
        "Des certificats de signature accessibles uniquement aux jobs autorisés",
        "Certificados de firma accesibles solo para los jobs autorizados",
    ),
    L(
        "Permissions separated by project",
        "Des permissions séparées par projet",
        "Permisos separados por proyecto",
    ),
    L(
        "No automatic access to your personal keychain",
        "Aucun accès automatique au trousseau personnel",
        "Ningún acceso automático al llavero personal",
    ),
    L(
        "Pipelines from forks are validated first",
        "Une validation des pipelines provenant de forks",
        "Los pipelines procedentes de forks se validan antes",
    ),
    L(
        "Stronger isolation for pipelines that are not trusted",
        "Une isolation renforcée pour les pipelines non fiables",
        "Un aislamiento reforzado para los pipelines no fiables",
    ),
    L(
        "Audit logs",
        "Des journaux d'audit",
        "Registros de auditoría",
    ),
    L(
        "Jobs can be stopped at once",
        "Un arrêt immédiat des jobs",
        "Parada inmediata de los jobs",
    ),
    L(
        "The machine can be quarantined",
        "Une mise en quarantaine de la machine",
        "La máquina puede ponerse en cuarentena",
    ),
    L(
        "Limits on duration, resources and concurrency",
        "Des limites de durée, de ressources et de concurrence",
        "Límites de duración, recursos y concurrencia",
    ),
];

/// When a module is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Initial,
    Lab,
    MacAgent,
    Release,
}

impl When {
    pub fn key(self) -> &'static str {
        match self {
            When::Initial => "real",
            When::Lab => "sim",
            When::MacAgent => "native",
            When::Release => "mixed",
        }
    }

    pub fn label(self) -> L {
        match self {
            When::Initial => L("Initial phase", "Phase initiale", "Fase inicial"),
            When::Lab => L("From the LAB", "Dès le LAB", "Desde el LAB"),
            When::MacAgent => L(
                "From the Mac agent",
                "Dès l'agent Mac",
                "Desde el agente Mac",
            ),
            When::Release => L("Release phase", "Phase release", "Fase de release"),
        }
    }
}

/// The Mac is official from the first phases: module, when.
pub const PRIORITIES: [(L, When); 14] = [
    (
        L(
            "RUNIX agent protocol",
            "Protocole Agent RUNIX",
            "Protocolo de agente RUNIX",
        ),
        When::Initial,
    ),
    (
        L("Linux agent", "Agent Linux", "Agente Linux"),
        When::Initial,
    ),
    (
        L(
            "macOS agent, in Rust",
            "Agent macOS, en Rust",
            "Agente macOS, en Rust",
        ),
        When::Initial,
    ),
    (same("Machine registry"), When::Initial),
    (
        L(
            "Multi-capability scheduler",
            "Scheduler multicompétences",
            "Scheduler multicapacidad",
        ),
        When::Initial,
    ),
    (same("Mac LAB Simulator"), When::Lab),
    (same("Xcode detector"), When::MacAgent),
    (same("SwiftPM executor"), When::MacAgent),
    (same("Xcode build executor"), When::MacAgent),
    (same("Simulator executor"), When::MacAgent),
    (same("XCTest · XCUITest"), When::MacAgent),
    (same("Archive · IPA"), When::MacAgent),
    (same("Apple signing"), When::MacAgent),
    (same("App Store delivery"), When::Release),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn every_text_is_filled_in_every_language() {
        let mut texts: Vec<L> = Vec::new();
        texts.extend(ON_MAC.iter().map(|r| r.0));
        texts.extend(AGENT_MODES);
        texts.extend(DETECTS);
        texts.extend(JOBS.iter().map(|j| j.2));
        texts.extend(POOLS.iter().map(|p| p.2));
        texts.extend(SECURITY);
        texts.extend(PRIORITIES.iter().map(|p| p.0));
        for when in [When::Initial, When::Lab, When::MacAgent, When::Release] {
            texts.push(when.label());
            assert!(!when.key().is_empty());
        }
        for text in texts {
            for lang in Lang::ALL {
                assert!(!text.get(lang).trim().is_empty(), "{text:?}");
            }
        }
    }

    #[test]
    fn the_mac_agent_is_built_in_the_first_phases() {
        let agent = PRIORITIES
            .iter()
            .find(|p| p.0.get(Lang::En).starts_with("macOS agent"))
            .unwrap();
        assert_eq!(agent.1, When::Initial);
        // The same Mac may sit in three pools; one pool stays simulated, for the LAB.
        let native = POOLS.iter().filter(|p| p.1 == Need::MacNative).count();
        assert_eq!(native, 3);
        assert_eq!(POOLS.iter().filter(|p| p.1 == Need::Simulation).count(), 1);
    }
}
