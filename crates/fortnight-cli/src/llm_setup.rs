//! Choosing the endpoint and the API key (PLAN.md 3.3 and 7.1).
//!
//! Endpoint precedence: flags, then `FORTNIGHT_LLM_*` environment variables,
//! then the saved settings. Overriding the base URL (by flag or
//! environment) assumes the new endpoint needs a key unless `--keyless` or
//! `FORTNIGHT_LLM_KEYLESS` says otherwise. Key precedence:
//! `FORTNIGHT_LLM_API_KEY`, then the key file (password from
//! `--password-stdin` or a terminal prompt), otherwise no key. The key is
//! never printed, logged or saved.
//!
//! A saved key only goes to the host it was saved for
//! (`fortnight_core::api_key`): overriding the base URL with another host
//! needs a key from the environment, which is for the endpoint of this run.
//!
//! The saved decision model (`Settings::decision_llm`, recommended tasks
//! only) has its own optional key: `FORTNIGHT_DECISION_API_KEY`, then
//! `llm-key-decision`, opened with the same password in the same prompt.
//! Without one for its host it borrows the main key if that is. Only a run
//! that makes recommendations opens it.

use crate::args::LlmArgs;
use crate::error::{CliError, CliResult};
use fortnight_core::api_key::{self, ApiKey, host_of};
use fortnight_core::domain::{LlmSettings, Protocol};
use fortnight_core::fallback::{Endpoint, PlanRoute};
use fortnight_core::llm::{self, LlmError};
use fortnight_core::secure;
use fortnight_core::vault::{self, VaultError};
use secrecy::SecretString;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// The main endpoint, and the decision model for recommended tasks if one
/// is saved (`Settings::decision_llm`) and this run makes recommendations.
#[derive(Clone)]
pub struct LlmHandle {
    pub main: Endpoint,
    pub decision: Option<Endpoint>,
}

impl LlmHandle {
    /// Where a request of this kind goes: recommendations to the decision
    /// model (falling back to the main endpoint), everything else to the
    /// main endpoint.
    pub fn route(&self, kind: fortnight_core::domain::ReportKind) -> PlanRoute {
        let decision = match kind {
            fortnight_core::domain::ReportKind::Plan => self.decision.clone(),
            fortnight_core::domain::ReportKind::Summary => None,
        };
        PlanRoute::new(self.main.clone(), decision)
    }
}

const NOT_CONFIGURED: &str = "no LLM endpoint is configured. Set it in the app's Settings, with \
     FORTNIGHT_LLM_BASE_URL and FORTNIGHT_LLM_MODEL, or with --base-url and --model.";

/// Whether an environment flag's value means yes.
fn truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Saved settings, then the environment (`var`), then the flags. A base
/// URL from the environment or a flag is a different endpoint, so the
/// saved `keyless` doesn't carry over; `--keyless` or
/// `FORTNIGHT_LLM_KEYLESS` marks the result keyless. A protocol other than
/// `openai` or `anthropic` in `FORTNIGHT_LLM_PROTOCOL` is a usage error.
pub fn effective_settings(
    saved: &LlmSettings,
    var: impl Fn(&str) -> Option<String>,
    flags: &LlmArgs,
) -> CliResult<LlmSettings> {
    let get = |name: &str| var(name).filter(|v| !v.trim().is_empty());
    if let Some(p) = get("FORTNIGHT_LLM_PROTOCOL") {
        crate::args::parse_protocol(&p)
            .map_err(|e| CliError::usage(format!("FORTNIGHT_LLM_PROTOCOL: {e}")))?;
    }
    let mut out = llm::with_overrides(saved, &var);
    if let Some(p) = flags.protocol {
        out.protocol = p;
    }
    if let Some(url) = flags.base_url.as_deref().filter(|v| !v.trim().is_empty()) {
        out.base_url = url.trim().to_string();
    }
    // A different endpoint is assumed to need a key; naming the saved one
    // again keeps its setting.
    if out.base_url.trim() != saved.base_url.trim() {
        out.keyless = false;
    }
    if let Some(model) = flags.model.as_deref().filter(|v| !v.trim().is_empty()) {
        out.model = model.trim().to_string();
    }
    if flags.keyless || get("FORTNIGHT_LLM_KEYLESS").is_some_and(|v| truthy(&v)) {
        out.keyless = true;
    }
    Ok(out)
}

