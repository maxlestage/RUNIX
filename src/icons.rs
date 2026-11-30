//! Inline SVG icons (24 px grid, stroked with the text colour) and the RUNIX mark.

use paquets::prelude::*;

/// The paths of an icon. Unknown names give an empty icon.
fn paths(name: &str) -> &'static str {
    match name {
        "arrow" => r#"<path d="M5 12h14M13 6l6 6-6 6"/>"#,
        "up" => r#"<path d="M12 19V5M6 11l6-6 6 6"/>"#,
        "external" => r#"<path d="M14 5h5v5M19 5l-8 8M11 7H6v11h11v-5"/>"#,
        "check" => r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#,
        "close" => r#"<path d="M6 6l12 12M18 6L6 18"/>"#,
        "play" => r#"<path d="M8 5.5v13l11-6.5z"/>"#,
        "retry" => r#"<path d="M4 12a8 8 0 1 0 2.6-5.9M4 4v5h5"/>"#,
        "bug" => {
            r#"<path d="M9 8a3 3 0 0 1 6 0M7 11h10v4a5 5 0 0 1-10 0zM3 13h4M17 13h4M5 7l3 3M19 7l-3 3M5 20l3-3M19 20l-3-3"/>"#
        }
        "engine" => {
            r#"<circle cx="5" cy="12" r="2"/><circle cx="19" cy="6" r="2"/><circle cx="19" cy="18" r="2"/><path d="M7 12h3c3 0 3-6 7-6M10 12c3 0 3 6 7 6"/>"#
        }
        "runner" => {
            r#"<rect x="4" y="5" width="16" height="6" rx="1.5"/><rect x="4" y="13" width="16" height="6" rx="1.5"/><path d="M7.5 8h.01M7.5 16h.01M11 8h5M11 16h5"/>"#
        }
        "source" => {
            r#"<circle cx="6" cy="6" r="2"/><circle cx="6" cy="18" r="2"/><circle cx="18" cy="9" r="2"/><path d="M6 8v8M18 11c0 4-6 3-10 5"/>"#
        }
        "registry" => r#"<path d="M12 3l8 4.5v9L12 21l-8-4.5v-9zM4 7.5l8 4.5 8-4.5M12 12v9"/>"#,
        "security" => {
            r#"<path d="M12 3l7 3v5c0 5-3 8.5-7 10-4-1.5-7-5-7-10V6zM9 12l2.2 2.2L15 10.5"/>"#
        }
        "cache" => r#"<path d="M13 3L5 13.5h6L10 21l8-10.5h-6z"/>"#,
        "sandbox" => {
            r#"<rect x="3.5" y="3.5" width="17" height="17" rx="3"/><rect x="8" y="8" width="8" height="8" rx="1.5"/>"#
        }
        "scheduler" => r#"<circle cx="12" cy="12" r="8.5"/><path d="M12 7v5l3.5 2"/>"#,
        "workflow" => r#"<path d="M6 4h9l4 4v12H6zM14 4v5h5M9 13h7M9 16.5h5"/>"#,
        "artifacts" => {
            r#"<path d="M4 8l8-4 8 4v8l-8 4-8-4zM12 12l8-4M12 12L4 8M12 12v8M8 6l8 4"/>"#
        }
        "testing" => {
            r#"<path d="M9 3h6M10 3v6l-5 9a2 2 0 0 0 1.8 3h10.4a2 2 0 0 0 1.8-3l-5-9V3M7.5 15h9"/>"#
        }
        "deploy" => {
            r#"<path d="M12 15c-1-4 1-9 6-11 1 5-1 9-5 11zM12 15l-3-3M9 12c-2 0-4 1-5 3l3 .5M12 15c0 2-1 4-3 5l-.5-3M15.5 8.5h.01"/>"#
        }
        "git" => {
            r#"<circle cx="7" cy="5.5" r="2"/><circle cx="7" cy="18.5" r="2"/><circle cx="17" cy="12" r="2"/><path d="M7 7.5v9M7 12h8"/>"#
        }
        "dashboard" => {
            r#"<rect x="3.5" y="4" width="17" height="16" rx="2"/><path d="M3.5 9h17M9 9v11M12.5 13h5M12.5 16.5h3"/>"#
        }
        "analytics" => r#"<path d="M4 20V4M4 20h16M8 16v-4M12 16V8M16 16v-6M20 16v-9"/>"#,
        "bell" => r#"<path d="M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15zM10 20a2 2 0 0 0 4 0"/>"#,
        "terminal" => {
            r#"<rect x="3" y="4.5" width="18" height="15" rx="2"/><path d="M7 9.5l3 2.5-3 2.5M12.5 15H17"/>"#
        }
        "api" => r#"<path d="M9 3v4M15 3v4M6 7h12v4a6 6 0 0 1-12 0zM12 17v4"/>"#,
        "ai" => {
            r#"<path d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8zM18.5 15.5l.8 2.2 2.2.8-2.2.8-.8 2.2-.8-2.2-2.2-.8 2.2-.8z"/>"#
        }
        "monorepo" => {
            r#"<rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><path d="M17 13.5v7M13.5 17h7"/>"#
        }
        "environments" => {
            r#"<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c3 3 3 14 0 17M12 3.5c-3 3-3 14 0 17"/>"#
        }
        "governance" => {
            r#"<circle cx="9" cy="8" r="3"/><path d="M3 20c0-3.5 2.5-6 6-6s6 2.5 6 6M16 5.5a3 3 0 0 1 0 5.5M17.5 14.5c2.2.6 3.5 2.6 3.5 5.5"/>"#
        }
        "audit" => r#"<path d="M8 4h11v16H5V7zM8 4v3H5M9 11h7M9 14.5h7M9 18h4"/>"#,
        "selfhosted" => r#"<path d="M4 10l8-6 8 6v10H4zM9.5 20v-6h5v6"/>"#,
        "observability" => r#"<path d="M3 12h4l2.5-6 4 12 2.5-6h5"/>"#,
        "lock" => {
            r#"<rect x="5" y="10.5" width="14" height="10" rx="2"/><path d="M8 10.5V8a4 4 0 0 1 8 0v2.5M12 14.5v2.5"/>"#
        }
        "globe" => {
            r#"<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c3 3 3 14 0 17M12 3.5c-3 3-3 14 0 17"/>"#
        }
        "copy" => {
            r#"<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>"#
        }
        "phone" => r#"<rect x="7" y="2.5" width="10" height="19" rx="2.5"/><path d="M11 18.5h2"/>"#,
        "layers" => r#"<path d="M12 3l9 5-9 5-9-5zM3 12.5l9 5 9-5M3 16.5l9 5 9-5"/>"#,
        "github" => {
            r#"<path d="M9 19c-4 1.3-4-2-6-2.5M15 21.5v-3.2c0-1 .1-1.4-.5-2 2.8-.3 5.5-1.4 5.5-6a4.6 4.6 0 0 0-1.3-3.2 4.2 4.2 0 0 0-.1-3.2s-1-.3-3.4 1.300a11.700 11.700 0 0 0-6 0C6.800 3.600 5.800 3.900 5.800 3.900a4.200 4.200 0 0 0-.1 3.200A4.600 4.600 0 0 0 4.400 10.300c0 4.600 2.700 5.700 5.500 6-.6.6-.6 1.200-.5 2v3.200"/>"#
        }
        _ => "",
    }
}

