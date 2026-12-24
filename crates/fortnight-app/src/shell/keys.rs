//! The API keys: the main and the decision model's key in memory, whether
//! each key file exists and which host it is for, the LLM clients built from
//! them, and Lock and unlock (including saving and removing a key from
//! Settings). Which key an endpoint gets is `fortnight_core::api_key`'s
//! decision.

use super::settings_panel::load_models;
use crate::{Message, Ready};
use fortnight_app::views::settings::{self, KeyState};
use fortnight_core::api_key::{self, ApiKey, KeyProblem, SavedKey};
use fortnight_core::decision::DecisionClient;
use fortnight_core::domain::{LlmSettings, Protocol};
use fortnight_core::llm::{self, LlmClient};
use fortnight_core::vault::{self, VaultError};
use iced::Task;
use secrecy::SecretString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// One saved key.
#[derive(Default)]
struct Slot {
    /// There is a key file.
    exists: bool,
    /// The host the key file names, for when the key is locked.
    host: Option<String>,
    /// The key, while it is unlocked.
    key: Option<ApiKey>,
}

impl Slot {
    /// Locked, if the file `path` exists.
    fn open(path: &Path) -> Slot {
        Slot {
            exists: path.exists(),
            host: vault::host(path),
            key: None,
        }
    }

    /// The file exists and holds `key`.
    fn unlocked(key: ApiKey) -> Slot {
        Slot {
            exists: true,
            host: key.host().map(str::to_string),
            key: Some(key),
        }
    }

    fn saved(&self) -> SavedKey {
        let host = self.host.clone();
        match (self.exists, &self.key) {
            (false, _) => SavedKey::None,
            (true, None) => SavedKey::Locked { host },
            (true, Some(_)) => SavedKey::Unlocked { host },
        }
    }

    fn state(&self) -> KeyState {
        match self.saved() {
            SavedKey::None => KeyState::NoKey,
            SavedKey::Locked { .. } => KeyState::Locked,
            SavedKey::Unlocked { .. } => KeyState::Unlocked,
        }
    }
}

/// The saved keys.
#[derive(Default)]
pub(crate) struct Keys {
    main: Slot,
    /// The decision model's own key (`vault::decision_key_path`), under the
    /// same password: unlocked and locked together with `main`.
    decision: Slot,
}

impl Keys {
    /// Both keys locked, noting which key files exist in `dir`.
    pub(crate) fn open(dir: &Path) -> Keys {
        Keys {
            main: Slot::open(&vault::key_path(dir)),
            decision: Slot::open(&vault::decision_key_path(dir)),
        }
    }

    fn slot(&self, which: settings::Which) -> &Slot {
        match which {
            settings::Which::Main => &self.main,
            settings::Which::Decision => &self.decision,
        }
    }

    fn slot_mut(&mut self, which: settings::Which) -> &mut Slot {
        match which {
            settings::Which::Main => &mut self.main,
            settings::Which::Decision => &mut self.decision,
        }
    }

    /// The main endpoint `llm` can't be used with the saved key as it is.
    fn check_main(&self, llm: &LlmSettings) -> Result<(), KeyProblem> {
        api_key::check(llm, &[&self.main.saved()])
    }

    /// The decision endpoint `llm` can use neither its own key nor the main
    /// one as they are.
    fn check_decision(&self, llm: &LlmSettings) -> Result<(), KeyProblem> {
        api_key::check(llm, &[&self.decision.saved(), &self.main.saved()])
    }

    pub(super) fn client_for(
        &self,
        llm: &LlmSettings,
    ) -> Result<(Arc<dyn LlmClient>, Option<String>), String> {
        self.check_main(llm).map_err(|e| e.to_string())?;
        let config = api_key::main_config(llm, self.main.key.as_ref());
        let host = config.endpoint_host();
        let client = llm::connect(llm.protocol, config).map_err(|e| e.to_string())?;
        Ok((client, host))
    }

    /// The client for the decision model (`Settings::decision_llm`) with
    /// these fields, and its host.
    pub(super) fn decision_client_for(
        &self,
        llm: &LlmSettings,
    ) -> Result<(Arc<dyn LlmClient>, Option<String>), String> {
        self.check_decision(llm).map_err(|e| e.to_string())?;
        let config =
            api_key::decision_config(llm, self.main.key.as_ref(), self.decision.key.as_ref());
        let host = config.endpoint_host();
        let client = llm::connect(llm.protocol, config).map_err(|e| e.to_string())?;
        Ok((client, host))
    }

    pub(super) fn key_state(&self, which: settings::Which) -> KeyState {
        self.slot(which).state()
    }