/// The key files a run opens, each with the saved endpoint its key is for
/// if the file doesn't say (`ApiKey::or_for`).
#[derive(Debug, Clone, Default)]
pub struct KeyFiles {
    pub main: Option<(PathBuf, LlmSettings)>,
    pub decision: Option<(PathBuf, LlmSettings)>,
}

/// The keys of a run: the environment's (`env`: main, decision), or else
/// those in `files`, opened with one password, asked for once: one line of
/// `stdin` when `password_stdin` is set, otherwise whatever `prompt` returns
/// (the terminal prompt in the real program). Both files share that password
/// (the app keeps them so). It fails if the main key file doesn't open, or
/// if only the decision key file was needed and it doesn't open. A decision
/// key file that doesn't open beside a main one that does is left out.
pub fn resolve_keys(
    files: KeyFiles,
    env: (Option<ApiKey>, Option<ApiKey>),
    password_stdin: bool,
    stdin: &mut dyn BufRead,
    prompt: &mut dyn FnMut() -> std::io::Result<String>,
) -> CliResult<(Option<ApiKey>, Option<ApiKey>)> {
    let (env_main, env_decision) = env;
    let main = files.main.filter(|_| env_main.is_none());
    let decision = files.decision.filter(|_| env_decision.is_none());
    if main.is_none() && decision.is_none() {
        return Ok((env_main, env_decision));
    }
    let password = read_password(password_stdin, stdin, prompt)?;
    let open = |file: Option<(PathBuf, LlmSettings)>| {
        file.map(|(path, saved)| vault::unlock(&path, &password).map(|key| key.or_for(&saved)))
            .transpose()
    };
    let unlock_error = |e: VaultError| match e {
        VaultError::WrongPassword => CliError::failure("wrong password"),
        e => CliError::failure(e.to_string()),
    };
    match (open(main), open(decision)) {
        (Err(e), _) | (Ok(None), Err(e)) => Err(unlock_error(e)),
        (Ok(main), decision) => Ok((env_main.or(main), env_decision.or(decision.ok().flatten()))),
    }
}

/// The key file at `path` and the host its key is for, from the file or,
/// failing that, `saved`. `None` if there is no file.
fn key_file(
    path: PathBuf,
    saved: &LlmSettings,
) -> Option<((PathBuf, LlmSettings), Option<String>)> {
    if !path.exists() {
        return None;
    }
    let host =
        vault::host(&path).or_else(|| (!saved.keyless).then(|| host_of(&saved.base_url)).flatten());
    Some(((path, saved.clone()), host))
}

/// Which key files to open so that `llm` (the main endpoint of this run)
/// and `decision` have their keys. `saved` is the main endpoint in the
/// settings. `has_env_key`: the main key comes from the environment.
///
/// The saved main key isn't used when the run names another host (its flags
/// or the environment). One that isn't for the saved endpoint either is an
/// error, before any password is asked for.
fn key_files(
    data_dir: &Path,
    saved: &LlmSettings,
    llm: &LlmSettings,
    decision: &LlmSettings,
    has_env_key: bool,
) -> CliResult<KeyFiles> {
    let main = key_file(vault::key_path(data_dir), saved);
    let own = key_file(vault::decision_key_path(data_dir), decision);
    let is_for = |host: &Option<String>, llm: &LlmSettings| {
        host.is_some() && *host == host_of(&llm.base_url)
    };
    // A keyless or local endpoint (Ollama, LM Studio) needs no key: its
    // file isn't opened, so there is no password prompt. The environment
    // keys still apply to a local one, for a local proxy.
    let named_another_host = host_of(&llm.base_url) != host_of(&saved.base_url);
    let main_needed = secure::needs_saved_key(llm)
        && !has_env_key
        && (!named_another_host || main.as_ref().is_some_and(|(_, host)| is_for(host, llm)));
    if main_needed
        && let Some((_, host)) = &main
        && !is_for(host, llm)
    {
        let sent_to = host_of(&llm.base_url).unwrap_or_else(|| llm.base_url.clone());
        return Err(CliError::failure(format!(
            "the saved API key is for {}, not {sent_to}. Pass this endpoint's key in \
             FORTNIGHT_LLM_API_KEY, or use --keyless if it does not need a key.",
            host.as_deref().unwrap_or("another endpoint"),
        )));
    }
    let decision_needed = decision.is_configured() && secure::needs_saved_key(decision);
    let own = own.filter(|(_, host)| decision_needed && is_for(host, decision));
    let borrowed = decision_needed
        && own.is_none()
        && !has_env_key
        && main
            .as_ref()
            .is_some_and(|(_, host)| is_for(host, decision));
    Ok(KeyFiles {
        main: main
            .filter(|_| main_needed || borrowed)
            .map(|(file, _)| file),
        decision: own.map(|(file, _)| file),
    })
}

