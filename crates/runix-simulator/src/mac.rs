//! The Mac simulation engine: what the Apple tools would say, on a Mac that is not
//! there. It recognises `swift`, `xcodebuild`, `xcrun simctl`, `codesign`,
//! `xcrun notarytool` and uploads to App Store Connect, checks their parameters against
//! the simulated machine (its SDKs, its simulator devices) like the real tools would,
//! and answers with realistic, deterministic output, every line marked as simulated.
//! Nothing is built, signed, notarized or sent: it says so.

use runix_runner_agent::Profile;

use crate::apple::{self, Work};

/// What a command of the shell did, in the simulation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub lines: Vec<String>,
    pub code: i32,
}

impl Ran {
    fn ok(lines: Vec<String>) -> Ran {
        Ran { lines, code: 0 }
    }

    fn error(code: i32, line: String) -> Ran {
        Ran {
            lines: vec![line],
            code,
        }
    }
}

/// The words of a command, as the shell would split them (quotes kept together).
pub fn words(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in command.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            None => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(word);
    }
    out
}

/// The SDKs of the simulated machine, from its capabilities.
pub fn sdks(profile: &Profile) -> Vec<&'static str> {
    let mut sdks = Vec::new();
    if profile.has("xcode") {
        sdks.push("macosx");
    }
    if profile.has("ios_build") || profile.has("ios_simulator") {
        sdks.extend(["iphoneos", "iphonesimulator"]);
    }
    if profile.has("watchos") {
        sdks.extend(["watchos", "watchsimulator"]);
    }
    if profile.has("tvos") {
        sdks.extend(["appletvos", "appletvsimulator"]);
    }
    if profile.has("visionos") {
        sdks.extend(["xros", "xrsimulator"]);
    }
    sdks
}

/// The simulator devices of a machine with these capabilities.
pub fn devices(has: impl Fn(&str) -> bool) -> Vec<String> {
    let mut devices = Vec::new();
    if has("ios_simulator") {
        devices.extend(["iPhone 16", "iPhone 16 Pro", "iPad Pro 13-inch (M4)"]);
    }
    if has("watchos") {
        devices.push("Apple Watch Series 10 (46mm)");
    }
    if has("tvos") {
        devices.push("Apple TV 4K (3rd generation)");
    }
    if has("visionos") {
        devices.push("Apple Vision Pro");
    }
    devices.into_iter().map(str::to_owned).collect()
}

/// The SDK a destination platform needs.
fn platform_sdk(platform: &str) -> Option<&'static str> {
    Some(match platform {
        "iOS Simulator" => "iphonesimulator",
        "iOS" => "iphoneos",
        "macOS" => "macosx",
        "watchOS Simulator" => "watchsimulator",
        "watchOS" => "watchos",
        "tvOS Simulator" => "appletvsimulator",
        "tvOS" => "appletvos",
        "visionOS Simulator" => "xrsimulator",
        "visionOS" => "xros",
        _ => return None,
    })
}

fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// A number of tests, deterministic for the command.
fn tests(draw: &dyn Fn(&str) -> f64, command: &str) -> u32 {
    12 + (draw(command) * 180.0) as u32
}

/// The words of a command from its tool on: without the variables set before it, nor the
/// `xcrun` that looks for it.
pub fn tool(command: &str) -> Vec<String> {
    let mut args = words(command);
    let before = args.iter().take_while(|a| apple::assigned(a)).count();
    args.drain(..before);
    if args.first().is_some_and(|a| a == "xcrun")
        && args
            .get(1)
            .is_some_and(|a| a == "xcodebuild" || a == "swift")
    {
        args.remove(0);
    }
    args
}

/// The simulation of one command, or `None` when it is not an Apple tool; `work`: the
/// project it runs in, when it was read.
pub fn run(
    command: &str,
    profile: &Profile,
    draw: &dyn Fn(&str) -> f64,
    work: Option<&Work>,
) -> Option<Ran> {
    let args = tool(command);
    let (tool, rest) = args.split_first()?;
    match tool.as_str() {
        "swift" => Some(swift(rest, profile, draw, command, work)),
        "xcodebuild" => Some(xcodebuild(rest, profile, draw, command, work)),
        "xcrun" => xcrun(rest, profile),
        "codesign" => Some(Ran::ok(vec![
            "codesign: signing simulated: no identity was used, nothing was signed".into(),
        ])),
        _ => None,
    }
}

