//! What the code of an application asks of the system: the uses that need a sentence of
//! the `Info.plist` for the person, or a reason in the privacy manifest.

use std::sync::LazyLock;

use regex::Regex;

/// A use of the system, and the keys of which one at least must be said.
pub struct Use {
    pub what: &'static str,
    pattern: Regex,
    pub keys: &'static [&'static str],
    /// Asked of an iPhone or an iPad only.
    pub ios: bool,
}

/// The uses that end the application at once without their sentence.
pub static USES: LazyLock<Vec<Use>> = LazyLock::new(|| {
    type Row = (&'static str, &'static str, &'static [&'static str], bool);
    let rows: [Row; 21] = [
        (
            "the camera",
            r"requestAccess\s*\(\s*for\s*:\s*(?:AVMediaType)?\.video\b|requestAccessForMediaType\s*:\s*AVMediaTypeVideo|\.sourceType\s*=\s*(?:\.camera\b|UIImagePickerController(?:\.SourceType\.camera|SourceTypeCamera))",
            &["NSCameraUsageDescription"],
            false,
        ),
        (
            "the microphone",
            r"requestAccess\s*\(\s*for\s*:\s*(?:AVMediaType)?\.audio\b|requestAccessForMediaType\s*:\s*AVMediaTypeAudio|\brequestRecordPermission\b",
            &["NSMicrophoneUsageDescription"],
            false,
        ),
        (
            "the photos",
            r"\bPHPhotoLibrary\s*\.\s*requestAuthorization\b(?:\s*\(\s*for\s*:\s*\.readWrite)?|\bPHPhotoLibrary\s+requestAuthorization\b",
            &[
                "NSPhotoLibraryUsageDescription",
                "NSPhotoLibraryAddUsageDescription",
            ],
            false,
        ),
        (
            "adding a photo",
            r"\bUIImageWriteToSavedPhotosAlbum\s*\(|\bUISaveVideoAtPathToSavedPhotosAlbum\s*\(",
            &[
                "NSPhotoLibraryAddUsageDescription",
                "NSPhotoLibraryUsageDescription",
            ],
            true,
        ),
        (
            "the location",
            r"\brequestWhenInUseAuthorization\b",
            &["NSLocationWhenInUseUsageDescription"],
            true,
        ),
        (
            "the location at any time",
            r"\brequestAlwaysAuthorization\b",
            &["NSLocationAlwaysAndWhenInUseUsageDescription"],
            true,
        ),
        (
            "the contacts",
            r"requestAccess\s*\(\s*for\s*:\s*\.contacts\b|requestAccessForEntityType\s*:\s*CNEntityTypeContacts",
            &["NSContactsUsageDescription"],
            false,
        ),
        (
            "the calendars",
            r"requestAccess\s*\(\s*to\s*:\s*\.event\b|requestAccessToEntityType\s*:\s*EKEntityTypeEvent|\brequestFullAccessToEvents\b",
            &[
                "NSCalendarsFullAccessUsageDescription",
                "NSCalendarsUsageDescription",
            ],
            false,
        ),
        (
            "adding an event",
            r"\brequestWriteOnlyAccessToEvents\b",
            &[
                "NSCalendarsWriteOnlyAccessUsageDescription",
                "NSCalendarsUsageDescription",
            ],
            false,
        ),
        (
            "the reminders",
            r"requestAccess\s*\(\s*to\s*:\s*\.reminder\b|requestAccessToEntityType\s*:\s*EKEntityTypeReminder|\brequestFullAccessToReminders\b",
            &[
                "NSRemindersFullAccessUsageDescription",
                "NSRemindersUsageDescription",
            ],
            false,
        ),
        (
            "the motion",
            r"\bCMPedometer\s*\(|\bCMMotionActivityManager\s*\(|\[\s*(?:CMPedometer|CMMotionActivityManager)\s+(?:alloc|new)\b",
            &["NSMotionUsageDescription"],
            true,
        ),
        (
            "Face ID",
            r"\.evaluatePolicy\s*\(|\bevaluatePolicy\s*:",
            &["NSFaceIDUsageDescription"],
            true,
        ),
        (
            "the recognition of speech",
            r"\bSFSpeechRecognizer\s*(?:\.\s*|\s)requestAuthorization\b",
            &["NSSpeechRecognitionUsageDescription"],
            false,
        ),
        (
            "following the person",
            r"\brequestTrackingAuthorization",
            &["NSUserTrackingUsageDescription"],
            true,
        ),
        (
            "Bluetooth",
            r"\bCB(?:Central|Peripheral)Manager\s*\(|\[\s*CB(?:Central|Peripheral)Manager\s+(?:alloc|new)\b",
            &["NSBluetoothAlwaysUsageDescription"],
            true,
        ),
        (
            "the health data",
            r"requestAuthorization\s*\(\s*toShare\s*:|\brequestAuthorizationToShareTypes\b",
            &[
                "NSHealthShareUsageDescription",
                "NSHealthUpdateUsageDescription",
            ],
            true,
        ),
        (
            "the home",
            r"\bHMHomeManager\s*\(|\[\s*HMHomeManager\s+(?:alloc|new)\b",
            &["NSHomeKitUsageDescription"],
            true,
        ),
        (
            "Siri",
            r"\bINPreferences\s*(?:\.\s*|\s)requestSiriAuthorization\b",
            &["NSSiriUsageDescription"],
            true,
        ),
        (
            "the reading of tags",
            r"\bNFC(?:NDEF|Tag|VAS)ReaderSession\s*\(|\[\s*NFC(?:NDEF|Tag|VAS)ReaderSession\s+alloc\b",
            &["NFCReaderUsageDescription"],
            true,
        ),
        (
            "the music",
            r"\bMPMediaLibrary\s*(?:\.\s*|\s)requestAuthorization\b|\bMusicAuthorization\s*\.\s*request\b",
            &["NSAppleMusicUsageDescription"],
            true,
        ),
        (
            "the devices of the local network",
            r"\bNWBrowser\s*\(",
            &["NSLocalNetworkUsageDescription"],
            true,
        ),
    ];
    rows.into_iter()
        .filter_map(|(what, pattern, keys, ios)| {
            let pattern = Regex::new(pattern).ok()?;
            Some(Use {
                what,
                pattern,
                keys,
                ios,
            })
        })
        .collect()
});

