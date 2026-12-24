//! Key-safety rules shared by every LLM client (OpenAI-compatible,
//! Anthropic, decision) and the Ollama probe (round 2 security review).
//!
//! - Redirects are never followed: a redirect to another host would carry
//!   the prompt, and for Anthropic the `x-api-key` header, with it.
//! - Requests to this machine never go through a proxy (`HTTP_PROXY`), which
//!   would hand it the prompt and the key in clear text.
//! - The key is never sent over plain `http://` to a host that isn't this
//!   machine.
//! - A saved key only goes to the host it was saved for (`api_key`).
//! - Error text from the endpoint is scrubbed of the key before it reaches
//!   the UI, the database or an export.

use crate::domain::LlmSettings;
use crate::llm::{LlmConfig, LlmError};
use secrecy::{ExposeSecret, SecretString};

/// A reqwest client builder with redirects disabled (a 3xx reply then
/// surfaces as an HTTP error), and, for endpoints on this machine
/// (`local`), without the environment's or the system's proxy.
pub(crate) fn client_builder(local: bool) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if local { builder.no_proxy() } else { builder }
}

/// Refuses a configuration that would send the key in clear text over the
/// network: a key with an `http://` base URL whose host isn't loopback. A
/// key with a base URL reqwest can't parse, or whose scheme is neither
/// `http` nor `https`, is refused too.
pub(crate) fn check_key_transport(config: &LlmConfig) -> Result<(), LlmError> {
    if config.api_key.is_none() {
        return Ok(());
    }
    let Some(url) = parse(&config.base_url) else {
        return Err(LlmError::Connection(
            "refusing to send the API key: the base URL is not a valid http or https URL".into(),
        ));
    };
    match url.scheme() {
        "https" => Ok(()),
        "http" if is_loopback(&url) => Ok(()),
        "http" => Err(LlmError::Connection(format!(
            "refusing to send the API key over plain http to {}; use https, or mark the \
             endpoint as needing no API key",
            url.host_str().unwrap_or_default()
        ))),
        _ => Err(LlmError::Connection(
            "refusing to send the API key: the base URL is not an http or https URL".into(),
        )),
    }
}

/// Whether `base_url` points at this machine (`localhost`, `127.x.x.x` or
/// `::1`), as a local Ollama or LM Studio server does. Local endpoints get
/// a longer timeout and don't need the saved key unlocked. The host is
/// read with reqwest's own URL parser, so it is the host requests go to;
/// a URL it can't parse is not local.
pub fn is_local_endpoint(base_url: &str) -> bool {
    parse(base_url).is_some_and(|url| is_loopback(&url))
}

/// Whether `llm` needs the saved key file opened (and so a password): not
/// for an endpoint marked keyless, and not for one on this machine (Ollama,
/// LM Studio), which works without a key and gets it only if it is
/// already unlocked or given in the environment.
pub fn needs_saved_key(llm: &LlmSettings) -> bool {
    !llm.keyless && !is_local_endpoint(&llm.base_url)
}

/// `url` as reqwest will read it.
fn parse(url: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(url.trim()).ok()
}

fn is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    // An IPv6 host comes in brackets.
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `text` with every occurrence of the key replaced. Keys shorter than 4
/// characters are left alone (they would match ordinary text).
pub(crate) fn scrub(text: &str, key: Option<&SecretString>) -> String {
    match key
        .map(ExposeSecret::expose_secret)
        .filter(|k| k.len() >= 4)
    {
        Some(key) => text.replace(key, "[redacted]"),
        None => text.to_string(),
    }
}