/// What a check of the project gives: what it says, or a refusal, which is only said when
/// a command before may have made what is missing.
fn asked<'a, T: Default>(
    work: Option<&'a Work>,
    lines: &mut Vec<String>,
    check: impl FnOnce(&'a Work) -> Result<T, Ran>,
) -> Result<T, Ran> {
    let Some(work) = work else {
        return Ok(T::default());
    };
    match check(work) {
        Err(refused) if !work.certain => {
            lines.push(
                "the source alone would be refused; a command before may have made what it lacks:"
                    .into(),
            );
            lines.extend(refused.lines.into_iter().map(|l| format!("    {l}")));
            Ok(T::default())
        }
        other => other,
    }
}

fn swift(
    args: &[String],
    profile: &Profile,
    draw: &dyn Fn(&str) -> f64,
    command: &str,
    work: Option<&Work>,
) -> Ran {
    if !profile.has("swift") {
        return Ran::error(
            127,
            "swift: command not found on this simulated machine".into(),
        );
    }
    match args.first().map(String::as_str) {
        Some("--version") => Ran::ok(vec![
            "Swift version 6.2 (simulated)".into(),
            format!("Target: {}-apple-macosx", profile.machine.architecture),
        ]),
        Some(what @ ("build" | "test")) => {
            let mut lines = Vec::new();
            let (said, counted) = match asked(work, &mut lines, |w| w.package(args)) {
                Ok(checked) => checked,
                Err(refused) => return refused,
            };
            lines.extend(said);
            lines.push("Building for debugging...".into());
            if what == "build" {
                lines.push("Build complete! (simulated, nothing compiled)".into());
            } else {
                let n = counted.unwrap_or_else(|| tests(draw, command));
                lines.push("Test Suite 'All tests' started (simulated)".into());
                lines.push(format!(
                    "Executed {n} tests, with 0 failures (0 unexpected) (simulated)"
                ));
            }
            Ran::ok(lines)
        }
        Some(other) => Ran::ok(vec![format!("swift {other}: simulated")]),
        None => Ran::error(64, "swift: missing subcommand".into()),
    }
}

