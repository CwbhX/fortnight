//! The chain the app runs once the user unlocks: key file → unlock →
//! OpenAI-compatible client → request with `Authorization: Bearer <key>`.

use fortnight_core::api_key::{ApiKey, main_config};
use fortnight_core::domain::{LlmSettings, Protocol};
use fortnight_core::llm::{ChatRequest, LlmClient};
use fortnight_core::openai::OpenAiClient;
use fortnight_core::vault;
use secrecy::SecretString;
use serde_json::json;
use wiremock::matchers::{bearer_token, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A unique temp folder, removed on drop (also when the test panics).
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("fortnight-e2e-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn unlocked_key_is_sent_as_bearer_token() {
    let server = MockServer::start().await;
    let dir = TempDir::new();
    let file = vault::key_path(&dir.0);
    vault::save(
        &file,
        &ApiKey::for_url(SecretString::from("sk-test-key"), &server.uri()),
        &SecretString::from("correct horse".to_string()),
    )
    .unwrap();
    assert!(vault::unlock(&file, &SecretString::from("wrong pass".to_string())).is_err());
    let key = vault::unlock(&file, &SecretString::from("correct horse".to_string())).unwrap();
    drop(dir);

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(bearer_token("sk-test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "m",
            "choices": [{"finish_reason": "stop", "message": {"content": "OK"}}]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let llm = LlmSettings {
        protocol: Protocol::OpenAi,
        base_url: format!("{}/v1/", server.uri()),
        model: "m".into(),
        keyless: false,
    };
    let client = OpenAiClient::new(main_config(&llm, Some(&key))).unwrap();
    let reply = client.chat(ChatRequest::test()).await.unwrap();
    assert_eq!(reply.text, "OK");
}
