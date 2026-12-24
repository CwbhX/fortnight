//! Which API key goes to which endpoint: the one place that decides it, for
//! the app (saved settings and unsaved Settings fields alike) and the CLI.
//!
//! A key belongs to the host it was saved for ([`ApiKey::host`], kept in the
//! key file) and is only ever sent there. Changing an endpoint's address
//! therefore never sends the old provider's key to the new one: the key has
//! to be saved again for it.
//!
//! The decision model uses its own key, or the main key when that belongs to
//! the decision model's host.

use crate::domain::LlmSettings;
use crate::llm::LlmConfig;
use crate::secure::needs_saved_key;
use secrecy::SecretString;

/// A key and the host it belongs to.
#[derive(Debug, Clone)]
pub struct ApiKey {
    secret: SecretString,
    host: Option<String>,
}

impl ApiKey {
    /// `host` as [`host_of`] gives it. A key whose host isn't known
    /// (`None`: a key file from before hosts were kept) is sent nowhere.
    pub fn new(secret: SecretString, host: Option<String>) -> Self {
        ApiKey { secret, host }
    }

    /// A key for the endpoint at `base_url`.
    pub fn for_url(secret: SecretString, base_url: &str) -> Self {
        ApiKey::new(secret, host_of(base_url))
    }

    /// A key from a file that doesn't say which host it is for is taken to
    /// be for `saved`, the endpoint saved in the settings: that is where it
    /// has been sent so far. Not if that endpoint takes no key.
    pub fn or_for(mut self, saved: &LlmSettings) -> Self {
        if self.host.is_none() && !saved.keyless {
            self.host = host_of(&saved.base_url);
        }
        self
    }

    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    pub fn secret(&self) -> &SecretString {
        &self.secret
    }

    /// The key, if `llm` is on its host and takes a key.
    fn given_to(&self, llm: &LlmSettings) -> Option<SecretString> {
        (!llm.keyless && is_host(self.host(), llm)).then(|| self.secret.clone())
    }
}

/// The host (and a non-default port) requests to `base_url` go to, or
/// `None` if it isn't a usable URL.
pub fn host_of(base_url: &str) -> Option<String> {
    let config = LlmConfig {
        base_url: base_url.into(),
        model: String::new(),
        api_key: None,
    };
    config.endpoint_host()
}

/// Whether `host` is known and is `llm`'s.
fn is_host(host: Option<&str>, llm: &LlmSettings) -> bool {
    host.is_some() && host_of(&llm.base_url).as_deref() == host
}

/// The config for the main endpoint: `key` only if it belongs there.
pub fn main_config(llm: &LlmSettings, key: Option<&ApiKey>) -> LlmConfig {
    LlmConfig::from_settings(llm, key.and_then(|k| k.given_to(llm)))
}

/// The config for the decision endpoint: its own key, or else the main
/// one, whichever belongs there.
pub fn decision_config(
    decision: &LlmSettings,
    main_key: Option<&ApiKey>,
    decision_key: Option<&ApiKey>,
) -> LlmConfig {
    let key = [decision_key, main_key]
        .into_iter()
        .flatten()
        .find_map(|k| k.given_to(decision));
    LlmConfig::from_settings(decision, key)
}

/// A saved key as far as it is known without its password.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SavedKey {
    /// No key file.
    #[default]
    None,
    /// `host` is `None` while it isn't known (an old key file).
    Locked {
        host: Option<String>,
    },
    Unlocked {
        host: Option<String>,
    },
}

/// Why `llm` can't use any of the saved keys it needs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyProblem {
    #[error("The API key is locked. Unlock it first.")]
    Locked,
    #[error("The saved API key isn't for this address{}. Save a key for it.", for_host(.0))]
    OtherHost(Option<String>),
}

fn for_host(host: &Option<String>) -> String {
    host.as_ref()
        .map(|h| format!(" (it is for {h})"))
        .unwrap_or_default()
}

/// Whether a request to `llm` can be made with the saved `keys` it may use
/// (its own first). `Ok` too when there is no key at all: some servers need
/// none, and the endpoint says so if it does.
pub fn check(llm: &LlmSettings, keys: &[&SavedKey]) -> Result<(), KeyProblem> {
    if !needs_saved_key(llm) {
        return Ok(());
    }
    let mut problem = Ok(());
    for key in keys {
        match key {
            SavedKey::None => {}
            SavedKey::Unlocked { host } if is_host(host.as_deref(), llm) => return Ok(()),
            // Unlocking it may be all that is missing.
            SavedKey::Locked { host } if host.is_none() || is_host(host.as_deref(), llm) => {
                return Err(KeyProblem::Locked);
            }
            SavedKey::Locked { host } | SavedKey::Unlocked { host } => {
                if problem.is_ok() {
                    problem = Err(KeyProblem::OtherHost(host.clone()));
                }
            }
        }
    }
    problem
}