fn xcodebuild(
    args: &[String],
    profile: &Profile,
    draw: &dyn Fn(&str) -> f64,
    command: &str,
    work: Option<&Work>,
) -> Ran {
    if !profile.has("xcode") {
        return Ran::error(
            127,
            "xcodebuild: Xcode is not on this simulated machine".into(),
        );
    }
    let sdks = sdks(profile);
    if args.iter().any(|a| a == "-version") {
        return Ran::ok(vec![
            "Xcode 26.0 (simulated)".into(),
            "Build version 17A000".into(),
        ]);
    }
    if args.iter().any(|a| a == "-showsdks") {
        let mut lines = vec!["SDKs of this simulated machine:".into()];
        lines.extend(sdks.iter().map(|s| format!("\t-sdk {s}")));
        return Ran::ok(lines);
    }
    if args.iter().any(|a| a == "-exportArchive") {
        let Some(archive) = option(args, "-archivePath") else {
            return Ran::error(
                64,
                "xcodebuild: error: -exportArchive requires -archivePath".into(),
            );
        };
        let Some(options) = option(args, "-exportOptionsPlist") else {
            return Ran::error(
                64,
                "xcodebuild: error: -exportArchive requires -exportOptionsPlist".into(),
            );
        };
        let mut lines = Vec::new();
        match asked(work, &mut lines, |w| w.export(options)) {
            Ok(said) => lines.extend(said),
            Err(refused) => return refused,
        }
        let to = option(args, "-exportPath").unwrap_or(".");
        lines.push(format!(
            "Exported {archive} to: {to} (simulated: no IPA was written)"
        ));
        lines.push("** EXPORT SUCCEEDED ** (simulated)".into());
        return Ran::ok(lines);
    }
    let mut checked = Vec::new();
    let opened = match asked(work, &mut checked, |w| w.open(args)) {
        Ok(opened) => opened,
        Err(refused) => return refused,
    };
    if args.iter().any(|a| a == "-list")
        && let (Some(work), Some(opened)) = (work, &opened)
    {
        return work.list(opened);
    }
    let actions: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| {
            matches!(
                *a,
                "build"
                    | "test"
                    | "archive"
                    | "clean"
                    | "build-for-testing"
                    | "test-without-building"
                    | "analyze"
            )
        })
        .collect();
    let actions = if actions.is_empty() {
        vec!["build"]
    } else {
        actions
    };
    // Without a scheme, a target of the project is built, and only that.
    let scheme = option(args, "-scheme");
    if scheme.is_none() {
        let more = actions.iter().find(|a| !matches!(**a, "build" | "clean"));
        let why = match more {
            Some(action) => format!("The {action} action requires specifying a scheme."),
            None if option(args, "-workspace").is_some() => {
                "If you specify a workspace then you must also specify a scheme.".into()
            }
            None => String::new(),
        };
        if !why.is_empty() {
            return Ran::error(64, format!("xcodebuild: error: {why}"));
        }
    }
    if let Some(sdk) = option(args, "-sdk") {
        let base = sdk.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        if !sdks.contains(&base) {
            return Ran::error(
                64,
                format!(
                    "xcodebuild: error: SDK \"{sdk}\" cannot be located on this simulated machine"
                ),
            );
        }
    }
    if let Some(destination) = option(args, "-destination") {
        let fields: Vec<(&str, &str)> = destination
            .split(',')
            .filter_map(|f| f.split_once('='))
            .map(|(k, v)| (k.trim(), v.trim()))
            .collect();
        let get = |k: &str| fields.iter().find(|(key, _)| *key == k).map(|(_, v)| *v);
        let platform = get("platform").unwrap_or("");
        let unable = || {
            Ran::error(
                70,
                format!(
                    "xcodebuild: error: Unable to find a destination matching the provided destination specifier: {{ {destination} }} (simulated devices: {})",
                    if profile.simulators.is_empty() {
                        "none".to_owned()
                    } else {
                        profile.simulators.join(", ")
                    }
                ),
            )
        };
        if get("generic/platform").is_none() {
            match platform_sdk(platform) {
                Some(sdk) if sdks.contains(&sdk) => {}
                _ => return unable(),
            }
            if let Some(name) = get("name")
                && !profile.simulators.iter().any(|d| d == name)
            {
                return unable();
            }
        }
    }
    let mut lines = vec![format!(
        "Command line invocation (simulated): xcodebuild, {}",
        scheme.map_or_else(|| "no scheme".to_owned(), |s| format!("scheme {s}"))
    )];
    lines.append(&mut checked);
    let mut counted = None;
    if let Some(opened) = &opened {
        let of = |w: &Work| w.check(opened, scheme, &actions, args);
        match asked(work, &mut lines, of) {
            Ok((said, count)) => {
                lines.extend(said);
                counted = count;
            }
            Err(refused) => {
                lines.extend(refused.lines);
                return Ran {
                    lines,
                    code: refused.code,
                };
            }
        }
    }
    for action in actions {
        match action {
            "test" | "test-without-building" => {
                let n = counted.unwrap_or_else(|| tests(draw, command));
                lines.push("Testing started (simulated)".into());
                lines.push(format!(
                    "Executed {n} tests, with 0 failures (0 unexpected) (simulated)"
                ));
                lines.push("** TEST SUCCEEDED ** (simulated)".into());
            }
            "archive" => {
                let path = option(args, "-archivePath").unwrap_or("build/App.xcarchive");
                lines.push(format!(
                    "Archive: {path} (simulated: no archive was written)"
                ));
                lines.push("** ARCHIVE SUCCEEDED ** (simulated)".into());
            }
            other => lines.push(format!(
                "** {} SUCCEEDED ** (simulated)",
                other.to_uppercase().replace('-', " ")
            )),
        }
    }
    Ran::ok(lines)
}

