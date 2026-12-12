//! The new-session page: the brand, then either the services to connect one of (nothing to sign requests with yet)
//! or the tagline and the folder the next session works in. Upstream's `welcome()`, with Emptyhand's own mark and
//! words where Freehand has its logo and lettering.

use dioxus::prelude::*;
use serde_json::Value;

use crate::app::{self, base_name, short};
use crate::icons::Icon;
use crate::state::*;

#[component]
pub fn Welcome() -> Element {
    let ov = OVERVIEW.cloned();
    let ready = ov.as_ref().is_none_or(|o| o.get("ready").and_then(Value::as_bool).unwrap_or(true));
    let cwd = CWD.cloned();
    rsx! {
        div { class: "welcome",
            div { class: "welcome-brand",
                img { class: "on-light", src: "logo-on-light.svg", alt: "Emptyhand" }
                img { class: "on-dark", src: "logo-on-dark.svg", alt: "Emptyhand" }
            }
            if !ready {
                h2 { class: "welcome-title", "Welcome to Emptyhand" }
                div { class: "setup",
                    p { class: "setup-lede", "Pick the service you have an account with to start." }
                    div { class: "setup-tiles",
                        for (name, detail, tab, mark) in [("OpenAI", "API key", "openai", "O"), ("Anthropic", "Claude models", "anthropic", "A"),
                                                          ("Local model", "llama-server, LM Studio, Ollama…", "local", "L"),
                                                          ("More services", "DeepSeek, OpenRouter, Gemini, Kimi, Qwen…", "more", "")] {
                            button { class: "setup-tile", r#type: "button", "data-service": "{tab}",
                                onclick: move |_| app::run_act(Act::Settings("account")),
                                if tab == "more" { span { class: "svc-mark", Icon { name: "plus" } } }
                                else { span { class: "svc-mark svc-{tab}", "{mark}" } }
                                span { class: "words", b { "{name}" } span { "{detail}" } }
                                Icon { name: "chev" }
                            }
                        }
                    }
                    p { class: "setup-note", "Emptyhand talks to the service directly, with your own key, or to a model on this machine." }
                }
            } else {
                h2 { class: "welcome-title welcome-tagline", span { class: "tagline-words", "Give the model an empty hand." } }
                if ov.is_some() {
                    button { class: "chip where", r#type: "button", id: "where",
                        title: if cwd.is_none() { "Each conversation has its own local folder".to_string() } else { short(cwd.as_deref().unwrap_or("")) },
                        onclick: move |_| crate::menus::pick_project(),
                        Icon { name: "folder" }
                        if let Some(c) = cwd.as_deref() { span { "Work in" } b { {base_name(c)} } } else { b { "Conversation" } }
                        Icon { name: "chev" }
                    }
                }
            }
        }
    }
}
