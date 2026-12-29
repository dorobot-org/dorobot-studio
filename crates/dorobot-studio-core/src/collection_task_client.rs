//! Desktop REST client for guided collection tasks.

use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read, path::Path, time::Duration};
use url::Url;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtomicStep {
    pub step_index: u32,
    pub label: String,
    pub display: String,
    pub expected_sec: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionTask {
    pub task_id: String,
    pub dataset_id: String,
    pub project: String,
    pub scene: String,
    pub robot_type: String,
    pub device_id: Option<String>,
    pub dataflow_template: String,
    pub target_episodes: u32,
    pub completed_episodes: u32,
    pub abnormal_ratio: f64,
    pub initial_state_desc: String,
    pub reset_countdown_sec: u32,
    pub camera_names: Vec<String>,
    pub atomic_steps: Vec<AtomicStep>,
    pub assignee: Option<String>,
    pub status: String,
}

/// Mirrors the local dataset store's id rule: `^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$`.
fn valid_local_id(id: &str) -> bool {
    id.len() <= 128
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

impl CollectionTask {
    /// A task created on the operator's machine without Cloud; episodes go to
    /// the local dataset named `task_id`.
    pub fn local(
        task_id: &str,
        device_id: &str,
        robot_type: &str,
        camera_names: Vec<String>,
        step_labels: &[String],
    ) -> Result<CollectionTask, String> {
        if !valid_local_id(task_id) {
            return Err(
                "Task ID must start with a letter or digit and use only letters, digits, '.', '-' or '_' (max 128)"
                    .into(),
            );
        }
        if !valid_local_id(device_id) {
            return Err(
                "Device ID must start with a letter or digit and use only letters, digits, '.', '-' or '_' (max 128)"
                    .into(),
            );
        }
        if camera_names.is_empty() {
            return Err("The robot reports no cameras".into());
        }
        Ok(CollectionTask {
            task_id: task_id.into(),
            dataset_id: task_id.into(),
            project: "local".into(),
            scene: "local".into(),
            robot_type: robot_type.into(),
            device_id: Some(device_id.into()),
            dataflow_template: String::new(),
            target_episodes: 0,
            completed_episodes: 0,
            abnormal_ratio: 0.0,
            initial_state_desc: String::new(),
            reset_countdown_sec: 5,
            camera_names,
            atomic_steps: step_labels
                .iter()
                .enumerate()
                .map(|(i, label)| AtomicStep {
                    step_index: i as u32,
                    label: label.clone(),
                    display: label.clone(),
                    expected_sec: 5.0,
                })
                .collect(),
            assignee: None,
            status: "LOCAL".into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudCollectionTask {
    #[serde(flatten)]
    pub task: CollectionTask,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

impl std::ops::Deref for CloudCollectionTask {
    type Target = CollectionTask;
    fn deref(&self) -> &Self::Target {
        &self.task
    }
}

#[derive(Debug, Deserialize)]
pub struct TaskList {
    pub items: Vec<CollectionTask>,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CloudTaskList {
    pub items: Vec<CloudCollectionTask>,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateCollectionTaskEnvelope {
    #[serde(flatten)]
    pub base: CreateCollectionTaskRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthInfo {
    pub ok: bool,
    #[serde(default)]
    pub local_test_server: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub max_episode_upload_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginResponse {
    pub token: String,
    pub subject: String,
    pub role: String,
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default)]
    pub expires_at_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthMeResponse {
    pub subject: String,
    pub role: String,
    #[serde(default)]
    pub projects: Vec<String>,
    #[serde(default)]
    pub local_test_server: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudProject {
    pub project_id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub task_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateProjectRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateCollectionTaskRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_episodes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_state_desc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abnormal_ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_countdown_sec: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CloudProjectList {
    pub items: Vec<CloudProject>,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UploadEpisodeReceipt {
    pub record_id: String,
    #[serde(default)]
    pub dataset_id: String,
    #[serde(default)]
    pub episode_index: i64,
    pub sha256: String,
    #[serde(default)]
    pub dataset_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetLeaseInfo {
    pub dataset_id: String,
    pub lease_id: String,
    pub holder_subject: String,
    pub expires_at_ms: f64,
    #[serde(default)]
    pub dataset_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetManifestFile {
    pub path: String,
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetManifest {
    pub dataset_id: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub active_lease: Option<DatasetLeaseInfo>,
    #[serde(default)]
    pub info: serde_json::Value,
    #[serde(default)]
    pub files: Vec<DatasetManifestFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudEpisodeMeta {
    pub episode_index: u64,
    #[serde(default)]
    pub length: u64,
    #[serde(default)]
    pub task: String,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub trim_start_frame: u64,
    #[serde(default)]
    pub trim_end_frame: u64,
    #[serde(default)]
    pub quality_tags: Vec<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub episode_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CloudEpisodeList {
    pub dataset_id: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub episodes: Vec<CloudEpisodeMeta>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EpisodeEditPatch {
    pub episode_index: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_start_frame: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_end_frame: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitEditsRequest {
    pub base_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    pub episode_edits: Vec<EpisodeEditPatch>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitEditsResponse {
    pub revision: u64,
    #[serde(default)]
    pub auto_merged: bool,
    #[serde(default)]
    pub applied_episodes: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditConflictItem {
    pub episode_index: u64,
    pub client_edit: EpisodeEditPatch,
    pub server_state: CloudEpisodeMeta,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditConflictPayload {
    pub server_revision: u64,
    pub base_revision: u64,
    #[serde(default)]
    pub conflicting_episodes: Vec<EditConflictItem>,
    #[serde(default)]
    pub non_conflicting_episodes: Vec<u64>,
}

#[derive(Default, Serialize)]
pub struct TaskFilters<'a> {
    pub project: Option<&'a str>,
    pub status: Option<&'a str>,
    pub assignee: Option<&'a str>,
    pub device_id: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudRecordFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudRecord {
    pub record_id: String,
    pub status: String,
    pub manifest_schema: String,
    pub project: String,
    pub scene: String,
    pub device_id: String,
    pub task_id: String,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub episode_index: Option<i64>,
    #[serde(default)]
    pub num_frames: u64,
    #[serde(default)]
    pub captured_at_ms: f64,
    #[serde(default)]
    pub uploaded_at_ms: f64,
    #[serde(default)]
    pub uploaded_by: String,
    #[serde(default)]
    pub closure_sha256: String,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub files: Vec<CloudRecordFile>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CloudRecordList {
    pub items: Vec<CloudRecord>,
    pub total: usize,
}

#[derive(Default)]
pub struct RecordFilters<'a> {
    pub project: Option<&'a str>,
    pub scene: Option<&'a str>,
    pub device_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudRecordDownload {
    pub bytes: Vec<u8>,
    pub closure_sha256: Option<String>,
    pub archive_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorContract {
    pub status_code: u16,
    pub error_code: &'static str,
    pub recoverable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateCollectionTaskRequest {
    pub project: String,
    pub scene: String,
    pub robot_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub dataflow_template: String,
    pub target_episodes: u32,
    pub abnormal_ratio: f64,
    pub initial_state_desc: String,
    pub reset_countdown_sec: u32,
    pub camera_names: Vec<String>,
    pub atomic_steps: Vec<AtomicStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
}

pub const MAX_CREATE_TASK_BYTES: usize = 65_536;
pub const DEFAULT_EPISODE_UPLOAD_TIMEOUT_SECS: u64 = 60;
pub const MAX_EPISODE_UPLOAD_TIMEOUT_SECS: u64 = 1800;

/// Scale upload timeout proportionally to archive size (`60s + 1s/MiB`, clamped to `[60s, 1800s]`)
/// so large LeRobot v3 single-episode archives do not fail prematurely at a hardcoded 60 seconds.
pub fn compute_episode_upload_timeout(total_bytes: u64) -> Duration {
    let extra_secs = total_bytes / (1024 * 1024);
    Duration::from_secs(
        DEFAULT_EPISODE_UPLOAD_TIMEOUT_SECS
            .saturating_add(extra_secs)
            .clamp(
                DEFAULT_EPISODE_UPLOAD_TIMEOUT_SECS,
                MAX_EPISODE_UPLOAD_TIMEOUT_SECS,
            ),
    )
}

impl CreateCollectionTaskRequest {
    pub fn validate(&self) -> Result<(), CloudTaskError> {
        for (name, val) in [
            ("project", self.project.as_str()),
            ("scene", self.scene.as_str()),
            ("robot_type", self.robot_type.as_str()),
        ] {
            if val.trim().is_empty()
                || val.len() > 128
                || val.chars().any(|c| c.is_control())
            {
                return Err(CloudTaskError::ValidationFailed(format!(
                    "{name} must be 1..=128 non-control characters"
                )));
            }
        }
        if !(1..=100_000).contains(&self.target_episodes) {
            return Err(CloudTaskError::ValidationFailed(
                "target_episodes must be in 1..=100000".into(),
            ));
        }
        if !self.abnormal_ratio.is_finite() || !(0.0..=1.0).contains(&self.abnormal_ratio) {
            return Err(CloudTaskError::ValidationFailed(
                "abnormal_ratio must be finite in 0.0..=1.0".into(),
            ));
        }
        if self.reset_countdown_sec > 120 {
            return Err(CloudTaskError::ValidationFailed(
                "reset_countdown_sec must be <= 120".into(),
            ));
        }
        if self.camera_names.is_empty() || self.camera_names.len() > 16 {
            return Err(CloudTaskError::ValidationFailed(
                "camera_names must contain 1..=16 entries".into(),
            ));
        }
        for cam in &self.camera_names {
            if !valid_local_id(cam) {
                return Err(CloudTaskError::ValidationFailed(format!(
                    "Invalid camera name: {cam}"
                )));
            }
        }
        if self.atomic_steps.len() > 64 {
            return Err(CloudTaskError::ValidationFailed(
                "atomic_steps must contain at most 64 steps".into(),
            ));
        }
        for (i, st) in self.atomic_steps.iter().enumerate() {
            if st.step_index != i as u32 {
                return Err(CloudTaskError::ValidationFailed(format!(
                    "atomic_steps[{i}].step_index must be {i}"
                )));
            }
            if st.label.trim().is_empty() {
                return Err(CloudTaskError::ValidationFailed(format!(
                    "atomic_steps[{i}].label must not be empty"
                )));
            }
            if !st.expected_sec.is_finite() || !(0.0..=3600.0).contains(&st.expected_sec) {
                return Err(CloudTaskError::ValidationFailed(format!(
                    "atomic_steps[{i}].expected_sec must be finite in 0.0..=3600.0"
                )));
            }
        }
        let body = serde_json::to_vec(self)
            .map_err(|e| CloudTaskError::ValidationFailed(e.to_string()))?;
        if body.len() > MAX_CREATE_TASK_BYTES {
            return Err(CloudTaskError::PayloadTooLarge);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CloudEndpointPolicy {
    pub allow_trusted_lan_http: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum CloudTaskError {
    #[error("Enter a valid HTTP or HTTPS Cloud URL")]
    InvalidUrl,
    #[error("Non-loopback Cloud URL requires HTTPS (or configure DOROBOT_CLOUD_TRUSTED_ENDPOINTS)")]
    InsecureEndpoint,
    #[error("Enter a Cloud Bearer token")]
    InvalidToken,
    #[error("Invalid username or password")]
    InvalidCredentials,
    #[error("Cloud task request validation failed: {0}")]
    ValidationFailed(String),
    #[error("Cloud authentication failed (HTTP 401). Check your Bearer token")]
    Unauthorized,
    #[error("Cloud forbidden (HTTP 403). Admin role or matching project required")]
    Forbidden,
    #[error("无法领取自己发布的任务，请在本地列表中直接采集和训练")]
    SelfClaimForbidden,
    #[error("Cloud resource not found (HTTP 404)")]
    NotFound,
    #[error("Cloud conflict (HTTP 409). Task may already be claimed or key reused")]
    Conflict,
    #[error("Cloud project still contains tasks and cannot be deleted (HTTP 409)")]
    ProjectHasTasks,
    #[error("Cloud task cannot be deleted in its current state (HTTP 409)")]
    TaskNotDeletable,
    #[error("Cloud task is closed or taken down (HTTP 409)")]
    TaskClosed,
    #[error("Cloud revision mismatch (server revision {server_revision})")]
    RevisionMismatch { server_revision: u64 },
    #[error("Cloud edit conflict on overlapping episodes (HTTP 409)")]
    EditConflict(Box<EditConflictPayload>),
    #[error("Dataset is currently locked for editing by {holder_subject}")]
    EditLocked {
        holder_subject: String,
        expires_at_ms: f64,
    },
    #[error("Cloud request or response payload exceeded size limit (HTTP 413)")]
    PayloadTooLarge,
    #[error("Cloud request timed out")]
    Timeout,
    #[error("Cloud returned HTTP 429 Too Many Requests")]
    RateLimited,
    #[error("Cloud server error (HTTP {0})")]
    ServerError(u16),
    #[error(
        "Cloud returned HTTP {0}. Check the token permissions, task assignment and Cloud address"
    )]
    Http(u16),
    #[error("Cannot reach Cloud. Check the Cloud address and network connection")]
    Unreachable,
    #[error("Cloud returned an invalid collection task response")]
    InvalidResponse,
    #[error("Cloud download exceeded the {limit_bytes}-byte client limit")]
    ResponseTooLarge { limit_bytes: u64 },
    #[error("Downloaded file SHA-256 mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
    #[error("Cloud request cancelled")]
    Cancelled,
}

impl CloudTaskError {
    pub fn status_code(&self) -> Option<u16> {
        match self {
            Self::InvalidUrl | Self::InsecureEndpoint => Some(400),
            Self::InvalidToken | Self::InvalidCredentials | Self::Unauthorized => Some(401),
            Self::Forbidden | Self::SelfClaimForbidden => Some(403),
            Self::NotFound => Some(404),
            Self::Conflict
            | Self::ProjectHasTasks
            | Self::TaskNotDeletable
            | Self::TaskClosed
            | Self::RevisionMismatch { .. }
            | Self::EditConflict(_) => Some(409),
            Self::PayloadTooLarge | Self::ResponseTooLarge { .. } => Some(413),
            Self::ValidationFailed(_) | Self::ChecksumMismatch { .. } => Some(422),
            Self::EditLocked { .. } => Some(423),
            Self::RateLimited => Some(429),
            Self::Cancelled => Some(499),
            Self::ServerError(code) | Self::Http(code) => Some(*code),
            Self::Unreachable => Some(503),
            Self::Timeout => Some(504),
            Self::InvalidResponse => Some(502),
        }
    }

    pub fn contract(&self) -> ErrorContract {
        match self {
            Self::InvalidUrl => ErrorContract {
                status_code: 400,
                error_code: "E_CLOUD_INVALID_URL",
                recoverable: false,
            },
            Self::InsecureEndpoint => ErrorContract {
                status_code: 400,
                error_code: "E_CLOUD_INSECURE_ENDPOINT",
                recoverable: false,
            },
            Self::InvalidToken => ErrorContract {
                status_code: 401,
                error_code: "E_CLOUD_INVALID_TOKEN",
                recoverable: false,
            },
            Self::InvalidCredentials => ErrorContract {
                status_code: 401,
                error_code: "E_AUTH_INVALID_CREDENTIALS",
                recoverable: false,
            },
            Self::ValidationFailed(_) => ErrorContract {
                status_code: 422,
                error_code: "E_CLOUD_VALIDATION_FAILED",
                recoverable: false,
            },
            Self::Unauthorized => ErrorContract {
                status_code: 401,
                error_code: "E_CLOUD_UNAUTHORIZED",
                recoverable: false,
            },
            Self::Forbidden => ErrorContract {
                status_code: 403,
                error_code: "E_CLOUD_FORBIDDEN",
                recoverable: false,
            },
            Self::SelfClaimForbidden => ErrorContract {
                status_code: 403,
                error_code: "E_SELF_CLAIM_FORBIDDEN",
                recoverable: false,
            },
            Self::NotFound => ErrorContract {
                status_code: 404,
                error_code: "E_CLOUD_NOT_FOUND",
                recoverable: false,
            },
            Self::Conflict => ErrorContract {
                status_code: 409,
                error_code: "E_CLOUD_CONFLICT",
                recoverable: false,
            },
            Self::ProjectHasTasks => ErrorContract {
                status_code: 409,
                error_code: "E_PROJECT_HAS_TASKS",
                recoverable: false,
            },
            Self::TaskNotDeletable => ErrorContract {
                status_code: 409,
                error_code: "E_TASK_NOT_DELETABLE",
                recoverable: false,
            },
            Self::TaskClosed => ErrorContract {
                status_code: 409,
                error_code: "E_TASK_CLOSED",
                recoverable: false,
            },
            Self::RevisionMismatch { .. } => ErrorContract {
                status_code: 409,
                error_code: "E_REVISION_MISMATCH",
                recoverable: true,
            },
            Self::EditConflict(_) => ErrorContract {
                status_code: 409,
                error_code: "E_EDIT_CONFLICT",
                recoverable: true,
            },
            Self::EditLocked { .. } => ErrorContract {
                status_code: 423,
                error_code: "E_EDIT_LOCKED",
                recoverable: true,
            },
            Self::PayloadTooLarge | Self::ResponseTooLarge { .. } => ErrorContract {
                status_code: 413,
                error_code: "E_CLOUD_PAYLOAD_TOO_LARGE",
                recoverable: false,
            },
            Self::Timeout => ErrorContract {
                status_code: 504,
                error_code: "E_CLOUD_TIMEOUT",
                recoverable: true,
            },
            Self::Unreachable => ErrorContract {
                status_code: 503,
                error_code: "E_CLOUD_UNREACHABLE",
                recoverable: true,
            },
            Self::RateLimited => ErrorContract {
                status_code: 429,
                error_code: "E_CLOUD_RATE_LIMITED",
                recoverable: true,
            },
            Self::ServerError(_) => ErrorContract {
                status_code: 502,
                error_code: "E_CLOUD_SERVER_ERROR",
                recoverable: true,
            },
            Self::InvalidResponse => ErrorContract {
                status_code: 502,
                error_code: "E_CLOUD_INVALID_RESPONSE",
                recoverable: false,
            },
            Self::ChecksumMismatch { .. } => ErrorContract {
                status_code: 422,
                error_code: "E_CHECKSUM_MISMATCH",
                recoverable: false,
            },
            Self::Cancelled => ErrorContract {
                status_code: 499,
                error_code: "E_CLOUD_CANCELLED",
                recoverable: true,
            },
            Self::Http(status) => {
                let error_code = match *status {
                    400 => "E_CLOUD_BAD_REQUEST",
                    405 => "E_CLOUD_METHOD_NOT_ALLOWED",
                    410 => "E_CLOUD_GONE",
                    415 => "E_CLOUD_UNSUPPORTED_MEDIA_TYPE",
                    400..=499 => "E_CLOUD_CLIENT_ERROR",
                    500..=599 => "E_CLOUD_SERVER_ERROR",
                    _ => "E_CLOUD_HTTP_ERROR",
                };
                ErrorContract {
                    status_code: *status,
                    error_code,
                    recoverable: matches!(*status, 408 | 429 | 500..=599),
                }
            }
        }
    }

    pub fn from_http_status(status: u16) -> Self {
        match status {
            401 => Self::Unauthorized,
            403 => Self::Forbidden,
            404 => Self::NotFound,
            408 | 504 => Self::Timeout,
            409 => Self::Conflict,
            413 => Self::PayloadTooLarge,
            422 => Self::ValidationFailed("Server rejected request payload (HTTP 422)".into()),
            423 => Self::EditLocked {
                holder_subject: "unknown".into(),
                expires_at_ms: 0.0,
            },
            429 => Self::RateLimited,
            500..=599 => Self::ServerError(status),
            other => Self::Http(other),
        }
    }

    pub fn from_status_and_body(status: u16, body: &[u8]) -> Self {
        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) {
            if let Some(code) = val.get("error_code").and_then(|v| v.as_str()) {
                match code {
                    "E_AUTH_INVALID_CREDENTIALS" => return Self::InvalidCredentials,
                    "E_SELF_CLAIM_FORBIDDEN" => return Self::SelfClaimForbidden,
                    "E_CLOUD_VALIDATION_FAILED" => {
                        let detail = val
                            .get("detail")
                            .and_then(|v| v.as_str())
                            .unwrap_or("Validation failed")
                            .to_string();
                        return Self::ValidationFailed(detail);
                    }
                    "E_PROJECT_HAS_TASKS" => return Self::ProjectHasTasks,
                    "E_TASK_NOT_DELETABLE" => return Self::TaskNotDeletable,
                    "E_TASK_CLOSED" => return Self::TaskClosed,
                    "E_REVISION_MISMATCH" => {
                        let rev = val.get("server_revision").and_then(|v| v.as_u64()).unwrap_or(0);
                        return Self::RevisionMismatch { server_revision: rev };
                    }
                    "E_EDIT_CONFLICT" => {
                        if let Ok(payload) = serde_json::from_value::<EditConflictPayload>(val.clone()) {
                            return Self::EditConflict(Box::new(payload));
                        }
                    }
                    "E_EDIT_LOCKED" => {
                        let holder = val
                            .get("holder_subject")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let exp = val
                            .get("expires_at_ms")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        return Self::EditLocked {
                            holder_subject: holder,
                            expires_at_ms: exp,
                        };
                    }
                    _ => {}
                }
            }
        }
        Self::from_http_status(status)
    }
}

pub struct CloudTaskClient {
    base_url: Url,
    token: String,
    agent: ureq::Agent,
}

impl std::fmt::Debug for CloudTaskClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudTaskClient")
            .field("base_url", &self.base_url.as_str())
            .field("token", &"[REDACTED]")
            .finish()
    }
}

pub fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim().trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn origin_matches_trusted_env(origin: &Url) -> bool {
    let raw = match std::env::var("DOROBOT_CLOUD_TRUSTED_ENDPOINTS") {
        Ok(v) => v,
        Err(_) => return false,
    };
    let want = origin.as_str().trim_end_matches('/');
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .any(|entry| {
            cloud_origin(entry)
                .map(|u| u.as_str().trim_end_matches('/').eq_ignore_ascii_case(want))
                .unwrap_or(false)
        })
}

fn cloud_origin(input: &str) -> Option<Url> {
    let mut url = Url::parse(input.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    url.set_path("/");
    Some(url)
}

/// Build the Cloud review tab URL using only the origin and the dataset ID.
pub fn build_reviewer_url(base_url: &str, dataset_id: &str) -> String {
    let Some(mut url) = cloud_origin(base_url) else {
        return String::new();
    };
    url.query_pairs_mut()
        .append_pair("tab", "review")
        .append_pair("dataset_id", dataset_id);
    url.into()
}

impl CloudTaskClient {
    pub fn new(base_url: &str, token: &str) -> Result<Self, CloudTaskError> {
        Self::new_checked(base_url, token, CloudEndpointPolicy::default())
    }

    pub fn new_checked(
        base_url: &str,
        token: &str,
        policy: CloudEndpointPolicy,
    ) -> Result<Self, CloudTaskError> {
        let base_url = cloud_origin(base_url).ok_or(CloudTaskError::InvalidUrl)?;
        if base_url.scheme() == "http" {
            let host = base_url.host_str().unwrap_or("");
            if !is_loopback_host(host)
                && !policy.allow_trusted_lan_http
                && !origin_matches_trusted_env(&base_url)
            {
                return Err(CloudTaskError::InsecureEndpoint);
            }
        }
        let token = token.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(CloudTaskError::InvalidToken);
        }
        Ok(Self {
            base_url,
            token: token.into(),
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(Duration::from_secs(5))
                .build(),
        })
    }

    pub fn create_task(
        &self,
        req: &CreateCollectionTaskRequest,
        idempotency_key: &str,
    ) -> Result<CollectionTask, CloudTaskError> {
        req.validate()?;
        let body = serde_json::to_string(req)
            .map_err(|e| CloudTaskError::ValidationFailed(e.to_string()))?;
        let url = self.task_url(None);
        let mut request = self
            .agent
            .post(url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json");
        let idem = idempotency_key.trim();
        if !idem.is_empty() && idem.bytes().all(|b| b.is_ascii_graphic()) {
            request = request.set("X-Idempotency-Key", idem);
        }
        self.decode_statuses(request.send_string(&body), &[200, 201])
    }

    pub fn base_url(&self) -> &str {
        self.base_url.as_str()
    }

    pub fn probe_health(base_url: &str, policy: CloudEndpointPolicy) -> Result<HealthInfo, CloudTaskError> {
        let origin = cloud_origin(base_url).ok_or(CloudTaskError::InvalidUrl)?;
        if origin.scheme() == "http" {
            let host = origin.host_str().unwrap_or("");
            if !is_loopback_host(host)
                && !policy.allow_trusted_lan_http
                && !origin_matches_trusted_env(&origin)
            {
                return Err(CloudTaskError::InsecureEndpoint);
            }
        }
        let mut url = origin;
        url.set_path("/health");
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(Duration::from_secs(3))
            .build();
        decode_static(agent.get(url.as_str()).call(), &[200])
    }

    pub fn health(&self) -> Result<HealthInfo, CloudTaskError> {
        let mut url = self.base_url.clone();
        url.set_path("/health");
        self.decode_statuses(self.agent.get(url.as_str()).call(), &[200])
    }

    pub fn login_password(
        base_url: &str,
        username: &str,
        password: &str,
        policy: CloudEndpointPolicy,
    ) -> Result<(Self, LoginResponse), CloudTaskError> {
        let origin = cloud_origin(base_url).ok_or(CloudTaskError::InvalidUrl)?;
        if origin.scheme() == "http" {
            let host = origin.host_str().unwrap_or("");
            if !is_loopback_host(host)
                && !policy.allow_trusted_lan_http
                && !origin_matches_trusted_env(&origin)
            {
                return Err(CloudTaskError::InsecureEndpoint);
            }
        }
        let mut url = origin.clone();
        url.set_path("/api/v1/auth/login");
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(Duration::from_secs(5))
            .build();
        let body = serde_json::json!({ "username": username.trim(), "password": password });
        let login: LoginResponse = decode_static(
            agent
                .post(url.as_str())
                .set("Content-Type", "application/json")
                .send_string(&body.to_string()),
            &[200],
        )?;
        let client = Self::new_checked(origin.as_str(), &login.token, policy)?;
        Ok((client, login))
    }

    pub fn auth_me(&self) -> Result<AuthMeResponse, CloudTaskError> {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/auth/me");
        self.get_url(&url)
    }

    pub fn logout(&self) -> Result<(), CloudTaskError> {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/auth/session");
        self.decode_no_content(
            self.agent
                .delete(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .call(),
            &[200, 204],
        )
    }

    /// Returns `(projects, projects_crud_supported)`. Gracefully falls back when
    /// connected to `dorobot-cloud@2d2a518d` where `/api/v1/projects` returns 404.
    pub fn list_projects(&self) -> Result<(Vec<CloudProject>, bool), CloudTaskError> {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/projects");
        match self.get_url::<CloudProjectList>(&url) {
            Ok(list) => Ok((list.items, true)),
            Err(CloudTaskError::NotFound) => {
                let mut names = std::collections::BTreeSet::new();
                if let Ok(me) = self.auth_me() {
                    for p in me.projects {
                        if !p.trim().is_empty() {
                            names.insert(p);
                        }
                    }
                }
                if let Ok(tasks) = self.list(&TaskFilters::default()) {
                    for t in tasks.items {
                        if !t.project.trim().is_empty() {
                            names.insert(t.project);
                        }
                    }
                }
                let derived = names
                    .into_iter()
                    .map(|p| CloudProject {
                        project_id: p.clone(),
                        name: p,
                        description: String::new(),
                        archived: false,
                        created_by: None,
                        task_count: 0,
                    })
                    .collect();
                Ok((derived, false))
            }
            Err(e) => Err(e),
        }
    }

    pub fn create_project(&self, project_id: &str, name: &str) -> Result<CloudProject, CloudTaskError> {
        let pid = project_id.trim();
        if pid.is_empty() || pid.eq_ignore_ascii_case("local") || name.trim().is_empty() {
            return Err(CloudTaskError::ValidationFailed(
                "Project ID cannot be empty or 'local'".into(),
            ));
        }
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/projects");
        let body = serde_json::json!({"project_id": pid, "name": name.trim()});
        self.decode_statuses(
            self.agent
                .post(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .set("Content-Type", "application/json")
                .send_string(&body.to_string()),
            &[200, 201],
        )
    }

    pub fn update_project(
        &self,
        project_id: &str,
        req: &UpdateProjectRequest,
    ) -> Result<CloudProject, CloudTaskError> {
        let pid = project_id.trim();
        if pid.is_empty() || pid.eq_ignore_ascii_case("local") {
            return Err(CloudTaskError::ValidationFailed(
                "Invalid project_id".into(),
            ));
        }
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/projects");
        url.path_segments_mut().expect("HTTP origin").push(pid);
        let body = serde_json::to_string(req)
            .map_err(|e| CloudTaskError::ValidationFailed(e.to_string()))?;
        self.decode(
            self.agent
                .request("PATCH", url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .set("Content-Type", "application/json")
                .send_string(&body),
        )
    }

    pub fn delete_project(&self, project_id: &str) -> Result<(), CloudTaskError> {
        let pid = project_id.trim();
        if pid.is_empty() || pid.eq_ignore_ascii_case("local") {
            return Err(CloudTaskError::ValidationFailed(
                "Invalid project_id".into(),
            ));
        }
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/projects");
        url.path_segments_mut().expect("HTTP origin").push(pid);
        self.decode_no_content(
            self.agent
                .delete(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .call(),
            &[200, 204],
        )
    }

    pub fn create_task_meta(
        &self,
        req: &CreateCollectionTaskRequest,
        environment_mode: Option<&str>,
        idempotency_key: &str,
    ) -> Result<CloudCollectionTask, CloudTaskError> {
        req.validate()?;
        let env = CreateCollectionTaskEnvelope {
            base: req.clone(),
            environment_mode: environment_mode.map(String::from),
        };
        let body = serde_json::to_string(&env)
            .map_err(|e| CloudTaskError::ValidationFailed(e.to_string()))?;
        let url = self.task_url(None);
        let mut request = self
            .agent
            .post(url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json");
        let idem = idempotency_key.trim();
        if !idem.is_empty() && idem.bytes().all(|b| b.is_ascii_graphic()) {
            request = request.set("X-Idempotency-Key", idem);
        }
        self.decode_statuses(request.send_string(&body), &[200, 201])
    }

    pub fn list_tasks_meta(&self, filters: &TaskFilters<'_>) -> Result<CloudTaskList, CloudTaskError> {
        let mut url = self.task_url(None);
        for (name, value) in [
            ("project", filters.project),
            ("status", filters.status),
            ("assignee", filters.assignee),
            ("device_id", filters.device_id),
        ] {
            if let Some(value) = value {
                url.query_pairs_mut().append_pair(name, value);
            }
        }
        self.get_url(&url)
    }

    pub fn get_task_meta(&self, task_id: &str) -> Result<CloudCollectionTask, CloudTaskError> {
        self.get_url(&self.task_url(Some(task_id)))
    }

    pub fn claim_task_meta(
        &self,
        task_id: &str,
        device_id: &str,
        assignee: Option<&str>,
    ) -> Result<CloudCollectionTask, CloudTaskError> {
        let mut url = self.task_url(Some(task_id));
        url.path_segments_mut().expect("HTTP origin").push("claim");
        let mut body = serde_json::json!({ "device_id": device_id });
        if let Some(assignee) = assignee {
            body["assignee"] = serde_json::Value::String(assignee.into());
        }
        self.decode(
            self.agent
                .post(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .set("Content-Type", "application/json")
                .send_string(&body.to_string()),
        )
    }

    pub fn update_task_status(
        &self,
        task_id: &str,
        status: &str,
        base_revision: Option<u64>,
    ) -> Result<CloudCollectionTask, CloudTaskError> {
        self.patch_task_full(
            task_id,
            &UpdateCollectionTaskRequest {
                status: Some(status.to_string()),
                base_revision,
                ..Default::default()
            },
        )
    }

    pub fn patch_task_full(
        &self,
        task_id: &str,
        patch: &UpdateCollectionTaskRequest,
    ) -> Result<CloudCollectionTask, CloudTaskError> {
        let url = self.task_url(Some(task_id));
        let mut req = self
            .agent
            .request("PATCH", url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json");
        if let Some(rev) = patch.base_revision {
            req = req.set("If-Match", &format!("\"rev-{rev}\""));
        }
        let body = serde_json::to_string(patch)
            .map_err(|e| CloudTaskError::ValidationFailed(e.to_string()))?;
        self.decode(req.send_string(&body))
    }

    pub fn delete_task(&self, task_id: &str) -> Result<(), CloudTaskError> {
        let url = self.task_url(Some(task_id));
        self.decode_no_content(
            self.agent
                .delete(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .call(),
            &[200, 204],
        )
    }

    pub fn unclaim_task(
        &self,
        task_id: &str,
        base_revision: Option<u64>,
    ) -> Result<CloudCollectionTask, CloudTaskError> {
        let mut url = self.task_url(Some(task_id));
        url.path_segments_mut().expect("HTTP origin").push("unclaim");
        let mut req = self
            .agent
            .post(url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/json");
        if let Some(rev) = base_revision {
            req = req.set("If-Match", &format!("\"rev-{rev}\""));
        }
        let body = match base_revision {
            Some(rev) => serde_json::json!({ "base_revision": rev }).to_string(),
            None => "{}".into(),
        };
        self.decode(req.send_string(&body))
    }

    /// Upload a single-episode tar archive using `multipart/form-data` field `name="archive"`.
    pub fn upload_episode(
        &self,
        dataset_id: &str,
        archive_bytes: &[u8],
        filename: &str,
        idempotency_key: &str,
    ) -> Result<UploadEpisodeReceipt, CloudTaskError> {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/datasets");
        {
            let mut segs = url.path_segments_mut().expect("HTTP origin");
            segs.push(dataset_id);
            segs.push("episodes");
        }
        let boundary = format!("dorobot-{}", uuid::Uuid::new_v4().simple());
        let safe_name = filename.replace('"', "_");
        let mut body = Vec::with_capacity(archive_bytes.len() + 256);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"archive\"; filename=\"{safe_name}\"\r\n\
                 Content-Type: application/x-tar\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(archive_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let total_len = body.len() as u64;

        let mut req = self
            .agent
            .post(url.as_str())
            .timeout(compute_episode_upload_timeout(total_len))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set(
                "Content-Type",
                &format!("multipart/form-data; boundary={boundary}"),
            )
            .set("Content-Length", &total_len.to_string());
        let idem = idempotency_key.trim();
        if !idem.is_empty() && idem.bytes().all(|b| b.is_ascii_graphic()) {
            req = req.set("X-Idempotency-Key", idem);
        }
        self.decode_statuses(req.send_bytes(&body), &[200, 201])
    }

    /// Stream a single-episode tar archive directly from disk without buffering it in memory.
    pub fn upload_episode_file(
        &self,
        dataset_id: &str,
        archive_path: &Path,
        filename: &str,
        idempotency_key: &str,
    ) -> Result<UploadEpisodeReceipt, CloudTaskError> {
        let file = File::open(archive_path)
            .map_err(|e| CloudTaskError::ValidationFailed(format!("open archive failed: {e}")))?;
        let file_len = file
            .metadata()
            .map_err(|e| CloudTaskError::ValidationFailed(format!("stat archive failed: {e}")))?
            .len();
        self.upload_episode_file_with_timeout(
            dataset_id,
            archive_path,
            filename,
            idempotency_key,
            compute_episode_upload_timeout(file_len),
        )
    }

    /// Stream a single-episode tar archive directly from disk using an explicit request timeout.
    pub fn upload_episode_file_with_timeout(
        &self,
        dataset_id: &str,
        archive_path: &Path,
        filename: &str,
        idempotency_key: &str,
        timeout: Duration,
    ) -> Result<UploadEpisodeReceipt, CloudTaskError> {
        let file = File::open(archive_path)
            .map_err(|e| CloudTaskError::ValidationFailed(format!("open archive failed: {e}")))?;
        let file_len = file
            .metadata()
            .map_err(|e| CloudTaskError::ValidationFailed(format!("stat archive failed: {e}")))?
            .len();
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/datasets");
        {
            let mut segs = url.path_segments_mut().expect("HTTP origin");
            segs.push(dataset_id);
            segs.push("episodes");
        }
        let boundary = format!("dorobot-{}", uuid::Uuid::new_v4().simple());
        let safe_name = filename.replace('"', "_");
        let preamble = format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"archive\"; filename=\"{safe_name}\"\r\n\
             Content-Type: application/x-tar\r\n\r\n"
        )
        .into_bytes();
        let epilogue = format!("\r\n--{boundary}--\r\n").into_bytes();
        let total_len = (preamble.len() as u64)
            .checked_add(file_len)
            .and_then(|n| n.checked_add(epilogue.len() as u64))
            .ok_or_else(|| CloudTaskError::ValidationFailed("archive size overflow".into()))?;
        let reader = std::io::Cursor::new(preamble)
            .chain(file)
            .chain(std::io::Cursor::new(epilogue));

        let mut req = self
            .agent
            .post(url.as_str())
            .timeout(timeout)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set(
                "Content-Type",
                &format!("multipart/form-data; boundary={boundary}"),
            )
            .set("Content-Length", &total_len.to_string());
        let idem = idempotency_key.trim();
        if !idem.is_empty() && idem.bytes().all(|b| b.is_ascii_graphic()) {
            req = req.set("X-Idempotency-Key", idem);
        }
        self.decode_statuses(req.send(reader), &[200, 201])
    }

    pub fn acquire_dataset_lease(
        &self,
        dataset_id: &str,
        lease_id: Option<&str>,
        ttl_ms: u64,
    ) -> Result<DatasetLeaseInfo, CloudTaskError> {
        let mut url = self.dataset_url(dataset_id, "lease");
        let _ = &mut url;
        let body = serde_json::json!({ "lease_id": lease_id, "ttl_ms": ttl_ms });
        self.decode(
            self.agent
                .post(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .set("Content-Type", "application/json")
                .send_string(&body.to_string()),
        )
    }

    pub fn release_dataset_lease(&self, dataset_id: &str, lease_id: &str) -> Result<(), CloudTaskError> {
        let mut url = self.dataset_url(dataset_id, "lease");
        url.query_pairs_mut().append_pair("lease_id", lease_id);
        self.decode_no_content(
            self.agent
                .delete(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .call(),
            &[200, 204],
        )
    }

    pub fn get_dataset_manifest(&self, dataset_id: &str) -> Result<DatasetManifest, CloudTaskError> {
        self.get_url(&self.dataset_url(dataset_id, "lerobot-manifest"))
    }

    pub fn list_dataset_episodes(&self, dataset_id: &str) -> Result<CloudEpisodeList, CloudTaskError> {
        self.get_url(&self.dataset_url(dataset_id, "episodes"))
    }

    pub fn commit_dataset_edits(
        &self,
        dataset_id: &str,
        req: &CommitEditsRequest,
    ) -> Result<CommitEditsResponse, CloudTaskError> {
        let url = self.dataset_url(dataset_id, "commit-edits");
        let body = serde_json::to_string(req)
            .map_err(|e| CloudTaskError::ValidationFailed(e.to_string()))?;
        self.decode(
            self.agent
                .post(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .set("Content-Type", "application/json")
                .set("If-Match", &format!("\"rev-{}\"", req.base_revision))
                .send_string(&body),
        )
    }

    fn dataset_url(&self, dataset_id: &str, leaf: &str) -> Url {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/datasets");
        {
            let mut segs = url.path_segments_mut().expect("HTTP origin");
            segs.push(dataset_id);
            segs.push(leaf);
        }
        url
    }

    pub fn list(&self, filters: &TaskFilters<'_>) -> Result<TaskList, CloudTaskError> {
        let mut url = self.task_url(None);
        for (name, value) in [
            ("project", filters.project),
            ("status", filters.status),
            ("assignee", filters.assignee),
            ("device_id", filters.device_id),
        ] {
            if let Some(value) = value {
                url.query_pairs_mut().append_pair(name, value);
            }
        }
        self.get_url(&url)
    }

    pub fn get(&self, task_id: &str) -> Result<CollectionTask, CloudTaskError> {
        self.get_url(&self.task_url(Some(task_id)))
    }

    pub fn claim(
        &self,
        task_id: &str,
        device_id: &str,
        assignee: Option<&str>,
    ) -> Result<CollectionTask, CloudTaskError> {
        let mut url = self.task_url(Some(task_id));
        url.path_segments_mut().expect("HTTP origin").push("claim");
        let mut body = serde_json::json!({ "device_id": device_id });
        if let Some(assignee) = assignee {
            body["assignee"] = serde_json::Value::String(assignee.into());
        }
        self.decode(
            self.agent
                .post(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .set("Content-Type", "application/json")
                .send_string(&body.to_string()),
        )
    }

    pub fn list_records(&self, filters: &RecordFilters<'_>) -> Result<CloudRecordList, CloudTaskError> {
        let mut url = self.record_url(None);
        for (name, value) in [
            ("project", filters.project),
            ("scene", filters.scene),
            ("device_id", filters.device_id),
            ("task_id", filters.task_id),
        ] {
            if let Some(value) = value {
                url.query_pairs_mut().append_pair(name, value);
            }
        }
        if let Some(limit) = filters.limit {
            url.query_pairs_mut()
                .append_pair("limit", &limit.to_string());
        }
        if let Some(offset) = filters.offset {
            url.query_pairs_mut()
                .append_pair("offset", &offset.to_string());
        }
        self.get_url(&url)
    }

    pub fn get_record(&self, record_id: &str) -> Result<CloudRecord, CloudTaskError> {
        self.get_url(&self.record_url(Some(record_id)))
    }

    /// Download the record's tar.gz archive, returning raw bytes, server `X-Closure-SHA256`,
    /// and the locally computed `archive_sha256`. To cryptographically verify individual files
    /// against `CloudRecord.files[].sha256`, use [`Self::download_record_file`].
    pub fn download_record(&self, record_id: &str) -> Result<CloudRecordDownload, CloudTaskError> {
        use sha2::{Digest, Sha256};

        const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
        let mut url = self.record_url(Some(record_id));
        url.path_segments_mut().expect("HTTP origin").push("download");
        let response = match self
            .agent
            .get(url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .call()
        {
            Ok(response) if response.status() == 200 => response,
            Ok(response) => return Err(CloudTaskError::from_http_status(response.status())),
            Err(ureq::Error::Status(status, _)) => return Err(CloudTaskError::from_http_status(status)),
            Err(ureq::Error::Transport(t)) => return Err(map_transport_error(t)),
        };
        let closure_sha256 = response.header("X-Closure-SHA256").map(str::to_owned);
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(MAX_DOWNLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| CloudTaskError::InvalidResponse)?;
        if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
            return Err(CloudTaskError::ResponseTooLarge {
                limit_bytes: MAX_DOWNLOAD_BYTES,
            });
        }
        let archive_sha256 = format!("{:x}", Sha256::digest(&bytes));
        Ok(CloudRecordDownload {
            bytes,
            closure_sha256,
            archive_sha256,
        })
    }

    /// Download a single file from a record and verify its computed SHA-256 against `expected_sha256`.
    pub fn download_record_file(
        &self,
        record_id: &str,
        rel_path: &str,
        expected_sha256: &str,
    ) -> Result<Vec<u8>, CloudTaskError> {
        use sha2::{Digest, Sha256};

        const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
        let mut url = self.record_url(Some(record_id));
        {
            let mut segs = url.path_segments_mut().expect("HTTP origin");
            segs.push("files");
            for part in rel_path.split('/').filter(|p| !p.is_empty()) {
                segs.push(part);
            }
        }
        let response = match self
            .agent
            .get(url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .call()
        {
            Ok(response) if response.status() == 200 => response,
            Ok(response) => return Err(CloudTaskError::from_http_status(response.status())),
            Err(ureq::Error::Status(status, _)) => return Err(CloudTaskError::from_http_status(status)),
            Err(ureq::Error::Transport(t)) => return Err(map_transport_error(t)),
        };
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(MAX_DOWNLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| CloudTaskError::InvalidResponse)?;
        if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
            return Err(CloudTaskError::ResponseTooLarge {
                limit_bytes: MAX_DOWNLOAD_BYTES,
            });
        }
        let actual = format!("{:x}", Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err(CloudTaskError::ChecksumMismatch {
                expected: expected_sha256.to_ascii_lowercase(),
                actual,
            });
        }
        Ok(bytes)
    }

    fn record_url(&self, record_id: Option<&str>) -> Url {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/records");
        if let Some(record_id) = record_id {
            url.path_segments_mut().expect("HTTP origin").push(record_id);
        }
        url
    }

    fn task_url(&self, task_id: Option<&str>) -> Url {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/collection-tasks");
        if let Some(task_id) = task_id {
            url.path_segments_mut().expect("HTTP origin").push(task_id);
        }
        url
    }

    fn get_url<T: serde::de::DeserializeOwned>(&self, url: &Url) -> Result<T, CloudTaskError> {
        self.decode(
            self.agent
                .get(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .call(),
        )
    }

    fn decode<T: serde::de::DeserializeOwned>(
        &self,
        response: Result<ureq::Response, ureq::Error>,
    ) -> Result<T, CloudTaskError> {
        self.decode_statuses(response, &[200])
    }

    fn decode_statuses<T: serde::de::DeserializeOwned>(
        &self,
        response: Result<ureq::Response, ureq::Error>,
        ok_statuses: &[u16],
    ) -> Result<T, CloudTaskError> {
        decode_static(response, ok_statuses)
    }

    fn decode_no_content(
        &self,
        response: Result<ureq::Response, ureq::Error>,
        ok_statuses: &[u16],
    ) -> Result<(), CloudTaskError> {
        decode_no_content_static(response, ok_statuses)
    }
}

fn decode_response_bytes(
    response: Result<ureq::Response, ureq::Error>,
    ok_statuses: &[u16],
) -> Result<(u16, Vec<u8>), CloudTaskError> {
    const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
    let response = match response {
        Ok(response) if ok_statuses.contains(&response.status()) => response,
        Ok(response) => {
            let st = response.status();
            let mut err_body = Vec::new();
            let _ = response.into_reader().take(65_536).read_to_end(&mut err_body);
            return Err(CloudTaskError::from_status_and_body(st, &err_body));
        }
        Err(ureq::Error::Status(status, response)) => {
            let mut err_body = Vec::new();
            let _ = response.into_reader().take(65_536).read_to_end(&mut err_body);
            return Err(CloudTaskError::from_status_and_body(status, &err_body));
        }
        Err(ureq::Error::Transport(t)) => return Err(map_transport_error(t)),
    };
    let status = response.status();
    if status == 204 {
        return Ok((status, Vec::new()));
    }
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|_| CloudTaskError::InvalidResponse)?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(CloudTaskError::PayloadTooLarge);
    }
    Ok((status, body))
}

fn decode_static<T: serde::de::DeserializeOwned>(
    response: Result<ureq::Response, ureq::Error>,
    ok_statuses: &[u16],
) -> Result<T, CloudTaskError> {
    let (_status, body) = decode_response_bytes(response, ok_statuses)?;
    serde_json::from_slice(&body).map_err(|_| CloudTaskError::InvalidResponse)
}

fn decode_no_content_static(
    response: Result<ureq::Response, ureq::Error>,
    ok_statuses: &[u16],
) -> Result<(), CloudTaskError> {
    let (status, body) = decode_response_bytes(response, ok_statuses)?;
    if status == 204 || body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(());
    }
    let _: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| CloudTaskError::InvalidResponse)?;
    Ok(())
}

fn map_transport_error(t: ureq::Transport) -> CloudTaskError {
    let msg = t.to_string().to_ascii_lowercase();
    if msg.contains("timed out") || msg.contains("timeout") {
        CloudTaskError::Timeout
    } else {
        CloudTaskError::Unreachable
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };

    const TASK: &str = r#"{"task_id":"ctask_42","dataset_id":"ctask_42","project":"robotics",
        "scene":"shelf","robot_type":"unitree_g1_23dof_dex1","device_id":"g1-lab-01",
        "dataflow_template":"g1_xr_teleop_record.yml","target_episodes":20,"completed_episodes":2,
        "abnormal_ratio":0.1,"initial_state_desc":"Stand by the table","reset_countdown_sec":5,
        "camera_names":["head_rgb","left_wrist_rgb","right_wrist_rgb"],"atomic_steps":[
        {"step_index":0,"label":"approach","display":"Approach object","expected_sec":3.0}],
        "assignee":"operator","status":"ASSIGNED"}"#;

    #[test]
    fn task_uses_frozen_fields() {
        let task: CollectionTask = serde_json::from_str(TASK).unwrap();
        assert_eq!(task.atomic_steps[0].expected_sec, 3.0);
        assert_eq!(
            serde_json::to_value(task).unwrap(),
            serde_json::from_str::<serde_json::Value>(TASK).unwrap()
        );
    }

    #[test]
    fn reviewer_uses_root_and_encodes_dataset_without_credentials() {
        assert_eq!(
            build_reviewer_url(
                "http://user:secret@cloud:8080/api?token=secret#secret",
                "a&b=?"
            ),
            "http://cloud:8080/?tab=review&dataset_id=a%26b%3D%3F"
        );
        assert_eq!(
            build_reviewer_url(
                "https://user:secret@cloud:9443/api?token=secret#secret",
                "ctask_42"
            ),
            "https://cloud:9443/?tab=review&dataset_id=ctask_42"
        );
        assert_eq!(
            build_reviewer_url("https://cloud/api", "ctask_42"),
            "https://cloud/?tab=review&dataset_id=ctask_42"
        );
        assert!(build_reviewer_url("javascript:alert(1)", "dataset").is_empty());
    }

    #[test]
    fn list_and_claim_use_frozen_paths_and_bearer_header() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for (expected, reply) in [
                (
                    "GET /api/v1/collection-tasks?project=robotics&device_id=g1-lab-01 HTTP/1.1",
                    format!(r#"{{"items":[{TASK}],"total":1}}"#),
                ),
                (
                    "POST /api/v1/collection-tasks/ctask_42/claim HTTP/1.1",
                    TASK.to_string(),
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), expected);
                let mut auth = false;
                let mut length = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    if name.eq_ignore_ascii_case("authorization") {
                        auth = value.trim() == "Bearer sample-token";
                    }
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
                assert!(auth);
                if expected.starts_with("POST") {
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                        json!({"device_id":"g1-lab-01"})
                    );
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply).unwrap();
            }
        });
        let client = CloudTaskClient::new(&base, "sample-token").unwrap();
        let tasks = client
            .list(&TaskFilters {
                project: Some("robotics"),
                device_id: Some("g1-lab-01"),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tasks.total, 1);
        assert_eq!(
            client
                .claim(&tasks.items[0].task_id, "g1-lab-01", None)
                .unwrap()
                .dataset_id,
            "ctask_42"
        );
        server.join().unwrap();
    }

    #[test]
    fn local_task_validates_ids_steps_and_cameras() {
        let cams = || vec!["head_rgb".to_string()];
        let steps = vec!["reach".to_string(), "grasp".to_string()];
        let ok = CollectionTask::local("lt1.a-b_c", "dev-1", "generic", cams(), &steps).unwrap();
        assert_eq!(ok.dataset_id, "lt1.a-b_c");
        assert_eq!((ok.project.as_str(), ok.scene.as_str()), ("local", "local"));
        assert_eq!(ok.status, "LOCAL");
        assert_eq!(ok.target_episodes, 0);
        assert_eq!(ok.reset_countdown_sec, 5);
        assert_eq!(ok.assignee, None);
        assert_eq!(ok.device_id.as_deref(), Some("dev-1"));
        assert_eq!(ok.atomic_steps[1].step_index, 1);
        assert_eq!(ok.atomic_steps[1].display, "grasp");
        assert_eq!(ok.atomic_steps[1].expected_sec, 5.0);
        for bad in ["bad id!", "", ".x", "-x", "_x", &"a".repeat(129)] {
            assert!(
                CollectionTask::local(bad, "dev", "g", cams(), &steps).is_err(),
                "{bad}"
            );
            assert!(
                CollectionTask::local("t", bad, "g", cams(), &steps).is_err(),
                "{bad}"
            );
        }
        assert!(CollectionTask::local(&"a".repeat(128), "dev", "g", cams(), &steps).is_ok());
        let empty_steps = CollectionTask::local("t", "dev", "g", cams(), &[]).unwrap();
        assert!(empty_steps.atomic_steps.is_empty());
        assert!(CollectionTask::local("t", "dev", "g", Vec::new(), &steps).is_err());
    }

    #[test]
    fn list_get_and_download_records_verify_file_sha_and_reject_tamper() {
        use sha2::{Digest, Sha256};

        let file_body = b"verified-meta-info-json";
        let file_sha = format!("{:x}", Sha256::digest(file_body));
        let record_json = format!(
            r#"{{"record_id":"rec_001","status":"REGISTERED","manifest_schema":"dorobot.upload-manifest/v1","project":"pilot1","scene":"retail_shelf","device_id":"g1-lab-01","task_id":"ctask_42","repo_id":"dorobot/g1","episode_index":0,"num_frames":30,"captured_at_ms":1000.0,"uploaded_at_ms":2000.0,"uploaded_by":"robot_device","closure_sha256":"abc123","total_bytes":{},"files":[{{"path":"meta/info.json","bytes":{},"sha256":"{file_sha}"}}]}}"#,
            file_body.len(),
            file_body.len()
        );
        let archive_body = b"fake-tar-gz-bytes";
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let cases: Vec<(&str, Vec<u8>, &str, Option<&str>)> = vec![
                (
                    "GET /api/v1/records?project=pilot1&scene=retail_shelf&device_id=g1-lab-01&task_id=ctask_42&limit=10&offset=0 HTTP/1.1",
                    format!(r#"{{"items":[{record_json}],"total":1}}"#).into_bytes(),
                    "application/json",
                    None,
                ),
                (
                    "GET /api/v1/records/rec_001 HTTP/1.1",
                    record_json.as_bytes().to_vec(),
                    "application/json",
                    None,
                ),
                (
                    "GET /api/v1/records/rec_001/download HTTP/1.1",
                    archive_body.to_vec(),
                    "application/gzip",
                    Some("abc123"),
                ),
                (
                    "GET /api/v1/records/rec_001/files/meta/info.json HTTP/1.1",
                    file_body.to_vec(),
                    "application/octet-stream",
                    None,
                ),
                (
                    "GET /api/v1/records/rec_001/files/meta/info.json HTTP/1.1",
                    b"tampered-bytes".to_vec(),
                    "application/octet-stream",
                    None,
                ),
            ];
            for (expected, body, ctype, closure) in cases {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), expected);
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let extra = closure
                    .map(|h| format!("X-Closure-SHA256: {h}\r\n"))
                    .unwrap_or_default();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        let client = CloudTaskClient::new(&base, "sample-token").unwrap();
        let listed = client
            .list_records(&RecordFilters {
                project: Some("pilot1"),
                scene: Some("retail_shelf"),
                device_id: Some("g1-lab-01"),
                task_id: Some("ctask_42"),
                limit: Some(10),
                offset: Some(0),
            })
            .unwrap();
        assert_eq!(listed.total, 1);
        assert_eq!(listed.items[0].record_id, "rec_001");
        let detail = client.get_record("rec_001").unwrap();
        assert_eq!(detail.closure_sha256, "abc123");
        let dl = client.download_record("rec_001").unwrap();
        assert_eq!(dl.bytes, archive_body);
        assert_eq!(dl.closure_sha256.as_deref(), Some("abc123"));
        assert_eq!(dl.archive_sha256.len(), 64);
        let ok_file = client
            .download_record_file("rec_001", "meta/info.json", &file_sha)
            .unwrap();
        assert_eq!(ok_file, file_body);
        let err = client
            .download_record_file("rec_001", "meta/info.json", &file_sha)
            .unwrap_err();
        assert!(matches!(err, CloudTaskError::ChecksumMismatch { .. }));
        server.join().unwrap();
    }

    #[test]
    fn test_cloud_error_contract_table_all_variants() {
        let cases: Vec<(CloudTaskError, u16, &'static str, bool)> = vec![
            (CloudTaskError::InvalidUrl, 400, "E_CLOUD_INVALID_URL", false),
            (CloudTaskError::InsecureEndpoint, 400, "E_CLOUD_INSECURE_ENDPOINT", false),
            (CloudTaskError::InvalidToken, 401, "E_CLOUD_INVALID_TOKEN", false),
            (CloudTaskError::InvalidCredentials, 401, "E_AUTH_INVALID_CREDENTIALS", false),
            (CloudTaskError::Unauthorized, 401, "E_CLOUD_UNAUTHORIZED", false),
            (CloudTaskError::Forbidden, 403, "E_CLOUD_FORBIDDEN", false),
            (CloudTaskError::SelfClaimForbidden, 403, "E_SELF_CLAIM_FORBIDDEN", false),
            (CloudTaskError::NotFound, 404, "E_CLOUD_NOT_FOUND", false),
            (CloudTaskError::Conflict, 409, "E_CLOUD_CONFLICT", false),
            (CloudTaskError::ProjectHasTasks, 409, "E_PROJECT_HAS_TASKS", false),
            (CloudTaskError::TaskNotDeletable, 409, "E_TASK_NOT_DELETABLE", false),
            (CloudTaskError::TaskClosed, 409, "E_TASK_CLOSED", false),
            (CloudTaskError::RevisionMismatch { server_revision: 3 }, 409, "E_REVISION_MISMATCH", true),
            (CloudTaskError::EditConflict(Box::new(EditConflictPayload { server_revision: 4, base_revision: 2, conflicting_episodes: vec![], non_conflicting_episodes: vec![] })), 409, "E_EDIT_CONFLICT", true),
            (CloudTaskError::PayloadTooLarge, 413, "E_CLOUD_PAYLOAD_TOO_LARGE", false),
            (CloudTaskError::ResponseTooLarge { limit_bytes: 10 }, 413, "E_CLOUD_PAYLOAD_TOO_LARGE", false),
            (CloudTaskError::ValidationFailed("bad".into()), 422, "E_CLOUD_VALIDATION_FAILED", false),
            (CloudTaskError::ChecksumMismatch { expected: "a".into(), actual: "b".into() }, 422, "E_CHECKSUM_MISMATCH", false),
            (CloudTaskError::EditLocked { holder_subject: "alice".into(), expires_at_ms: 0.0 }, 423, "E_EDIT_LOCKED", true),
            (CloudTaskError::RateLimited, 429, "E_CLOUD_RATE_LIMITED", true),
            (CloudTaskError::Cancelled, 499, "E_CLOUD_CANCELLED", true),
            (CloudTaskError::InvalidResponse, 502, "E_CLOUD_INVALID_RESPONSE", false),
            (CloudTaskError::ServerError(500), 502, "E_CLOUD_SERVER_ERROR", true),
            (CloudTaskError::Unreachable, 503, "E_CLOUD_UNREACHABLE", true),
            (CloudTaskError::Timeout, 504, "E_CLOUD_TIMEOUT", true),
        ];
        for (err, status, code, rec) in cases {
            let c = err.contract();
            assert_eq!(c.status_code, status, "{err:?}");
            assert_eq!(c.error_code, code, "{err:?}");
            assert_eq!(c.recoverable, rec, "{err:?}");
        }
    }

    #[test]
    fn test_cloud_client_https_gate_token_redaction_and_create_task_idempotency() {
        let secret = "super-secret-bearer-token-123";
        // Non-loopback plain http is blocked Fail-Closed.
        assert!(matches!(
            CloudTaskClient::new("http://192.168.1.50:8080", secret),
            Err(CloudTaskError::InsecureEndpoint)
        ));
        // HTTPS non-loopback succeeds and redacts token in Debug output.
        let https_client = CloudTaskClient::new("https://cloud.dorobot.example", secret).unwrap();
        let dbg = format!("{https_client:?}");
        assert!(!dbg.contains(secret), "token leaked in Debug: {dbg}");
        assert!(dbg.contains("[REDACTED]"), "missing REDACTED marker: {dbg}");

        // Loopback http allowed and sends X-Idempotency-Key + exact JSON schema.
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let srv = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut req_line = String::new();
            reader.read_line(&mut req_line).unwrap();
            assert_eq!(req_line.trim_end(), "POST /api/v1/collection-tasks HTTP/1.1");
            let mut content_len = 0usize;
            let mut idem_seen = None;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap();
                    } else if k.eq_ignore_ascii_case("x-idempotency-key") {
                        idem_seen = Some(v.trim().to_string());
                    }
                }
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body).unwrap();
            assert_eq!(idem_seen.as_deref(), Some("idem-key-1"));
            let val: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(val["atomic_steps"], json!([]));
            assert_eq!(val["scene"], "g1-dex1-tabletop-sim-scene@1");
            let resp = TASK;
            write!(
                stream,
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                resp.len()
            )
            .unwrap();
        });
        let client = CloudTaskClient::new(&base, secret).unwrap();
        let req = CreateCollectionTaskRequest {
            project: "robotics".into(),
            scene: "g1-dex1-tabletop-sim-scene@1".into(),
            robot_type: "unitree_g1_23dof_dex1".into(),
            device_id: Some("g1-sim-01".into()),
            dataflow_template: "g1_sim_vr_collect.yml".into(),
            target_episodes: 20,
            abnormal_ratio: 0.0,
            initial_state_desc: "Starter".into(),
            reset_countdown_sec: 3,
            camera_names: vec!["head_rgb".into(), "left_wrist_rgb".into(), "right_wrist_rgb".into()],
            atomic_steps: Vec::new(),
            assignee: None,
        };
        let created = client.create_task(&req, "idem-key-1").unwrap();
        assert_eq!(created.task_id, "ctask_42");
        srv.join().unwrap();

        // Oversized initial_state_desc rejected locally as PayloadTooLarge.
        let mut huge = req;
        huge.initial_state_desc = "x".repeat(MAX_CREATE_TASK_BYTES + 16);
        assert!(matches!(
            client.create_task(&huge, "idem-big"),
            Err(CloudTaskError::PayloadTooLarge)
        ));
    }

    #[test]
    fn red_green_v203_cloud_http_contract_no_recursion_conflict_codes_and_204_decode() {
        for (status, exp_code, exp_rec) in [
            (302, "E_CLOUD_HTTP_ERROR", false),
            (400, "E_CLOUD_BAD_REQUEST", false),
            (401, "E_CLOUD_UNAUTHORIZED", false),
            (403, "E_CLOUD_FORBIDDEN", false),
            (404, "E_CLOUD_NOT_FOUND", false),
            (405, "E_CLOUD_METHOD_NOT_ALLOWED", false),
            (408, "E_CLOUD_TIMEOUT", true),
            (409, "E_CLOUD_CONFLICT", false),
            (410, "E_CLOUD_GONE", false),
            (413, "E_CLOUD_PAYLOAD_TOO_LARGE", false),
            (415, "E_CLOUD_UNSUPPORTED_MEDIA_TYPE", false),
            (418, "E_CLOUD_CLIENT_ERROR", false),
            (422, "E_CLOUD_VALIDATION_FAILED", false),
            (423, "E_EDIT_LOCKED", true),
            (429, "E_CLOUD_RATE_LIMITED", true),
            (500, "E_CLOUD_SERVER_ERROR", true),
            (502, "E_CLOUD_SERVER_ERROR", true),
            (503, "E_CLOUD_SERVER_ERROR", true),
            (504, "E_CLOUD_TIMEOUT", true),
        ] {
            let err = CloudTaskError::from_http_status(status);
            let c = err.contract();
            assert_eq!(c.error_code, exp_code, "status={status}");
            assert_eq!(c.recoverable, exp_rec, "status={status}");
        }

        assert_eq!(
            CloudTaskError::from_status_and_body(409, br#"{"error_code":"E_PROJECT_HAS_TASKS"}"#)
                .contract()
                .error_code,
            "E_PROJECT_HAS_TASKS"
        );
        assert_eq!(
            CloudTaskError::from_status_and_body(409, br#"{"error_code":"E_TASK_NOT_DELETABLE"}"#)
                .contract()
                .error_code,
            "E_TASK_NOT_DELETABLE"
        );
        assert_eq!(
            CloudTaskError::from_status_and_body(409, br#"{"error_code":"OTHER"}"#)
                .contract()
                .error_code,
            "E_CLOUD_CONFLICT"
        );

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let srv = thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });
        let client = CloudTaskClient::new(&base, "tok-204").unwrap();
        client.logout().unwrap();
        client.delete_project("demo-proj").unwrap();
        client.delete_task("task-1").unwrap();
        client.release_dataset_lease("ds-1", "lease-1").unwrap();
        srv.join().unwrap();
    }

    #[test]
    fn red_green_issue150_upload_timeout_scales_with_archive_size() {
        assert_eq!(compute_episode_upload_timeout(0), Duration::from_secs(60));
        assert_eq!(
            compute_episode_upload_timeout(128 * 1024 * 1024),
            Duration::from_secs(188)
        );
        assert_eq!(
            compute_episode_upload_timeout(512 * 1024 * 1024),
            Duration::from_secs(572)
        );
        assert_eq!(
            compute_episode_upload_timeout(10 * 1024 * 1024 * 1024),
            Duration::from_secs(1800)
        );
    }
}