fn xcrun(args: &[String], profile: &Profile) -> Option<Ran> {
    let (tool, rest) = args.split_first()?;
    Some(match tool.as_str() {
        "simctl" => match rest.first().map(String::as_str) {
            Some("list") => {
                let mut lines = vec!["== Devices (simulated) ==".into()];
                lines.extend(
                    profile
                        .simulators
                        .iter()
                        .map(|d| format!("    {d} (Shutdown)")),
                );
                Ran::ok(lines)
            }
            Some("boot") => match rest.get(1) {
                Some(device) if profile.simulators.iter().any(|d| d == device) => {
                    Ran::ok(vec![format!("{device}: booted (simulated)")])
                }
                Some(device) => Ran::error(
                    148,
                    format!(
                        "An error was encountered processing the command: Invalid device: {device}"
                    ),
                ),
                None => Ran::error(64, "simctl boot: missing device".into()),
            },
            _ => Ran::ok(vec!["simctl: simulated".into()]),
        },
        "notarytool" => match rest.first().map(String::as_str) {
            Some("submit") if rest.len() > 1 && !rest[1].starts_with('-') => Ran::ok(vec![
                format!(
                    "Conducting pre-submission checks for {} (simulated)",
                    rest[1]
                ),
                "Submission ID received: 00000000-0000-0000-0000-000000000000 (simulated)".into(),
                "status: Accepted (simulated: nothing was sent to Apple)".into(),
            ]),
            Some("submit") => {
                Ran::error(64, "notarytool submit: missing the file to notarize".into())
            }
            _ => Ran::ok(vec!["notarytool: simulated".into()]),
        },
        "altool" => Ran::ok(vec![
            "App Store Connect: upload simulated, nothing was sent".into(),
        ]),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mac() -> Profile {
        crate::built_in("mac-mini").unwrap()
    }

    fn sim(command: &str) -> Ran {
        run(command, &mac(), &|_| 0.5, None).unwrap()
    }

    #[test]
    fn words_keep_quotes_together() {
        assert_eq!(
            words(
                "xcodebuild test -destination 'platform=iOS Simulator,name=iPhone 16' -scheme \"My App\""
            ),
            [
                "xcodebuild",
                "test",
                "-destination",
                "platform=iOS Simulator,name=iPhone 16",
                "-scheme",
                "My App"
            ]
        );
    }

    #[test]
    fn xcodebuild_tests_on_a_simulated_device() {
        let ran =
            sim("xcodebuild test -scheme App -destination 'platform=iOS Simulator,name=iPhone 16'");
        assert_eq!(ran.code, 0);
        assert!(
            ran.lines.contains(
                &"Executed 102 tests, with 0 failures (0 unexpected) (simulated)".to_owned()
            ),
            "{ran:?}"
        );
        assert!(
            ran.lines
                .contains(&"** TEST SUCCEEDED ** (simulated)".to_owned())
        );
    }

    #[test]
    fn wrong_parameters_fail_as_the_real_tools_would() {
        assert_eq!(sim("xcodebuild build").code, 0, "the first target");
        assert_eq!(sim("xcodebuild archive").code, 64);
        assert_eq!(sim("xcodebuild -workspace App.xcworkspace").code, 64);
        let ran =
            sim("xcodebuild test -scheme App -destination 'platform=iOS Simulator,name=iPhone 99'");
        assert_eq!(ran.code, 70);
        assert!(ran.lines[0].contains("iPhone 16"), "{ran:?}");
        // No watchOS on a Mac Mini of the lab.
        assert_eq!(sim("xcodebuild build -scheme App -sdk watchos").code, 64);
        assert_eq!(
            sim("xcodebuild test -scheme App -destination 'platform=watchOS Simulator,name=Apple Watch Series 10 (46mm)'").code,
            70
        );
        assert_eq!(
            sim("xcodebuild -exportArchive -archivePath a.xcarchive").code,
            64
        );
        assert_eq!(sim("xcrun simctl boot 'iPhone 99'").code, 148);
        assert_eq!(sim("xcrun notarytool submit --wait").code, 64);
    }

    #[test]
    fn archive_export_sign_notarize_upload_are_simulated_and_say_so() {
        let archive = sim("xcodebuild archive -scheme App -archivePath build/App.xcarchive");
        assert!(
            archive
                .lines
                .iter()
                .any(|l| l.contains("no archive was written"))
        );
        let export = sim(
            "xcodebuild -exportArchive -archivePath build/App.xcarchive -exportOptionsPlist e.plist -exportPath out",
        );
        assert_eq!(export.code, 0);
        assert!(export.lines[0].contains("no IPA was written"));
        assert!(sim("codesign -s - App.app").lines[0].contains("nothing was signed"));
        assert!(
            sim("xcrun notarytool submit out/App.zip --wait").lines[2]
                .contains("nothing was sent to Apple")
        );
        assert!(sim("xcrun altool --upload-app -f App.ipa").lines[0].contains("nothing was sent"));
        assert_eq!(sim("swift test").code, 0);
        assert!(run("cargo test", &mac(), &|_| 0.5, None).is_none());
        // A machine with every SDK.
        let pro = crate::built_in("mac-pro").unwrap();
        let ran = run(
            "xcodebuild test -scheme Watch -destination 'platform=watchOS Simulator,name=Apple Watch Series 10 (46mm)'",
            &pro,
            &|_| 0.0,
            None,
        )
        .unwrap();
        assert_eq!(ran.code, 0, "{ran:?}");
    }
}
