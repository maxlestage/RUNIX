//! The catalogs of images (`.xcassets`).

use std::path::Path;

use serde_json::Value;

use crate::disk::{Disk, Found, shown};
use crate::{Finding, Severity, finding};

/// What a PNG says of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Png {
    pub width: u32,
    pub height: u32,
    pub alpha: bool,
}

/// The size of a PNG, and whether it may be transparent.
pub fn png(bytes: &[u8]) -> Option<Png> {
    let header = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let number = |at: usize| Some(u32::from_be_bytes(header.get(at..at + 4)?.try_into().ok()?));
    if header.get(4..8)? != b"IHDR" {
        return None;
    }
    let kind = *header.get(17)?;
    let mut alpha = matches!(kind, 4 | 6);
    // A transparent colour in a palette.
    let mut at = 0;
    while let Some(size) = number(at) {
        match header.get(at + 4..at + 8)? {
            b"tRNS" => alpha = true,
            b"IDAT" => break,
            _ => {}
        }
        at = at
            .checked_add(usize::try_from(size).ok()?)?
            .checked_add(12)?;
    }
    Some(Png {
        width: number(8)?,
        height: number(12)?,
        alpha,
    })
}

/// Looks at a set of a catalog, by its `Contents.json`; `published`: its icons are those
/// of an application.
pub fn set(disk: &mut Disk, file: &Path, published: bool, out: &mut Vec<Finding>) {
    let Some(bytes) = disk.read(file) else {
        return;
    };
    let name = shown(file);
    let folder = file.parent().unwrap_or(Path::new(""));
    let place = folder
        .file_name()
        .map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let contents: Value = match serde_json::from_slice(&bytes) {
        Ok(contents) => contents,
        Err(e) => {
            out.push(finding(
                "asset-catalog",
                Severity::High,
                &name,
                e.line().max(1),
                &place,
                format!("it is not JSON, and the catalog is not built: {e}"),
            ));
            return;
        }
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let line = |of: &str| {
        let quoted = Value::from(of).to_string();
        text.find(&quoted)
            .map_or(1, |at| 1 + text[..at].matches('\n').count())
    };
    let images = ["images", "layers", "symbols", "data"]
        .iter()
        .filter_map(|k| contents.get(*k)?.as_array());
    let icon = place.ends_with(".appiconset");
    let mut store = false;
    let mut phone = false;
    for image in images.flatten() {
        let say = |key: &str| image.get(key).and_then(Value::as_str).unwrap_or_default();
        let idiom = say("idiom");
        phone |= matches!(idiom, "iphone" | "ipad" | "ios-marketing" | "universal")
            && say("platform") != "macos";
        let Some(of) = image.get("filename").and_then(Value::as_str) else {
            continue;
        };
        let path = folder.join(of);
        match disk.look(&path) {
            Found::No => {
                out.push(finding(
                    "asset-missing",
                    Severity::Medium,
                    &name,
                    line(of),
                    &place,
                    format!("the file `{of}` is not in it: the image is not in the application"),
                ));
                continue;
            }
            Found::OtherCase(real) => out.push(finding(
                "letter-case",
                Severity::Medium,
                &name,
                line(of),
                &place,
                format!("`{of}` is `{real}` on the disk: it is not found where capitals count"),
            )),
            _ => {}
        }
        let size: Option<f64> = say("size").split('x').next().and_then(|s| s.parse().ok());
        let scale: f64 = say("scale").trim_end_matches('x').parse().unwrap_or(1.0);
        let due = size.map(|s| s * scale);
        let marketing = icon
            && (idiom == "ios-marketing"
                || (size == Some(1024.0)
                    && idiom == "universal"
                    && image.get("appearances").is_none()));
        store |= marketing;
        if !icon || !of.to_lowercase().ends_with(".png") {
            continue;
        }
        let Some(png) = disk.read(&path).as_deref().and_then(png) else {
            out.push(finding(
                "app-icon",
                Severity::Medium,
                &name,
                line(of),
                &place,
                format!("`{of}` is not a PNG"),
            ));
            continue;
        };
        if let Some(due) = due
            && ((f64::from(png.width) - due).abs() > 0.5
                || (f64::from(png.height) - due).abs() > 0.5)
        {
            out.push(finding(
                "app-icon",
                Severity::Medium,
                &name,
                line(of),
                &place,
                format!(
                    "`{of}` is {}×{} pixels, and {due}×{due} are due: it is not taken",
                    png.width, png.height
                ),
            ));
        }
        if marketing && published && png.alpha {
            out.push(finding(
                "app-icon",
                Severity::Medium,
                &name,
                line(of),
                &place,
                format!("`{of}` may be transparent: the App Store refuses such an icon"),
            ));
        }
    }
    if icon && published && phone && !store {
        out.push(finding(
            "app-icon",
            Severity::Medium,
            &name,
            1,
            &place,
            "it has no icon of 1024×1024: the App Store refuses the application".into(),
        ));
    }
}
