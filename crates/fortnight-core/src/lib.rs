//! Fortnight core: all logic, no UI.

pub mod anthropic;
pub mod api_key;
pub mod datadir;
pub mod decision;
pub mod domain;
pub mod export;
pub mod fallback;
pub mod llm;
pub(crate) mod llm_http;
pub mod notes;
pub mod ollama;
pub mod openai;
pub mod order;
pub mod parse;
pub mod report;
pub mod secure;
pub mod sqlite;
pub mod store;
pub mod vault;
pub mod week;