    /// The host each saved key is for, if there is one and it is known.
    pub(super) fn hosts(&self) -> settings::PerBlock<Option<String>> {
        settings::PerBlock {
            main: self.main.host.clone(),
            decision: self.decision.host.clone(),
        }
    }

    /// Both keys together, for the top bar's lock: locked if either saved
    /// key is.
    pub(crate) fn any_key_state(&self) -> KeyState {
        match (self.main.state(), self.decision.state()) {
            (KeyState::NoKey, KeyState::NoKey) => KeyState::NoKey,
            (KeyState::Locked, _) | (_, KeyState::Locked) => KeyState::Locked,
            _ => KeyState::Unlocked,
        }
    }
}

impl Ready {
    /// Why the LLM can't be used right now, if it can't.
    pub(super) fn blocked(&self) -> Option<String> {
        if !self.settings.llm.is_configured() {
            Some("no endpoint is set up in Settings.".into())
        } else {
            match self.keys.check_main(&self.settings.llm) {
                Ok(()) => None,
                Err(KeyProblem::Locked) => Some("the API key is locked.".into()),
                Err(KeyProblem::OtherHost(_)) => {
                    Some("the saved API key isn't for the URL in Settings.".into())
                }
            }
        }
    }

    /// The saved recommendations model is an Ollama decision model.
    pub(crate) fn decision_active(&self) -> bool {
        let d = &self.settings.decision_llm;
        d.protocol == Protocol::OllamaDecision && d.is_configured()
    }

    /// The saved decision model's client, for priority suggestions.
    pub(super) fn decision_model(&self) -> Option<DecisionClient> {
        if !self.decision_active() {
            return None;
        }
        self.keys.check_decision(&self.settings.decision_llm).ok()?;
        let config = api_key::decision_config(
            &self.settings.decision_llm,
            self.keys.main.key.as_ref(),
            self.keys.decision.key.as_ref(),
        );
        // Suggestions are only worth having quickly.
        DecisionClient::new(config)
            .ok()
            .map(|c| c.with_timeout(Duration::from_secs(15)))
    }

    /// The client a Settings Test or Load models button asks for.
    pub(super) fn settings_client(
        &self,
        llm: &LlmSettings,
        which: settings::Which,
    ) -> Result<(Arc<dyn LlmClient>, Option<String>), String> {
        match which {
            settings::Which::Main => self.keys.client_for(llm),
            settings::Which::Decision => self.keys.decision_client_for(llm),
        }
    }

    /// Forgets the key and stops every request that holds a copy of it.
    /// Reports being generated are dropped (not stored); the schedule
    /// generates them again after the next unlock.
    pub(crate) fn lock(&mut self) {
        self.keys.main.key = None; // dropping the SecretString zeroizes it
        self.keys.decision.key = None;
        self.unlock_seq += 1;
        self.key_save_seq += 1;
        self.test_seq += 1;
        self.reports.abort_all();
        for handle in self.key_requests.drain(..) {
            handle.abort();
        }
        self.later_days.abort_all();
        self.suggest.cancel();
        self.abort_model_requests();
        self.testing = false;
        self.saving_key = false;
        self.key_message = None;
    }

    /// The `which` key's file, if there is one, and the saved endpoint it
    /// is for if it doesn't say (`vault::unlock_and_update`).
    fn key_file(&self, which: settings::Which) -> Option<(PathBuf, LlmSettings)> {
        let saved = match which {
            settings::Which::Main => &self.settings.llm,
            settings::Which::Decision => &self.settings.decision_llm,
        };
        self.keys
            .slot(which)
            .exists
            .then(|| (self.key_path(which), saved.clone()))
    }

    fn key_path(&self, which: settings::Which) -> PathBuf {
        match which {
            settings::Which::Main => vault::key_path(&self.data_dir),
            settings::Which::Decision => vault::decision_key_path(&self.data_dir),
        }
    }

    /// Opens both saved keys with `password`. Fails only if it opens
    /// neither.
    pub(crate) fn unlock(&mut self, password: SecretString) -> Task<Message> {
        self.unlock_seq += 1;
        let seq = self.unlock_seq;
        self.unlock_view.set_busy(true);
        let main = self.key_file(settings::Which::Main);
        let decision = self.key_file(settings::Which::Decision);
        blocking(
            move || match (open(main, &password), open(decision, &password)) {
                (Err(e), Err(_) | Ok(None)) | (Ok(None), Err(e)) => Err(e),
                (main, decision) => Ok((main.ok().flatten(), decision.ok().flatten())),
            },
            move |res| Message::Unlocked(seq, res),
        )
    }