/// An icon, hidden from screen readers.
pub fn icon(name: &str) -> Element {
    span()
        .class("icon")
        .attr("aria-hidden", "true")
        .html(format!(
            r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">{}</svg>"#,
            paths(name)
        ))
}

/// The RUNIX mark: three parallel lanes merging into one forward run.
pub const MARK: &str = r##"<svg viewBox="0 0 64 64" fill="none" stroke-linecap="round" stroke-linejoin="round"><defs><linearGradient id="rx-g" x1="8" y1="8" x2="56" y2="56" gradientUnits="userSpaceOnUse"><stop stop-color="#00ff9d"/><stop offset="1" stop-color="#19e3d2"/></linearGradient></defs><rect x="2" y="2" width="60" height="60" rx="15" fill="#0b1014" stroke="#1d2a30" stroke-width="1.5"/><g stroke="url(#rx-g)" stroke-width="4.5"><path class="mark__lane" pathLength="1" d="M14 20h9c8 0 8 12 17 12"/><path class="mark__lane" pathLength="1" d="M14 32h26"/><path class="mark__lane" pathLength="1" d="M14 44h9c8 0 8-12 17-12"/><path class="mark__run" pathLength="1" d="M42 22l10 10-10 10"/></g></svg>"##;

/// The mark, as an element.
pub fn mark() -> Element {
    span().class("mark").attr("aria-hidden", "true").html(MARK)
}