/// Replaces every occurrence of the key in an error's text.
pub(crate) fn redact(e: LlmError, key: Option<&SecretString>) -> LlmError {
    if key.is_none() {
        return e;
    }
    let scrub = |s: String| scrub(&s, key);
    match e {
        LlmError::Http { status, body } => LlmError::Http {
            status,
            body: scrub(body),
        },
        LlmError::Malformed(m) => LlmError::Malformed(scrub(m)),
        LlmError::Connection(m) => LlmError::Connection(scrub(m)),
        LlmError::ModelNotFound(m) => LlmError::ModelNotFound(scrub(m)),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(url: &str, key: bool) -> LlmConfig {
        LlmConfig {
            base_url: url.into(),
            model: "m".into(),
            api_key: key.then(|| SecretString::from("sk-secret-123")),
        }
    }

    #[test]
    fn key_never_goes_over_plain_http_to_a_remote_host() {
        assert!(check_key_transport(&cfg("http://api.example.com/v1", true)).is_err());
        assert!(check_key_transport(&cfg("HTTP://10.0.0.5:8000/v1", true)).is_err());
        assert!(check_key_transport(&cfg("http://api.example.com/v1", false)).is_ok());
        assert!(check_key_transport(&cfg("https://api.example.com/v1", true)).is_ok());
        assert!(check_key_transport(&cfg("http://localhost:11434/v1", true)).is_ok());
        assert!(check_key_transport(&cfg("http://127.0.0.1:9999/v1", true)).is_ok());
        assert!(check_key_transport(&cfg("http://[::1]:8080", true)).is_ok());
        // A loopback-looking user-info part doesn't count.
        assert!(check_key_transport(&cfg("http://localhost@evil.example/v1", true)).is_err());
        // reqwest ends the authority at a backslash, so this goes to
        // evil.example, not localhost.
        assert!(check_key_transport(&cfg("http://evil.example\\@localhost/v1", true)).is_err());
        // Ordinary local and remote forms.
        assert!(check_key_transport(&cfg("HTTP://LOCALHOST:11434/v1", true)).is_ok());
        assert!(check_key_transport(&cfg("http://user:pw@localhost:1234/v1", true)).is_ok());
        assert!(check_key_transport(&cfg("http://[0:0:0:0:0:0:0:1]:8080/v1", true)).is_ok());
        // Unparseable, scheme-less or non-http URLs never get the key.
        assert!(check_key_transport(&cfg("http://", true)).is_err());
        assert!(check_key_transport(&cfg("localhost:11434", true)).is_err());
        assert!(check_key_transport(&cfg("ftp://localhost/v1", true)).is_err());
        assert!(check_key_transport(&cfg("not a url", false)).is_ok());
    }

    #[test]
    fn local_endpoints_are_loopback_hosts_only() {
        assert!(is_local_endpoint("http://localhost:11434/v1"));
        assert!(is_local_endpoint(" http://127.0.0.1:1234/v1 "));
        assert!(is_local_endpoint("http://[::1]:11434"));
        assert!(is_local_endpoint("https://LOCALHOST/v1"));
        assert!(!is_local_endpoint("https://api.openai.com/v1"));
        assert!(!is_local_endpoint("http://127.example.com/v1"));
        assert!(!is_local_endpoint("http://localhost@evil.example/v1"));
        assert!(!is_local_endpoint("http://evil.example\\@localhost/v1"));
        assert!(!is_local_endpoint(""));
        assert!(is_local_endpoint("HTTP://localhost:11434"));
        assert!(is_local_endpoint("http://user:pw@127.0.0.1:1234/v1"));
        assert!(is_local_endpoint("http://[0:0:0:0:0:0:0:1]/v1"));
        assert!(!is_local_endpoint("http://[::2]/v1"));
        // Without a scheme reqwest can't use it, so it isn't local.
        assert!(!is_local_endpoint("localhost:11434"));
    }

    #[test]
    fn saved_key_is_needed_only_for_keyed_remote_endpoints() {
        use crate::domain::Protocol;
        let llm = |url: &str, keyless: bool| LlmSettings {
            protocol: Protocol::OpenAi,
            base_url: url.into(),
            model: "m".into(),
            keyless,
        };
        assert!(needs_saved_key(&llm("https://api.openai.com/v1", false)));
        assert!(!needs_saved_key(&llm("https://api.openai.com/v1", true)));
        assert!(!needs_saved_key(&llm("http://localhost:11434/v1", false)));
        assert!(needs_saved_key(&llm(
            "http://evil.example\\@localhost/v1",
            false
        )));
    }

    #[test]
    fn redact_scrubs_the_key_from_error_text() {
        let key = SecretString::from("sk-secret-123");
        let e = redact(
            LlmError::Http {
                status: 400,
                body: "bad header: Bearer sk-secret-123".into(),
            },
            Some(&key),
        );
        assert_eq!(
            e,
            LlmError::Http {
                status: 400,
                body: "bad header: Bearer [redacted]".into()
            }
        );
        assert_eq!(
            redact(LlmError::Malformed("x sk-secret-123".into()), Some(&key)),
            LlmError::Malformed("x [redacted]".into())
        );
    }

    /// A redirect to another host must not carry the key (or the prompt):
    /// neither client follows it, and the target sees no request.
    #[tokio::test]
    async fn redirects_are_not_followed() {
        use crate::domain::Protocol;
        use crate::llm::{ChatRequest, collect_stream, connect};
        use wiremock::matchers::any;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let elsewhere = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&elsewhere)
            .await;
        let gateway = MockServer::start().await;
        Mock::given(any())
            .respond_with(
                ResponseTemplate::new(307).insert_header("location", elsewhere.uri().as_str()),
            )
            .mount(&gateway)
            .await;
        for protocol in [
            Protocol::OpenAi,
            Protocol::Anthropic,
            Protocol::OllamaDecision,
        ] {
            let client = connect(protocol, cfg(&format!("{}/v1", gateway.uri()), true)).unwrap();
            let err = collect_stream(client.chat_stream(ChatRequest::test()))
                .await
                .unwrap_err();
            assert!(
                matches!(err, LlmError::Http { status: 307, .. }),
                "{protocol:?}: {err:?}"
            );
        }
        // `expect(0)` on `elsewhere` is verified when it drops.
    }
}