/// One line of `stdin` with `password_stdin`, otherwise `prompt`'s answer.
/// The plain-text buffers are wiped when dropped.
fn read_password(
    password_stdin: bool,
    stdin: &mut dyn BufRead,
    prompt: &mut dyn FnMut() -> std::io::Result<String>,
) -> CliResult<SecretString> {
    let line = if password_stdin {
        // Room up front, so reading rarely regrows (and leaves a copy).
        let mut line = Zeroizing::new(String::with_capacity(256));
        stdin.read_line(&mut line)?;
        // Only the line ending goes; a password may end in a space.
        while line.ends_with(['\n', '\r']) {
            line.pop();
        }
        line
    } else {
        Zeroizing::new(prompt().map_err(|e| {
            CliError::failure(format!(
                "cannot read the key password: {e}. Use --password-stdin or set FORTNIGHT_LLM_API_KEY."
            ))
        })?)
    };
    Ok(SecretString::from(line.as_str()))
}

/// `connect`'s error as a CLI error: "not configured" is a usage error
/// (exit 2); anything else (such as refusing to send a key over plain
/// http) is a failure with its own message.
fn connect_error(e: LlmError) -> CliError {
    match e {
        LlmError::NotConfigured => CliError::not_configured(NOT_CONFIGURED),
        e => CliError::failure(e.to_string()),
    }
}

/// The client for these settings, with this key if it is for their host.
/// Not configured is a usage error (exit 2), any other problem a failure
/// (exit 1).
pub fn build_client(llm: &LlmSettings, key: Option<&ApiKey>) -> CliResult<LlmHandle> {
    let config = api_key::main_config(llm, key);
    let host = config.endpoint_host();
    let client = llm::connect(llm.protocol, config).map_err(connect_error)?;
    Ok(LlmHandle {
        main: Endpoint { client, host },
        decision: None,
    })
}

/// Adds the saved decision model to `handle`, unless it isn't configured
/// or can't be built. It uses whichever key is for its host
/// (`api_key::decision_config`).
pub fn with_decision(
    mut handle: LlmHandle,
    decision: &LlmSettings,
    main_key: Option<&ApiKey>,
    decision_key: Option<&ApiKey>,
) -> LlmHandle {
    if decision.is_configured() {
        let config = api_key::decision_config(decision, main_key, decision_key);
        let host = config.endpoint_host();
        handle.decision = llm::connect(decision.protocol, config)
            .ok()
            .map(|client| Endpoint { client, host });
    }
    handle
}

/// What the process gives `connect_with`: the environment and the ways to
/// ask for the key password.
pub struct Process<'a> {
    /// Reads an environment variable.
    pub var: &'a dyn Fn(&str) -> Option<String>,
    /// `FORTNIGHT_LLM_API_KEY` and `FORTNIGHT_DECISION_API_KEY`.
    pub keys: (Option<SecretString>, Option<SecretString>),
    pub stdin: &'a mut dyn BufRead,
    pub prompt: &'a mut dyn FnMut() -> std::io::Result<String>,
}

/// Everything from settings to client. Checks the endpoint is configured
/// before asking for a password. The saved decision model is used only when
/// `uses_decision` (the run makes recommendations), and not when the flags
/// name an endpoint (then that endpoint does everything); otherwise its key
/// file isn't opened.
pub fn connect_with(
    saved: &LlmSettings,
    decision: &LlmSettings,
    flags: &LlmArgs,
    data_dir: &Path,
    uses_decision: bool,
    process: Process<'_>,
) -> CliResult<LlmHandle> {
    let get = |name: &str| (process.var)(name).filter(|v| !v.trim().is_empty());
    let endpoint_overridden = flags.protocol.is_some()
        || flags.base_url.is_some()
        || flags.model.is_some()
        || get("FORTNIGHT_LLM_PROTOCOL").is_some()
        || get("FORTNIGHT_LLM_BASE_URL").is_some()
        || get("FORTNIGHT_LLM_MODEL").is_some();
    let decision = if uses_decision && !endpoint_overridden {
        decision.clone()
    } else {
        LlmSettings::default()
    };
    let llm = effective_settings(saved, process.var, flags)?;
    if llm.protocol == Protocol::OllamaDecision {
        return Err(CliError::usage(
            "the main endpoint's protocol must be openai or anthropic",
        ));
    }
    if !llm.is_configured() {
        return Err(CliError::not_configured(NOT_CONFIGURED));
    }
    // An environment key is given for the endpoint of this run.
    let (env_main, env_decision) = process.keys;
    let env_main = env_main.map(|k| ApiKey::for_url(k, &llm.base_url));
    let env_decision = env_decision.map(|k| ApiKey::for_url(k, &decision.base_url));
    let files = key_files(data_dir, saved, &llm, &decision, env_main.is_some())?;
    let (main_key, decision_key) = resolve_keys(
        files,
        (env_main, env_decision),
        flags.password_stdin,
        process.stdin,
        process.prompt,
    )?;
    let handle = build_client(&llm, main_key.as_ref())?;
    Ok(with_decision(
        handle,
        &decision,
        main_key.as_ref(),
        decision_key.as_ref(),
    ))
}