/// The uses the App Store asks a reason for: `(category, what)`.
pub static REASONS: LazyLock<Vec<(&'static str, &'static str, Regex)>> = LazyLock::new(|| {
    [
        (
            "NSPrivacyAccessedAPICategoryUserDefaults",
            "the settings kept by the system (UserDefaults)",
            r"\b(?:NS)?UserDefaults\b|@AppStorage\b",
        ),
        (
            "NSPrivacyAccessedAPICategorySystemBootTime",
            "the time since the start of the device",
            r"\bsystemUptime\b|\bmach_absolute_time\s*\(",
        ),
        (
            "NSPrivacyAccessedAPICategoryDiskSpace",
            "the room left on the device",
            r"\bvolumeAvailableCapacity(?:ForImportantUsage|ForOpportunisticUsage)?(?:Key)?\b|\bsystemFreeSize\b|\bNSFileSystemFreeSize\b",
        ),
        (
            "NSPrivacyAccessedAPICategoryFileTimestamp",
            "the dates of the files",
            r"\b(?:contentModificationDateKey|creationDateKey|fileModificationDate|NSFileModificationDate|NSFileCreationDate)\b",
        ),
        (
            "NSPrivacyAccessedAPICategoryActiveKeyboards",
            "the keyboards of the person",
            r"\bactiveInputModes\b",
        ),
    ]
    .into_iter()
    .filter_map(|(category, what, pattern)| Some((category, what, Regex::new(pattern).ok()?)))
    .collect()
});

/// The code of a file of Swift, Objective-C or C, its comments and its texts made of
/// spaces, its lines kept.
pub fn bare(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    // `/* /* */ */`, as Swift has them.
    let mut depth = 0;
    let blank = |out: &mut String, passed: &str| {
        out.extend(passed.chars().map(|c| if c == '\n' { '\n' } else { ' ' }));
    };
    while let Some(first) = rest.chars().next() {
        let passed = if depth > 0 {
            if rest.starts_with("*/") {
                depth -= 1;
                2
            } else if rest.starts_with("/*") {
                depth += 1;
                2
            } else {
                first.len_utf8()
            }
        } else if rest.starts_with("/*") {
            depth = 1;
            2
        } else if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if let Some(inside) = rest.strip_prefix("\"\"\"") {
            inside.find("\"\"\"").map_or(rest.len(), |end| end + 6)
        } else if let Some(inside) = rest.strip_prefix('"') {
            let mut escaped = false;
            let end = inside.char_indices().find(|(_, c)| {
                let ends = !escaped && (*c == '"' || *c == '\n');
                escaped = !escaped && *c == '\\';
                ends
            });
            end.map_or(rest.len(), |(at, c)| 1 + at + usize::from(c == '"'))
        } else {
            out.push(first);
            rest = &rest[first.len_utf8()..];
            continue;
        };
        blank(&mut out, &rest[..passed]);
        rest = &rest[passed..];
    }
    out
}

/// The line of the first match in a code already [`bare`].
pub fn line_of(pattern: &Regex, code: &str) -> Option<usize> {
    let at = pattern.find(code)?.start();
    Some(1 + code[..at].matches('\n').count())
}

impl Use {
    pub fn line(&self, code: &str) -> Option<usize> {
        line_of(&self.pattern, code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_use_is_seen_in_the_code_only() {
        assert_eq!((USES.len(), REASONS.len()), (21, 5), "every pattern is one");
        let code = bare(
            "// requestWhenInUseAuthorization()\nlet a = \"evaluatePolicy( \\\" é\"\n/* /* UserDefaults */ x */\nmanager.requestWhenInUseAuthorization()\nlet t = \"\"\"\n mach_absolute_time()\n\"\"\"\nCBCentralManager(delegate: self)\n",
        );
        let seen: Vec<(&str, usize)> = USES
            .iter()
            .filter_map(|u| Some((u.what, u.line(&code)?)))
            .collect();
        assert_eq!(seen, [("the location", 4), ("Bluetooth", 8)]);
        assert!(REASONS.iter().all(|(_, _, p)| !p.is_match(&code)));
        let code = bare("AVCaptureDevice.requestAccess(for: .video) { _ in }\n[UIDevice x];");
        assert!(USES[0].line(&code).is_some() && USES[1].line(&code).is_none());
    }
}