/// Whether one of `keys` may be used for `llm`, locked or not.
pub fn has_key(llm: &LlmSettings, keys: &[&SavedKey]) -> bool {
    keys.iter().any(|k| **k != SavedKey::None)
        && !matches!(check(llm, keys), Err(KeyProblem::OtherHost(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Protocol;
    use secrecy::ExposeSecret;

    fn llm(url: &str) -> LlmSettings {
        LlmSettings {
            protocol: Protocol::OpenAi,
            base_url: url.into(),
            model: "m".into(),
            keyless: false,
        }
    }

    fn key(secret: &str, url: &str) -> ApiKey {
        ApiKey::for_url(SecretString::from(secret), url)
    }

    fn sent(config: LlmConfig) -> Option<String> {
        config.api_key.map(|k| k.expose_secret().to_string())
    }

    const OPENAI: &str = "https://api.openai.com/v1";
    const DEEPSEEK: &str = "https://api.deepseek.com/v1";

    #[test]
    fn a_key_goes_only_to_its_own_host() {
        let k = key("sk-1", OPENAI);
        let to = |url: &str| sent(main_config(&llm(url), Some(&k)));
        assert_eq!(to(" https://api.openai.com/v1 ").as_deref(), Some("sk-1"));
        assert_eq!(to("https://API.openai.com/other").as_deref(), Some("sk-1"));
        for other in [
            DEEPSEEK,
            "https://api.openai.com.evil.example/v1",
            "https://api.openai.com@evil.example/v1",
            "https://api.openai.com:8443/v1",
            "http://localhost:11434/v1",
            "not a url",
            "",
        ] {
            assert_eq!(to(other), None, "{other}");
        }
        // Not a host at all doesn't match another non-host.
        assert_eq!(sent(main_config(&llm(""), Some(&key("sk-1", "")))), None);
        let unknown = ApiKey::new(SecretString::from("sk-1"), None);
        assert_eq!(sent(main_config(&llm(OPENAI), Some(&unknown))), None);
        // A keyless endpoint gets none, even on the key's host.
        let mut keyless = llm(OPENAI);
        keyless.keyless = true;
        assert_eq!(sent(main_config(&keyless, Some(&k))), None);
        assert_eq!(sent(decision_config(&keyless, Some(&k), Some(&k))), None);
    }

    #[test]
    fn a_key_without_a_host_is_for_the_saved_endpoint() {
        let old = || ApiKey::new(SecretString::from("sk-1"), None);
        assert_eq!(old().or_for(&llm(OPENAI)).host(), Some("api.openai.com"));
        assert_eq!(
            key("k", DEEPSEEK).or_for(&llm(OPENAI)).host(),
            Some("api.deepseek.com")
        );
        let mut keyless = llm("http://localhost:11434/v1");
        keyless.keyless = true;
        assert_eq!(old().or_for(&keyless).host(), None);
        assert_eq!(old().or_for(&llm("")).host(), None);
    }

    #[test]
    fn the_decision_model_uses_its_own_key_or_borrows_the_main_one() {
        let (main, own) = (key("sk-1", OPENAI), key("ds-2", DEEPSEEK));
        let to = |url: &str, own| sent(decision_config(&llm(url), Some(&main), own));
        assert_eq!(to(DEEPSEEK, Some(&own)).as_deref(), Some("ds-2"));
        assert_eq!(to(OPENAI, None).as_deref(), Some("sk-1"));
        // Its own key doesn't follow it to another host.
        assert_eq!(to(OPENAI, Some(&own)).as_deref(), Some("sk-1"));
        assert_eq!(to("https://other.example/v1", Some(&own)), None);
        assert_eq!(to(DEEPSEEK, None), None);
    }

    #[test]
    fn check_says_what_is_missing() {
        let locked = |h: &str| SavedKey::Locked {
            host: Some(h.into()),
        };
        let open = |h: &str| SavedKey::Unlocked {
            host: Some(h.into()),
        };
        let none = SavedKey::None;
        let l = llm(OPENAI);
        assert_eq!(check(&l, &[&none]), Ok(()));
        assert!(!has_key(&l, &[&none]));
        assert_eq!(check(&l, &[&open("api.openai.com")]), Ok(()));
        let here = locked("api.openai.com");
        assert_eq!(check(&l, &[&here]), Err(KeyProblem::Locked));
        assert!(has_key(&l, &[&here]));
        // Unlocking wouldn't help with another host's key.
        let there = locked("api.deepseek.com");
        let other = check(&l, &[&there]).unwrap_err();
        assert_eq!(
            other,
            KeyProblem::OtherHost(Some("api.deepseek.com".into()))
        );
        assert!(!has_key(&l, &[&there]));
        assert_eq!(
            other.to_string(),
            "The saved API key isn't for this address (it is for api.deepseek.com). \
             Save a key for it."
        );
        // The first that fits decides; an old file's host may fit.
        assert_eq!(check(&l, &[&there, &open("api.openai.com")]), Ok(()));
        let old = SavedKey::Locked { host: None };
        assert_eq!(check(&l, &[&old]), Err(KeyProblem::Locked));
        // A local or keyless endpoint needs none.
        assert_eq!(check(&llm("http://localhost:1/v1"), &[&there]), Ok(()));
    }
}
