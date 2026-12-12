//! The page's line icons: the same 24-unit paths as upstream's `ICONS`, drawn by the stylesheet's `.i` rules.

use dioxus::prelude::*;

pub fn path(name: &str) -> &'static str {
    match name {
        "menu" => "M4 7h16M4 12h16M4 17h16",
        "more" => "M5 12h.01M12 12h.01M19 12h.01",
        "send" => "M12 19V5M5 12l7-7 7 7",
        "moreVertical" => "M12 5h.01M12 12h.01M12 19h.01",
        "overview" => "M5 4h14v16H5zM8 8h8M8 12h8M8 16h5",
        "stop" => "M8.5 8.5h7v7h-7z",
        "close" => "M6 6l12 12M18 6L6 18",
        "check" => "M5 12.5l4.5 4.5L19 7.5",
        "plus" => "M12 5v14M5 12h14",
        "search" => "M17.5 11a6.5 6.5 0 1 1-13 0 6.5 6.5 0 0 1 13 0zM20 20l-4.4-4.4",
        "chev" => "M9 6l6 6-6 6",
        "down" => "M7 10l5 5 5-5",
        "up" => "M7 14l5-5 5 5",
        "back" => "M15 6l-6 6 6 6",
        "external" => "M14 4h6v6M20 4l-9 9M18 14v6H4V6h6",
        "sun" => "M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM12 2.5v2M12 19.5v2M4.6 4.6L6 6M18 18l1.4 1.4M2.5 12h2M19.5 12h2M4.6 19.4L6 18M18 6l1.4-1.4",
        "moon" => "M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z",
        "monitor" => "M4 5h16v11H4zM9 20h6M12 16v4",
        "trash" => "M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3",
        "pencil" => "M4 20l4.5-1 10-10a2.1 2.1 0 0 0-3-3l-10 10L4 20zM14 7l3 3",
        "copy" => "M9 9h10v10H9zM5 15V5h10",
        "rewind" => "M4.5 9.5A8 8 0 1 1 6 16.5M4 4.5v5h5",
        "branch" => "M6 4v10M6 20a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5zM18 9.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5zM18 9.5c0 5-6 4-11 7",
        "pin" => "M9 4h6M10 4v5.5L7 13h10l-3-3.5V4M12 13v7",
        "side" => "M4 5h16v14H4zM9.5 5v14",
        "file" => "M7 3h7l4 4v14H7zM14 3v4h4",
        "folder" => "M3 7V5h6l2 2h10v13H3z",
        "folderOpen" => "M3 20V5h6l2 2h8v3M3 20l3-10h15l-3 10z",
        "refresh" => "M20 5v5h-5M20 10a8 8 0 1 0-1 7",
        "terminal" => "M3 5h18v14H3zM6 9l3 3-3 3M12 15h5",
        "play" => "M8 5.5v13l10.5-6.5z",
        "panel" => "M4 5h16v14H4zM14.5 5v14",
        "code" => "M8.5 7.5L4 12l4.5 4.5M15.5 7.5L20 12l-4.5 4.5",
        "gitbranch" => "M6.5 3.5v10.5M6.5 20.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5zM17.5 8.5a2.5 2.5 0 1 0 0-5 2.5 2.5 0 0 0 0 5zM17.5 8.5a8.5 8.5 0 0 1-8.6 8.4",
        "gear" => "M10.2 5.3L10.6 2.9h2.8l.4 2.4L15.5 6l1.9-1.4 2 2L18 8.5l.7 1.7 2.4.4v2.8l-2.4.4-.7 1.7 1.4 1.9-2 2L15.5 18l-1.7.7-.4 2.4h-2.8l-.4-2.4L8.5 18l-1.9 1.4-2-2L6 15.5l-.7-1.7-2.4-.4v-2.8l2.4-.4.7-1.7-1.4-1.9 2-2L8.5 6zM15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0z",
        "star" => "M12 3.8l2.5 5.1 5.6.8-4.05 3.95.95 5.6L12 16.6l-5 2.65.95-5.6L3.9 9.7l5.6-.8z",
        "git" => "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM3 12h6M15 12h6",
        "inbox" => "M4 13h4.5l1.5 2.5h4l1.5-2.5H20M4 13l2.5-8h11L20 13v6H4z",
        "activity" => "M3 12h4l3-7 4 14 3-7h4",
        "prompt" => "M5 7.5l4.5 4.5L5 16.5M12 17h7",
        "columns" => "M4 5h16v14H4zM12 5v14",
        "wrap" => "M4 6h16M4 12h12.5a3 3 0 0 1 0 6H13M15 16l-2 2 2 2M4 18h5",
        "checkCircle" => "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM8.5 12.5l2.5 2.5 4.5-5",
        "globe" => "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM3.5 9h17M3.5 15h17M12 3c2.4 2.5 3.6 5.5 3.6 9s-1.2 6.5-3.6 9c-2.4-2.5-3.6-5.5-3.6-9S9.6 5.5 12 3z",
        _ => "",
    }
}

#[component]
pub fn Icon(name: String, #[props(default)] class: String) -> Element {
    let d = path(&name);
    let cls = if class.is_empty() { "i".to_string() } else { format!("i {class}") };
    let width = if name == "more" || name == "moreVertical" { "2.6" } else { "" };
    rsx! {
        svg { class: "{cls}", view_box: "0 0 24 24", "aria-hidden": "true",
            if width.is_empty() { path { d: "{d}" } } else { path { d: "{d}", stroke_width: "{width}" } }
        }
    }
}

/// The same icon as markup, for what is built as a string (the conversation's replies).
pub fn html(name: &str) -> String {
    format!("<svg class=\"i\" viewBox=\"0 0 24 24\" aria-hidden=\"true\"><path d=\"{}\"></path></svg>", path(name))
}

/// Activity's trace, in the logo's colours while something works: drawn twice over its width, mirrored, and slid
/// along by that much so the loop has no seam.
#[component]
pub fn ActivityGlyph(live: bool) -> Element {
    let d = path("activity");
    let colors = ["#ffc42e", "#ff8a2a", "#ff4a4a", "#ff4d8d", "#d43dd0", "#7a4dff", "#3a78ff", "#22c3f3"];
    rsx! {
        svg { class: "i", view_box: "0 0 24 24", "aria-hidden": "true",
            if live {
                defs {
                    linearGradient { id: "activity-flow", "gradientUnits": "userSpaceOnUse", "spreadMethod": "reflect", x1: "3", y1: "0", x2: "21", y2: "0",
                        for (n, c) in colors.iter().enumerate() {
                            stop { offset: "{n as f64 / 7.0}", "stop-color": "{c}" }
                        }
                        animateTransform { "attributeName": "gradientTransform", r#type: "translate", from: "0 0", to: "36 0", dur: "4s", "repeatCount": "indefinite" }
                    }
                }
            }
            path { d: "{d}" }
        }
    }
}