    /// The unlock prompt's answer: the keys it opened, or why not.
    pub(crate) fn unlocked(
        &mut self,
        seq: u64,
        result: Result<(Option<ApiKey>, Option<ApiKey>), VaultError>,
    ) -> Task<Message> {
        // Ignore stale or cancelled unlock completions (after Cancel or Lock).
        if seq != self.unlock_seq || !self.unlocking {
            self.local = true;
            return Task::none();
        }
        match result {
            Ok((main, decision)) => {
                if let Some(key) = main {
                    self.keys.main = Slot::unlocked(key);
                }
                if let Some(key) = decision {
                    self.keys.decision = Slot::unlocked(key);
                }
                self.close_unlock();
                self.key_message = None;
                // What failed while locked out may work now.
                self.reset_backoff();
                return Task::batch([self.catch_up(), load_models()]);
            }
            Err(e) => self.unlock_view.set_error(e.to_string()),
        }
        self.catch_up()
    }

    /// A key `set_key` saved, or why it couldn't.
    pub(crate) fn key_saved(
        &mut self,
        seq: u64,
        result: Result<NewKey, VaultError>,
    ) -> Task<Message> {
        if seq != self.key_save_seq {
            // A save that raced with Lock or Remove must not leave its key
            // unlocked in memory, but its file is there now.
            if let Ok(saved) = result {
                let on_disk = Slot::open(&self.key_path(saved.which));
                *self.keys.slot_mut(saved.which) = on_disk;
            }
            return Task::none();
        }
        self.saving_key = false;
        match result {
            Ok(saved) => {
                let other = other(saved.which);
                *self.keys.slot_mut(saved.which) = Slot::unlocked(saved.key);
                // The password opened the other key too.
                if let Some(key) = saved.other {
                    *self.keys.slot_mut(other) = Slot::unlocked(key);
                }
                self.key_message = None;
                // A new key may fix what failed.
                self.reset_backoff();
                return Task::batch([self.catch_up(), load_models()]);
            }
            // Only the check against the other key can say this.
            Err(VaultError::WrongPassword) => {
                self.key_message = Some(
                    "That doesn't match the password for your other saved key. Both keys \
                     use the same password."
                        .into(),
                )
            }
            Err(e) => self.key_message = Some(e.to_string()),
        }
        self.catch_up()
    }

    /// Saves `api_key` as the `which` key under `password` (Settings).
    pub(super) fn set_key(
        &mut self,
        api_key: ApiKey,
        password: SecretString,
        which: settings::Which,
    ) -> Task<Message> {
        self.key_save_seq += 1;
        let seq = self.key_save_seq;
        self.saving_key = true;
        self.key_message = None;
        let path = self.key_path(which);
        let other = self.key_file(other(which));
        blocking(
            move || {
                // One password for both keys: it must open the
                // other one, if there is one.
                let other = open(other, &password)?;
                vault::save(&path, &api_key, &password)?;
                Ok(NewKey {
                    which,
                    key: api_key,
                    other,
                })
            },
            move |res| Message::KeySaved(seq, res),
        )
    }

    /// Removes the `which` key file and forgets the key (Settings).
    pub(super) fn remove_key(&mut self, which: settings::Which) -> Task<Message> {
        self.key_save_seq += 1;
        self.saving_key = false;
        match vault::remove(&self.key_path(which)) {
            Ok(()) => {
                *self.keys.slot_mut(which) = Slot::default();
                self.key_message = None;
                return load_models();
            }
            Err(e) => self.key_message = Some(e.to_string()),
        }
        Task::none()
    }
}

/// A key `SetKey` saved, and the other key if the password opened it.
#[derive(Debug, Clone)]
pub(crate) struct NewKey {
    which: settings::Which,
    key: ApiKey,
    other: Option<ApiKey>,
}

fn other(which: settings::Which) -> settings::Which {
    match which {
        settings::Which::Main => settings::Which::Decision,
        settings::Which::Decision => settings::Which::Main,
    }
}

/// Unlocks a `Ready::key_file`, if there is one.
fn open(
    file: Option<(PathBuf, LlmSettings)>,
    password: &SecretString,
) -> Result<Option<ApiKey>, VaultError> {
    file.map(|(path, saved)| vault::unlock_and_update(&path, password, &saved))
        .transpose()
}

/// Runs blocking work (Argon2) off the UI thread.
fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, VaultError> + Send + 'static,
    done: impl Fn(Result<T, VaultError>) -> Message + Send + 'static,
) -> Task<Message> {
    Task::perform(
        async move {
            tokio::task::spawn_blocking(work)
                .await
                .unwrap_or_else(|e| Err(VaultError::Io(e.to_string())))
        },
        done,
    )
}
