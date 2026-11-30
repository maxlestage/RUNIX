//! What the site says about the Apple pipeline: the three execution engines, what really
//! runs on Linux and what needs a Mac, the project analyzer, the build simulator and the
//! Mac native runner, in English, French and Spanish.

use crate::i18n::{L, same};

/// What something needs to exist for real.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// Really runs on Linux, today.
    Linux,
    /// Developed and tested as a simulation.
    Simulation,
    /// Needs a real Mac.
    Mac,
    /// Needs the real Apple chain (macOS, Apple tools and accounts).
    AppleChain,
    /// Really runs on a Mac connected through its native agent.
    MacNative,
    /// Depends on the machine, the target or the configuration.
    Depends,
}

impl Need {
    pub fn key(self) -> &'static str {
        match self {
            Need::Linux => "real",
            Need::Simulation => "sim",
            Need::Mac | Need::AppleChain => "mac",
            Need::MacNative => "native",
            Need::Depends => "mixed",
        }
    }

    pub fn label(self) -> L {
        match self {
            Need::Linux => L("Real on Linux", "Réel sous Linux", "Real en Linux"),
            Need::Simulation => L("Simulation", "Simulation", "Simulación"),
            Need::Mac => L("Mac required", "Mac requis", "Mac necesario"),
            Need::AppleChain => L(
                "Real Apple chain required",
                "Chaîne Apple réelle requise",
                "Cadena Apple real necesaria",
            ),
            Need::MacNative => L("Real on your Mac", "Réel sur votre Mac", "Real en tu Mac"),
            Need::Depends => L(
                "It depends",
                "Selon la configuration",
                "Según la configuración",
            ),
        }
    }
}

/// The three execution engines: name, icon, what it does, what it costs while RUNIX
/// is being developed, what comes out.
pub const ENGINES: [(&str, &str, Need, L, L, L); 3] = [
    (
        "Linux Docker Engine",
        "runner",
        Need::Linux,
        L(
            "Real builds and real tests, in containers",
            "Compilation et tests réels, dans des conteneurs",
            "Compilación y tests reales, en contenedores",
        ),
        L("Local", "Local", "Local"),
        L("Real Linux jobs", "Jobs Linux réels", "Jobs Linux reales"),
    ),
    (
        "Apple Simulation Engine",
        "layers",
        Need::Simulation,
        L(
            "Apple jobs simulated, on real project analysis",
            "Jobs Apple simulés, sur une vraie analyse du projet",
            "Jobs Apple simulados, sobre un análisis real del proyecto",
        ),
        L("Local", "Local", "Local"),
        L(
            "Simulated Apple jobs",
            "Jobs Apple simulés",
            "Jobs Apple simulados",
        ),
    ),
    (
        "Mac Native Runner",
        "deploy",
        Need::MacNative,
        L(
            "Real Xcode builds, on your own Mac, through a native agent",
            "Builds Xcode réels, sur votre propre Mac, par un agent natif",
            "Builds reales de Xcode, en tu propio Mac, mediante un agente nativo",
        ),
        L(
            "Your own Mac, no fleet",
            "Votre propre Mac, sans parc",
            "Tu propio Mac, sin parque",
        ),
        L(
            "Real Xcode builds",
            "Builds Xcode réels",
            "Builds reales de Xcode",
        ),
    ),
];