/// `connect_with` for the real program: the process environment, standard
/// input and a terminal prompt.
pub fn connect_from_settings(
    saved: &LlmSettings,
    decision: &LlmSettings,
    flags: &LlmArgs,
    data_dir: &Path,
    uses_decision: bool,
) -> CliResult<LlmHandle> {
    let stdin = std::io::stdin();
    connect_with(
        saved,
        decision,
        flags,
        data_dir,
        uses_decision,
        Process {
            var: &|n| std::env::var(n).ok(),
            keys: (llm::env_api_key(), llm::env_decision_api_key()),
            stdin: &mut stdin.lock(),
            prompt: &mut || rpassword::prompt_password("API key password: "),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fortnight_core::domain::Protocol;
    use secrecy::ExposeSecret;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "fortnight-cli-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn secret(s: &str) -> SecretString {
        SecretString::from(s.to_string())
    }

    fn no_prompt() -> impl FnMut() -> std::io::Result<String> {
        || panic!("must not prompt")
    }

    const MAIN: &str = "https://api.example.com/v1";
    const DECISION: &str = "https://decide.example.com/v1";

    /// A key for the endpoint at `url`.
    fn key(s: &str, url: &str) -> ApiKey {
        ApiKey::for_url(secret(s), url)
    }

    fn exposed(k: Option<ApiKey>) -> Option<String> {
        k.map(|k| k.secret().expose_secret().to_string())
    }

    /// The key files in `dir` that a run needing the `main` and/or the
    /// `decision` key opens.
    fn files(dir: &Path, main: bool, decision: bool) -> KeyFiles {
        let file = |needed: bool, path: PathBuf, url| {
            (needed && path.exists()).then(|| (path, settings(url, false)))
        };
        KeyFiles {
            main: file(main, vault::key_path(dir), MAIN),
            decision: file(decision, vault::decision_key_path(dir), DECISION),
        }
    }

    /// `resolve_keys` for the main key only.
    fn resolve_key(
        data_dir: &Path,
        env_key: Option<ApiKey>,
        password_stdin: bool,
        stdin: &mut dyn BufRead,
        prompt: &mut dyn FnMut() -> std::io::Result<String>,
    ) -> CliResult<Option<ApiKey>> {
        let (key, _) = resolve_keys(
            files(data_dir, true, false),
            (env_key, None),
            password_stdin,
            stdin,
            prompt,
        )?;
        Ok(key)
    }

    #[test]
    fn flags_beat_env_beat_saved() {
        let saved = LlmSettings {
            protocol: Protocol::OpenAi,
            base_url: "http://saved/v1".into(),
            model: "saved".into(),
            keyless: false,
        };
        let env = |name: &str| match name {
            "FORTNIGHT_LLM_BASE_URL" => Some("http://env/v1".to_string()),
            "FORTNIGHT_LLM_MODEL" => Some("env-model".to_string()),
            _ => None,
        };
        let none = LlmArgs::default();
        let got = effective_settings(&saved, env, &none).unwrap();
        assert_eq!(got.base_url, "http://env/v1");
        assert_eq!(got.model, "env-model");
        assert_eq!(got.protocol, Protocol::OpenAi);

        let flags = LlmArgs {
            protocol: Some(Protocol::Anthropic),
            model: Some("flag-model".into()),
            ..LlmArgs::default()
        };
        let got = effective_settings(&saved, env, &flags).unwrap();
        assert_eq!(got.protocol, Protocol::Anthropic);
        assert_eq!(got.base_url, "http://env/v1");
        assert_eq!(got.model, "flag-model");
    }

    #[test]
    fn env_key_beats_the_key_file_and_never_prompts() {
        let dir = temp_dir("envkey");
        std::fs::write(vault::key_path(&dir), b"not even a real key file").unwrap();
        let got = resolve_key(
            &dir,
            Some(key("sk-env", MAIN)),
            true,
            &mut std::io::Cursor::new(b"ignored\n".to_vec()),
            &mut no_prompt(),
        )
        .unwrap();
        assert_eq!(exposed(got).as_deref(), Some("sk-env"));
    }

    #[test]
    fn no_key_file_means_no_key_and_no_prompt() {
        let dir = temp_dir("nokey");
        let got = resolve_key(
            &dir,
            None,
            false,
            &mut std::io::Cursor::new(Vec::new()),
            &mut no_prompt(),
        )
        .unwrap();
        assert!(got.is_none());
    }

    #[test]
    fn password_stdin_unlocks_the_key_file() {
        let dir = temp_dir("stdin");
        vault::save(
            &vault::key_path(&dir),
            &key("sk-from-file", MAIN),
            &secret("correct horse"),
        )
        .unwrap();
        let got = resolve_key(
            &dir,
            None,
            true,
            &mut std::io::Cursor::new(b"correct horse\r\nsecond line\n".to_vec()),
            &mut no_prompt(),
        )
        .unwrap();
        assert_eq!(exposed(got).as_deref(), Some("sk-from-file"));

        let err = resolve_key(
            &dir,
            None,
            true,
            &mut std::io::Cursor::new(b"wrong password\n".to_vec()),
            &mut no_prompt(),
        )
        .unwrap_err();
        assert_eq!(err.code, 1);
        assert!(err.message.contains("wrong password"));
    }

    #[test]
    fn prompt_is_used_without_password_stdin() {
        let dir = temp_dir("prompt");
        vault::save(
            &vault::key_path(&dir),
            &key("sk-p", MAIN),
            &secret("hunter2hunter2"),
        )
        .unwrap();
        let mut asked = 0;
        let got = resolve_key(
            &dir,
            None,
            false,
            &mut std::io::Cursor::new(Vec::new()),
            &mut || {
                asked += 1;
                Ok("hunter2hunter2".to_string())
            },
        )
        .unwrap();
        assert_eq!(exposed(got).as_deref(), Some("sk-p"));
        assert_eq!(asked, 1);

        let err = resolve_key(
            &dir,
            None,
            false,
            &mut std::io::Cursor::new(Vec::new()),
            &mut || Err(std::io::Error::other("no tty")),
        )
        .unwrap_err();
        assert!(err.message.contains("--password-stdin"));
    }

    #[test]
    fn one_password_opens_both_key_files() {
        let dir = temp_dir("both-keys");
        let pw = secret("correct horse");
        vault::save(&vault::key_path(&dir), &key("sk-main", MAIN), &pw).unwrap();
        vault::save(
            &vault::decision_key_path(&dir),
            &key("sk-dec", DECISION),
            &pw,
        )
        .unwrap();
        let mut prompts = 0;
        let (main, decision) = resolve_keys(
            files(&dir, true, true),
            (None, None),
            false,
            &mut &b""[..],
            &mut || {
                prompts += 1;
                Ok("correct horse".into())
            },
        )
        .unwrap();
        assert_eq!(prompts, 1);
        assert_eq!(exposed(main).as_deref(), Some("sk-main"));
        assert_eq!(exposed(decision).as_deref(), Some("sk-dec"));

        // A local main endpoint: only the decision key is opened.
        let (main, decision) = resolve_keys(
            files(&dir, false, true),
            (None, None),
            true,
            &mut &b"correct horse\n"[..],
            &mut no_prompt(),
        )
        .unwrap();
        assert!(main.is_none());
        assert_eq!(exposed(decision).as_deref(), Some("sk-dec"));

        // Environment keys win and need no password.
        let (main, decision) = resolve_keys(
            files(&dir, true, true),
            (Some(key("env-main", MAIN)), Some(key("env-dec", DECISION))),
            false,
            &mut &b""[..],
            &mut no_prompt(),
        )
        .unwrap();
        assert_eq!(exposed(main).as_deref(), Some("env-main"));
        assert_eq!(exposed(decision).as_deref(), Some("env-dec"));

        let err = resolve_keys(
            files(&dir, true, true),
            (None, None),
            true,
            &mut &b"wrong password\n"[..],
            &mut no_prompt(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("wrong password"), "{err}");
    }

    #[test]
    fn keyless_endpoint_never_gets_the_key() {
        let lan = |keyless| LlmSettings {
            protocol: Protocol::OpenAi,
            base_url: "http://192.168.1.20:11434/v1".into(),
            model: "llama3.2".into(),
            keyless,
        };
        let k = key("sk-1", "http://192.168.1.20:11434/v1");
        // With the key, plain http to another machine is refused...
        assert!(build_client(&lan(false), Some(&k)).is_err());
        // ...but a keyless endpoint drops the key and connects.
        assert!(build_client(&lan(true), Some(&k)).is_ok());
    }

    #[test]
    fn unconfigured_endpoint_is_a_usage_error() {
        let err = build_client(&LlmSettings::default(), None).err().unwrap();
        assert_eq!(err.code, 2);
        let ok = build_client(
            &LlmSettings {
                protocol: Protocol::OpenAi,
                base_url: "http://user:pw@localhost:11434/v1".into(),
                model: "m".into(),
                keyless: false,
            },
            None,
        )
        .ok()
        .unwrap();
        assert_eq!(ok.main.host.as_deref(), Some("localhost:11434"));
    }

    #[test]
    fn connect_from_settings_checks_config_before_prompting() {
        // No endpoint anywhere (flags empty; the env of the test process is
        // not set for these) -> exit 2 without touching stdin or the key.
        let saved = LlmSettings::default();
        if std::env::var("FORTNIGHT_LLM_BASE_URL").is_ok() {
            return; // a developer's own environment; nothing to check
        }
        let dir = temp_dir("cfg");
        let err = connect_from_settings(
            &saved,
            &LlmSettings::default(),
            &LlmArgs::default(),
            &dir,
            false,
        )
        .err()
        .unwrap();
        assert_eq!(err.code, 2);
        assert_eq!(err.kind, crate::error::ErrorKind::NotConfigured);
    }

    fn settings(base_url: &str, keyless: bool) -> LlmSettings {
        LlmSettings {
            protocol: Protocol::OpenAi,
            base_url: base_url.into(),
            model: "m".into(),
            keyless,
        }
    }

    /// `connect_with` with no environment and no environment keys; the
    /// password, if asked for, comes from `prompt`.
    fn connect(
        saved: &LlmSettings,
        decision: &LlmSettings,
        flags: &LlmArgs,
        dir: &Path,
        uses_decision: bool,
        prompt: &mut dyn FnMut() -> std::io::Result<String>,
    ) -> CliResult<LlmHandle> {
        connect_with(
            saved,
            decision,
            flags,
            dir,
            uses_decision,
            Process {
                var: &|_| None,
                keys: (None, None),
                stdin: &mut &b""[..],
                prompt,
            },
        )
    }

    #[test]
    fn summary_never_opens_the_decision_key() {
        // Main = keyless local endpoint; decision = remote with a key file.
        let dir = temp_dir("summary-no-decision");
        vault::save(
            &vault::decision_key_path(&dir),
            &key("sk-dec", DECISION),
            &secret("pw-pw-pw-pw"),
        )
        .unwrap();
        let main = settings("http://localhost:11434/v1", true);
        let decision = settings(DECISION, false);
        let flags = LlmArgs::default();
        // The summary asks for nothing and has no decision model.
        let h = connect(&main, &decision, &flags, &dir, false, &mut no_prompt()).unwrap();
        assert!(h.decision.is_none());
        // Recommendations open the decision key (one prompt).
        let mut asked = 0;
        let h = connect(&main, &decision, &flags, &dir, true, &mut || {
            asked += 1;
            Ok("pw-pw-pw-pw".into())
        })
        .unwrap();
        assert_eq!(asked, 1);
        assert_eq!(
            h.decision.unwrap().host.as_deref(),
            Some("decide.example.com")
        );
    }

    #[test]
    fn a_main_key_file_that_does_not_open_is_fatal() {
        let dir = temp_dir("main-fails");
        // The main file is corrupt; the decision file opens.
        std::fs::write(vault::key_path(&dir), b"not a key file").unwrap();
        let pw = secret("correct horse");
        vault::save(
            &vault::decision_key_path(&dir),
            &key("sk-dec", DECISION),
            &pw,
        )
        .unwrap();
        let err = resolve_keys(
            files(&dir, true, true),
            (None, None),
            true,
            &mut &b"correct horse\n"[..],
            &mut no_prompt(),
        )
        .unwrap_err();
        assert_eq!(err.code, 1);

        // A decision file that doesn't open beside a good main one is left
        // out (the decision model then borrows the main key on its host).
        let dir = temp_dir("decision-fails");
        vault::save(&vault::key_path(&dir), &key("sk-main", MAIN), &pw).unwrap();
        std::fs::write(vault::decision_key_path(&dir), b"not a key file").unwrap();
        let (main, decision) = resolve_keys(
            files(&dir, true, true),
            (None, None),
            true,
            &mut &b"correct horse\n"[..],
            &mut no_prompt(),
        )
        .unwrap();
        assert_eq!(exposed(main).as_deref(), Some("sk-main"));
        assert!(decision.is_none());
    }

    #[test]
    fn overriding_the_base_url_drops_the_saved_keyless() {
        // Saved: keyless Ollama. Override to a remote endpoint by flag or
        // by environment: it needs a key again.
        let saved = settings("http://localhost:11434/v1", true);
        let flags = LlmArgs {
            base_url: Some("https://api.openai.com/v1".into()),
            ..LlmArgs::default()
        };
        let got = effective_settings(&saved, |_| None, &flags).unwrap();
        assert!(!got.keyless);
        let env = |n: &str| {
            (n == "FORTNIGHT_LLM_BASE_URL").then(|| "https://api.openai.com/v1".to_string())
        };
        let got = effective_settings(&saved, env, &LlmArgs::default()).unwrap();
        assert!(!got.keyless);
        // Only the model changed: still the same keyless endpoint.
        let model_only = LlmArgs {
            model: Some("other".into()),
            ..LlmArgs::default()
        };
        assert!(
            effective_settings(&saved, |_| None, &model_only)
                .unwrap()
                .keyless
        );
        // Naming the saved URL again (as a cron script might) keeps it.
        let same = |n: &str| {
            (n == "FORTNIGHT_LLM_BASE_URL").then(|| " http://localhost:11434/v1 ".to_string())
        };
        assert!(
            effective_settings(&saved, same, &LlmArgs::default())
                .unwrap()
                .keyless
        );
    }

    /// Overriding the endpoint with another host never sends it the saved
    /// key, nor asks for its password; the same host still gets it.
    #[test]
    fn a_saved_key_stays_with_its_host() {
        let dir = temp_dir("other-host");
        let pw = "pw-pw-pw-pw";
        vault::save(&vault::key_path(&dir), &key("sk", MAIN), &secret(pw)).unwrap();
        let saved = settings(MAIN, false);
        let none = LlmSettings::default();
        let to = |url: &str| LlmArgs {
            base_url: Some(url.into()),
            ..LlmArgs::default()
        };
        let other = to("https://other.example/v1");
        let h = connect(&saved, &none, &other, &dir, false, &mut no_prompt()).unwrap();
        assert_eq!(h.main.host.as_deref(), Some("other.example"));
        // Saved settings that moved to another host than the key's say so.
        let moved = settings("https://other.example/v1", false);
        let flags = LlmArgs::default();
        let err = connect(&moved, &none, &flags, &dir, false, &mut no_prompt())
            .err()
            .unwrap();
        assert_eq!(err.code, 1);
        assert!(
            err.message
                .contains("is for api.example.com, not other.example"),
            "{}",
            err.message
        );
        assert!(err.message.contains("FORTNIGHT_LLM_API_KEY"));
        // An environment key is for the endpoint of the run.
        let given = connect_with(
            &saved,
            &none,
            &other,
            &dir,
            false,
            Process {
                var: &|_| None,
                keys: (Some(secret("other-key")), None),
                stdin: &mut &b""[..],
                prompt: &mut no_prompt(),
            },
        );
        assert!(given.is_ok());
        let mut asked = 0;
        let same = to("https://api.example.com/v2");
        connect(&saved, &none, &same, &dir, false, &mut || {
            asked += 1;
            Ok(pw.into())
        })
        .unwrap();
        assert_eq!(asked, 1);
    }

    #[test]
    fn key_files_opens_only_what_the_endpoints_can_use() {
        let dir = temp_dir("key-files");
        let pw = secret("pw-pw-pw-pw");
        vault::save(&vault::key_path(&dir), &key("sk", MAIN), &pw).unwrap();
        let (main, local) = (
            settings(MAIN, false),
            settings("http://localhost:1/v1", true),
        );
        let opens = |llm: &LlmSettings, decision: &LlmSettings| {
            let f = key_files(&dir, llm, llm, decision, false).unwrap();
            (f.main.is_some(), f.decision.is_some())
        };
        let none = LlmSettings::default();
        assert_eq!(opens(&main, &none), (true, false));
        assert_eq!(opens(&local, &none), (false, false));
        // A local main endpoint, and recommendations from the main key's
        // host: it is borrowed.
        assert_eq!(opens(&local, &main), (true, false));
        assert_eq!(opens(&local, &settings(DECISION, false)), (false, false));
        // The decision model's own key, only for its own host.
        vault::save(&vault::decision_key_path(&dir), &key("d", DECISION), &pw).unwrap();
        assert_eq!(opens(&main, &settings(DECISION, false)), (true, true));
        assert_eq!(opens(&local, &main), (true, false));
    }

    #[test]
    fn keyless_flag_and_env_mark_the_override_keyless() {
        // Saved: remote with a key file. Override to a LAN box with
        // --keyless: no prompt, and it connects over plain http.
        let dir = temp_dir("keyless-flag");
        vault::save(
            &vault::key_path(&dir),
            &key("sk", MAIN),
            &secret("pw-pw-pw-pw"),
        )
        .unwrap();
        let saved = settings("https://api.example.com/v1", false);
        let lan = LlmArgs {
            base_url: Some("http://lan-box:11434/v1".into()),
            keyless: true,
            ..LlmArgs::default()
        };
        let none = LlmSettings::default();
        assert!(connect(&saved, &none, &lan, &dir, false, &mut no_prompt()).is_ok());

        let env = |n: &str| match n {
            "FORTNIGHT_LLM_BASE_URL" => Some("http://lan-box:11434/v1".to_string()),
            "FORTNIGHT_LLM_KEYLESS" => Some("1".to_string()),
            _ => None,
        };
        let got = effective_settings(&saved, env, &LlmArgs::default()).unwrap();
        assert!(got.keyless);
        let env_off = |n: &str| match n {
            "FORTNIGHT_LLM_KEYLESS" => Some("0".to_string()),
            _ => None,
        };
        let got = effective_settings(&saved, env_off, &LlmArgs::default()).unwrap();
        assert!(!got.keyless);
    }

    #[test]
    fn connect_errors_other_than_not_configured_are_failures() {
        // A key over plain http to another machine is refused: exit 1 with
        // the real reason, not "not configured".
        let dir = temp_dir("http-key");
        let saved = settings("http://10.0.0.5:8000/v1", false);
        let err = connect_with(
            &saved,
            &LlmSettings::default(),
            &LlmArgs::default(),
            &dir,
            false,
            Process {
                var: &|_| None,
                keys: (Some(secret("x")), None),
                stdin: &mut &b""[..],
                prompt: &mut no_prompt(),
            },
        )
        .err()
        .unwrap();
        assert_eq!(err.code, 1);
        assert_eq!(err.kind, crate::error::ErrorKind::Other);
        assert!(err.message.contains("plain http"), "{}", err.message);
    }

    #[test]
    fn the_decision_protocol_is_refused_for_the_main_endpoint() {
        let saved = settings("http://localhost:11434/v1", false);
        let env = |n: &str| (n == "FORTNIGHT_LLM_PROTOCOL").then(|| "decision".to_string());
        let err = effective_settings(&saved, env, &LlmArgs::default()).unwrap_err();
        assert_eq!(err.code, 2);
        assert!(
            err.message.contains("openai or anthropic"),
            "{}",
            err.message
        );
        let env = |n: &str| (n == "FORTNIGHT_LLM_PROTOCOL").then(|| "Anthropic".to_string());
        let got = effective_settings(&saved, env, &LlmArgs::default()).unwrap();
        assert_eq!(got.protocol, Protocol::Anthropic);
    }

    #[test]
    fn password_stdin_keeps_trailing_spaces() {
        let got = read_password(true, &mut &b"pass word \r\n"[..], &mut no_prompt()).unwrap();
        assert_eq!(got.expose_secret(), "pass word ");
    }

    #[test]
    fn env_endpoint_override_bypasses_saved_decision_model() {
        let dir = temp_dir("env-bypass-decision");
        let saved = settings("http://localhost:11434/v1", true);
        let decision = settings("https://decision.example/v1", false);
        vault::save(
            &vault::decision_key_path(&dir),
            &key("sk-dec", "https://decision.example/v1"),
            &secret("pw-pw-pw-pw"),
        )
        .unwrap();
        let h = connect_with(
            &saved,
            &decision,
            &LlmArgs::default(),
            &dir,
            true,
            Process {
                var: &|n| (n == "FORTNIGHT_LLM_MODEL").then(|| "override-model".to_string()),
                keys: (None, None),
                stdin: &mut &b""[..],
                prompt: &mut no_prompt(),
            },
        )
        .unwrap();
        assert!(h.decision.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
