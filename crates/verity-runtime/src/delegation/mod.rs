mod locks;
mod run;
mod storage;

use crate::git::GitError;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use verity_core::TaskId;

pub use run::delegate_with_options;
pub use storage::{
    cancel, cleanup, list_results, list_results_with_errors, load_result, load_transcript,
    try_load_result, UnreadableTaskResult,
};

#[derive(Clone, Default)]
pub struct DelegateOptions {
    pub pi_program: Option<String>,
    pub pi_args: Vec<String>,
    pub providers_json: Option<String>,
    pub provider_keys: BTreeMap<String, String>,
    pub cancelled: Arc<AtomicBool>,
}

impl DelegateOptions {
    pub fn from_environment() -> Self {
        Self {
            pi_program: std::env::var("VERITY_PI_BIN").ok(),
            providers_json: std::env::var("VERITY_DESKTOP_PROVIDERS").ok(),
            provider_keys: std::env::vars()
                .filter(|(name, _)| {
                    name.starts_with("VERITY_DESKTOP_KEY_") || name.ends_with("_API_KEY")
                })
                .collect(),
            ..Self::default()
        }
    }
}

pub(super) fn io(error: std::io::Error) -> String {
    error.to_string()
}
pub(super) fn ge(error: GitError) -> String {
    error.to_string()
}

pub(super) fn candidate_ref_for(task: &TaskId) -> String {
    format!("refs/verity/candidates/{}", task.as_str())
}

pub fn candidate_ref(task_id: &str) -> Result<String, String> {
    let task = TaskId::parse(task_id).map_err(|e| e.to_string())?;
    Ok(candidate_ref_for(&task))
}
