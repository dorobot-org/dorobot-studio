//! Lightweight, service-supplied model metadata. This module never reads model files.
use dorobot_studio_core::api::robotics::ModelRecord;
use serde_json::Value;

#[derive(Default)]
pub(crate) struct ModelMetadata {
    pub provider: Option<String>,
    pub diagnostic_only: Option<bool>,
    pub sampling_scope: Value,
    pub episode_ids: Vec<String>,
    pub chunk_size: Option<u64>,
    pub source_n_action_steps: Option<u64>,
}
impl ModelMetadata {
    pub fn from_record(model: &ModelRecord) -> Self {
        let provenance = &model.provenance;
        let sampling_scope = provenance["sampling_scope"].clone();
        Self {
            provider: provenance["provider"].as_str().map(str::to_owned),
            diagnostic_only: provenance["diagnostic_only"].as_bool(),
            episode_ids: sampling_scope["episode_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            sampling_scope,
            chunk_size: provenance["execution"]["chunk_size"].as_u64(),
            source_n_action_steps: provenance["execution"]["source_n_action_steps"].as_u64(),
        }
    }
    pub fn fixed_example_available(&self) -> bool {
        self.diagnostic_only == Some(true)
            && self.episode_ids.len() == 1
            && self.chunk_size.is_some_and(|size| size > 0)
            && self.source_n_action_steps.is_some_and(|steps| {
                steps > 0 && self.chunk_size.is_some_and(|chunk| steps <= chunk)
            })
    }
}