/// What RUNIX can really run on Linux, and what needs a Mac: what, need, detail.
pub const ON_LINUX: [(L, Need, L); 17] = [
    (
        L(
            "Compiling Linux-compatible Swift",
            "Compiler du Swift compatible Linux",
            "Compilar Swift compatible con Linux",
        ),
        Need::Linux,
        same(""),
    ),
    (same("SwiftPM"), Need::Linux, same("")),
    (
        L(
            "Linux-compatible Swift tests",
            "Tests Swift compatibles Linux",
            "Tests de Swift compatibles con Linux",
        ),
        Need::Linux,
        same(""),
    ),
    (
        L(
            "Swift code analysis",
            "Analyse de code Swift",
            "Análisis de código Swift",
        ),
        Need::Linux,
        L(
            "Depending on the tools",
            "Selon les outils",
            "Según las herramientas",
        ),
    ),
    (
        L(
            "Cross-platform Swift packages",
            "Packages Swift multiplateformes",
            "Paquetes Swift multiplataforma",
        ),
        Need::Linux,
        L(
            "Depending on their dependencies",
            "Selon leurs dépendances",
            "Según sus dependencias",
        ),
    ),
    (
        L(
            "Xcode project validation",
            "Validation des projets Xcode",
            "Validación de proyectos Xcode",
        ),
        Need::Linux,
        L(
            "By analysing the configuration",
            "Par analyse de la configuration",
            "Mediante análisis de la configuración",
        ),
    ),
    (
        L(
            "Parsing .pbxproj projects",
            "Parsing des projets .pbxproj",
            "Parsing de proyectos .pbxproj",
        ),
        Need::Linux,
        same(""),
    ),
    (
        L(
            ".xcassets analysis",
            "Analyse des fichiers .xcassets",
            "Análisis de archivos .xcassets",
        ),
        Need::Linux,
        same(""),
    ),
    (
        L(
            "Info.plist analysis",
            "Analyse de Info.plist",
            "Análisis de Info.plist",
        ),
        Need::Linux,
        same(""),
    ),
    (
        L(
            "Entitlements check",
            "Vérification des entitlements",
            "Verificación de los entitlements",
        ),
        Need::Linux,
        same(""),
    ),
    (
        L(
            "Build settings check",
            "Vérification des paramètres de build",
            "Verificación de los ajustes de build",
        ),
        Need::Linux,
        same(""),
    ),
    (
        L(
            "Compiling with Xcode",
            "Compilation avec Xcode",
            "Compilación con Xcode",
        ),
        Need::Mac,
        same(""),
    ),
    (
        L(
            "Apple's iOS Simulator",
            "Simulateur iOS Apple",
            "Simulador de iOS de Apple",
        ),
        Need::Mac,
        same(""),
    ),
    (
        L(
            "Xcode-specific XCTest",
            "XCTest spécifique à Xcode",
            "XCTest específico de Xcode",
        ),
        Need::Mac,
        same(""),
    ),
    (
        L(
            "A real Apple signature",
            "Signature Apple réelle",
            "Firma real de Apple",
        ),
        Need::AppleChain,
        same(""),
    ),
    (
        L(
            "An IPA really exported by Xcode",
            "IPA réellement exporté par Xcode",
            "Un IPA realmente exportado por Xcode",
        ),
        Need::Mac,
        same(""),
    ),
    (
        L(
            "Upload to App Store Connect",
            "Envoi vers App Store Connect",
            "Envío a App Store Connect",
        ),
        Need::AppleChain,
        L(
            "For the build and some operations",
            "Pour le build et certaines opérations",
            "Para el build y algunas operaciones",
        ),
    ),
];

/// The files the project analyzer reads.
pub const ANALYZER_FILES: [&str; 13] = [
    ".xcodeproj",
    ".xcworkspace",
    "Package.swift",
    ".pbxproj",
    "Info.plist",
    ".entitlements",
    ".xcassets",
    ".strings",
    ".stringsdict",
    ".swift",
    ".plist",
    ".json",
    ".yaml",
];

/// What the project analyzer really checks, on Linux.
pub const ANALYZER_CHECKS: [L; 14] = [
    L(
        "Parsing of the project",
        "Parsing du projet",
        "Parsing del proyecto",
    ),
    L("Targets", "Targets", "Targets"),
    L(
        "Schemes, when they are defined and readable",
        "Schemes, lorsqu'ils sont définis et analysables",
        "Schemes, cuando están definidos y son analizables",
    ),
    L("Configurations", "Configurations", "Configuraciones"),
    L("Architectures", "Architectures", "Arquitecturas"),
    L(
        "Minimum OS versions",
        "Versions minimales",
        "Versiones mínimas",
    ),
    L("Dependencies", "Dépendances", "Dependencias"),
    L(
        "Signing configuration",
        "Configuration de signature",
        "Configuración de firma",
    ),
    same("Entitlements"),
    L(
        "Assets and resources",
        "Assets et ressources",
        "Assets y recursos",
    ),
    L(
        "Missing files and broken references",
        "Fichiers manquants et références cassées",
        "Archivos que faltan y referencias rotas",
    ),
    L("Build settings", "Paramètres de build", "Ajustes de build"),
    L(
        "Test configurations",
        "Configurations de tests",
        "Configuraciones de tests",
    ),
    L(
        "Configuration errors",
        "Erreurs de configuration",
        "Errores de configuración",
    ),
];

/// The chain the build simulator plays: step, whether it is real analysis.
pub const BUILD_CHAIN: [(L, bool); 9] = [
    (same("Checkout"), true),
    (
        L(
            "Project inspection",
            "Inspection du projet",
            "Inspección del proyecto",
        ),
        true,
    ),
    (
        L(
            "Dependency analysis",
            "Analyse des dépendances",
            "Análisis de dependencias",
        ),
        true,
    ),
    (
        L(
            "Build configuration validation",
            "Validation de la configuration de build",
            "Validación de la configuración de build",
        ),
        true,
    ),
    (
        L(
            "Build simulation",
            "Simulation du build",
            "Simulación del build",
        ),
        false,
    ),
    (
        L(
            "Test simulation",
            "Simulation des tests",
            "Simulación de los tests",
        ),
        false,
    ),
    (
        L(
            "Signing validation",
            "Validation de la signature",
            "Validación de la firma",
        ),
        true,
    ),
    (
        L(
            "Export simulation",
            "Simulation de l'export",
            "Simulación de la exportación",
        ),
        false,
    ),
    (
        L(
            "Release simulation",
            "Simulation de la release",
            "Simulación de la release",
        ),
        false,
    ),
];

/// The real chain, once a Mac is connected.
pub const MAC_CHAIN: [&str; 6] = [
    "RUNIX Mac Agent",
    "Xcode",
    "iOS build",
    "Signing",
    "IPA",
    "App Store Connect",
];

