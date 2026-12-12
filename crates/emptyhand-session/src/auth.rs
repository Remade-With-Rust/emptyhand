//! Sign-in: the seam, stubbed (plan §9, Tim 2026-12-09: "stub sign-ins"). Freehand signs in with a ChatGPT or a
//! Copilot plan; Emptyhand has neither. What it has is this trait and a registry, so a build that can sign in (mID,
//! once Emptyhand runs on the MATA network, or a private build) registers an implementation and the command line
//! uses it, the way an in-process engine registers a provider. With nothing registered every sign-in says so and
//! points at what works: an API key in the environment, or a local model.

use std::sync::Mutex;

/// Something a person can sign in with.
pub trait SignIn: Send + Sync {
    /// The name `emptyhand login NAME` takes.
    fn name(&self) -> &str;
    /// Sign in; the line to show when it worked.
    fn login(&self) -> Result<String, String>;
    /// Sign out; the line to show.
    fn logout(&self) -> Result<String, String>;
    /// One line for `emptyhand status` when signed in, None when not.
    fn status(&self) -> Option<String>;
}

static REGISTERED: Mutex<Vec<&'static dyn SignIn>> = Mutex::new(Vec::new());

/// Make a sign-in available (a binary that links one calls this before `emptyhand_cli::run`).
pub fn register(s: &'static dyn SignIn) {
    let mut r = REGISTERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    r.retain(|x| x.name() != s.name());
    r.push(s);
}

pub fn registered() -> Vec<&'static dyn SignIn> {
    REGISTERED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// The sign-in called `name`, or the first registered when no name is given.
pub fn find(name: Option<&str>) -> Option<&'static dyn SignIn> {
    let all = registered();
    match name {
        Some(n) => all.into_iter().find(|s| s.name() == n),
        None => all.into_iter().next(),
    }
}

/// What a sign-in that is not there says, for `name` (ChatGPT and Copilot are the ones Freehand has).
pub fn unavailable(name: Option<&str>) -> String {
    let what = match name {
        Some("copilot") => "Sign-in with a GitHub Copilot plan",
        Some("chatgpt") | None => "Sign-in with a ChatGPT plan",
        Some(_) => "That sign-in",
    };
    format!(
        "{what} is not available in Emptyhand.\n\
             Use an API key: set OPENAI_API_KEY (or the variable a config names with api_key_env),\n\
             or a local model: emptyhand --provider openai-chat --api-base http://127.0.0.1:8080/v1 -p \"<task>\""
    )
}

/// The environment variables Emptyhand reads keys from (the built-in providers' and the usual vendors').
pub const KEY_NAMES: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENROUTER_API_KEY",
    "GEMINI_API_KEY",
    "DEEPSEEK_API_KEY",
    "MISTRAL_API_KEY",
    "MOONSHOT_API_KEY",
    "DASHSCOPE_API_KEY",
    "ZAI_API_KEY",
    "XAI_API_KEY",
];

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl SignIn for Fake {
        fn name(&self) -> &str {
            "mid"
        }
        fn login(&self) -> Result<String, String> {
            Ok("signed in".into())
        }
        fn logout(&self) -> Result<String, String> {
            Ok("signed out".into())
        }
        fn status(&self) -> Option<String> {
            Some("Signed in with mID".into())
        }
    }
    static FAKE: Fake = Fake;

    #[test]
    fn a_registered_sign_in_is_found_and_others_say_what_works() {
        assert!(find(Some("chatgpt")).is_none());
        assert!(unavailable(Some("chatgpt")).contains("OPENAI_API_KEY"));
        register(&FAKE);
        assert_eq!(find(Some("mid")).map(|s| s.name().to_string()).as_deref(), Some("mid"));
        assert_eq!(find(None).and_then(|s| s.login().ok()).as_deref(), Some("signed in"));
    }
}
