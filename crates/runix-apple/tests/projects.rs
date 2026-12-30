//! Projects as Xcode writes them, right, then with one thing wrong after the other.

use std::path::{Path, PathBuf};

use runix_apple::{Severity, scan};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let path = std::env::temp_dir().join(format!("runix-apple-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn change(&self, name: &str, from: &str, to: &str) {
        let text = std::fs::read_to_string(self.0.join(name)).unwrap();
        assert!(text.contains(from), "{name} has no `{from}`");
        self.write(name, text.replace(from, to));
    }

    fn remove(&self, name: &str) {
        std::fs::remove_file(self.0.join(name)).unwrap();
    }

    /// The rules found, with their severity, sorted.
    fn found(&self) -> Vec<(&'static str, Severity)> {
        let mut out: Vec<_> = (scan(&self.0).findings.iter())
            .map(|f| (f.rule, f.severity))
            .collect();
        out.sort();
        out
    }

    fn messages(&self) -> String {
        let all = scan(&self.0).findings;
        let of = all
            .iter()
            .map(|f| format!("{}:{} {}\n", f.file, f.line, f.message));
        of.collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const PROJECT: &str = "ios/App.xcodeproj/project.pbxproj";
const INFO: &str = "ios/App/Info.plist";
const SCHEME: &str = "ios/App.xcodeproj/xcshareddata/xcschemes/App.xcscheme";

/// An icon of 1024×1024, of this kind of colours (2: opaque, 6: with transparency).
fn icon(side: u32, colours: u8) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    out.extend(side.to_be_bytes());
    out.extend(side.to_be_bytes());
    out.extend([8, colours, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    out.extend(b"IDAT\0\0\0\0");
    out
}

/// An application, its extension, its tests, and nothing wrong.
fn right(name: &str) -> Folder {
    let dir = Folder::new(name);
    dir.write(
        PROJECT,
        r#"// !$*UTF8*$!
{
	archiveVersion = 1;
	objectVersion = 77;
	objects = {
		F1 /* App.swift */ = {isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = App.swift; sourceTree = "<group>"; };
		F2 = {isa = PBXFileReference; lastKnownFileType = folder.assetcatalog; path = Assets.xcassets; sourceTree = "<group>"; };
		F3 = {isa = PBXFileReference; lastKnownFileType = text.xml; path = PrivacyInfo.xcprivacy; sourceTree = "<group>"; };
		F4 = {isa = PBXFileReference; explicitFileType = "wrapper.app-extension"; path = Widget.appex; sourceTree = BUILT_PRODUCTS_DIR; };
		F5 = {isa = PBXFileReference; lastKnownFileType = text.xcconfig; path = Shared.xcconfig; sourceTree = "<group>"; };
		F6 = {isa = PBXFileReference; name = en; path = en.lproj/Localizable.strings; sourceTree = "<group>"; };
		F7 = {isa = PBXFileReference; path = fr.lproj/Localizable.strings; name = fr; sourceTree = "<group>"; };
		V1 = {isa = PBXVariantGroup; children = (F6, F7, ); name = Localizable.strings; sourceTree = "<group>"; };
		B1 = {isa = PBXBuildFile; fileRef = F1; };
		B2 = {isa = PBXBuildFile; fileRef = F2; };
		B3 = {isa = PBXBuildFile; fileRef = F3; };
		B4 = {isa = PBXBuildFile; fileRef = F4; };
		B5 = {isa = PBXBuildFile; fileRef = V1; };
		S1 = {isa = PBXFileSystemSynchronizedRootGroup; path = Widget; sourceTree = "<group>"; exceptions = (X1, ); };
		S2 = {isa = PBXFileSystemSynchronizedRootGroup; path = AppTests; sourceTree = "<group>"; };
		X1 = {isa = PBXFileSystemSynchronizedBuildFileExceptionSet; membershipExceptions = (Info.plist, ); target = T2; };
		G1 = {isa = PBXGroup; children = (G2, S1, S2, F5, ); sourceTree = "<group>"; };
		G2 = {isa = PBXGroup; children = (F1, F2, F3, V1, ); path = App; sourceTree = "<group>"; };
		P1 = {isa = PBXSourcesBuildPhase; files = (B1, ); };
		P2 = {isa = PBXResourcesBuildPhase; files = (B2, B3, B5, ); };
		P3 = {isa = PBXCopyFilesBuildPhase; files = (B4, ); dstSubfolderSpec = 13; };
		D1 = {isa = PBXTargetDependency; target = T2; };
		D2 = {isa = PBXTargetDependency; target = T1; };
		T1 /* App */ = {
			isa = PBXNativeTarget;
			buildConfigurationList = L1;
			buildPhases = (P1, P2, P3, );
			dependencies = (D1, );
			name = App;
			productType = "com.apple.product-type.application";
		};
		T2 = {isa = PBXNativeTarget; buildConfigurationList = L2; buildPhases = (); fileSystemSynchronizedGroups = (S1, ); name = Widget; productReference = F4; productType = "com.apple.product-type.app-extension"; };
		T3 = {isa = PBXNativeTarget; buildConfigurationList = L3; buildPhases = (); dependencies = (D2, ); fileSystemSynchronizedGroups = (S2, ); name = AppTests; productType = "com.apple.product-type.bundle.unit-test"; };
		R1 = {isa = XCRemoteSwiftPackageReference; repositoryURL = "https://git.example/kit.git"; requirement = {kind = upToNextMajorVersion; minimumVersion = 1.0.0; }; };
		PR = {isa = PBXProject; buildConfigurationList = L0; developmentRegion = en; mainGroup = G1; packageReferences = (R1, ); targets = (T1, T2, T3, ); };
		L0 = {isa = XCConfigurationList; buildConfigurations = (C1, C2, ); };
		C1 = {isa = XCBuildConfiguration; baseConfigurationReference = F5; name = Debug; buildSettings = {SDKROOT = iphoneos; SWIFT_VERSION = 6.0; IPHONEOS_DEPLOYMENT_TARGET = 17.0; ONLY_ACTIVE_ARCH = YES; }; };
		C2 = {isa = XCBuildConfiguration; baseConfigurationReference = F5; name = Release; buildSettings = {SDKROOT = iphoneos; SWIFT_VERSION = 6.0; IPHONEOS_DEPLOYMENT_TARGET = 17.0; }; };
		L1 = {isa = XCConfigurationList; buildConfigurations = (C3, C4, ); };
		C3 = {isa = XCBuildConfiguration; name = Debug; buildSettings = {
			ASSETCATALOG_COMPILER_APPICON_NAME = AppIcon;
			CODE_SIGN_ENTITLEMENTS = App/App.entitlements;
			CODE_SIGN_STYLE = Automatic;
			INFOPLIST_FILE = "$(SRCROOT)/App/Info.plist";
			PRODUCT_BUNDLE_IDENTIFIER = "$(BASE).app";
			PRODUCT_NAME = "$(TARGET_NAME)";
		}; };
		C4 = {isa = XCBuildConfiguration; name = Release; buildSettings = {
			ASSETCATALOG_COMPILER_APPICON_NAME = AppIcon;
			CODE_SIGN_ENTITLEMENTS = App/App.entitlements;
			CODE_SIGN_STYLE = Automatic;
			INFOPLIST_FILE = "$(SRCROOT)/App/Info.plist";
			PRODUCT_BUNDLE_IDENTIFIER = "$(BASE).app";
			PRODUCT_NAME = "$(TARGET_NAME)";
		}; };
		L2 = {isa = XCConfigurationList; buildConfigurations = (C5, C6, ); };
		C5 = {isa = XCBuildConfiguration; name = Debug; buildSettings = {GENERATE_INFOPLIST_FILE = YES; INFOPLIST_FILE = Widget/Info.plist; PRODUCT_BUNDLE_IDENTIFIER = "$(BASE).app.widget"; }; };
		C6 = {isa = XCBuildConfiguration; name = Release; buildSettings = {GENERATE_INFOPLIST_FILE = YES; INFOPLIST_FILE = Widget/Info.plist; PRODUCT_BUNDLE_IDENTIFIER = "$(BASE).app.widget"; }; };
		L3 = {isa = XCConfigurationList; buildConfigurations = (C7, C8, ); };
		C7 = {isa = XCBuildConfiguration; name = Debug; buildSettings = {TEST_HOST = "$(BUILT_PRODUCTS_DIR)/App.app/App"; }; };
		C8 = {isa = XCBuildConfiguration; name = Release; buildSettings = {TEST_HOST = "$(BUILT_PRODUCTS_DIR)/App.app/App"; }; };
	};
	rootObject = PR;
}
"#,
    );
    dir.write(
        "ios/Shared.xcconfig",
        "BASE = com.example\nMARKETING_VERSION = 1.4.2\nCURRENT_PROJECT_VERSION = 12\n",
    );
    dir.write(
        INFO,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>$(PRODUCT_BUNDLE_IDENTIFIER)</string>
	<key>CFBundleShortVersionString</key>
	<string>$(MARKETING_VERSION)</string>
	<key>CFBundleVersion</key>
	<string>$(CURRENT_PROJECT_VERSION)</string>
	<key>NSCameraUsageDescription</key>
	<string>To read a code</string>
</dict>
</plist>
"#,
    );
    dir.write(
        "ios/App/App.entitlements",
        "<plist version=\"1.0\"><dict>\n<key>com.apple.security.application-groups</key>\n<array><string>group.com.example.app</string></array>\n<key>com.apple.developer.associated-domains</key>\n<array><string>applinks:example.org</string></array>\n</dict></plist>\n",
    );
    dir.write(
        "ios/App/App.swift",
        "import AVFoundation\n\nfunc ask() async {\n    _ = await AVCaptureDevice.requestAccess(for: .video)\n    UserDefaults.standard.set(true, forKey: \"asked\")\n}\n",
    );
    dir.write(
        "ios/App/PrivacyInfo.xcprivacy",
        "<plist version=\"1.0\"><dict><key>NSPrivacyAccessedAPITypes</key><array><dict><key>NSPrivacyAccessedAPIType</key><string>NSPrivacyAccessedAPICategoryUserDefaults</string><key>NSPrivacyAccessedAPITypeReasons</key><array><string>CA92.1</string></array></dict></array></dict></plist>\n",
    );
    dir.write(
        "ios/App/Assets.xcassets/Contents.json",
        "{\"info\":{\"version\":1}}",
    );
    dir.write(
        "ios/App/Assets.xcassets/AppIcon.appiconset/Contents.json",
        "{\"images\":[\n{\"filename\":\"icon.png\",\"idiom\":\"universal\",\"platform\":\"ios\",\"size\":\"1024x1024\"}\n]}",
    );
    dir.write(
        "ios/App/Assets.xcassets/AppIcon.appiconset/icon.png",
        icon(1024, 2),
    );
    dir.write(
        "ios/App/en.lproj/Localizable.strings",
        "/* Said first */\n\"hello\" = \"Hello, %@\";\n\"left\" = \"%d left\";\n",
    );
    dir.write(
        "ios/App/fr.lproj/Localizable.strings",
        "\"hello\" = \"Bonjour %@\";\n\"left\" = \"il en reste %d\";\n",
    );
    dir.write("ios/Widget/Widget.swift", "import WidgetKit\n");
    dir.write(
        "ios/Widget/Info.plist",
        "<plist version=\"1.0\"><dict/></plist>",
    );
    dir.write(
        "ios/AppTests/AppTests.swift",
        "import XCTest\n@testable import App\n",
    );
    dir.write(
        SCHEME,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Scheme LastUpgradeVersion = "2600" version = "1.7">
   <BuildAction>
      <BuildActionEntries>
         <BuildActionEntry buildForArchiving = "YES">
            <BuildableReference BlueprintIdentifier = "T1" BlueprintName = "App" ReferencedContainer = "container:App.xcodeproj"/>
         </BuildActionEntry>
      </BuildActionEntries>
   </BuildAction>
   <TestAction buildConfiguration = "Debug">
      <Testables>
         <TestableReference skipped = "NO">
            <BuildableReference BlueprintIdentifier = "T3" BlueprintName = "AppTests" ReferencedContainer = "container:App.xcodeproj"/>
         </TestableReference>
      </Testables>
   </TestAction>
   <ArchiveAction buildConfiguration = "Release"/>
</Scheme>
"#,
    );
    dir.write(
        "ios/App.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved",
        r#"{"pins":[{"identity":"kit","kind":"remoteSourceControl","location":"https://git.example/kit","state":{"revision":"0","version":"1.2.0"}}],"version":3}"#,
    );
    dir
}

#[test]
fn a_right_project_is_read_and_nothing_is_said_of_it() {
    let dir = right("right");
    let scan = scan(&dir.0);
    assert_eq!(dir.messages(), "");
    let project = &scan.projects[0];
    assert_eq!(project.configurations, ["Debug", "Release"]);
    let names: Vec<_> = project.targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["App", "Widget", "AppTests"]);
    let app = &project.targets[0];
    assert!(app.carries.contains("Widget") && app.needs.contains("Widget"));
    let release = &app.configuration("Release").unwrap().settings;
    assert_eq!(
        release.get("PRODUCT_BUNDLE_IDENTIFIER").as_deref(),
        Some("com.example.app")
    );
    assert_eq!(
        project.targets[1].sources,
        [Path::new("ios/Widget/Widget.swift")]
    );
    assert!(
        project.targets[1].resources.is_empty(),
        "but its Info.plist"
    );
    assert_eq!(scan.schemes[0].scheme.name, "App");
    assert_eq!((scan.catalogs, scan.translations), (1, 2));
}

#[test]
fn each_thing_wrong_is_found_where_it_is() {
    use Severity::{Critical, High, Low, Medium};
    #[allow(clippy::type_complexity)]
    let cases: Vec<(&str, Box<dyn Fn(&Folder)>, &[(&str, Severity)], &str)> = vec![
        (
            "merge",
            Box::new(|d| d.change(PROJECT, "\tobjectVersion", "<<<<<<< HEAD\n\tobjectVersion")),
            &[("project-unreadable", Critical)],
            "project.pbxproj:4 the project cannot be opened",
        ),
        (
            "file",
            Box::new(|d| d.remove("ios/App/App.swift")),
            &[("missing-file", High)],
            "project.pbxproj:6 ios/App/App.swift is not there: the build stops",
        ),
        (
            "case",
            Box::new(|d| d.change(PROJECT, "path = App.swift", "path = app.swift")),
            &[("letter-case", Medium)],
            "`ios/App/app.swift` is `ios/App/App.swift` on the disk",
        ),
        (
            "camera",
            Box::new(|d| d.change(INFO, "NSCameraUsageDescription", "Nothing")),
            &[("usage-description", High)],
            "App.swift:4 it asks for the camera",
        ),
        (
            "camera-empty",
            Box::new(|d| d.change(INFO, "To read a code", " ")),
            &[("usage-description", High)],
            "says it with an empty text",
        ),
        (
            "privacy",
            Box::new(|d| {
                d.change(
                    "ios/App/PrivacyInfo.xcprivacy",
                    "CategoryUserDefaults",
                    "CategoryDiskSpace",
                )
            }),
            &[("privacy-manifest", Medium)],
            "App.swift:5 it uses the settings kept by the system",
        ),
        (
            "identifier",
            Box::new(|d| d.change(PROJECT, "$(BASE).app.widget", "org.other.widget")),
            &[("bundle-identifier", High), ("bundle-identifier", High)],
            "`org.other.widget` is carried by `com.example.app`",
        ),
        (
            "version",
            Box::new(|d| d.change("ios/Shared.xcconfig", "1.4.2", "1.4-beta")),
            &[("bundle-version", Medium), ("bundle-version", Medium)],
            "CFBundleShortVersionString `1.4-beta`",
        ),
        (
            "tests-older",
            Box::new(|d| {
                d.change(
                    PROJECT,
                    "{TEST_HOST =",
                    "{IPHONEOS_DEPLOYMENT_TARGET = 16.0; TEST_HOST =",
                );
            }),
            &[("minimum-version", High), ("minimum-version", High)],
            "it is for iOS 16.0, and App, that it needs, for iOS 17.0",
        ),
        (
            "host",
            Box::new(|d| d.change(PROJECT, "App.app/App", "Old.app/Old")),
            &[("test-host", High), ("test-host", High)],
            "its tests run in `Old.app`, that no target makes",
        ),
        (
            "swift",
            Box::new(|d| d.change(PROJECT, "SWIFT_VERSION = 6.0; ", "")),
            &[
                ("swift-version", High),
                ("swift-version", High),
                ("swift-version", High),
            ],
            "no SWIFT_VERSION",
        ),
        (
            "signing",
            Box::new(|d| {
                d.change(
                    PROJECT,
                    "CODE_SIGN_STYLE = Automatic;",
                    "CODE_SIGN_STYLE = Automatic; PROVISIONING_PROFILE_SPECIFIER = \"App Store\";",
                );
            }),
            &[("signing", High), ("signing", High)],
            "signed automatically, and by the profile `App Store`",
        ),
        (
            "domain",
            Box::new(|d| d.change("ios/App/App.entitlements", "applinks:", "https://")),
            &[("entitlements", High)],
            "App.entitlements:5 `https://example.org` is no domain",
        ),
        (
            "group",
            Box::new(|d| d.change("ios/App/App.entitlements", "group.com", "com")),
            &[("entitlements", High)],
            "does not begin with `group.`",
        ),
        (
            "icon",
            Box::new(|d| {
                let icon = icon(512, 6);
                d.write("ios/App/Assets.xcassets/AppIcon.appiconset/icon.png", icon);
            }),
            &[("app-icon", Medium), ("app-icon", Medium)],
            "`icon.png` is 512×512 pixels, and 1024×1024 are due",
        ),
        (
            "icon-name",
            Box::new(|d| d.change(PROJECT, "APPICON_NAME = AppIcon", "APPICON_NAME = Icon")),
            &[("app-icon", Medium), ("app-icon", Medium)],
            "its icons `Icon` are in none of its catalogs",
        ),
        (
            "format",
            Box::new(|d| {
                d.change(
                    "ios/App/fr.lproj/Localizable.strings",
                    "reste %d",
                    "reste %@",
                )
            }),
            &[("translation-format", High)],
            "fr.lproj/Localizable.strings:2 `left`: its value 1 is `%@`, and it is given `%d`",
        ),
        (
            "translation",
            Box::new(|d| {
                d.write(
                    "ios/App/fr.lproj/Localizable.strings",
                    "\"hello\" = \"Salut\"",
                )
            }),
            &[("translation-unreadable", High)],
            "its end where `;`",
        ),
        (
            "untranslated",
            Box::new(|d| {
                d.write(
                    "ios/App/fr.lproj/Localizable.strings",
                    "\"hello\" = \"Salut\";",
                )
            }),
            &[("translation-missing", Low)],
            "`left` of `en` are not translated",
        ),
        (
            "scheme-target",
            Box::new(|d| {
                d.change(
                    SCHEME,
                    "\"T1\" BlueprintName = \"App\"",
                    "\"T9\" BlueprintName = \"Gone\"",
                );
            }),
            &[("scheme-target", High)],
            "it builds `Gone`, which is no target",
        ),
        (
            "scheme-configuration",
            Box::new(|d| d.change(SCHEME, "\"Release\"", "\"Store\"")),
            &[("scheme-configuration", High)],
            "its action Archive is for the configuration `Store`",
        ),
        (
            "lock",
            Box::new(|d| d.change(PROJECT, "git.example/kit.git", "git.example/other")),
            &[("package-lock", Medium)],
            "`https://git.example/other` has no version in",
        ),
        (
            "branch",
            Box::new(|d| {
                d.change(
                    PROJECT,
                    "kind = upToNextMajorVersion; minimumVersion = 1.0.0;",
                    "kind = branch; branch = main;",
                );
            }),
            &[("package-branch", Medium)],
            "follows a branch",
        ),
        (
            "release",
            Box::new(|d| {
                d.change(
                    PROJECT,
                    "ONLY_ACTIVE_ARCH = YES;",
                    "ONLY_ACTIVE_ARCH = YES; SWIFT_OPTIMIZATION_LEVEL = \"-Onone\";",
                );
                d.change(PROJECT, "name = Release; buildSettings = {SDKROOT", "name = Release; buildSettings = {SWIFT_OPTIMIZATION_LEVEL = \"-Onone\"; SDKROOT");
            }),
            &[("release-settings", Medium)],
            "what is published is not optimised",
        ),
    ];
    let due: Vec<&str> = cases.iter().map(|c| c.0).collect();
    assert_eq!(due.len(), 24);
    for (name, spoil, rules, said) in cases {
        let dir = right(name);
        spoil(&dir);
        let mut rules = rules.to_vec();
        rules.sort();
        assert_eq!(dir.found(), rules, "{name}: {}", dir.messages());
        assert!(dir.messages().contains(said), "{name}: {}", dir.messages());
    }
}

#[test]
fn a_file_ignores_a_rule_and_git_says_what_is_made() {
    let dir = right("allow");
    dir.change(INFO, "NSCameraUsageDescription", "Nothing");
    dir.change(
        "ios/App/App.swift",
        "func ask",
        "// runix:allow usage-description\nfunc ask",
    );
    assert_eq!(dir.found(), []);
    // A file that is made before the build, and that Git ignores.
    dir.remove("ios/App/App.swift");
    assert_eq!(dir.found(), [("missing-file", Severity::High)]);
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir.0)
        .status();
    assert!(git.unwrap().success());
    dir.write(".gitignore", "App.swift\n");
    assert_eq!(dir.found(), []);
}

#[test]
fn a_package_and_a_project_of_xcodegen_are_checked() {
    let dir = Folder::new("others");
    dir.write(
        "Package.swift",
        "// swift-tools-version: 6.0\nimport PackageDescription\nlet package = Package(name: \"Kit\", targets: [\n  .target(name: \"Kit\"),\n  .testTarget(name: \"KitTests\", dependencies: [\"Kit\"]),\n])\n",
    );
    dir.write("Sources/Kit/Kit.swift", "public let one = 1\n");
    dir.write(
        "app/project.yml",
        "name: Demo\ntargets:\n  Demo:\n    type: application\n    platform: iOS\n    sources: [Code]\n    scheme:\n      testTargets: [DemoTests]\n  DemoTests:\n    type: bundle.unit-test\n    platform: iOS\n    sources: [Tests]\n",
    );
    dir.write("app/Code/App.swift", "");
    dir.write("app/Tests/T.swift", "");
    // A workflow, or another tool, may be a project.yml too.
    dir.write("other/project.yml", "name: x\njobs: {}\n");
    assert_eq!(
        dir.messages(),
        "Package.swift:5 its folder `Tests/KitTests` is not there: the package is not built\n"
    );
    let read = scan(&dir.0);
    assert_eq!(read.packages[0].name, "Kit");
    assert_eq!(read.described.len(), 1);
    assert_eq!(read.described[0].schemes, ["Demo"]);
    std::fs::rename(dir.0.join("app/Code"), dir.0.join("app/Other")).unwrap();
    assert!(
        dir.messages()
            .contains("app/project.yml:3 its sources `Code` are not there")
    );
}