/// The Macs RUNIX can connect: yours first, others later.
pub const REMOTE_MACS: [L; 5] = [
    L("Your own Mac", "Votre propre Mac", "Tu propio Mac"),
    L("A borrowed Mac", "Un Mac prêté", "Un Mac prestado"),
    L("A remote Mac", "Un Mac distant", "Un Mac remoto"),
    L(
        "A cloud Mac service",
        "Un service de Mac cloud",
        "Un servicio de Mac en la nube",
    ),
    L(
        "An authorised Apple infrastructure",
        "Une infrastructure Apple autorisée",
        "Una infraestructura Apple autorizada",
    ),
];

/// What makes the Mac runner a standard executor.
pub const EXECUTOR: [L; 5] = [
    L("Authentication", "Authentification", "Autenticación"),
    L("Capabilities", "Capacités", "Capacidades"),
    same("Logs"),
    L("Results", "Résultats", "Resultados"),
    L("Artifacts", "Artefacts", "Artefactos"),
];

/// What can be developed without a Mac: what, need, detail.
pub const WITHOUT_MAC: [(L, Need, L); 20] = [
    (same("RUNIX Server"), Need::Linux, same("")),
    (same("RUNIX Web"), Need::Linux, same("")),
    (same("RUNIX CLI"), Need::Linux, same("")),
    (same("Workflow Engine"), Need::Linux, same("")),
    (same("Scheduler"), Need::Linux, same("")),
    (L("Queue", "File d'attente", "Cola"), Need::Linux, same("")),
    (
        L("Linux agents", "Agents Linux", "Agentes Linux"),
        Need::Linux,
        same("Docker"),
    ),
    (same("Docker Executor"), Need::Linux, same("")),
    (L("Cache", "Cache", "Caché"), Need::Linux, same("")),
    (
        L("Artifacts", "Artefacts", "Artefactos"),
        Need::Linux,
        same(""),
    ),
    (same("Testing Engine"), Need::Linux, same("")),
    (
        same("Security Engine"),
        Need::Linux,
        L(
            "With the scanners available",
            "Avec les scanners disponibles",
            "Con los escáneres disponibles",
        ),
    ),
    (same("Apple Project Analyzer"), Need::Linux, same("")),
    (same("Apple Simulation Engine"), Need::Simulation, same("")),
    (same("Mac Machine Manager"), Need::Simulation, same("")),
    (same("Xcode Build Simulator"), Need::Simulation, same("")),
    (
        same("RUNIX Agent Protocol"),
        Need::Linux,
        L(
            "Developed and tested on the Linux side",
            "Développé et testé côté Linux",
            "Desarrollado y probado del lado Linux",
        ),
    ),
    (
        L(
            "A real Xcode build",
            "Un vrai build Xcode",
            "Un build real de Xcode",
        ),
        Need::Mac,
        same(""),
    ),
    (
        L(
            "A real Apple signature",
            "Une vraie signature Apple",
            "Una firma real de Apple",
        ),
        Need::AppleChain,
        same(""),
    ),
    (
        L(
            "A real iOS publication",
            "Une publication iOS réelle",
            "Una publicación real de iOS",
        ),
        Need::AppleChain,
        L(
            "For the iOS build",
            "Pour le build iOS",
            "Para el build de iOS",
        ),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn every_text_is_filled_in_every_language() {
        let mut texts: Vec<L> = Vec::new();
        texts.extend(ENGINES.iter().flat_map(|e| [e.3, e.4, e.5]));
        texts.extend(ON_LINUX.iter().map(|r| r.0));
        texts.extend(ANALYZER_CHECKS);
        texts.extend(BUILD_CHAIN.iter().map(|s| s.0));
        texts.extend(REMOTE_MACS);
        texts.extend(EXECUTOR);
        texts.extend(WITHOUT_MAC.iter().map(|r| r.0));
        for need in [
            Need::Linux,
            Need::Simulation,
            Need::Mac,
            Need::AppleChain,
            Need::MacNative,
            Need::Depends,
        ] {
            texts.push(need.label());
            assert!(!need.key().is_empty());
        }
        for text in texts {
            for lang in Lang::ALL {
                assert!(!text.get(lang).trim().is_empty(), "{text:?}");
            }
        }
    }

    #[test]
    fn what_needs_a_mac_is_never_said_to_run_on_linux() {
        for (what, need, _) in ON_LINUX.iter().chain(&WITHOUT_MAC) {
            let name = what.get(Lang::En);
            if name.contains("Xcode build")
                || name.contains("with Xcode")
                || name.contains("signature")
                || name.contains("iOS Simulator")
            {
                assert!(matches!(need, Need::Mac | Need::AppleChain), "{name}");
            }
        }
        // Eleven things really run on Linux, six need Apple's own tools.
        let real = ON_LINUX.iter().filter(|r| r.1 == Need::Linux).count();
        assert_eq!(real, 11);
        assert_eq!(ON_LINUX.len() - real, 6);
    }
}
