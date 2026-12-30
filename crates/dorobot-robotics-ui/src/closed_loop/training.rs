//! Remote training worker client for separate site-LAN Linux `RTX 5090` hosts.
//!
//! Never silently falls back to the operator's local Windows PC; tolerates transient
//! reconnects while polling remote job state and validates 64-char SHA-256 outputs.

use super::compute_nodes::{
    ComputeNodeConfig, ComputeNodeLiveSnapshot, ComputeNodeStore, JobArtifactsResponse,
    JobTelemetrySnapshot, NodeRuntimeSecret, NodeStatusResponse, NodeTransportMode,
};
use super::release::{QaMetrics, RecordingReleaseAdapter, ReleaseManifest};
use super::{
    is_valid_sha256_hex, ClosedLoopIntent, ClosedLoopState, EnvironmentMode, RobotProfileId,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;
use subtle::ConstantTimeEq;

const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;
const MAX_CHECKPOINT_TAR_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrainingTransport {
    #[default]
    Http,
    Ssh,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrainingTargetConfig {
    pub host_url: String,
    pub transport: TrainingTransport,
    #[serde(skip_serializing)]
    pub bearer_token: Option<String>,
    pub allow_local_fallback: bool,
    #[serde(default)]
    pub pinned_tls_cert_sha256: Option<String>,
}

impl std::fmt::Debug for TrainingTargetConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrainingTargetConfig")
            .field("host_url", &self.host_url)
            .field("transport", &self.transport)
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("allow_local_fallback", &self.allow_local_fallback)
            .field("pinned_tls_cert_sha256", &self.pinned_tls_cert_sha256)
            .finish()
    }
}

impl Default for TrainingTargetConfig {
    fn default() -> Self {
        Self {
            host_url: String::new(),
            transport: TrainingTransport::Http,
            bearer_token: None,
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        }
    }
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum TrainingError {
    #[error("Silent local Windows/host fallback is forbidden for closed-loop training")]
    LocalFallbackForbidden,
    #[error("Invalid remote training target configuration: {0}")]
    InvalidConfig(String),
    #[error("Invalid training job request: {0}")]
    InvalidRequest(String),
    #[error("Training gateway busy: {0}")]
    Busy(String),
    #[error("Duplicate training job id: {0}")]
    DuplicateJob(String),
    #[error("Training resource not found: {0}")]
    NotFound(String),
    #[error("Training payload too large: {0}")]
    PayloadTooLarge(String),
    #[error("Unsupported media type: {0}")]
    UnsupportedMediaType(String),
    #[error("Training release invalid ({code}): {detail}")]
    ReleaseInvalid {
        code: &'static str,
        detail: String,
    },
    #[error("Unsupported remote training transport: {0}")]
    UnsupportedTransport(&'static str),
    #[error("Remote training authentication failed: {0}")]
    Unauthorized(String),
    #[error("Remote training request timed out: {0}")]
    Timeout(String),
    #[error("Training service is stopping: {0}")]
    ServiceStopping(String),
    #[error("Remote training endpoint unreachable: {0}")]
    Unreachable(String),
    #[error("Remote training request cancelled")]
    Cancelled,
    #[error("Transport error: {0}")]
    Transport(String),
    #[error("Internal training error: {0}")]
    Internal(String),
}

impl TrainingError {
    /// Unified error contract table: `(http_status_code, error_code, recoverable)`.
    pub const fn contract(&self) -> (u16, &'static str, bool) {
        match self {
            Self::LocalFallbackForbidden => (400, "E_LOCAL_FALLBACK_FORBIDDEN", false),
            Self::InvalidConfig(_) | Self::InvalidRequest(_) => (400, "E_INPUT_INVALID", false),
            Self::Busy(_) => (409, "E_BUSY", true),
            Self::DuplicateJob(_) => (409, "E_DUPLICATE_JOB", false),
            Self::NotFound(_) => (404, "E_NOT_FOUND", false),
            Self::PayloadTooLarge(_) => (413, "E_PAYLOAD_TOO_LARGE", false),
            Self::UnsupportedMediaType(_) => (415, "E_UNSUPPORTED_MEDIA_TYPE", false),
            Self::ReleaseInvalid { code, .. } => (422, code, false),
            Self::UnsupportedTransport(_) => (400, "E_UNSUPPORTED_TRANSPORT", false),
            Self::Unauthorized(_) => (401, "E_UNAUTHORIZED", false),
            Self::Timeout(_) => (504, "E_TRAIN_TIMEOUT", true),
            Self::ServiceStopping(_) => (503, "E_SERVICE_STOPPING", true),
            Self::Unreachable(_) => (503, "E_TRAIN_UNREACHABLE", true),
            Self::Cancelled => (499, "E_CANCELLED", true),
            Self::Transport(_) => (502, "E_TRAIN_TRANSPORT", true),
            Self::Internal(_) => (500, "E_INTERNAL", false),
        }
    }

    pub const fn is_permanent(&self) -> bool {
        !self.contract().2
    }
}

/// Shared Gate B S3 status-to-`TrainingError` mapping for both in-process and HTTP clients.
pub(crate) fn map_gateway_status_to_training_error(
    status: u16,
    code: Option<&str>,
    detail: String,
) -> TrainingError {
    match status {
        401 | 403 => TrainingError::Unauthorized(detail),
        404 => TrainingError::NotFound(detail),
        409 => {
            if code == Some("E_DUPLICATE_JOB") {
                TrainingError::DuplicateJob(detail)
            } else {
                TrainingError::Busy(detail)
            }
        }
        413 => TrainingError::PayloadTooLarge(detail),
        415 => TrainingError::UnsupportedMediaType(detail),
        422 => {
            let stable_code = match code {
                Some("E_RELEASE_SHA_MISMATCH") => "E_RELEASE_SHA_MISMATCH",
                Some("E_PROVENANCE_MISMATCH") => "E_PROVENANCE_MISMATCH",
                Some("E_DIGEST_MISMATCH") => "E_DIGEST_MISMATCH",
                _ => "E_RELEASE_INVALID",
            };
            TrainingError::ReleaseInvalid {
                code: stable_code,
                detail,
            }
        }
        408 | 504 => TrainingError::Timeout(detail),
        429 => TrainingError::Unreachable(detail),
        503 => {
            if code == Some("E_SERVICE_STOPPING") {
                TrainingError::ServiceStopping(detail)
            } else {
                TrainingError::Unreachable(detail)
            }
        }
        499 => TrainingError::Cancelled,
        500 => TrainingError::Internal(detail),
        400 | 410 => TrainingError::InvalidRequest(detail),
        _ => TrainingError::Transport(detail),
    }
}

pub fn is_valid_job_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_loopback_http_host(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]"
    )
}

/// Build a canonical POSIX ustar tar archive from a verified release directory.
///
/// Re-verifies the manifest and per-file SHA-256 digests while reading each file
/// so the uploaded tar cannot drift from `manifest.bundle_sha256`.
pub fn pack_verified_release_tar(
    expected_root: &Path,
    manifest: &ReleaseManifest,
) -> Result<Vec<u8>, TrainingError> {
    use sha2::{Digest, Sha256};

    RecordingReleaseAdapter::verify_release_at(manifest, expected_root).map_err(|err| {
        TrainingError::InvalidRequest(format!("release verification failed: {err}"))
    })?;

    fn write_octal(field: &mut [u8], val: u64) {
        let width = field.len() - 1;
        let s = format!("{val:0width$o}");
        let bytes = s.as_bytes();
        let start = width.saturating_sub(bytes.len());
        for b in &mut field[..width] {
            *b = b'0';
        }
        field[start..width].copy_from_slice(&bytes[bytes.len().saturating_sub(width)..]);
        field[width] = 0;
    }

    fn push_ustar_entry(
        out: &mut Vec<u8>,
        rel_path: &str,
        data: &[u8],
    ) -> Result<(), TrainingError> {
        if rel_path.is_empty()
            || rel_path.starts_with('/')
            || rel_path.contains('\\')
            || rel_path.contains(':')
            || rel_path.contains('\0')
            || rel_path.split('/').any(|s| s.is_empty() || s == "." || s == "..")
        {
            return Err(TrainingError::InvalidRequest(format!(
                "unsafe tar entry path: {rel_path:?}"
            )));
        }
        let mut header = [0u8; 512];
        let raw_path = rel_path.as_bytes();
        if raw_path.len() <= 100 {
            header[..raw_path.len()].copy_from_slice(raw_path);
        } else {
            let mut split_at = None;
            for (i, &b) in raw_path.iter().enumerate() {
                if b == b'/' && i <= 155 && (raw_path.len() - i - 1) <= 100 {
                    split_at = Some(i);
                }
            }
            let Some(pos) = split_at else {
                return Err(TrainingError::InvalidRequest(format!(
                    "tar entry path exceeds POSIX ustar 100/155 limits: {rel_path:?}"
                )));
            };
            let prefix = &raw_path[..pos];
            let name = &raw_path[pos + 1..];
            header[..name.len()].copy_from_slice(name);
            header[345..345 + prefix.len()].copy_from_slice(prefix);
        }
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        write_octal(&mut header[124..136], data.len() as u64);
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let chksum: u32 = header.iter().map(|&b| b as u32).sum();
        let chksum_str = format!("{chksum:06o}\0 ");
        header[148..156].copy_from_slice(chksum_str.as_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        if pad > 0 {
            out.resize(out.len() + pad, 0);
        }
        Ok(())
    }

    let mut out = Vec::new();
    const MAX_RELEASE_TAR_BYTES: usize = 512 * 1024 * 1024;
    for (rel_path, expected_sha) in &manifest.files {
        let mut full_path = expected_root.to_path_buf();
        for seg in rel_path.split('/') {
            full_path.push(seg);
        }
        let meta = std::fs::symlink_metadata(&full_path).map_err(|e| {
            TrainingError::InvalidRequest(format!("failed to stat release file {rel_path}: {e}"))
        })?;
        if meta.file_type().is_symlink() {
            return Err(TrainingError::InvalidRequest(format!(
                "symbolic links are forbidden in release tar: {rel_path}"
            )));
        }
        if meta.len().saturating_add(out.len() as u64).saturating_add(1536)
            > MAX_RELEASE_TAR_BYTES as u64
        {
            return Err(TrainingError::InvalidRequest(
                "release tar exceeds 512 MiB size limit".into(),
            ));
        }
        let data = std::fs::read(&full_path).map_err(|e| {
            TrainingError::InvalidRequest(format!("failed to read release file {rel_path}: {e}"))
        })?;
        let mut hasher = Sha256::new();
        hasher.update(&data);
        let actual_sha = format!("{:x}", hasher.finalize());
        if &actual_sha != expected_sha {
            return Err(TrainingError::InvalidRequest(format!(
                "release file changed during tar pack: {rel_path}"
            )));
        }
        let padded = data.len().div_ceil(512).saturating_mul(512);
        if out
            .len()
            .saturating_add(512)
            .saturating_add(padded)
            .saturating_add(1024)
            > MAX_RELEASE_TAR_BYTES
        {
            return Err(TrainingError::InvalidRequest(
                "release tar exceeds 512 MiB size limit".into(),
            ));
        }
        push_ustar_entry(&mut out, rel_path, &data)?;
    }

    let mut sanitized_manifest = manifest.clone();
    sanitized_manifest.dataset_root = PathBuf::new();
    let manifest_bytes = serde_json::to_vec_pretty(&sanitized_manifest)
        .map_err(|e| TrainingError::Internal(format!("manifest serialization failed: {e}")))?;
    let manifest_padded = manifest_bytes.len().div_ceil(512).saturating_mul(512);
    if out
        .len()
        .saturating_add(512)
        .saturating_add(manifest_padded)
        .saturating_add(1024)
        > MAX_RELEASE_TAR_BYTES
    {
        return Err(TrainingError::InvalidRequest(
            "release tar exceeds 512 MiB size limit".into(),
        ));
    }
    push_ustar_entry(
        &mut out,
        RecordingReleaseAdapter::MANIFEST_FILENAME,
        &manifest_bytes,
    )?;

    // Two 512-byte zero blocks terminate the POSIX tar stream.
    out.resize(out.len() + 1024, 0);
    Ok(out)
}

impl TrainingTargetConfig {
    pub fn validate(&self) -> Result<(), TrainingError> {
        if self.allow_local_fallback {
            return Err(TrainingError::LocalFallbackForbidden);
        }
        let target = self.host_url.trim();
        if target.is_empty() {
            return Err(TrainingError::InvalidConfig(
                "host_url must not be empty".into(),
            ));
        }
        if target.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(TrainingError::InvalidConfig(
                "host_url must not contain whitespace or control characters".into(),
            ));
        }
        if let Some(tok) = self.bearer_token.as_deref() {
            if !tok.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
                return Err(TrainingError::InvalidConfig(
                    "bearer_token must contain only printable non-whitespace ASCII characters"
                        .into(),
                ));
            }
        }
        if let Some(pin) = self.pinned_tls_cert_sha256.as_deref().filter(|s| !s.trim().is_empty()) {
            if !is_valid_sha256_hex(pin.trim()) {
                return Err(TrainingError::InvalidConfig(
                    "pinned_tls_cert_sha256 must be 64 lowercase hex characters".into(),
                ));
            }
        }
        match self.transport {
            TrainingTransport::Http => {
                if target.contains('?') || target.contains('#') {
                    return Err(TrainingError::InvalidConfig(
                        "HTTP training target must not contain query or fragment".into(),
                    ));
                }
                let Some(rest) = target
                    .strip_prefix("https://")
                    .or_else(|| target.strip_prefix("http://"))
                else {
                    return Err(TrainingError::InvalidConfig(
                        "HTTP training target must start with http:// or https://".into(),
                    ));
                };
                let authority = rest.split('/').next().unwrap_or("");
                if authority.is_empty()
                    || authority.starts_with(['?', '#'])
                    || authority.contains('@')
                {
                    return Err(TrainingError::InvalidConfig(
                        "HTTP training target must specify a valid host without embedded credentials".into(),
                    ));
                }
                if !is_loopback_http_host(target) {
                    if !target.starts_with("https://") {
                        return Err(TrainingError::InvalidConfig(
                            "Cleartext http:// is forbidden for non-loopback training hosts (use https:// with bearer_token)".into(),
                        ));
                    }
                    if !self
                        .bearer_token
                        .as_deref()
                        .is_some_and(|t| !t.trim().is_empty())
                    {
                        return Err(TrainingError::InvalidConfig(
                            "Non-loopback https:// training target requires a non-empty bearer_token".into(),
                        ));
                    }
                }
            }
            TrainingTransport::Ssh => {
                if target.starts_with('-')
                    || target
                        .strip_prefix("ssh://")
                        .is_some_and(|rest| rest.starts_with('-'))
                {
                    return Err(TrainingError::InvalidConfig(
                        "SSH training target must not start with '-'".into(),
                    ));
                }
                if !(target.starts_with("ssh://") || target.contains('@')) {
                    return Err(TrainingError::InvalidConfig(
                        "SSH training target must specify user@host or ssh://".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrainingJobRequest {
    pub job_id: String,
    pub dataset_release_sha256: String,
    pub dataset_uri: String,
    pub robot: RobotProfileId,
    #[serde(default)]
    pub profile_id: String,
    pub provenance: EnvironmentMode,
    pub policy_arch: String,
    pub epochs: u32,
}

impl TrainingJobRequest {
    pub fn from_verified_release_at(
        job_id: impl Into<String>,
        expected_root: &std::path::Path,
        manifest: &ReleaseManifest,
        dataset_uri: impl Into<String>,
        policy_arch: impl Into<String>,
        epochs: u32,
    ) -> Result<Self, TrainingError> {
        RecordingReleaseAdapter::verify_release_at(manifest, expected_root).map_err(|err| {
            TrainingError::InvalidRequest(format!("release verification failed: {err}"))
        })?;
        let req = Self {
            job_id: job_id.into(),
            dataset_release_sha256: manifest.bundle_sha256.clone(),
            dataset_uri: dataset_uri.into(),
            robot: manifest.robot,
            profile_id: manifest.profile_id.clone(),
            provenance: manifest.provenance,
            policy_arch: policy_arch.into(),
            epochs,
        };
        req.validate()?;
        Ok(req)
    }

    pub fn validate(&self) -> Result<(), TrainingError> {
        if !is_valid_job_id(&self.job_id) {
            return Err(TrainingError::InvalidRequest(
                "job_id must be 1..=128 chars of [A-Za-z0-9._-] and not '.' or '..'".into(),
            ));
        }
        if !is_valid_sha256_hex(&self.dataset_release_sha256) {
            return Err(TrainingError::InvalidRequest(
                "dataset_release_sha256 must be 64 lowercase hex characters".into(),
            ));
        }
        if RobotProfileId::from_profile_id(&self.profile_id) != Some(self.robot) {
            return Err(TrainingError::InvalidRequest(format!(
                "profile_id {:?} does not match robot {:?}",
                self.profile_id, self.robot
            )));
        }
        if self.dataset_uri.trim().is_empty() {
            return Err(TrainingError::InvalidRequest(
                "dataset_uri must not be empty".into(),
            ));
        }
        if self.dataset_uri.contains('\\') {
            return Err(TrainingError::InvalidRequest(
                "dataset_uri must not contain backslashes".into(),
            ));
        }
        if self.policy_arch.trim().is_empty() {
            return Err(TrainingError::InvalidRequest(
                "policy_arch must not be empty".into(),
            ));
        }
        if self.epochs == 0 {
            return Err(TrainingError::InvalidRequest("epochs must be > 0".into()));
        }
        Ok(())
    }

    pub fn validate_for_target(&self, config: &TrainingTargetConfig) -> Result<(), TrainingError> {
        self.validate()?;
        if self
            .dataset_uri
            .trim()
            .to_ascii_lowercase()
            .starts_with("file://")
            && !is_loopback_http_host(&config.host_url)
        {
            return Err(TrainingError::InvalidRequest(
                "file:// dataset_uri is forbidden for non-loopback training targets; upload the verified release tar instead".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum TrainingJobPhase {
    #[default]
    Idle,
    Queued,
    Preparing,
    Running {
        epoch: u32,
        total_epochs: u32,
        loss: f64,
    },
    Evaluating,
    Succeeded {
        checkpoint_sha256: String,
        #[serde(default)]
        dataset_release_sha256: String,
        provenance: EnvironmentMode,
        eval_summary: String,
    },
    Failed {
        reason: String,
    },
    Cancelled,
}

impl TrainingJobPhase {
    pub const fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded { .. } | Self::Failed { .. } | Self::Cancelled
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteTrainingSnapshot {
    pub job_id: Option<String>,
    pub phase: TrainingJobPhase,
    pub endpoint: String,
    pub reconnect_attempts: u32,
    pub connected: bool,
    pub last_error: Option<String>,
}

pub trait TrainingTransportClient: Send {
    fn upload_release(
        &mut self,
        _expected_root: &Path,
        _manifest: &ReleaseManifest,
    ) -> Result<String, TrainingError> {
        Err(TrainingError::UnsupportedTransport(
            "release upload not implemented",
        ))
    }
    fn submit(&mut self, req: &TrainingJobRequest) -> Result<String, TrainingError>;
    fn poll_status(&mut self, job_id: &str) -> Result<TrainingJobPhase, TrainingError>;
    fn cancel(&mut self, job_id: &str) -> Result<(), TrainingError>;
    fn node_status(&mut self) -> Result<NodeStatusResponse, TrainingError> {
        Err(TrainingError::UnsupportedTransport(
            "node_status not implemented",
        ))
    }
    fn poll_telemetry(
        &mut self,
        _job_id: &str,
        _since_step: u64,
        _log_cursor: usize,
    ) -> Result<JobTelemetrySnapshot, TrainingError> {
        Err(TrainingError::UnsupportedTransport(
            "poll_telemetry not implemented",
        ))
    }
    fn get_artifacts(&mut self, _job_id: &str) -> Result<JobArtifactsResponse, TrainingError> {
        Err(TrainingError::UnsupportedTransport(
            "get_artifacts not implemented",
        ))
    }
    fn download_checkpoint_tar(
        &mut self,
        _job_id: &str,
    ) -> Result<(Vec<u8>, String), TrainingError> {
        Err(TrainingError::UnsupportedTransport(
            "download_checkpoint_tar not implemented",
        ))
    }
}

#[derive(Debug)]
struct PinnedCertVerifier {
    expected_sha256: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl PinnedCertVerifier {
    fn from_hex(hex_str: &str) -> Result<Self, TrainingError> {
        let trimmed = hex_str.trim();
        if !is_valid_sha256_hex(trimmed) {
            return Err(TrainingError::InvalidConfig(
                "pinned_tls_cert_sha256 must be 64 lowercase hex characters".into(),
            ));
        }
        let mut out = [0u8; 32];
        for i in 0..32 {
            out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16)
                .map_err(|_| TrainingError::InvalidConfig("invalid hex in cert pin".into()))?;
        }
        Ok(Self {
            expected_sha256: out,
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        })
    }
}

impl rustls::client::danger::ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls_pki_types::CertificateDer<'_>,
        _intermediates: &[rustls_pki_types::CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let digest = Sha256::digest(end_entity.as_ref());
        if bool::from(digest.as_slice().ct_eq(&self.expected_sha256)) {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "server TLS certificate SHA-256 does not match pinned fingerprint".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Deserialize)]
struct SubmitResponse {
    job_id: String,
}

#[derive(Deserialize)]
struct UploadReleaseResponse {
    dataset_uri: String,
    dataset_release_sha256: String,
}

pub struct HttpTrainingClient {
    base_url: String,
    bearer_token: Option<String>,
    agent: ureq::Agent,
    upload_agent: ureq::Agent,
}

impl HttpTrainingClient {
    pub fn from_config(config: &TrainingTargetConfig) -> Result<Self, TrainingError> {
        if config.transport != TrainingTransport::Http {
            return Err(TrainingError::InvalidConfig(
                "HttpTrainingClient requires TrainingTransport::Http".into(),
            ));
        }
        config.validate()?;
        let pinned_cfg = if let Some(pin) = config
            .pinned_tls_cert_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let verifier = Arc::new(PinnedCertVerifier::from_hex(pin)?);
            let provider = Arc::clone(&verifier.provider);
            let tls_cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| TrainingError::InvalidConfig(format!("rustls init failed: {e}")))?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth();
            Some(Arc::new(tls_cfg))
        } else {
            None
        };
        let mut agent_b = ureq::AgentBuilder::new()
            .redirects(0)
            .try_proxy_from_env(false)
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(5))
            .timeout_write(Duration::from_secs(5))
            .timeout(Duration::from_secs(15));
        let mut upload_b = ureq::AgentBuilder::new()
            .redirects(0)
            .try_proxy_from_env(false)
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(30))
            .timeout_write(Duration::from_secs(30))
            .timeout(Duration::from_secs(120));
        if let Some(tls_cfg) = pinned_cfg {
            agent_b = agent_b.tls_config(Arc::clone(&tls_cfg));
            upload_b = upload_b.tls_config(tls_cfg);
        }
        Ok(Self {
            base_url: config.host_url.trim().trim_end_matches('/').to_string(),
            bearer_token: config.bearer_token.clone(),
            agent: agent_b.build(),
            upload_agent: upload_b.build(),
        })
    }

    fn apply_auth(&self, mut req: ureq::Request) -> ureq::Request {
        if let Some(token) = self.bearer_token.as_deref().filter(|t| !t.is_empty()) {
            req = req.set("Authorization", &format!("Bearer {token}"));
        }
        req
    }

    fn parse_error_code(resp: ureq::Response) -> Option<String> {
        let mut buf = Vec::new();
        if resp.into_reader().take(4096).read_to_end(&mut buf).is_err() || buf.is_empty() {
            return None;
        }
        let val: serde_json::Value = serde_json::from_slice(&buf).ok()?;
        let code = val.get("error_code")?.as_str()?.trim();
        if !code.is_empty()
            && code.len() <= 64
            && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            Some(code.to_string())
        } else {
            None
        }
    }

    fn sanitize_ureq_error(err: ureq::Error) -> TrainingError {
        match err {
            ureq::Error::Status(code, resp) => {
                let parsed_code = Self::parse_error_code(resp);
                let detail = match parsed_code.as_deref() {
                    Some(c) => format!("HTTP {code} [{c}]"),
                    None => format!("HTTP {code}"),
                };
                map_gateway_status_to_training_error(code, parsed_code.as_deref(), detail)
            }
            ureq::Error::Transport(transport) => {
                let kind = transport.kind();
                let desc = format!("transport error ({kind:?})");
                match kind {
                    ureq::ErrorKind::Dns | ureq::ErrorKind::ConnectionFailed => {
                        TrainingError::Unreachable(desc)
                    }
                    ureq::ErrorKind::Io => {
                        if transport.message().is_some_and(|m| {
                            let low = m.to_ascii_lowercase();
                            low.contains("timed out") || low.contains("timeout")
                        }) {
                            TrainingError::Timeout(desc)
                        } else {
                            TrainingError::Unreachable(desc)
                        }
                    }
                    _ => TrainingError::Transport(desc),
                }
            }
        }
    }

    fn read_json<T: serde::de::DeserializeOwned>(
        resp: Result<ureq::Response, ureq::Error>,
    ) -> Result<T, TrainingError> {
        let ok = match resp {
            Ok(r) if (200..300).contains(&r.status()) => r,
            Ok(r) => {
                let code = r.status();
                return Err(Self::sanitize_ureq_error(ureq::Error::Status(code, r)));
            }
            Err(err) => return Err(Self::sanitize_ureq_error(err)),
        };
        let mut bytes = Vec::new();
        ok.into_reader()
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|io_err| match io_err.kind() {
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => {
                    TrainingError::Timeout("response read timed out".into())
                }
                std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::UnexpectedEof => {
                    TrainingError::Unreachable(format!("response read interrupted ({:?})", io_err.kind()))
                }
                _ => TrainingError::Transport("response read failed".into()),
            })?;
        if bytes.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(TrainingError::Transport("Response exceeds 1 MiB limit".into()));
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| TrainingError::Transport("invalid JSON response".into()))
    }
}

impl TrainingTransportClient for HttpTrainingClient {
    fn upload_release(
        &mut self,
        expected_root: &Path,
        manifest: &ReleaseManifest,
    ) -> Result<String, TrainingError> {
        let tar_bytes = pack_verified_release_tar(expected_root, manifest)?;
        let url = format!("{}/v1/releases/upload", self.base_url);
        let http_req = self
            .apply_auth(self.upload_agent.post(&url))
            .set("Content-Type", "application/x-tar")
            .set("X-Release-Sha256", &manifest.bundle_sha256);
        let parsed: UploadReleaseResponse = Self::read_json(http_req.send_bytes(&tar_bytes))?;
        if parsed.dataset_release_sha256 != manifest.bundle_sha256 {
            return Err(TrainingError::Transport(
                "Remote server returned mismatched dataset_release_sha256".into(),
            ));
        }
        if parsed.dataset_uri.trim().is_empty() || parsed.dataset_uri.contains('\\') {
            return Err(TrainingError::Transport(
                "Remote server returned invalid dataset_uri".into(),
            ));
        }
        Ok(parsed.dataset_uri)
    }

    fn submit(&mut self, req: &TrainingJobRequest) -> Result<String, TrainingError> {
        if !is_valid_job_id(&req.job_id) {
            return Err(TrainingError::InvalidRequest("Invalid training job_id".into()));
        }
        let url = format!("{}/v1/training/jobs", self.base_url);
        let body = serde_json::to_string(req)
            .map_err(|_| TrainingError::Internal("request serialization failed".into()))?;
        let http_req = self
            .apply_auth(self.agent.post(&url))
            .set("Content-Type", "application/json");
        let parsed: SubmitResponse = Self::read_json(http_req.send_string(&body))?;
        if !is_valid_job_id(&parsed.job_id) {
            return Err(TrainingError::Transport(
                "Remote server returned invalid job_id".into(),
            ));
        }
        Ok(parsed.job_id)
    }

    fn poll_status(&mut self, job_id: &str) -> Result<TrainingJobPhase, TrainingError> {
        if !is_valid_job_id(job_id) {
            return Err(TrainingError::InvalidRequest("Invalid training job_id".into()));
        }
        let url = format!("{}/v1/training/jobs/{job_id}", self.base_url);
        let http_req = self.apply_auth(self.agent.get(&url));
        Self::read_json(http_req.call())
    }

    fn cancel(&mut self, job_id: &str) -> Result<(), TrainingError> {
        if !is_valid_job_id(job_id) {
            return Err(TrainingError::InvalidRequest("Invalid training job_id".into()));
        }
        let url = format!("{}/v1/training/jobs/{job_id}/cancel", self.base_url);
        let http_req = self
            .apply_auth(self.agent.post(&url))
            .set("Content-Type", "application/json");
        match http_req.send_string("{}") {
            Ok(r) if (200..300).contains(&r.status()) => Ok(()),
            Ok(r) => {
                let code = r.status();
                Err(Self::sanitize_ureq_error(ureq::Error::Status(code, r)))
            }
            Err(err) => Err(Self::sanitize_ureq_error(err)),
        }
    }

    fn node_status(&mut self) -> Result<NodeStatusResponse, TrainingError> {
        let url = format!("{}/v1/node/status", self.base_url);
        let http_req = self.apply_auth(self.agent.get(&url));
        Self::read_json(http_req.call())
    }

    fn poll_telemetry(
        &mut self,
        job_id: &str,
        since_step: u64,
        log_cursor: usize,
    ) -> Result<JobTelemetrySnapshot, TrainingError> {
        if !is_valid_job_id(job_id) {
            return Err(TrainingError::InvalidRequest("Invalid training job_id".into()));
        }
        let url = format!(
            "{}/v1/training/jobs/{job_id}/telemetry?since_step={since_step}&log_cursor={log_cursor}",
            self.base_url
        );
        let http_req = self.apply_auth(self.agent.get(&url));
        Self::read_json(http_req.call())
    }

    fn get_artifacts(&mut self, job_id: &str) -> Result<JobArtifactsResponse, TrainingError> {
        if !is_valid_job_id(job_id) {
            return Err(TrainingError::InvalidRequest("Invalid training job_id".into()));
        }
        let url = format!("{}/v1/training/jobs/{job_id}/artifacts", self.base_url);
        let http_req = self.apply_auth(self.agent.get(&url));
        Self::read_json(http_req.call())
    }

    fn download_checkpoint_tar(
        &mut self,
        job_id: &str,
    ) -> Result<(Vec<u8>, String), TrainingError> {
        if !is_valid_job_id(job_id) {
            return Err(TrainingError::InvalidRequest("Invalid training job_id".into()));
        }
        let url = format!("{}/v1/training/jobs/{job_id}/checkpoint.tar", self.base_url);
        let http_req = self.apply_auth(self.upload_agent.get(&url));
        let ok = match http_req.call() {
            Ok(r) if (200..300).contains(&r.status()) => r,
            Ok(r) => {
                let code = r.status();
                return Err(Self::sanitize_ureq_error(ureq::Error::Status(code, r)));
            }
            Err(err) => return Err(Self::sanitize_ureq_error(err)),
        };
        let header_sha = ok
            .header("X-Checkpoint-Sha256")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mut bytes = Vec::new();
        ok.into_reader()
            .take(MAX_CHECKPOINT_TAR_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|io_err| match io_err.kind() {
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => {
                    TrainingError::Timeout("checkpoint download timed out".into())
                }
                _ => TrainingError::Unreachable("checkpoint download interrupted".into()),
            })?;
        if bytes.len() as u64 > MAX_CHECKPOINT_TAR_BYTES {
            return Err(TrainingError::PayloadTooLarge(
                "checkpoint tar exceeds 512 MiB limit".into(),
            ));
        }
        Ok((bytes, header_sha))
    }
}

pub struct RemoteTrainingWorker {
    config: TrainingTargetConfig,
    client: Box<dyn TrainingTransportClient>,
    snapshot: RemoteTrainingSnapshot,
    submitted_provenance: Option<EnvironmentMode>,
    submitted_dataset_sha256: Option<String>,
    last_training_error: Option<TrainingError>,
}

impl RemoteTrainingWorker {
    pub fn from_config(config: TrainingTargetConfig) -> Result<Self, TrainingError> {
        config.validate()?;
        match config.transport {
            TrainingTransport::Http => Self::from_http_config(config),
            TrainingTransport::Ssh => Err(TrainingError::UnsupportedTransport("ssh")),
        }
    }

    pub fn from_http_config(config: TrainingTargetConfig) -> Result<Self, TrainingError> {
        let client = HttpTrainingClient::from_config(&config)?;
        Self::with_client(config, Box::new(client))
    }

    pub(crate) fn with_client(
        config: TrainingTargetConfig,
        client: Box<dyn TrainingTransportClient>,
    ) -> Result<Self, TrainingError> {
        config.validate()?;
        let endpoint = config.host_url.clone();
        Ok(Self {
            config,
            client,
            snapshot: RemoteTrainingSnapshot {
                endpoint,
                ..Default::default()
            },
            submitted_provenance: None,
            submitted_dataset_sha256: None,
            last_training_error: None,
        })
    }

    pub(crate) fn with_in_process_client(
        endpoint: impl Into<String>,
        client: Box<dyn TrainingTransportClient>,
    ) -> Self {
        let ep = endpoint.into();
        Self {
            config: TrainingTargetConfig {
                host_url: ep.clone(),
                transport: TrainingTransport::Http,
                bearer_token: None,
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            },
            client,
            snapshot: RemoteTrainingSnapshot {
                endpoint: ep,
                connected: true,
                ..Default::default()
            },
            submitted_provenance: None,
            submitted_dataset_sha256: None,
            last_training_error: None,
        }
    }

    pub fn config(&self) -> &TrainingTargetConfig {
        &self.config
    }

    pub fn snapshot(&self) -> &RemoteTrainingSnapshot {
        &self.snapshot
    }

    #[cfg(test)]
    pub(crate) fn submitted_dataset_sha256(&self) -> Option<&str> {
        self.submitted_dataset_sha256.as_deref()
    }

    pub fn submit(&mut self, req: &TrainingJobRequest) -> Result<String, TrainingError> {
        req.validate_for_target(&self.config)?;
        if self.snapshot.job_id.is_some()
            && !self.snapshot.phase.is_terminal()
            && self.snapshot.phase != TrainingJobPhase::Idle
        {
            return Err(TrainingError::InvalidRequest(
                "an active remote training job is already running".into(),
            ));
        }
        let job_id = self.client.submit(req)?;
        self.submitted_provenance = Some(req.provenance);
        self.submitted_dataset_sha256 = Some(req.dataset_release_sha256.clone());
        self.snapshot.job_id = Some(job_id.clone());
        self.snapshot.phase = TrainingJobPhase::Queued;
        self.snapshot.connected = true;
        self.snapshot.reconnect_attempts = 0;
        self.snapshot.last_error = None;
        self.last_training_error = None;
        Ok(job_id)
    }

    pub fn poll(&mut self) -> &RemoteTrainingSnapshot {
        let Some(job_id) = self.snapshot.job_id.clone() else {
            return &self.snapshot;
        };
        if self.snapshot.phase.is_terminal() {
            return &self.snapshot;
        }
        match self.client.poll_status(&job_id) {
            Ok(phase) => {
                self.snapshot.connected = true;
                self.snapshot.reconnect_attempts = 0;
                self.snapshot.last_error = None;
                self.last_training_error = None;
                self.snapshot.phase = match phase {
                    TrainingJobPhase::Idle => TrainingJobPhase::Failed {
                        reason: "remote server reported unexpected Idle state for active job"
                            .into(),
                    },
                    TrainingJobPhase::Succeeded {
                        ref checkpoint_sha256,
                        ..
                    } if !is_valid_sha256_hex(checkpoint_sha256) => TrainingJobPhase::Failed {
                        reason: "invalid 64-hex checkpoint_sha256".into(),
                    },
                    TrainingJobPhase::Succeeded {
                        ref dataset_release_sha256,
                        provenance,
                        ..
                    } if self.submitted_provenance != Some(provenance)
                        || (!dataset_release_sha256.is_empty()
                            && self.submitted_dataset_sha256.as_deref()
                                != Some(dataset_release_sha256.as_str()))
                        || dataset_release_sha256.is_empty() =>
                    {
                        TrainingJobPhase::Failed {
                            reason: "remote training provenance or dataset_release_sha256 mismatch"
                                .into(),
                        }
                    }
                    valid => valid,
                };
            }
            Err(err) => {
                self.snapshot.connected = false;
                self.snapshot.last_error = Some(err.to_string());
                if err.is_permanent() {
                    self.last_training_error = Some(err.clone());
                    self.snapshot.phase = TrainingJobPhase::Failed {
                        reason: format!("permanent remote training error: {err}"),
                    };
                } else {
                    // Keep job_id and keep polling remotely on transient transport disruption; NEVER fall back locally.
                    self.snapshot.reconnect_attempts =
                        self.snapshot.reconnect_attempts.saturating_add(1);
                }
            }
        }
        &self.snapshot
    }

    pub fn cancel(&mut self) -> Result<(), TrainingError> {
        let Some(job_id) = self.snapshot.job_id.clone() else {
            return Ok(());
        };
        if self.snapshot.phase.is_terminal() {
            return Ok(());
        }
        self.client.cancel(&job_id)?;
        // Do NOT mark Cancelled locally before the remote server confirms a terminal phase.
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DetachedRemoteJob {
    node_id: String,
    node_config_gen: u64,
    job_id: String,
    submission_uncertain: bool,
}

enum ClosedLoopEvent {
    Snapshot(RemoteTrainingSnapshot),
    Telemetry(JobTelemetrySnapshot),
    NodeLive {
        live: ComputeNodeLiveSnapshot,
        error: Option<TrainingError>,
    },
    NodeProvisioned {
        node_id: String,
        provision_gen: u64,
        updated_node: ComputeNodeConfig,
        data_root: PathBuf,
        tunnel: Option<super::ssh_provision::SshTunnelHandle>,
        secret: NodeRuntimeSecret,
        live: ComputeNodeLiveSnapshot,
        message: String,
    },
    NodeProvisionFailed {
        node_id: String,
        error: TrainingError,
    },
    NodeTunnelReconnected {
        node_id: String,
        provision_gen: u64,
        tunnel: super::ssh_provision::SshTunnelHandle,
        secret: NodeRuntimeSecret,
        live: ComputeNodeLiveSnapshot,
        message: String,
    },
    NodeTunnelReconnectFailed {
        node_id: String,
        error: TrainingError,
    },
    NodeDecommissioned {
        node_id: String,
        data_root: PathBuf,
        message: String,
    },
    NodeDecommissionFailed {
        node_id: String,
        error: TrainingError,
    },
    DetachedCancelDone {
        request_id: u64,
        node_id: String,
        job_id: String,
        node_config_gen: u64,
        result: Result<(), TrainingError>,
    },
    LocalProbe(crate::managed_services::ManagedServiceStatus),
    ManagedServerAttached {
        child: Option<crate::managed_services::ManagedChild>,
        ownership: crate::managed_services::ServiceOwnership,
        endpoint: String,
        token: Option<String>,
        cuda_available: Option<bool>,
        device_label: Option<String>,
        pid: Option<u32>,
    },
    Finished {
        snapshot: RemoteTrainingSnapshot,
        error: Option<TrainingError>,
        tunnel_lost_job: Option<(String, String, bool)>,
    },
}

struct PendingDetachedCancel {
    request_id: u64,
    node_id: String,
    job_id: String,
    node_config_gen: u64,
    error_seq_at_start: u64,
    rx: Receiver<ClosedLoopEvent>,
}

/// Host service owning dataset release manifests and background remote 5090 training polling.
///
/// Note: remote training submit/poll/cancel runs on a background thread; dataset hashing in
/// `BuildRelease*` / `VerifyRelease` / `SubmitVerifiedReleaseTraining` runs synchronously on `dispatch`.
pub struct ClosedLoopService {
    state: ClosedLoopState,
    events_rx: Option<Receiver<ClosedLoopEvent>>,
    probe_rx: Option<Receiver<ClosedLoopEvent>>,
    node_probe_rx: Option<Receiver<ClosedLoopEvent>>,
    node_provision_rx: Option<Receiver<ClosedLoopEvent>>,
    node_reconnect_rx: Option<Receiver<ClosedLoopEvent>>,
    detached_cancel_rx: Option<PendingDetachedCancel>,
    next_detached_cancel_req_id: u64,
    error_seq: u64,
    ssh_tunnels: std::collections::HashMap<String, super::ssh_provision::SshTunnelHandle>,
    node_secrets: std::collections::HashMap<String, NodeRuntimeSecret>,
    node_config_gen: std::collections::HashMap<String, u64>,
    cancel_flag: Option<Arc<AtomicBool>>,
    stop_polling_flag: Option<Arc<AtomicBool>>,
    worker_thread: Option<JoinHandle<()>>,
    retired_workers: Vec<JoinHandle<()>>,
    managed_training: Option<crate::managed_services::ManagedChild>,
    local_gateway: Option<Arc<super::train_gateway::TrainingGatewayCore>>,
    local_gateway_work_dir: Option<PathBuf>,
    active_remote_config: Option<TrainingTargetConfig>,
    active_remote_node_id: Option<String>,
    detached_remote_job: Option<DetachedRemoteJob>,
    last_error_from_node_probe: bool,
    managed_training_ownership: crate::managed_services::ServiceOwnership,
}

impl Default for ClosedLoopService {
    fn default() -> Self {
        Self {
            state: ClosedLoopState::default(),
            events_rx: None,
            probe_rx: None,
            node_probe_rx: None,
            node_provision_rx: None,
            node_reconnect_rx: None,
            detached_cancel_rx: None,
            next_detached_cancel_req_id: 1,
            error_seq: 0,
            ssh_tunnels: std::collections::HashMap::new(),
            node_secrets: std::collections::HashMap::new(),
            node_config_gen: std::collections::HashMap::new(),
            cancel_flag: None,
            stop_polling_flag: None,
            worker_thread: None,
            retired_workers: Vec::new(),
            managed_training: None,
            local_gateway: None,
            local_gateway_work_dir: None,
            active_remote_config: None,
            active_remote_node_id: None,
            detached_remote_job: None,
            last_error_from_node_probe: false,
            managed_training_ownership: crate::managed_services::ServiceOwnership::None,
        }
    }
}

/// Poll `GET /v1/node/status` through an optional SSH loopback tunnel until the forwarding port
/// accepts connections or `timeout` elapses, failing fast if the tunnel child exits early.
fn wait_for_tunnel_node_status(
    target_cfg: &TrainingTargetConfig,
    mut tunnel: Option<&mut super::ssh_provision::SshTunnelHandle>,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<(NodeStatusResponse, u32), TrainingError> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(t) = tunnel.as_deref_mut() {
            if !t.is_alive() {
                return Err(TrainingError::Unreachable(
                    "SSH loopback tunnel exited before remote node became reachable".into(),
                ));
            }
        }
        let t0 = std::time::Instant::now();
        match HttpTrainingClient::from_config(target_cfg).and_then(|mut c| c.node_status()) {
            Ok(st) => return Ok((st, t0.elapsed().as_millis() as u32)),
            Err(err) => {
                let retryable = matches!(
                    err,
                    TrainingError::Unreachable(_)
                        | TrainingError::Timeout(_)
                        | TrainingError::Transport(_)
                );
                if !retryable || std::time::Instant::now() >= deadline {
                    return Err(err);
                }
                std::thread::sleep(poll_interval);
            }
        }
    }
}

fn reconnect_tunnel_blocking<F>(
    node: &ComputeNodeConfig,
    resolved_token: String,
    provision_gen: u64,
    expected_ver: &str,
    timeout: Duration,
    poll_interval: Duration,
    open_tunnel: F,
) -> Result<ClosedLoopEvent, TrainingError>
where
    F: FnOnce(
        &ComputeNodeConfig,
        u16,
    ) -> Result<super::ssh_provision::SshTunnelHandle, TrainingError>,
{
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| TrainingError::Internal(format!("bind local tunnel port failed: {e}")))?;
    let local_port = listener
        .local_addr()
        .map_err(|e| TrainingError::Internal(format!("read local tunnel port failed: {e}")))?
        .port();
    drop(listener);
    let mut tunnel = open_tunnel(node, local_port)?;
    let tunnel_url = tunnel.local_url();
    let target_cfg = node
        .to_target_config(Some(&tunnel_url), Some(resolved_token.clone()))
        .map_err(TrainingError::InvalidConfig)?;
    let (st, rtt_ms) =
        wait_for_tunnel_node_status(&target_cfg, Some(&mut tunnel), timeout, poll_interval)?;
    if st.node_id != node.node_id {
        drop(tunnel);
        return Err(TrainingError::InvalidConfig(format!(
            "Compute node identity mismatch after tunnel reconnect: expected {:?}, remote reported {:?}",
            node.node_id, st.node_id
        )));
    }
    let live = ComputeNodeLiveSnapshot {
        node_id: node.node_id.clone(),
        reachable: true,
        tunnel_local_url: Some(tunnel_url),
        last_heartbeat_utc: Some(
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        ),
        heartbeat_rtt_ms: Some(rtt_ms),
        version_compatible: st.daemon_version == expected_ver,
        daemon_version_remote: Some(st.daemon_version),
        gpus: st.gpus,
        disk_free_gib: st
            .disk_free_bytes
            .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0)),
        disk_total_gib: st
            .disk_total_bytes
            .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0)),
        active_job_id: st.active_job_id,
        last_error: None,
    };
    Ok(ClosedLoopEvent::NodeTunnelReconnected {
        node_id: node.node_id.clone(),
        provision_gen,
        tunnel,
        secret: NodeRuntimeSecret {
            bearer_token: Some(resolved_token),
        },
        live,
        message: format!("Reconnected SSH tunnel to {}", node.node_id),
    })
}

impl ClosedLoopService {
    pub fn state(&self) -> &ClosedLoopState {
        &self.state
    }

    pub fn has_detached_remote_job(&self) -> bool {
        self.detached_remote_job.is_some()
    }

    pub fn has_detached_remote_job_for_node(&self, node_id: &str) -> bool {
        self.detached_remote_job
            .as_ref()
            .is_some_and(|j| j.node_id == node_id)
    }

    /// Re-open ONLY the SSH loopback tunnel for `node_id` without re-provisioning or restarting
    /// the remote daemon, verify `GET /v1/node/status` identity matches `node_id`, and allow
    /// cancelling a detached remote job once the tunnel is restored.
    pub fn reconnect_compute_node_tunnel(&mut self, node_id: String, token: Option<String>) {
        let Some(node) = self
            .state
            .compute_nodes
            .iter()
            .find(|n| n.node_id == node_id)
            .cloned()
        else {
            self.set_plain_error(
                404,
                "E_NOT_FOUND",
                false,
                format!("Unknown compute node: {node_id}"),
            );
            return;
        };
        if let Err(e) = node.validate() {
            self.set_plain_error(400, "E_INPUT_INVALID", false, e);
            return;
        }
        let resolved_token = match token.filter(|t| !t.is_empty()) {
            Some(tok) => {
                if let Err(e) = super::ssh_provision::validate_node_bearer_token(&tok) {
                    self.set_plain_error(400, "E_INPUT_INVALID", false, e.to_string());
                    return;
                }
                tok
            }
            None => match self
                .node_secrets
                .get(&node_id)
                .and_then(|s| s.bearer_token.clone())
                .filter(|t| t.len() >= 32)
            {
                Some(tok) => tok,
                None => {
                    self.set_plain_error(
                        401,
                        "E_UNAUTHORIZED",
                        false,
                        format!("No bearer token available to reconnect tunnel for {node_id}"),
                    );
                    return;
                }
            },
        };
        let provision_gen = self.node_config_gen.get(&node_id).copied().unwrap_or(0);
        let expected_ver = super::train_gateway::DAEMON_VERSION.to_string();
        let (tx, rx) = mpsc::channel();
        self.node_reconnect_rx = Some(rx);
        self.state.node_provision_status = Some(format!("Reconnecting SSH tunnel to {node_id}..."));
        let _ = std::thread::Builder::new()
            .name("compute-node-reconnect".into())
            .spawn(move || {
                let res = reconnect_tunnel_blocking(
                    &node,
                    resolved_token,
                    provision_gen,
                    &expected_ver,
                    Duration::from_secs(6),
                    Duration::from_millis(250),
                    super::ssh_provision::open_ssh_loopback_tunnel,
                );
                match res {
                    Ok(ev) => {
                        let _ = tx.send(ev);
                    }
                    Err(error) => {
                        let _ = tx.send(ClosedLoopEvent::NodeTunnelReconnectFailed {
                            node_id,
                            error,
                        });
                    }
                }
            });
    }

    fn prune_dead_tunnels(&mut self) {
        let mut dead_nodes = Vec::new();
        self.ssh_tunnels.retain(|id, t| {
            let alive = t.is_alive();
            if !alive {
                dead_nodes.push(id.clone());
            }
            alive
        });
        for dead in dead_nodes {
            if self.active_remote_node_id.as_deref() == Some(dead.as_str()) {
                // Keep `state.remote_training.job_id` so the worker's Finished event records the
                // matching `DetachedRemoteJob`, and do NOT set `stop_polling_flag` here — let the
                // worker emit a crisp `503 E_TRAIN_UNREACHABLE` Finished event.
                self.active_remote_config = None;
                self.active_remote_node_id = None;
            }
        }
    }

    fn invalidate_node_runtime(&mut self, node_id: &str) -> bool {
        let entry = self.node_config_gen.entry(node_id.to_string()).or_insert(0);
        *entry = entry.wrapping_add(1);
        self.ssh_tunnels.remove(node_id);
        self.node_secrets.remove(node_id);
        if self
            .detached_remote_job
            .as_ref()
            .is_some_and(|j| j.node_id == node_id)
        {
            self.detached_remote_job = None;
        }
        if self
            .detached_cancel_rx
            .as_ref()
            .is_some_and(|p| p.node_id == node_id)
        {
            self.detached_cancel_rx = None;
        }
        if self
            .state
            .compute_node_live
            .as_ref()
            .is_some_and(|l| l.node_id == node_id)
        {
            self.state.compute_node_live = None;
        }
        if self.active_remote_node_id.as_deref() == Some(node_id) {
            self.active_remote_config = None;
            self.active_remote_node_id = None;
            if let Some(flag) = &self.stop_polling_flag {
                flag.store(true, Ordering::SeqCst);
            }
            if self.state.busy {
                let err = TrainingError::Unreachable(format!(
                    "Compute node {node_id} configuration changed or removed; polling detached"
                ));
                self.state.remote_training.connected = false;
                if !self.state.remote_training.phase.is_terminal() {
                    self.state.remote_training.phase = TrainingJobPhase::Failed {
                        reason: err.to_string(),
                    };
                }
                self.state.remote_training.last_error = Some(err.to_string());
                self.set_training_error(&err);
                self.state.busy = false;
                self.events_rx = None;
                self.cancel_flag = None;
                self.stop_polling_flag = None;
                if let Some(handle) = self.worker_thread.take() {
                    self.retired_workers.push(handle);
                }
                return true;
            }
        }
        false
    }

    fn node_connection_changed(a: &ComputeNodeConfig, b: &ComputeNodeConfig) -> bool {
        a.ssh_user != b.ssh_user
            || a.ssh_host != b.ssh_host
            || a.ssh_port != b.ssh_port
            || a.remote_daemon_port != b.remote_daemon_port
            || a.auth != b.auth
    }

    /// Resolve a stored node bearer token ONLY when `host_url` shares the exact canonical
    /// HTTP origin with the live SSH loopback tunnel owned by `expected_node_id`.
    /// Dead tunnels are evicted immediately and invalidate matching active polling state.
    pub(crate) fn resolve_bound_node_bearer_token_for_node(
        &mut self,
        expected_node_id: &str,
        host_url: &str,
    ) -> Option<String> {
        use dorobot_studio_core::cloud_bridge::canonical_http_origin;
        self.prune_dead_tunnels();
        let target_origin = canonical_http_origin(host_url)?;
        let tunnel = self.ssh_tunnels.get(expected_node_id)?;
        if canonical_http_origin(&tunnel.local_url()).as_deref() != Some(target_origin.as_str()) {
            return None;
        }
        self.node_secrets
            .get(expected_node_id)
            .and_then(|s| s.bearer_token.clone())
    }

    pub fn dispatch(&mut self, intent: ClosedLoopIntent) {
        match intent {
            ClosedLoopIntent::BuildRelease {
                dataset_root,
                release_id,
                robot,
                profile_id,
                provenance,
                qa,
            } => self.build_release_for_profile(
                &dataset_root,
                release_id,
                robot,
                &profile_id,
                provenance,
                qa,
            ),
            ClosedLoopIntent::BuildReleaseFromCloudRecord {
                dataset_root,
                release_id,
                profile_id,
                provenance,
                qa,
                record,
            } => self.build_release_from_cloud_record(
                &dataset_root,
                release_id,
                &profile_id,
                provenance,
                qa,
                &record,
            ),
            ClosedLoopIntent::VerifyRelease {
                expected_root,
                manifest,
            } => {
                if let Err(err) = RecordingReleaseAdapter::verify_release_at(&manifest, &expected_root)
                {
                    self.set_release_error(&err);
                } else {
                    self.clear_error();
                }
            }
            ClosedLoopIntent::RegisterVerifiedRelease { manifest } => {
                if let Err(err) =
                    RecordingReleaseAdapter::verify_release_at(&manifest, &manifest.dataset_root)
                {
                    self.set_release_error(&err);
                } else {
                    self.state.last_release_has_real_hands = Some(manifest.robot.has_real_hands());
                    self.state.last_capability_notice = manifest
                        .robot
                        .capability_notice(dorobot_studio_core::i18n::Language::Chinese)
                        .map(str::to_string);
                    if !self
                        .state
                        .releases
                        .iter()
                        .any(|r| r.bundle_sha256 == manifest.bundle_sha256)
                    {
                        self.state.releases.push(manifest);
                    }
                    self.clear_error();
                }
            }
            ClosedLoopIntent::RegisterTierPin { mut pin } => {
                if !pin.tier.default_enabled() {
                    self.set_plain_error(
                        400,
                        "E_TIER_DISABLED",
                        false,
                        format!(
                            "Compute tier {} is disabled ({})",
                            pin.tier.id(),
                            pin.tier.status_note()
                        ),
                    );
                    return;
                }
                if pin.target_soc.trim() != pin.tier.target_soc() {
                    self.set_plain_error(
                        400,
                        "E_INPUT_INVALID",
                        false,
                        format!(
                            "target_soc {:?} does not match tier {} expected SoC {:?}",
                            pin.target_soc,
                            pin.tier.id(),
                            pin.tier.target_soc()
                        ),
                    );
                    return;
                }
                if let Some(rel) = self
                    .state
                    .releases
                    .iter()
                    .find(|r| r.bundle_sha256 == pin.release_sha256)
                {
                    if rel.provenance != pin.provenance {
                        self.set_plain_error(
                            400,
                            "E_PROVENANCE_MISMATCH",
                            false,
                            format!(
                                "Cannot register {:?} tier pin for {:?} release {}",
                                pin.provenance, rel.provenance, pin.release_sha256
                            ),
                        );
                        return;
                    }
                    if !pin.profile_id.trim().is_empty() && rel.profile_id != pin.profile_id {
                        self.set_plain_error(
                            400,
                            "E_PROFILE_MISMATCH",
                            false,
                            format!(
                                "Tier pin profile_id {:?} does not match release profile_id {:?}",
                                pin.profile_id, rel.profile_id
                            ),
                        );
                        return;
                    }
                }
                if !is_valid_sha256_hex(&pin.weights_sha256) {
                    self.set_plain_error(
                        400,
                        "E_INVALID_DIGEST",
                        false,
                        format!(
                            "Invalid 64-char SHA-256 for tier {}: {}",
                            pin.tier.id(),
                            pin.weights_sha256
                        ),
                    );
                    return;
                }
                if !pin.artifact_sha256.is_empty() && !is_valid_sha256_hex(&pin.artifact_sha256) {
                    self.set_plain_error(
                        400,
                        "E_INVALID_DIGEST",
                        false,
                        format!(
                            "Invalid 64-char artifact SHA-256 for tier {}: {}",
                            pin.tier.id(),
                            pin.artifact_sha256
                        ),
                    );
                    return;
                }
                if pin.artifact_kind.trim().is_empty() {
                    pin.artifact_kind = if is_valid_sha256_hex(&pin.artifact_sha256) {
                        "edge_artifact".into()
                    } else {
                        "checkpoint_sim_only".into()
                    };
                }
                // Never accept caller self-declared sign-off on pin registration.
                pin.sim_to_real_signed_off = false;
                self.state
                    .c3_sign_offs
                    .retain(|rec| rec.tier != pin.tier || rec.matches_pin(&pin));
                if self.state.has_valid_sign_off(&pin) {
                    pin.sim_to_real_signed_off = true;
                }
                if let Some(existing) = self.state.tier_pins.iter_mut().find(|p| p.tier == pin.tier)
                {
                    *existing = pin;
                } else {
                    self.state.tier_pins.push(pin);
                }
                self.state.last_deploy_check = None;
                self.clear_error();
            }
            ClosedLoopIntent::SignOffSimToReal {
                tier,
                signer,
                evidence_note,
            } => {
                let signer = signer.trim();
                let note = evidence_note.trim();
                if signer.is_empty() || note.is_empty() {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        400,
                        "E_INPUT_INVALID",
                        false,
                        "C3 Sim->Real sign-off requires non-empty signer and evidence note",
                    );
                    return;
                }
                let Some(pin_idx) = self.state.tier_pins.iter().position(|p| p.tier == tier) else {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        400,
                        "E_PIN_REQUIRED",
                        false,
                        format!(
                            "Cannot sign off C3 Sim->Real without a registered pin for tier {}",
                            tier.id()
                        ),
                    );
                    return;
                };
                let pin_snapshot = self.state.tier_pins[pin_idx].clone();
                if pin_snapshot.artifact_kind == "checkpoint_sim_only"
                    || !is_valid_sha256_hex(&pin_snapshot.artifact_sha256)
                {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        400,
                        "E_ARTIFACT_REQUIRED",
                        false,
                        format!(
                            "C3 Sim->Real sign-off for tier {} requires a verified 64-char target artifact SHA-256 (not checkpoint_sim_only)",
                            tier.id()
                        ),
                    );
                    return;
                }
                if !is_valid_sha256_hex(&pin_snapshot.release_sha256) {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        400,
                        "E_RELEASE_SHA_REQUIRED",
                        false,
                        format!(
                            "C3 Sim->Real sign-off for tier {} requires a valid 64-char release_sha256 binding",
                            tier.id()
                        ),
                    );
                    return;
                }
                let record = super::C3SignOffRecord {
                    release_sha256: pin_snapshot.release_sha256,
                    checkpoint_sha256: pin_snapshot.weights_sha256,
                    artifact_sha256: pin_snapshot.artifact_sha256,
                    profile_id: pin_snapshot.profile_id,
                    tier,
                    target_soc: pin_snapshot.target_soc,
                    signer: signer.to_string(),
                    evidence_note: note.to_string(),
                    signed_at_utc: chrono::Utc::now()
                        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                };
                self.state.c3_sign_offs.retain(|rec| rec.tier != tier);
                self.state.c3_sign_offs.push(record);
                self.state.tier_pins[pin_idx].sim_to_real_signed_off = true;
                self.clear_error();
            }
            ClosedLoopIntent::RevokeSimToRealSignOff => {
                self.state.c3_sign_offs.clear();
                for pin in &mut self.state.tier_pins {
                    if pin.provenance == EnvironmentMode::Sim {
                        pin.sim_to_real_signed_off = false;
                    }
                }
                self.state.last_deploy_check = None;
                self.clear_error();
            }
            ClosedLoopIntent::ValidateTierDeploy { tier, target_env } => {
                if !tier.default_enabled() {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        400,
                        "E_TIER_DISABLED",
                        false,
                        format!(
                            "Compute tier {} is disabled ({})",
                            tier.id(),
                            tier.status_note()
                        ),
                    );
                    return;
                }
                let Some(pin) = self.state.tier_pins.iter().find(|p| p.tier == tier) else {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        400,
                        "E_PIN_REQUIRED",
                        false,
                        format!(
                            "No verified 64-char SHA-256 weight pin registered for tier {}",
                            tier.id()
                        ),
                    );
                    return;
                };
                if !is_valid_sha256_hex(&pin.weights_sha256) {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        400,
                        "E_INVALID_DIGEST",
                        false,
                        format!(
                            "Invalid 64-char SHA-256 digest pinned for tier {}",
                            tier.id()
                        ),
                    );
                    return;
                }
                if target_env == EnvironmentMode::Real
                    && (pin.artifact_kind == "checkpoint_sim_only"
                        || !is_valid_sha256_hex(&pin.artifact_sha256))
                {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        400,
                        "E_ARTIFACT_REQUIRED",
                        false,
                        format!(
                            "Target artifact SHA-256 required before deploying to REAL tier {}",
                            tier.id()
                        ),
                    );
                    return;
                }
                if target_env == EnvironmentMode::Real
                    && pin.provenance == EnvironmentMode::Sim
                    && !self.state.has_valid_sign_off(pin)
                {
                    self.state.last_deploy_check = None;
                    self.set_plain_error(
                        403,
                        "E_C3_SIGNOFF_REQUIRED",
                        false,
                        format!(
                            "C3 Sim->Real sign-off required before deploying SIM weights to REAL tier {}",
                            tier.id()
                        ),
                    );
                    return;
                }
                let check_msg = format!(
                    "DEPLOY_OK tier={} soc={} env={:?} sha={}",
                    tier.id(),
                    pin.target_soc,
                    target_env,
                    &pin.weights_sha256[..12]
                );
                self.clear_error();
                self.state.last_deploy_check = Some(check_msg);
            }
            ClosedLoopIntent::SubmitVerifiedReleaseTraining {
                mut config,
                job_id,
                expected_root,
                manifest,
                dataset_uri,
                policy_arch,
                epochs,
            } => {
                self.prune_dead_tunnels();
                let mut bound_node_id: Option<String> = None;
                let host_trimmed = config.host_url.trim();
                if host_trimmed.is_empty() || host_trimmed == "https://192.168.1.50:8443" {
                    if let Some(sel_id) = &self.state.selected_compute_node_id {
                        if let Some(tunnel) = self.ssh_tunnels.get(sel_id) {
                            config.host_url = tunnel.local_url();
                            bound_node_id = Some(sel_id.clone());
                        }
                    }
                }
                if config
                    .bearer_token
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
                {
                    if let Some(sel_id) = self.state.selected_compute_node_id.clone() {
                        if let Some(tok) =
                            self.resolve_bound_node_bearer_token_for_node(&sel_id, &config.host_url)
                        {
                            config.bearer_token = Some(tok);
                            bound_node_id = Some(sel_id);
                        }
                    }
                }
                if bound_node_id.is_none() {
                    if let Some(target_origin) =
                        dorobot_studio_core::cloud_bridge::canonical_http_origin(&config.host_url)
                    {
                        if let Some(sel_id) = self.state.selected_compute_node_id.as_ref() {
                            if self.ssh_tunnels.get(sel_id).is_some_and(|t| {
                                dorobot_studio_core::cloud_bridge::canonical_http_origin(
                                    &t.local_url(),
                                )
                                .as_deref()
                                    == Some(target_origin.as_str())
                            }) {
                                bound_node_id = Some(sel_id.clone());
                            }
                        }
                        if bound_node_id.is_none() {
                            bound_node_id = self.ssh_tunnels.iter().find_map(|(id, t)| {
                                (dorobot_studio_core::cloud_bridge::canonical_http_origin(
                                    &t.local_url(),
                                )
                                .as_deref()
                                    == Some(target_origin.as_str()))
                                .then(|| id.clone())
                            });
                        }
                    }
                }
                if dataset_uri.trim().is_empty() {
                    if !is_valid_job_id(&job_id) {
                        self.set_training_error(&TrainingError::InvalidRequest(
                            "job_id must be 1..=128 chars of [A-Za-z0-9._-] and not '.' or '..'"
                                .into(),
                        ));
                        return;
                    }
                    if !is_valid_sha256_hex(&manifest.bundle_sha256) {
                        self.set_training_error(&TrainingError::InvalidRequest(
                            "dataset_release_sha256 must be 64 lowercase hex characters".into(),
                        ));
                        return;
                    }
                    if RobotProfileId::from_profile_id(&manifest.profile_id) != Some(manifest.robot)
                    {
                        self.set_training_error(&TrainingError::InvalidRequest(format!(
                            "profile_id {:?} does not match robot {:?}",
                            manifest.profile_id, manifest.robot
                        )));
                        return;
                    }
                    if policy_arch.trim().is_empty() {
                        self.set_training_error(&TrainingError::InvalidRequest(
                            "policy_arch must not be empty".into(),
                        ));
                        return;
                    }
                    if epochs == 0 {
                        self.set_training_error(&TrainingError::InvalidRequest(
                            "epochs must be > 0".into(),
                        ));
                        return;
                    }
                    let req = TrainingJobRequest {
                        job_id,
                        dataset_release_sha256: manifest.bundle_sha256.clone(),
                        dataset_uri: String::new(),
                        robot: manifest.robot,
                        profile_id: manifest.profile_id.clone(),
                        provenance: manifest.provenance,
                        policy_arch,
                        epochs,
                    };
                    self.submit_remote_training_with_upload(
                        config,
                        req,
                        Some((expected_root, manifest)),
                        bound_node_id,
                    );
                } else {
                    match TrainingJobRequest::from_verified_release_at(
                        job_id,
                        &expected_root,
                        &manifest,
                        dataset_uri,
                        policy_arch,
                        epochs,
                    ) {
                        Ok(req) => {
                            if let Err(err) = req.validate_for_target(&config) {
                                self.set_training_error(&err);
                                return;
                            }
                            self.submit_remote_training_with_upload(config, req, None, bound_node_id);
                        }
                        Err(err) => {
                            self.set_training_error(&err);
                        }
                    }
                }
            }
            ClosedLoopIntent::CancelRemoteTraining => {
                if let Some(flag) = &self.cancel_flag {
                    flag.store(true, Ordering::SeqCst);
                } else if self.has_detached_remote_job() {
                    let Some(detached) = self.detached_remote_job.clone() else {
                        return;
                    };
                    let current_gen = self
                        .node_config_gen
                        .get(&detached.node_id)
                        .copied()
                        .unwrap_or(0);
                    let node_opt = self
                        .state
                        .compute_nodes
                        .iter()
                        .find(|n| n.node_id == detached.node_id)
                        .cloned();
                    if current_gen != detached.node_config_gen || node_opt.is_none() {
                        self.detached_remote_job = None;
                        self.set_plain_error(
                            409,
                            "E_NODE_CONFIG_CHANGED",
                            false,
                            format!(
                                "Node {} configuration changed or was removed; refusing to cancel job {} on a different target",
                                detached.node_id, detached.job_id
                            ),
                        );
                        return;
                    }
                    let node = node_opt.unwrap();
                    self.prune_dead_tunnels();
                    let Some(local_url) = self
                        .ssh_tunnels
                        .get(&detached.node_id)
                        .map(|t| t.local_url())
                    else {
                        self.set_training_error(&TrainingError::Unreachable(format!(
                            "SSH tunnel to {} is disconnected; reconnect tunnel before cancelling remote job {}",
                            detached.node_id, detached.job_id
                        )));
                        return;
                    };
                    let Some(tok) = self
                        .resolve_bound_node_bearer_token_for_node(&detached.node_id, &local_url)
                    else {
                        self.set_training_error(&TrainingError::Unreachable(format!(
                            "SSH tunnel to {} has no bound bearer token; reconnect tunnel before cancelling remote job {}",
                            detached.node_id, detached.job_id
                        )));
                        return;
                    };
                    let target_cfg = match node.to_target_config(Some(&local_url), Some(tok)) {
                        Ok(c) => c,
                        Err(e) => {
                            self.set_plain_error(400, "E_INPUT_INVALID", false, e);
                            return;
                        }
                    };
                    if self.detached_cancel_rx.as_ref().is_some_and(|p| {
                        p.node_id == detached.node_id
                            && p.job_id == detached.job_id
                            && p.node_config_gen == detached.node_config_gen
                    }) {
                        self.state.remote_training.last_error = Some(format!(
                            "Cancel already in flight for remote job {}",
                            detached.job_id
                        ));
                        return;
                    }
                    let node_id = detached.node_id.clone();
                    let job_id = detached.job_id.clone();
                    let node_config_gen = detached.node_config_gen;
                    let request_id = self.next_detached_cancel_req_id;
                    self.next_detached_cancel_req_id =
                        self.next_detached_cancel_req_id.wrapping_add(1).max(1);
                    let error_seq_at_start = self.error_seq;
                    let (tx, rx) = mpsc::channel();
                    self.detached_cancel_rx = Some(PendingDetachedCancel {
                        request_id,
                        node_id: node_id.clone(),
                        job_id: job_id.clone(),
                        node_config_gen,
                        error_seq_at_start,
                        rx,
                    });
                    self.state.remote_training.last_error = Some(format!(
                        "Sending cancel for remote job {}…",
                        detached.job_id
                    ));
                    let spawn_res = std::thread::Builder::new()
                        .name("detached-remote-cancel".into())
                        .spawn(move || {
                            let result = HttpTrainingClient::from_config(&target_cfg)
                                .and_then(|mut c| c.cancel(&job_id));
                            let _ = tx.send(ClosedLoopEvent::DetachedCancelDone {
                                request_id,
                                node_id,
                                job_id,
                                node_config_gen,
                                result,
                            });
                        });
                    if let Err(err) = spawn_res {
                        self.detached_cancel_rx = None;
                        let msg = format!(
                            "Failed to spawn detached cancel worker for job {}: {err}",
                            detached.job_id
                        );
                        self.state.remote_training.last_error = Some(msg.clone());
                        self.set_plain_error(500, "E_INTERNAL", false, msg);
                    }
                }
            }
            ClosedLoopIntent::ProbeLocalTrainingEnvironment => {
                self.probe_local_training_environment();
            }
            ClosedLoopIntent::SubmitManagedLocalTraining {
                job_id,
                expected_root,
                manifest,
                policy_arch,
                epochs,
                data_root,
            } => {
                self.submit_managed_local_training(
                    job_id,
                    expected_root,
                    manifest,
                    policy_arch,
                    epochs,
                    data_root,
                );
            }
            ClosedLoopIntent::StopManagedLocalTraining => {
                self.stop_managed_local_training();
            }
            ClosedLoopIntent::LoadComputeNodes { data_root } => {
                match ComputeNodeStore::load(&data_root) {
                    Ok(nodes) => {
                        let mut to_invalidate = Vec::new();
                        for old in &self.state.compute_nodes {
                            match nodes.iter().find(|n| n.node_id == old.node_id) {
                                None => to_invalidate.push(old.node_id.clone()),
                                Some(new_node) if Self::node_connection_changed(old, new_node) => {
                                    to_invalidate.push(old.node_id.clone());
                                }
                                Some(_) => {}
                            }
                        }
                        let mut detached_active = false;
                        for id in to_invalidate {
                            detached_active |= self.invalidate_node_runtime(&id);
                        }
                        if self.state.selected_compute_node_id.is_none() {
                            self.state.selected_compute_node_id =
                                nodes.first().map(|n| n.node_id.clone());
                        }
                        let legacy_ids: Vec<String> = nodes
                            .iter()
                            .filter(|n| {
                                super::compute_nodes::validate_remote_deploy_root(&n.remote_root_dir)
                                    .is_err()
                            })
                            .map(|n| n.node_id.clone())
                            .collect();
                        if !legacy_ids.is_empty() {
                            self.state.node_provision_status = Some(format!(
                                "Migration warning: legacy remote_root_dir on [{}] must be updated to a dedicated directory or deleted before provisioning/decommissioning",
                                legacy_ids.join(", ")
                            ));
                        }
                        self.state.compute_nodes = nodes;
                        if !detached_active {
                            self.clear_error();
                        }
                    }
                    Err(e) => self.set_plain_error(400, "E_INPUT_INVALID", false, e),
                }
            }
            ClosedLoopIntent::SaveComputeNode { data_root, node } => {
                if let Err(e) = node.validate() {
                    self.set_plain_error(400, "E_INPUT_INVALID", false, e);
                    return;
                }
                let mut list = self.state.compute_nodes.clone();
                let mut connection_changed = false;
                if let Some(slot) = list.iter_mut().find(|n| n.node_id == node.node_id) {
                    connection_changed = Self::node_connection_changed(slot, &node);
                    *slot = node.clone();
                } else {
                    list.push(node.clone());
                }
                match ComputeNodeStore::save_atomic(&data_root, &list) {
                    Ok(_) => {
                        let node_id = node.node_id.clone();
                        let detached_active = if connection_changed {
                            self.invalidate_node_runtime(&node_id)
                        } else {
                            false
                        };
                        self.state.selected_compute_node_id = Some(node_id);
                        self.state.compute_nodes = list;
                        if !detached_active {
                            self.clear_error();
                        }
                    }
                    Err(e) => self.set_plain_error(500, "E_INTERNAL", false, e),
                }
            }
            ClosedLoopIntent::ProvisionComputeNode { data_root, node_id } => {
                let Some(node) = self
                    .state
                    .compute_nodes
                    .iter()
                    .find(|n| n.node_id == node_id)
                    .cloned()
                else {
                    self.set_plain_error(
                        404,
                        "E_NOT_FOUND",
                        false,
                        format!("Unknown compute node: {node_id}"),
                    );
                    return;
                };
                if let Err(e) = node.validate() {
                    self.set_plain_error(400, "E_INPUT_INVALID", false, e);
                    return;
                }
                if let Some(live) = self
                    .state
                    .compute_node_live
                    .as_ref()
                    .filter(|l| l.node_id == node_id)
                {
                    if let Some(active_job) = live.active_job_id.as_deref() {
                        self.set_plain_error(
                            409,
                            "E_NODE_BUSY",
                            true,
                            format!(
                                "Node {node_id} has active job {active_job}; wait or cancel before re-provisioning"
                            ),
                        );
                        return;
                    }
                }
                let studio_root = match crate::managed_services::resolve_studio_root() {
                    Ok(r) => r,
                    Err((_zh, en)) => {
                        self.set_plain_error(500, "E_INTERNAL", false, en);
                        return;
                    }
                };
                let local_binary = match resolve_train_gateway_binary(Some(&studio_root)) {
                    Ok(b) => b,
                    Err(err) => {
                        self.state.node_provision_status = Some(format!(
                            "Provision failed ({node_id}): {err}"
                        ));
                        self.set_training_error(&err);
                        return;
                    }
                };
                let workbench_dir = studio_root.join("tools").join("g1_workbench");
                if !workbench_dir.is_dir() {
                    let err = TrainingError::Internal(format!(
                        "Workbench script dir missing: {}",
                        workbench_dir.display()
                    ));
                    self.state.node_provision_status = Some(format!(
                        "Provision failed ({node_id}): {err}"
                    ));
                    self.set_training_error(&err);
                    return;
                }
                let existing_tunnel_url = match self.ssh_tunnels.get_mut(&node_id) {
                    Some(t) => {
                        if t.is_alive() {
                            Some(t.local_url())
                        } else {
                            self.ssh_tunnels.remove(&node_id);
                            None
                        }
                    }
                    None => None,
                };
                let existing_token = self
                    .node_secrets
                    .get(&node_id)
                    .and_then(|s| s.bearer_token.clone())
                    .filter(|t| t.len() >= 32);
                self.state.node_provision_status =
                    Some(format!("Provisioning {node_id} via SSH..."));
                self.clear_error();
                let gen_entry = self.node_config_gen.entry(node_id.clone()).or_insert(0);
                *gen_entry = gen_entry.wrapping_add(1);
                let provision_gen = *gen_entry;
                let (tx, rx) = mpsc::channel();
                self.node_provision_rx = Some(rx);
                let expected_ver = super::train_gateway::DAEMON_VERSION.to_string();
                let _ = std::thread::Builder::new()
                    .name("compute-node-provision".into())
                    .spawn(move || {
                        let res = (|| -> Result<ClosedLoopEvent, TrainingError> {
                            let mgr = super::ssh_provision::NodeProvisionManager::new(
                                super::ssh_provision::SystemOpenSshRunner,
                            );
                            let probe = mgr.probe_remote_node(&node, None)?;
                            let mut updated_node = node.clone();
                            updated_node.supervisor = probe.recommended_supervisor;
                            if updated_node.remote_python_override.is_none() {
                                if let Some(py) = probe
                                    .python_path
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    updated_node.remote_python_override = Some(py.to_string());
                                }
                            }
                            let token = existing_token
                                .unwrap_or_else(super::ssh_provision::generate_bearer_token_256bit);
                            let secret = NodeRuntimeSecret {
                                bearer_token: Some(token.clone()),
                            };
                            let msg = mgr.provision_daemon(
                                &updated_node,
                                Some(&secret),
                                &local_binary,
                                &workbench_dir,
                            )?;
                            let mut tunnel: Option<super::ssh_provision::SshTunnelHandle> = None;
                            let tunnel_url = match updated_node.transport_mode {
                                NodeTransportMode::SshLoopbackTunnel => {
                                    if let Some(reused) = existing_tunnel_url {
                                        Some(reused)
                                    } else {
                                        let listener = std::net::TcpListener::bind("127.0.0.1:0")
                                            .map_err(|e| {
                                                TrainingError::Internal(format!(
                                                    "bind local tunnel port failed: {e}"
                                                ))
                                            })?;
                                        let local_port = listener
                                            .local_addr()
                                            .map_err(|e| {
                                                TrainingError::Internal(format!(
                                                    "read local tunnel port failed: {e}"
                                                ))
                                            })?
                                            .port();
                                        drop(listener);
                                        let handle = super::ssh_provision::open_ssh_loopback_tunnel(
                                            &updated_node,
                                            local_port,
                                        )?;
                                        let u = handle.local_url();
                                        tunnel = Some(handle);
                                        Some(u)
                                    }
                                }
                            };
                            let target_cfg = updated_node
                                .to_target_config(tunnel_url.as_deref(), Some(token))
                                .map_err(TrainingError::InvalidConfig)?;
                            let status = wait_for_tunnel_node_status(
                                &target_cfg,
                                tunnel.as_mut(),
                                Duration::from_secs(6),
                                Duration::from_millis(250),
                            );
                            let (st, rtt_ms) = match status {
                                Ok(pair) => pair,
                                Err(err) => {
                                    drop(tunnel);
                                    return Err(err);
                                }
                            };
                            if st.node_id != updated_node.node_id {
                                drop(tunnel);
                                return Err(TrainingError::InvalidConfig(format!(
                                    "Compute node identity mismatch after provision: expected {:?}, remote reported {:?}",
                                    updated_node.node_id, st.node_id
                                )));
                            }
                            let live = ComputeNodeLiveSnapshot {
                                node_id: updated_node.node_id.clone(),
                                reachable: true,
                                tunnel_local_url: tunnel_url,
                                last_heartbeat_utc: Some(
                                    chrono::Utc::now()
                                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                                ),
                                heartbeat_rtt_ms: Some(rtt_ms),
                                version_compatible: st.daemon_version == expected_ver,
                                daemon_version_remote: Some(st.daemon_version),
                                gpus: st.gpus,
                                disk_free_gib: st
                                    .disk_free_bytes
                                    .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0)),
                                disk_total_gib: st
                                    .disk_total_bytes
                                    .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0)),
                                active_job_id: st.active_job_id,
                                last_error: None,
                            };
                            Ok(ClosedLoopEvent::NodeProvisioned {
                                node_id: updated_node.node_id.clone(),
                                provision_gen,
                                updated_node,
                                data_root,
                                tunnel,
                                secret,
                                live,
                                message: msg,
                            })
                        })();
                        match res {
                            Ok(ev) => {
                                let _ = tx.send(ev);
                            }
                            Err(error) => {
                                let _ = tx.send(ClosedLoopEvent::NodeProvisionFailed {
                                    node_id,
                                    error,
                                });
                            }
                        }
                    });
            }
            ClosedLoopIntent::DecommissionComputeNode {
                data_root,
                node_id,
                cancel_confirmed,
                purge_work_history,
            } => {
                let Some(node) = self
                    .state
                    .compute_nodes
                    .iter()
                    .find(|n| n.node_id == node_id)
                    .cloned()
                else {
                    self.invalidate_node_runtime(&node_id);
                    self.set_plain_error(
                        404,
                        "E_NOT_FOUND",
                        false,
                        format!("Unknown compute node: {node_id}"),
                    );
                    return;
                };
                if let Err(e) = node.validate() {
                    self.set_plain_error(400, "E_INPUT_INVALID", false, e);
                    return;
                }
                self.prune_dead_tunnels();
                let active_job_id = self
                    .state
                    .compute_node_live
                    .as_ref()
                    .filter(|l| l.node_id == node_id)
                    .and_then(|l| l.active_job_id.clone());
                if let Some(ref jid) = active_job_id {
                    if !cancel_confirmed {
                        self.set_plain_error(
                            409,
                            "E_BUSY",
                            true,
                            format!("Node {node_id} has active job {jid}; confirm cancellation first"),
                        );
                        return;
                    }
                    if let Some(tunnel_url) = self.ssh_tunnels.get(&node_id).map(|t| t.local_url()) {
                        if let Some(tok) =
                            self.resolve_bound_node_bearer_token_for_node(&node_id, &tunnel_url)
                        {
                            if let Ok(cfg) = node.to_target_config(Some(&tunnel_url), Some(tok)) {
                                if let Ok(mut client) = HttpTrainingClient::from_config(&cfg) {
                                    let _ = client.cancel(jid);
                                }
                            }
                        }
                    }
                }
                self.invalidate_node_runtime(&node_id);
                self.state.node_provision_status =
                    Some(format!("Decommissioning {node_id}..."));
                self.clear_error();
                let (tx, rx) = mpsc::channel();
                self.node_provision_rx = Some(rx);
                let _ = std::thread::Builder::new()
                    .name("compute-node-decommission".into())
                    .spawn(move || {
                        let mgr = super::ssh_provision::NodeProvisionManager::new(
                            super::ssh_provision::SystemOpenSshRunner,
                        );
                        match mgr.decommission_node(
                            &node,
                            None,
                            active_job_id.as_deref(),
                            cancel_confirmed,
                            purge_work_history,
                        ) {
                            Ok(()) => {
                                let _ = tx.send(ClosedLoopEvent::NodeDecommissioned {
                                    node_id: node.node_id.clone(),
                                    data_root,
                                    message: format!(
                                        "Decommissioned daemon and removed {}",
                                        node.node_id
                                    ),
                                });
                            }
                            Err(error) => {
                                let _ = tx.send(ClosedLoopEvent::NodeDecommissionFailed {
                                    node_id: node.node_id,
                                    error,
                                });
                            }
                        }
                    });
            }
            ClosedLoopIntent::RemoveComputeNode { data_root, node_id } => {
                let detached_active = self.invalidate_node_runtime(&node_id);
                let mut list = self.state.compute_nodes.clone();
                list.retain(|n| n.node_id != node_id);
                match ComputeNodeStore::save_atomic(&data_root, &list) {
                    Ok(_) => {
                        if self.state.selected_compute_node_id.as_deref() == Some(&node_id) {
                            self.state.selected_compute_node_id =
                                list.first().map(|n| n.node_id.clone());
                            self.state.compute_node_live = None;
                        }
                        self.state.compute_nodes = list;
                        if !detached_active {
                            self.clear_error();
                        }
                    }
                    Err(e) => self.set_plain_error(500, "E_INTERNAL", false, e),
                }
            }
            ClosedLoopIntent::SelectComputeNode { node_id } => {
                self.state.selected_compute_node_id = node_id;
                self.state.compute_node_live = None;
            }
            ClosedLoopIntent::ProbeComputeNode {
                node_id,
                token,
                local_tunnel_url,
            } => {
                let Some(node) = self
                    .state
                    .compute_nodes
                    .iter()
                    .find(|n| n.node_id == node_id)
                    .cloned()
                else {
                    self.set_plain_error(
                        404,
                        "E_NOT_FOUND",
                        false,
                        format!("Unknown compute node: {node_id}"),
                    );
                    return;
                };
                self.prune_dead_tunnels();
                let active_tunnel_url = self.ssh_tunnels.get(&node_id).map(|t| t.local_url());
                if active_tunnel_url.is_none()
                    && node.transport_mode == NodeTransportMode::SshLoopbackTunnel
                    && self.has_detached_remote_job_for_node(&node_id)
                {
                    self.reconnect_compute_node_tunnel(node_id, token);
                    return;
                }
                let local_tunnel_url = local_tunnel_url
                    .map(|u| u.trim().to_string())
                    .filter(|u| !u.is_empty())
                    .or(active_tunnel_url);
                let mut target_cfg = match node.to_target_config(local_tunnel_url.as_deref(), None) {
                    Ok(c) => c,
                    Err(e) => {
                        self.set_plain_error(400, "E_INPUT_INVALID", false, e);
                        return;
                    }
                };
                let explicit_token = token.filter(|t| !t.is_empty());
                let resolved_token = if let Some(tok) = explicit_token {
                    if let Err(e) = super::ssh_provision::validate_node_bearer_token(&tok) {
                        self.set_plain_error(400, "E_INPUT_INVALID", false, e.to_string());
                        return;
                    }
                    Some(tok)
                } else {
                    self.resolve_bound_node_bearer_token_for_node(&node_id, &target_cfg.host_url)
                };
                target_cfg.bearer_token = resolved_token;
                let (tx, rx) = mpsc::channel();
                self.node_probe_rx = Some(rx);
                let expected_ver = super::train_gateway::DAEMON_VERSION.to_string();
                let _ = std::thread::Builder::new()
                    .name("compute-node-probe".into())
                    .spawn(move || {
                        let start = std::time::Instant::now();
                        let mut live = ComputeNodeLiveSnapshot {
                            node_id: node.node_id.clone(),
                            tunnel_local_url: local_tunnel_url,
                            ..Default::default()
                        };
                        let mut probe_err: Option<TrainingError> = None;
                        match HttpTrainingClient::from_config(&target_cfg)
                            .and_then(|mut c| c.node_status())
                        {
                            Ok(st) => {
                                if st.node_id != node.node_id {
                                    let msg = format!(
                                        "Compute node identity mismatch: expected {:?}, remote reported {:?}",
                                        node.node_id, st.node_id
                                    );
                                    live.reachable = false;
                                    live.last_error = Some(msg.clone());
                                    probe_err = Some(TrainingError::InvalidConfig(msg));
                                } else {
                                    live.reachable = true;
                                    live.heartbeat_rtt_ms =
                                        Some(start.elapsed().as_millis() as u32);
                                    live.last_heartbeat_utc = Some(
                                        chrono::Utc::now()
                                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                                    );
                                    live.version_compatible = st.daemon_version == expected_ver;
                                    live.daemon_version_remote = Some(st.daemon_version);
                                    live.gpus = st.gpus;
                                    live.disk_free_gib = st
                                        .disk_free_bytes
                                        .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0));
                                    live.disk_total_gib = st
                                        .disk_total_bytes
                                        .map(|b| b as f64 / (1024.0 * 1024.0 * 1024.0));
                                    live.active_job_id = st.active_job_id;
                                }
                            }
                            Err(err) => {
                                live.reachable = false;
                                live.last_error = Some(err.to_string());
                                probe_err = Some(err);
                            }
                        }
                        let _ = tx.send(ClosedLoopEvent::NodeLive {
                            live,
                            error: probe_err,
                        });
                    });
            }
            ClosedLoopIntent::ImportCompletedCheckpoint {
                job_id,
                expected_ckpt_sha,
                expected_release_sha,
                models_root,
                model_id,
            } => {
                let mut client_box: Option<Box<dyn TrainingTransportClient>> =
                    if self.state.remote_training.endpoint == "in-process://local-gpu" {
                        self.local_gateway.as_ref().map(|gw| {
                            Box::new(super::train_gateway::InProcessTrainingClient::new(Arc::clone(gw)))
                                as Box<dyn TrainingTransportClient>
                        })
                    } else if let Some(active_node_id) = self.active_remote_node_id.clone() {
                        let Some(mut cfg) = self.active_remote_config.clone() else {
                            self.set_plain_error(
                                503,
                                "E_TRAIN_UNREACHABLE",
                                true,
                                "SSH tunnel for active compute node is no longer alive",
                            );
                            return;
                        };
                        let Some(tok) = self
                            .resolve_bound_node_bearer_token_for_node(&active_node_id, &cfg.host_url)
                        else {
                            self.set_plain_error(
                                503,
                                "E_TRAIN_UNREACHABLE",
                                true,
                                "SSH tunnel for active compute node is no longer alive",
                            );
                            return;
                        };
                        cfg.bearer_token = Some(tok);
                        HttpTrainingClient::from_config(&cfg)
                            .ok()
                            .map(|c| Box::new(c) as Box<dyn TrainingTransportClient>)
                    } else if let Some(ref cfg) = self.active_remote_config {
                        HttpTrainingClient::from_config(cfg)
                            .ok()
                            .map(|c| Box::new(c) as Box<dyn TrainingTransportClient>)
                    } else {
                        None
                    };
                let Some(mut client) = client_box.take() else {
                    self.set_plain_error(
                        503,
                        "E_TRAIN_UNREACHABLE",
                        true,
                        "No active local or remote gateway client available to download checkpoint",
                    );
                    return;
                };
                match super::ssh_provision::download_and_verify_checkpoint(
                    client.as_mut(),
                    &job_id,
                    &expected_ckpt_sha,
                    &expected_release_sha,
                    &models_root,
                    &model_id,
                ) {
                    Ok(imported) => {
                        self.state.last_imported_checkpoint_dir = Some(imported.model_dir);
                        self.state.last_imported_checkpoint_sha256 =
                            Some(imported.checkpoint_sha256);
                        self.clear_error();
                    }
                    Err(err) => self.set_training_error(&err),
                }
            }
            ClosedLoopIntent::ClearError => {
                self.clear_error();
            }
        }
    }

    fn clear_error(&mut self) {
        self.state.last_error = None;
        self.state.last_error_status = None;
        self.state.last_error_code = None;
        self.state.last_error_recoverable = None;
        self.last_error_from_node_probe = false;
    }

    fn set_plain_error(
        &mut self,
        status: u16,
        code: &str,
        recoverable: bool,
        message: impl Into<String>,
    ) {
        self.error_seq = self.error_seq.wrapping_add(1);
        self.state.last_error = Some(message.into());
        self.state.last_error_status = Some(status);
        self.state.last_error_code = Some(code.to_string());
        self.state.last_error_recoverable = Some(recoverable);
        self.last_error_from_node_probe = false;
    }

    fn set_release_error(&mut self, err: &super::ReleaseError) {
        let (status, code, recoverable) = err.contract();
        self.set_plain_error(status, code, recoverable, format!("[{code}] {err}"));
    }

    fn set_training_error(&mut self, err: &TrainingError) {
        let (status, code, recoverable) = err.contract();
        self.set_plain_error(status, code, recoverable, format!("[{code}] {err}"));
    }

    fn record_release_manifest(&mut self, manifest: ReleaseManifest) {
        let robot = manifest.robot;
        self.state.last_release_has_real_hands = Some(robot.has_real_hands());
        self.state.last_capability_notice = robot
            .capability_notice(dorobot_studio_core::i18n::Language::English)
            .map(str::to_string);
        self.state
            .releases
            .retain(|r| r.release_id != manifest.release_id);
        self.state.releases.push(manifest);
        self.clear_error();
    }

    fn build_release_for_profile(
        &mut self,
        dataset_root: &std::path::Path,
        release_id: String,
        robot: RobotProfileId,
        profile_id: &str,
        provenance: EnvironmentMode,
        qa: QaMetrics,
    ) {
        match RecordingReleaseAdapter::build_release_for_profile(
            dataset_root,
            release_id,
            robot,
            profile_id,
            provenance,
            qa,
        ) {
            Ok(manifest) => self.record_release_manifest(manifest),
            Err(err) => self.set_release_error(&err),
        }
    }

    fn build_release_from_cloud_record(
        &mut self,
        dataset_root: &std::path::Path,
        release_id: String,
        profile_id: &str,
        provenance: EnvironmentMode,
        qa: QaMetrics,
        record: &dorobot_studio_core::collection_task_client::CloudRecord,
    ) {
        let Some(robot) = RobotProfileId::from_profile_id(profile_id) else {
            self.set_plain_error(
                400,
                "E_INPUT_INVALID",
                false,
                format!("Unsupported robot profile_id: {profile_id}"),
            );
            return;
        };
        let (verified_ref, preverified_files) =
            match RecordingReleaseAdapter::verify_cloud_record_files(dataset_root, record, None) {
                Ok(pair) => pair,
                Err(err) => {
                    self.set_release_error(&err);
                    return;
                }
            };
        match RecordingReleaseAdapter::build_release_with_cloud_records(
            dataset_root,
            release_id,
            robot,
            profile_id,
            provenance,
            qa,
            vec![verified_ref],
            Some(preverified_files),
        ) {
            Ok(manifest) => self.record_release_manifest(manifest),
            Err(err) => self.set_release_error(&err),
        }
    }

    fn submit_remote_training_with_upload(
        &mut self,
        config: TrainingTargetConfig,
        request: TrainingJobRequest,
        pending_upload: Option<(PathBuf, ReleaseManifest)>,
        bound_node_id: Option<String>,
    ) {
        if self.state.busy {
            self.set_plain_error(
                409,
                "E_BUSY",
                true,
                "A remote training job is already active",
            );
            return;
        }
        let worker = match RemoteTrainingWorker::from_config(config) {
            Ok(w) => w,
            Err(err) => {
                self.set_training_error(&err);
                return;
            }
        };
        self.spawn_worker_with_upload(worker, request, pending_upload, bound_node_id);
    }

    #[cfg(test)]
    fn spawn_worker(&mut self, worker: RemoteTrainingWorker, request: TrainingJobRequest) {
        self.spawn_worker_with_upload(worker, request, None, None);
    }

    fn spawn_worker_with_upload(
        &mut self,
        mut worker: RemoteTrainingWorker,
        mut request: TrainingJobRequest,
        pending_upload: Option<(PathBuf, ReleaseManifest)>,
        bound_node_id: Option<String>,
    ) {
        if self.state.busy {
            self.set_plain_error(
                409,
                "E_BUSY",
                true,
                "A remote training job is already active",
            );
            return;
        }
        if pending_upload.is_none() {
            if let Err(err) = request.validate_for_target(worker.config()) {
                self.set_training_error(&err);
                return;
            }
        }

        let endpoint = worker.config().host_url.clone();
        let (tx, rx): (Sender<ClosedLoopEvent>, Receiver<ClosedLoopEvent>) = mpsc::channel();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let stop_polling_flag = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel_flag);
        let thread_stop = Arc::clone(&stop_polling_flag);
        self.state.busy = true;
        self.clear_error();
        self.active_remote_config = Some(worker.config().clone());
        self.active_remote_node_id = bound_node_id.clone();
        self.detached_remote_job = None;
        self.detached_cancel_rx = None;
        self.state.active_telemetry = None;
        let req_job_id = request.job_id.clone();
        let initial_phase = if pending_upload.is_some() {
            TrainingJobPhase::Preparing
        } else {
            TrainingJobPhase::Queued
        };
        self.state.remote_training = RemoteTrainingSnapshot {
            job_id: Some(req_job_id.clone()),
            phase: initial_phase,
            endpoint,
            reconnect_attempts: 0,
            connected: false,
            last_error: None,
        };
        let tunnel_liveness = bound_node_id
            .as_deref()
            .and_then(|nid| self.ssh_tunnels.get(nid).map(|t| t.liveness()));
        let bound_nid_thread = bound_node_id.clone();
        self.events_rx = Some(rx);
        self.cancel_flag = Some(cancel_flag);
        self.stop_polling_flag = Some(stop_polling_flag);
        self.worker_thread = Some(std::thread::spawn(move || {
            let tunnel_dead = |tl: &Option<super::ssh_provision::TunnelLiveness>| -> bool {
                tl.as_ref().is_some_and(|probe| !probe.is_alive())
            };
            let fail_tunnel_dead = |worker: &RemoteTrainingWorker,
                                    tx: &Sender<ClosedLoopEvent>,
                                    submission_uncertain: bool| {
                let err = TrainingError::Unreachable(if submission_uncertain {
                    format!(
                        "SSH loopback tunnel exited while submitting job {req_job_id}; submission outcome uncertain — reconnect tunnel to verify or cancel"
                    )
                } else {
                    "SSH loopback tunnel exited; halting authenticated requests".into()
                });
                let mut snap = worker.snapshot().clone();
                if snap.job_id.is_none() {
                    snap.job_id = Some(req_job_id.clone());
                }
                snap.connected = false;
                snap.phase = TrainingJobPhase::Failed {
                    reason: err.to_string(),
                };
                snap.last_error = Some(err.to_string());
                let _ = tx.send(ClosedLoopEvent::Finished {
                    snapshot: snap,
                    error: Some(err),
                    tunnel_lost_job: bound_nid_thread
                        .clone()
                        .map(|nid| (nid, req_job_id.clone(), submission_uncertain)),
                });
            };
            if let Some((expected_root, manifest)) = pending_upload {
                if tunnel_dead(&tunnel_liveness) {
                    fail_tunnel_dead(&worker, &tx, false);
                    return;
                }
                if thread_stop.load(Ordering::SeqCst) {
                    return;
                }
                if thread_cancel.swap(false, Ordering::SeqCst) {
                    let mut snap = worker.snapshot().clone();
                    snap.phase = TrainingJobPhase::Cancelled;
                    let _ = tx.send(ClosedLoopEvent::Finished {
                        snapshot: snap,
                        error: None,
                        tunnel_lost_job: None,
                    });
                    return;
                }
                match worker.client.upload_release(&expected_root, &manifest) {
                    Ok(uploaded_uri) => {
                        request.dataset_uri = uploaded_uri;
                    }
                    Err(err) => {
                        if tunnel_dead(&tunnel_liveness) {
                            fail_tunnel_dead(&worker, &tx, false);
                            return;
                        }
                        let mut snap = worker.snapshot().clone();
                        if snap.job_id.is_none() {
                            snap.job_id = Some(req_job_id.clone());
                        }
                        snap.phase = TrainingJobPhase::Failed {
                            reason: err.to_string(),
                        };
                        snap.last_error = Some(err.to_string());
                        let _ = tx.send(ClosedLoopEvent::Finished {
                            snapshot: snap,
                            error: Some(err),
                            tunnel_lost_job: None,
                        });
                        return;
                    }
                }
                if tunnel_dead(&tunnel_liveness) {
                    fail_tunnel_dead(&worker, &tx, false);
                    return;
                }
                if thread_stop.load(Ordering::SeqCst) {
                    return;
                }
                if thread_cancel.swap(false, Ordering::SeqCst) {
                    let mut snap = worker.snapshot().clone();
                    snap.phase = TrainingJobPhase::Cancelled;
                    let _ = tx.send(ClosedLoopEvent::Finished {
                        snapshot: snap,
                        error: None,
                        tunnel_lost_job: None,
                    });
                    return;
                }
            }
            if tunnel_dead(&tunnel_liveness) {
                fail_tunnel_dead(&worker, &tx, false);
                return;
            }
            if let Err(err) = worker.submit(&request) {
                if tunnel_dead(&tunnel_liveness) {
                    fail_tunnel_dead(&worker, &tx, true);
                    return;
                }
                let mut snap = worker.snapshot().clone();
                if snap.job_id.is_none() {
                    snap.job_id = Some(req_job_id.clone());
                }
                snap.phase = TrainingJobPhase::Failed {
                    reason: err.to_string(),
                };
                snap.last_error = Some(err.to_string());
                let _ = tx.send(ClosedLoopEvent::Finished {
                    snapshot: snap,
                    error: Some(err),
                    tunnel_lost_job: None,
                });
                return;
            }
            let _ = tx.send(ClosedLoopEvent::Snapshot(worker.snapshot().clone()));
            let mut pending_cancel_error: Option<String> = None;
            let mut since_step = 0u64;
            let mut log_cursor = 0usize;
            let mut agg_curve = Vec::new();
            let mut agg_logs = Vec::new();
            loop {
                if tunnel_dead(&tunnel_liveness) {
                    fail_tunnel_dead(&worker, &tx, false);
                    return;
                }
                if thread_stop.load(Ordering::SeqCst) {
                    // Detach polling on Studio shutdown WITHOUT cancelling the remote job.
                    return;
                }
                if thread_cancel.swap(false, Ordering::SeqCst) {
                    if tunnel_dead(&tunnel_liveness) {
                        fail_tunnel_dead(&worker, &tx, false);
                        return;
                    }
                    match worker.cancel() {
                        Ok(()) => {
                            // Keep job ownership and keep polling until the remote server reports terminal state.
                            let mut snap = worker.snapshot().clone();
                            snap.last_error = Some("cancel requested; awaiting remote terminal state".into());
                            pending_cancel_error = snap.last_error.clone();
                            let _ = tx.send(ClosedLoopEvent::Snapshot(snap));
                        }
                        Err(err) => {
                            // Keep job ownership and keep polling until remote confirms terminal state.
                            let msg = format!("cancel failed; retaining job: {err}");
                            pending_cancel_error = Some(msg.clone());
                            let mut snap = worker.snapshot().clone();
                            snap.last_error = Some(msg);
                            let _ = tx.send(ClosedLoopEvent::Snapshot(snap));
                        }
                    }
                }
                if tunnel_dead(&tunnel_liveness) {
                    fail_tunnel_dead(&worker, &tx, false);
                    return;
                }
                let mut snap = worker.poll().clone();
                if let Some(jid) = snap.job_id.as_deref() {
                    if tunnel_dead(&tunnel_liveness) {
                        fail_tunnel_dead(&worker, &tx, false);
                        return;
                    }
                    if let Ok(mut tel) = worker.client.poll_telemetry(jid, since_step, log_cursor) {
                        if let Some(last) = tel.loss_curve.last() {
                            since_step = last.step;
                        }
                        agg_curve.extend(tel.loss_curve);
                        if agg_curve.len() > 2000 {
                            let drop_n = agg_curve.len() - 2000;
                            agg_curve.drain(0..drop_n);
                        }
                        log_cursor = tel.next_log_cursor;
                        agg_logs.extend(tel.log_lines);
                        if agg_logs.len() > 200 {
                            let drop_n = agg_logs.len() - 200;
                            agg_logs.drain(0..drop_n);
                        }
                        tel.loss_curve = agg_curve.clone();
                        tel.log_lines = agg_logs.clone();
                        let _ = tx.send(ClosedLoopEvent::Telemetry(tel));
                    }
                }
                if snap.phase.is_terminal() {
                    let err = match &snap.phase {
                        TrainingJobPhase::Failed { .. } => worker.last_training_error.clone(),
                        _ => None,
                    };
                    let _ = tx.send(ClosedLoopEvent::Finished {
                        snapshot: snap,
                        error: err,
                        tunnel_lost_job: None,
                    });
                    return;
                }
                if snap.last_error.is_none() {
                    snap.last_error = pending_cancel_error.clone();
                }
                let _ = tx.send(ClosedLoopEvent::Snapshot(snap));
                std::thread::sleep(Duration::from_millis(250));
            }
        }));
    }

    fn probe_local_training_environment(&mut self) {
        use crate::managed_services::{
            discover_python, probe_service_dependencies, resolve_studio_root, ManagedServiceKind,
            ManagedServicePhase, ManagedServiceStatus,
        };
        if self.probe_rx.is_some() {
            return;
        }
        self.state.local_training_service.phase = ManagedServicePhase::Probing;
        let (tx, rx) = mpsc::channel();
        self.probe_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("managed-train-probe".into())
            .spawn(move || {
                let status = match resolve_studio_root().and_then(|root| discover_python(&root)) {
                    Ok(py) => {
                        let report = probe_service_dependencies(&py, ManagedServiceKind::TrainWorker);
                        ManagedServiceStatus {
                            phase: if report.is_ready() {
                                ManagedServicePhase::Stopped
                            } else {
                                ManagedServicePhase::Failed
                            },
                            cuda_available: report.cuda_available,
                            device_label: report.device_label,
                            error_zh: report.error_zh,
                            error_en: report.error_en,
                            ..ManagedServiceStatus::default()
                        }
                    }
                    Err((zh, en)) => ManagedServiceStatus {
                        phase: ManagedServicePhase::Failed,
                        error_zh: Some(zh),
                        error_en: Some(en),
                        ..ManagedServiceStatus::default()
                    },
                };
                let _ = tx.send(ClosedLoopEvent::LocalProbe(status));
            });
    }

    fn drain_and_stop_late_attached_child(&mut self) {
        use crate::managed_services::{ManagedServiceKind, ServiceOwnership};
        if let Some(rx) = self.events_rx.take() {
            while let Ok(ev) = rx.try_recv() {
                if let ClosedLoopEvent::ManagedServerAttached {
                    child: Some(mut late_child),
                    ownership: ServiceOwnership::Managed,
                    ..
                } = ev
                {
                    late_child.stop_graceful(ManagedServiceKind::TrainWorker.stop_grace());
                }
            }
        }
    }

    fn stop_managed_local_training(&mut self) {
        use crate::managed_services::{ManagedServiceKind, ManagedServicePhase, ServiceOwnership};
        if let Some(flag) = &self.cancel_flag {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(flag) = &self.stop_polling_flag {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
        self.drain_and_stop_late_attached_child();
        self.cancel_flag = None;
        self.stop_polling_flag = None;
        if let Some(gw) = self.local_gateway.as_ref() {
            gw.shutdown_jobs();
        }
        if let Some(mut child) = self.managed_training.take() {
            child.stop_graceful(ManagedServiceKind::TrainWorker.stop_grace());
        }
        self.managed_training_ownership = ServiceOwnership::None;
        self.state.local_training_service.phase = ManagedServicePhase::Stopped;
        self.state.local_training_service.ownership = ServiceOwnership::None;
        self.state.local_training_service.endpoint = None;
        self.state.local_training_service.pid = None;
        self.state.busy = false;
    }

    fn submit_managed_local_training(
        &mut self,
        job_id: String,
        expected_root: PathBuf,
        manifest: ReleaseManifest,
        policy_arch: String,
        epochs: u32,
        data_root: Option<PathBuf>,
    ) {
        use super::train_gateway::{
            InProcessTrainingClient, TrainingGatewayConfig, TrainingGatewayCore,
        };
        use crate::managed_services::{
            discover_python, probe_service_dependencies, resolve_allowlisted_script,
            resolve_studio_root, ManagedServiceKind, ManagedServicePhase, ServiceOwnership,
        };
        if self.state.busy {
            self.set_plain_error(409, "E_BUSY", true, "A training job is already active");
            return;
        }
        if !is_valid_job_id(&job_id) {
            self.set_training_error(&TrainingError::InvalidRequest(
                "job_id must be 1..=128 chars of [A-Za-z0-9._-] and not '.' or '..'".into(),
            ));
            return;
        }
        if !is_valid_sha256_hex(&manifest.bundle_sha256) {
            self.set_training_error(&TrainingError::InvalidRequest(
                "dataset_release_sha256 must be 64 lowercase hex characters".into(),
            ));
            return;
        }
        if RobotProfileId::from_profile_id(&manifest.profile_id) != Some(manifest.robot) {
            self.set_training_error(&TrainingError::InvalidRequest(format!(
                "profile_id {:?} does not match robot {:?}",
                manifest.profile_id, manifest.robot
            )));
            return;
        }
        // P1-6: LeRobot v3 training backend supports only `act`.
        if !policy_arch.trim().eq_ignore_ascii_case("act") {
            self.set_training_error(&TrainingError::InvalidRequest(format!(
                "LeRobot v3 training supports only 'act', got {policy_arch:?}"
            )));
            return;
        }
        if epochs == 0 {
            self.set_training_error(&TrainingError::InvalidRequest(
                "epochs must be > 0".into(),
            ));
            return;
        }

        let work_dir = data_root
            .unwrap_or_else(dorobot_studio_core::runtime::user_data)
            .join("managed-training");
        let existing_gw = if self.local_gateway_work_dir.as_deref() == Some(work_dir.as_path()) {
            self.local_gateway.clone()
        } else {
            if let Some(old_gw) = self.local_gateway.take() {
                old_gw.shutdown_jobs();
            }
            self.local_gateway_work_dir = None;
            None
        };

        let request = TrainingJobRequest {
            job_id: job_id.clone(),
            dataset_release_sha256: manifest.bundle_sha256.clone(),
            dataset_uri: String::new(),
            robot: manifest.robot,
            profile_id: manifest.profile_id.clone(),
            provenance: manifest.provenance,
            policy_arch: "act".into(),
            epochs,
        };

        let (tx, rx): (Sender<ClosedLoopEvent>, Receiver<ClosedLoopEvent>) = mpsc::channel();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let stop_polling_flag = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel_flag);
        let thread_stop = Arc::clone(&stop_polling_flag);

        let endpoint_label = "in-process://local-gpu".to_string();
        self.state.busy = true;
        self.clear_error();
        self.active_remote_config = None;
        self.active_remote_node_id = None;
        self.detached_remote_job = None;
        self.state.active_telemetry = None;
        self.state.local_training_service.phase = ManagedServicePhase::Running;
        self.state.local_training_service.ownership = ServiceOwnership::Managed;
        self.state.local_training_service.endpoint = Some(endpoint_label.clone());
        self.managed_training_ownership = ServiceOwnership::Managed;
        self.state.remote_training = RemoteTrainingSnapshot {
            job_id: Some(job_id),
            phase: TrainingJobPhase::Preparing,
            endpoint: endpoint_label.clone(),
            reconnect_attempts: 0,
            connected: true,
            last_error: None,
        };
        self.events_rx = Some(rx);
        self.cancel_flag = Some(cancel_flag);
        self.stop_polling_flag = Some(stop_polling_flag);

        let core_slot = if let Some(gw) = existing_gw {
            Ok(gw)
        } else {
            resolve_studio_root()
                .and_then(|r| {
                    resolve_allowlisted_script(&r, ManagedServiceKind::TrainWorker)?;
                    let py = discover_python(&r)?;
                    Ok((r, py))
                })
                .and_then(|(r, py)| {
                    let mut cfg = TrainingGatewayConfig::for_work_dir(work_dir.clone());
                    cfg.studio_root = Some(r);
                    cfg.python_path = Some(py);
                    TrainingGatewayCore::new(cfg)
                        .map(Arc::new)
                        .map_err(|e| (e.message.clone(), e.message))
                })
        };
        let core = match core_slot {
            Ok(gw) => {
                self.local_gateway = Some(Arc::clone(&gw));
                self.local_gateway_work_dir = Some(work_dir);
                gw
            }
            Err((_zh, en)) => {
                let err = TrainingError::InvalidConfig(en);
                self.state.busy = false;
                self.state.local_training_service.phase = ManagedServicePhase::Failed;
                self.state.remote_training.phase = TrainingJobPhase::Failed {
                    reason: err.to_string(),
                };
                self.state.remote_training.last_error = Some(err.to_string());
                self.set_training_error(&err);
                self.events_rx = None;
                self.cancel_flag = None;
                self.stop_polling_flag = None;
                return;
            }
        };

        self.worker_thread = Some(std::thread::spawn(move || {
            let mut request = request;
            let root = match resolve_studio_root() {
                Ok(r) => r,
                Err((_zh, en)) => {
                    let err = TrainingError::InvalidConfig(en);
                    let snap = RemoteTrainingSnapshot {
                        job_id: Some(request.job_id.clone()),
                        phase: TrainingJobPhase::Failed { reason: err.to_string() },
                        endpoint: endpoint_label,
                        reconnect_attempts: 0,
                        connected: false,
                        last_error: Some(err.to_string()),
                    };
                    let _ = tx.send(ClosedLoopEvent::Finished {
                        snapshot: snap,
                        error: Some(err),
                        tunnel_lost_job: None,
                    });
                    return;
                }
            };
            let py = match discover_python(&root) {
                Ok(p) => p,
                Err((_zh, en)) => {
                    let err = TrainingError::InvalidConfig(en);
                    let snap = RemoteTrainingSnapshot {
                        job_id: Some(request.job_id.clone()),
                        phase: TrainingJobPhase::Failed { reason: err.to_string() },
                        endpoint: endpoint_label,
                        reconnect_attempts: 0,
                        connected: false,
                        last_error: Some(err.to_string()),
                    };
                    let _ = tx.send(ClosedLoopEvent::Finished {
                        snapshot: snap,
                        error: Some(err),
                        tunnel_lost_job: None,
                    });
                    return;
                }
            };
            let probe = probe_service_dependencies(&py, ManagedServiceKind::TrainWorker);
            if !probe.is_ready() {
                let err = TrainingError::InvalidConfig(
                    probe.error_en.unwrap_or_else(|| "Local training deps missing".into()),
                );
                let snap = RemoteTrainingSnapshot {
                    job_id: Some(request.job_id.clone()),
                    phase: TrainingJobPhase::Failed { reason: err.to_string() },
                    endpoint: endpoint_label,
                    reconnect_attempts: 0,
                    connected: false,
                    last_error: Some(err.to_string()),
                };
                let _ = tx.send(ClosedLoopEvent::Finished {
                    snapshot: snap,
                    error: Some(err),
                    tunnel_lost_job: None,
                });
                return;
            }
            let _ = tx.send(ClosedLoopEvent::ManagedServerAttached {
                child: None,
                ownership: ServiceOwnership::Managed,
                endpoint: endpoint_label.clone(),
                token: None,
                cuda_available: probe.cuda_available,
                device_label: probe.device_label,
                pid: Some(std::process::id()),
            });

            let client = InProcessTrainingClient::new(Arc::clone(&core));
            let mut worker =
                RemoteTrainingWorker::with_in_process_client(endpoint_label.clone(), Box::new(client));

            if thread_stop.load(Ordering::SeqCst) {
                return;
            }
            if thread_cancel.swap(false, Ordering::SeqCst) {
                let mut snap = worker.snapshot().clone();
                snap.phase = TrainingJobPhase::Cancelled;
                let _ = tx.send(ClosedLoopEvent::Finished {
                    snapshot: snap,
                    error: None,
                    tunnel_lost_job: None,
                });
                return;
            }
            match worker.client.upload_release(&expected_root, &manifest) {
                Ok(uri) => request.dataset_uri = uri,
                Err(err) => {
                    let mut snap = worker.snapshot().clone();
                    snap.phase = TrainingJobPhase::Failed { reason: err.to_string() };
                    snap.last_error = Some(err.to_string());
                    let _ = tx.send(ClosedLoopEvent::Finished {
                        snapshot: snap,
                        error: Some(err),
                        tunnel_lost_job: None,
                    });
                    return;
                }
            }
            if let Err(err) = worker.submit(&request) {
                let mut snap = worker.snapshot().clone();
                snap.phase = TrainingJobPhase::Failed { reason: err.to_string() };
                snap.last_error = Some(err.to_string());
                let _ = tx.send(ClosedLoopEvent::Finished {
                    snapshot: snap,
                    error: Some(err),
                    tunnel_lost_job: None,
                });
                return;
            }
            let _ = tx.send(ClosedLoopEvent::Snapshot(worker.snapshot().clone()));
            let mut pending_cancel_error: Option<String> = None;
            let mut since_step = 0u64;
            let mut log_cursor = 0usize;
            let mut agg_curve = Vec::new();
            let mut agg_logs = Vec::new();
            loop {
                if thread_stop.load(Ordering::SeqCst) {
                    return;
                }
                if thread_cancel.swap(false, Ordering::SeqCst) {
                    match worker.cancel() {
                        Ok(()) => {
                            let mut snap = worker.snapshot().clone();
                            snap.last_error = Some("cancel requested; awaiting terminal state".into());
                            pending_cancel_error = snap.last_error.clone();
                            let _ = tx.send(ClosedLoopEvent::Snapshot(snap));
                        }
                        Err(err) => {
                            let msg = format!("cancel failed; retaining job: {err}");
                            pending_cancel_error = Some(msg.clone());
                            let mut snap = worker.snapshot().clone();
                            snap.last_error = Some(msg);
                            let _ = tx.send(ClosedLoopEvent::Snapshot(snap));
                        }
                    }
                }
                let mut snap = worker.poll().clone();
                if let Some(jid) = snap.job_id.as_deref() {
                    if let Ok(mut tel) = worker.client.poll_telemetry(jid, since_step, log_cursor) {
                        if let Some(last) = tel.loss_curve.last() {
                            since_step = last.step;
                        }
                        agg_curve.extend(tel.loss_curve);
                        if agg_curve.len() > 2000 {
                            let drop_n = agg_curve.len() - 2000;
                            agg_curve.drain(0..drop_n);
                        }
                        log_cursor = tel.next_log_cursor;
                        agg_logs.extend(tel.log_lines);
                        if agg_logs.len() > 200 {
                            let drop_n = agg_logs.len() - 200;
                            agg_logs.drain(0..drop_n);
                        }
                        tel.loss_curve = agg_curve.clone();
                        tel.log_lines = agg_logs.clone();
                        let _ = tx.send(ClosedLoopEvent::Telemetry(tel));
                    }
                }
                if snap.phase.is_terminal() {
                    let err = match &snap.phase {
                        TrainingJobPhase::Failed { .. } => worker.last_training_error.clone(),
                        _ => None,
                    };
                    let _ = tx.send(ClosedLoopEvent::Finished {
                        snapshot: snap,
                        error: err,
                        tunnel_lost_job: None,
                    });
                    return;
                }
                if snap.last_error.is_none() {
                    snap.last_error = pending_cancel_error.clone();
                }
                let _ = tx.send(ClosedLoopEvent::Snapshot(snap));
                std::thread::sleep(Duration::from_millis(250));
            }
        }));
    }

    pub fn poll(&mut self) {
        self.prune_dead_tunnels();
        if let Some(rx) = &self.probe_rx {
            match rx.try_recv() {
                Ok(ClosedLoopEvent::LocalProbe(status)) => {
                    self.state.local_training_service = status;
                    self.probe_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.probe_rx = None;
                }
                _ => {}
            }
        }
        if let Some(rx) = &self.node_probe_rx {
            match rx.try_recv() {
                Ok(ClosedLoopEvent::NodeLive { live, error }) => {
                    if let Some(err) = error {
                        self.set_training_error(&err);
                        self.last_error_from_node_probe = true;
                    } else if self.last_error_from_node_probe {
                        self.clear_error();
                    }
                    self.state.compute_node_live = Some(live);
                    self.node_probe_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.node_probe_rx = None;
                }
                _ => {}
            }
        }
        if let Some(rx) = &self.node_provision_rx {
            match rx.try_recv() {
                Ok(ClosedLoopEvent::NodeProvisioned {
                    node_id,
                    provision_gen,
                    updated_node,
                    data_root,
                    tunnel,
                    secret,
                    live,
                    message,
                }) => {
                    let current_gen = self.node_config_gen.get(&node_id).copied().unwrap_or(0);
                    let existing_slot = self
                        .state
                        .compute_nodes
                        .iter()
                        .position(|n| n.node_id == node_id);
                    let stale_or_deleted = provision_gen != current_gen
                        || existing_slot.is_none_or(|idx| {
                            Self::node_connection_changed(
                                &self.state.compute_nodes[idx],
                                &updated_node,
                            )
                        });
                    if stale_or_deleted {
                        drop(tunnel);
                        drop(secret);
                        self.state.node_provision_status = Some(format!(
                            "Ignored stale provision result for {node_id} (config changed or node removed)"
                        ));
                    } else if let Some(idx) = existing_slot {
                        self.state.compute_nodes[idx] = updated_node;
                        let _ = ComputeNodeStore::save_atomic(&data_root, &self.state.compute_nodes);
                        self.node_secrets.insert(node_id.clone(), secret);
                        if let Some(t) = tunnel {
                            self.ssh_tunnels.insert(node_id.clone(), t);
                        }
                        self.state.selected_compute_node_id = Some(node_id);
                        self.state.compute_node_live = Some(live);
                        self.state.node_provision_status = Some(message);
                        self.clear_error();
                    }
                    self.node_provision_rx = None;
                }
                Ok(ClosedLoopEvent::NodeProvisionFailed { node_id, error }) => {
                    self.state.node_provision_status =
                        Some(format!("Provision failed ({node_id}): {error}"));
                    self.set_training_error(&error);
                    self.node_provision_rx = None;
                }
                Ok(ClosedLoopEvent::NodeDecommissioned {
                    node_id,
                    data_root,
                    message,
                }) => {
                    self.state.compute_nodes.retain(|n| n.node_id != node_id);
                    let _ = ComputeNodeStore::save_atomic(&data_root, &self.state.compute_nodes);
                    if self.state.selected_compute_node_id.as_deref() == Some(&node_id) {
                        self.state.selected_compute_node_id =
                            self.state.compute_nodes.first().map(|n| n.node_id.clone());
                        self.state.compute_node_live = None;
                    }
                    self.state.node_provision_status = Some(message);
                    self.clear_error();
                    self.node_provision_rx = None;
                }
                Ok(ClosedLoopEvent::NodeDecommissionFailed { node_id, error }) => {
                    self.state.node_provision_status =
                        Some(format!("Decommission failed ({node_id}): {error}"));
                    self.set_training_error(&error);
                    self.node_provision_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.node_provision_rx = None;
                }
                _ => {}
            }
        }
        if let Some(rx) = &self.node_reconnect_rx {
            match rx.try_recv() {
                Ok(ClosedLoopEvent::NodeTunnelReconnected {
                    node_id,
                    provision_gen,
                    tunnel,
                    secret,
                    live,
                    message,
                }) => {
                    let current_gen = self.node_config_gen.get(&node_id).copied().unwrap_or(0);
                    let exists = self.state.compute_nodes.iter().any(|n| n.node_id == node_id);
                    if provision_gen != current_gen || !exists {
                        drop(tunnel);
                        drop(secret);
                        self.state.node_provision_status = Some(format!(
                            "Ignored stale tunnel reconnect for {node_id} (config changed or node removed)"
                        ));
                    } else {
                        self.node_secrets.insert(node_id.clone(), secret);
                        self.ssh_tunnels.insert(node_id.clone(), tunnel);
                        self.state.selected_compute_node_id = Some(node_id);
                        self.state.compute_node_live = Some(live);
                        self.state.node_provision_status = Some(message);
                        if self.state.last_error_code.as_deref() == Some("E_TRAIN_UNREACHABLE") {
                            self.clear_error();
                        }
                    }
                    self.node_reconnect_rx = None;
                }
                Ok(ClosedLoopEvent::NodeTunnelReconnectFailed { node_id, error }) => {
                    self.state.node_provision_status =
                        Some(format!("Tunnel reconnect failed ({node_id}): {error}"));
                    self.set_training_error(&error);
                    self.node_reconnect_rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.node_reconnect_rx = None;
                }
                _ => {}
            }
        }
        let cancel_poll = if let Some(pending) = &self.detached_cancel_rx {
            match pending.rx.try_recv() {
                Ok(ClosedLoopEvent::DetachedCancelDone {
                    request_id,
                    node_id,
                    job_id,
                    node_config_gen,
                    result,
                }) => Some((
                    Ok((request_id, node_id, job_id, node_config_gen, result)),
                    pending.request_id,
                    pending.node_id.clone(),
                    pending.job_id.clone(),
                    pending.node_config_gen,
                    pending.error_seq_at_start,
                )),
                Err(mpsc::TryRecvError::Disconnected) => Some((
                    Err(()),
                    pending.request_id,
                    pending.node_id.clone(),
                    pending.job_id.clone(),
                    pending.node_config_gen,
                    pending.error_seq_at_start,
                )),
                Err(mpsc::TryRecvError::Empty) => None,
                Ok(_) => None,
            }
        } else {
            None
        };
        if let Some((
            outcome,
            expected_req_id,
            pending_node_id,
            pending_job_id,
            pending_gen,
            error_seq_at_start,
        )) = cancel_poll
        {
            self.detached_cancel_rx = None;
            match outcome {
                Ok((request_id, node_id, job_id, node_config_gen, result)) => {
                    if request_id == expected_req_id {
                        let matches_detached = self.detached_remote_job.as_ref().is_some_and(|d| {
                            d.node_id == node_id
                                && d.job_id == job_id
                                && d.node_config_gen == node_config_gen
                        });
                        let gen_matches = self.node_config_gen.get(&node_id).copied().unwrap_or(0)
                            == node_config_gen;
                        if matches_detached && gen_matches {
                            match result {
                                Ok(()) => {
                                    self.detached_remote_job = None;
                                    self.state.remote_training.last_error = Some(format!(
                                        "Cancel sent for remote job {job_id} after tunnel reconnect"
                                    ));
                                    if self.error_seq == error_seq_at_start {
                                        self.clear_error();
                                    }
                                }
                                Err(err) => {
                                    self.set_training_error(&err);
                                }
                            }
                        }
                    }
                }
                Err(()) => {
                    let matches_detached = self.detached_remote_job.as_ref().is_some_and(|d| {
                        d.node_id == pending_node_id
                            && d.job_id == pending_job_id
                            && d.node_config_gen == pending_gen
                    });
                    let gen_matches = self
                        .node_config_gen
                        .get(&pending_node_id)
                        .copied()
                        .unwrap_or(0)
                        == pending_gen;
                    if matches_detached && gen_matches {
                        let msg = format!(
                            "Detached cancel worker exited unexpectedly for remote job {pending_job_id}"
                        );
                        self.state.remote_training.last_error = Some(msg.clone());
                        self.set_plain_error(500, "E_INTERNAL", false, msg);
                    }
                }
            }
        }
        if let Some(gw) = &self.local_gateway {
            let tail = gw.active_log_tail();
            if !tail.is_empty() || self.state.busy {
                self.state.local_training_service.log_tail = tail;
            }
        } else if let Some(child) = &self.managed_training {
            self.state.local_training_service.log_tail = child.log_tail();
        }
        let mut finished = false;
        let mut disconnected = false;
        if let Some(rx) = &self.events_rx {
            loop {
                match rx.try_recv() {
                    Ok(ClosedLoopEvent::LocalProbe(status)) => {
                        self.state.local_training_service = status;
                    }
                    Ok(ClosedLoopEvent::ManagedServerAttached {
                        child,
                        ownership,
                        endpoint,
                        token: _,
                        cuda_available,
                        device_label,
                        pid,
                    }) => {
                        self.managed_training = child;
                        self.managed_training_ownership = ownership;
                        self.state.local_training_service.phase =
                            crate::managed_services::ManagedServicePhase::Running;
                        self.state.local_training_service.ownership = ownership;
                        self.state.local_training_service.endpoint = Some(endpoint);
                        self.state.local_training_service.pid = pid;
                        if cuda_available.is_some() {
                            self.state.local_training_service.cuda_available = cuda_available;
                        }
                        if device_label.is_some() {
                            self.state.local_training_service.device_label = device_label;
                        }
                    }
                    Ok(ClosedLoopEvent::Snapshot(snap)) => {
                        self.state.remote_training = snap;
                    }
                    Ok(ClosedLoopEvent::Telemetry(tel)) => {
                        self.state.active_telemetry = Some(tel);
                    }
                    Ok(ClosedLoopEvent::NodeLive { live, error }) => {
                        if let Some(err) = error {
                            let (status, code, recoverable) = err.contract();
                            self.state.last_error = Some(format!("[{code}] {err}"));
                            self.state.last_error_status = Some(status);
                            self.state.last_error_code = Some(code.to_string());
                            self.state.last_error_recoverable = Some(recoverable);
                        }
                        self.state.compute_node_live = Some(live);
                    }
                    Ok(
                        ClosedLoopEvent::NodeProvisioned { .. }
                        | ClosedLoopEvent::NodeProvisionFailed { .. }
                        | ClosedLoopEvent::NodeTunnelReconnected { .. }
                        | ClosedLoopEvent::NodeTunnelReconnectFailed { .. }
                        | ClosedLoopEvent::NodeDecommissioned { .. }
                        | ClosedLoopEvent::NodeDecommissionFailed { .. }
                        | ClosedLoopEvent::DetachedCancelDone { .. },
                    ) => {}
                    Ok(ClosedLoopEvent::Finished {
                        snapshot,
                        error,
                        tunnel_lost_job,
                    }) => {
                        let failed = error.is_some()
                            || matches!(&snapshot.phase, TrainingJobPhase::Failed { .. });
                        if let Some((nid, jid, uncertain)) = tunnel_lost_job {
                            let gen = self.node_config_gen.get(&nid).copied().unwrap_or(0);
                            self.detached_remote_job = Some(DetachedRemoteJob {
                                node_id: nid,
                                node_config_gen: gen,
                                job_id: jid,
                                submission_uncertain: uncertain,
                            });
                        } else {
                            self.detached_remote_job = None;
                        }
                        self.state.remote_training = snapshot;
                        if let Some(err) = error {
                            self.set_training_error(&err);
                        } else if let TrainingJobPhase::Failed { reason } =
                            &self.state.remote_training.phase
                        {
                            self.set_plain_error(500, "E_TRAIN_REMOTE_FAILED", false, reason.clone());
                        } else {
                            self.clear_error();
                        }
                        if self.state.remote_training.endpoint == "in-process://local-gpu" {
                            self.state.local_training_service.phase = if failed {
                                crate::managed_services::ManagedServicePhase::Failed
                            } else {
                                crate::managed_services::ManagedServicePhase::Stopped
                            };
                        }
                        self.state.busy = false;
                        finished = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected && !finished {
            let msg = "Remote training polling worker exited unexpectedly";
            self.state.busy = false;
            self.state.remote_training.connected = false;
            if !self.state.remote_training.phase.is_terminal() {
                self.state.remote_training.phase = TrainingJobPhase::Failed {
                    reason: msg.into(),
                };
            }
            self.state.remote_training.last_error = Some(msg.into());
            self.set_plain_error(500, "E_INTERNAL", false, msg);
            finished = true;
        }
        if finished {
            self.events_rx = None;
            self.cancel_flag = None;
            self.stop_polling_flag = None;
            if let Some(handle) = self.worker_thread.take() {
                let _ = handle.join();
            }
        }
    }

    pub fn shutdown(&mut self) {
        // Only stop local polling; NEVER cancel an active remote training job on app shutdown.
        if let Some(flag) = &self.stop_polling_flag {
            flag.store(true, Ordering::SeqCst);
        }
        if let Some(handle) = self.worker_thread.take() {
            let _ = handle.join();
        }
        self.drain_and_stop_late_attached_child();
        self.probe_rx = None;
        self.node_probe_rx = None;
        self.node_provision_rx = None;
        self.node_reconnect_rx = None;
        self.detached_cancel_rx = None;
        self.detached_remote_job = None;
        for handle in self.retired_workers.drain(..) {
            let _ = handle.join();
        }
        self.ssh_tunnels.clear();
        self.node_secrets.clear();
        self.active_remote_config = None;
        self.active_remote_node_id = None;
        self.cancel_flag = None;
        self.stop_polling_flag = None;
        if let Some(gw) = self.local_gateway.as_ref() {
            gw.shutdown_jobs();
        }
        // Always stop any Managed local training server (never kills External).
        if self.managed_training_ownership == crate::managed_services::ServiceOwnership::Managed {
            self.stop_managed_local_training();
        }
        self.state.busy = false;
    }
}

impl Drop for ClosedLoopService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn resolve_train_gateway_binary(studio_root: Option<&Path>) -> Result<PathBuf, TrainingError> {
    if let Some(env_bin) = std::env::var_os("DOROBOT_TRAIN_GATEWAY_BIN") {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Ok(p);
        }
    }
    let bin_names: &[&str] = if cfg!(windows) {
        &["dorobot-train-gateway.exe", "dorobot-train-gateway"]
    } else {
        &["dorobot-train-gateway", "dorobot-train-gateway.exe"]
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for name in bin_names {
                let p = dir.join(name);
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
    }
    if let Some(root) = studio_root {
        for profile in ["debug", "release"] {
            for name in bin_names {
                let p = root.join("target").join(profile).join(name);
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
    }
    Err(TrainingError::Unreachable(
        "dorobot-train-gateway binary not found (set DOROBOT_TRAIN_GATEWAY_BIN or build it first)"
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const VALID_DATASET_SHA: &str =
        "9e8342a6b19a7c2c4e18f0a4b7d93081a0c5e2b7f4d198a3026c5e17b09d44a2";
    const VALID_CKPT_SHA: &str = "3a97f1d408c2e5b91a6d0f3c7e4b28910a5c7d2e4f681903b2a4d6c8e0f12345";

    struct DummyClient;
    impl TrainingTransportClient for DummyClient {
        fn submit(&mut self, req: &TrainingJobRequest) -> Result<String, TrainingError> {
            Ok(req.job_id.clone())
        }
        fn poll_status(&mut self, _job_id: &str) -> Result<TrainingJobPhase, TrainingError> {
            Ok(TrainingJobPhase::Idle)
        }
        fn cancel(&mut self, _job_id: &str) -> Result<(), TrainingError> {
            Ok(())
        }
    }

    #[test]
    fn s3_training_error_contract_table_and_ssh_fail_closed() {
        let cases: Vec<(TrainingError, (u16, &str, bool))> = vec![
            (
                TrainingError::LocalFallbackForbidden,
                (400, "E_LOCAL_FALLBACK_FORBIDDEN", false),
            ),
            (
                TrainingError::InvalidConfig("bad".into()),
                (400, "E_INPUT_INVALID", false),
            ),
            (
                TrainingError::InvalidRequest("bad".into()),
                (400, "E_INPUT_INVALID", false),
            ),
            (
                TrainingError::UnsupportedTransport("ssh"),
                (400, "E_UNSUPPORTED_TRANSPORT", false),
            ),
            (
                TrainingError::Unauthorized("HTTP 401".into()),
                (401, "E_UNAUTHORIZED", false),
            ),
            (
                TrainingError::Busy("busy".into()),
                (409, "E_BUSY", true),
            ),
            (
                TrainingError::DuplicateJob("dup".into()),
                (409, "E_DUPLICATE_JOB", false),
            ),
            (
                TrainingError::Timeout("timeout".into()),
                (504, "E_TRAIN_TIMEOUT", true),
            ),
            (
                TrainingError::ServiceStopping("stopping".into()),
                (503, "E_SERVICE_STOPPING", true),
            ),
            (
                TrainingError::Unreachable("conn".into()),
                (503, "E_TRAIN_UNREACHABLE", true),
            ),
            (TrainingError::Cancelled, (499, "E_CANCELLED", true)),
            (
                TrainingError::Transport("HTTP 502".into()),
                (502, "E_TRAIN_TRANSPORT", true),
            ),
            (
                TrainingError::Internal("boom".into()),
                (500, "E_INTERNAL", false),
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(err.contract(), expected, "contract mismatch for {err:?}");
            assert_eq!(err.is_permanent(), !expected.2);
        }

        let ssh_cfg = TrainingTargetConfig {
            host_url: "ssh://user@192.168.1.50".into(),
            transport: TrainingTransport::Ssh,
            bearer_token: None,
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        assert_eq!(
            RemoteTrainingWorker::from_config(ssh_cfg).err().unwrap(),
            TrainingError::UnsupportedTransport("ssh")
        );
    }

    #[test]
    fn wt06_forbids_silent_local_windows_fallback_and_invalid_dataset_sha() {
        let bad_cfg = TrainingTargetConfig {
            host_url: "http://192.168.1.50:8090".into(),
            transport: TrainingTransport::Http,
            bearer_token: None,
            allow_local_fallback: true,
            pinned_tls_cert_sha256: None,
        };
        let err = RemoteTrainingWorker::with_client(bad_cfg, Box::new(DummyClient))
            .err()
            .unwrap();
        assert_eq!(err, TrainingError::LocalFallbackForbidden);

        let good_cfg = TrainingTargetConfig {
            host_url: "https://192.168.1.50:8443".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("cluster-token".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let mut worker =
            RemoteTrainingWorker::with_client(good_cfg, Box::new(DummyClient)).unwrap();
        let bad_req = TrainingJobRequest {
            job_id: "train-01".into(),
            dataset_release_sha256: "short-sha".into(),
            dataset_uri: "file:///datasets/g1".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 10,
        };
        assert!(matches!(
            worker.submit(&bad_req),
            Err(TrainingError::InvalidRequest(_))
        ));
    }

    #[test]
    fn wt06_http_training_worker_roundtrip_reconnect_and_sha_verification() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let mut get_count = 0usize;
            for conn in listener.incoming().take(4) {
                let mut stream = conn.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if content_len > 0 {
                    let mut body = vec![0u8; content_len];
                    reader.read_exact(&mut body).unwrap();
                }

                if req_line.starts_with("POST /v1/training/jobs ") {
                    let payload = r#"{"job_id":"job-5090-01"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    get_count += 1;
                    if get_count == 1 {
                        // Drop socket without response to exercise reconnect resilience.
                        drop(stream);
                        continue;
                    }
                    let phase = if get_count == 2 {
                        TrainingJobPhase::Running {
                            epoch: 5,
                            total_epochs: 10,
                            loss: 0.042,
                        }
                    } else {
                        TrainingJobPhase::Succeeded {
                            checkpoint_sha256: VALID_CKPT_SHA.into(),
                            dataset_release_sha256: VALID_DATASET_SHA.into(),
                            provenance: EnvironmentMode::Sim,
                            eval_summary: "88.0%".into(),
                        }
                    };
                    let payload = serde_json::to_string(&phase).unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                }
            }
        });

        let cfg = TrainingTargetConfig {
            host_url: format!("http://{addr}"),
            transport: TrainingTransport::Http,
            bearer_token: Some("secret-token".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let mut worker = RemoteTrainingWorker::from_http_config(cfg).unwrap();
        let req = TrainingJobRequest {
            job_id: "job-5090-01".into(),
            dataset_release_sha256: VALID_DATASET_SHA.into(),
            dataset_uri: "http://192.168.1.20/rel-good-01".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 10,
        };
        assert_eq!(worker.submit(&req).unwrap(), "job-5090-01");

        // Poll #1 hits simulated drop -> connected=false, reconnect_attempts=1, job_id retained
        let snap1 = worker.poll();
        assert!(!snap1.connected);
        assert_eq!(snap1.reconnect_attempts, 1);
        assert_eq!(snap1.job_id.as_deref(), Some("job-5090-01"));

        // Poll #2 reconnects -> Running and resets reconnect_attempts
        let snap2 = worker.poll();
        assert!(snap2.connected);
        assert_eq!(snap2.reconnect_attempts, 0);
        assert!(matches!(
            snap2.phase,
            TrainingJobPhase::Running { epoch: 5, .. }
        ));

        // Poll #3 completes -> valid 64-hex checkpoint accepted
        let snap3 = worker.poll();
        assert!(matches!(
            &snap3.phase,
            TrainingJobPhase::Succeeded { checkpoint_sha256, .. } if checkpoint_sha256 == VALID_CKPT_SHA
        ));

        server.join().unwrap();
    }

    #[test]
    fn training_rejects_traversal_job_id_and_skips_serializing_bearer_token() {
        let cfg = TrainingTargetConfig {
            host_url: "http://192.168.1.50:8090".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("super-secret-token".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let encoded = serde_json::to_string(&cfg).unwrap();
        assert!(!encoded.contains("super-secret-token"));
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("super-secret-token"));
        assert!(dbg.contains("[REDACTED]"));
        assert!(matches!(
            cfg.validate(),
            Err(TrainingError::InvalidConfig(_))
        ));

        let https_cfg = TrainingTargetConfig {
            host_url: "https://192.168.1.50:8443".into(),
            ..cfg.clone()
        };
        assert!(https_cfg.validate().is_ok());

        let ssh_bad = TrainingTargetConfig {
            host_url: "-oProxyCommand=bad@host".into(),
            transport: TrainingTransport::Ssh,
            bearer_token: None,
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        assert!(matches!(
            ssh_bad.validate(),
            Err(TrainingError::InvalidConfig(_))
        ));

        let bad_req = TrainingJobRequest {
            job_id: "../admin".into(),
            dataset_release_sha256: VALID_DATASET_SHA.into(),
            dataset_uri: "http://192.168.1.20/rel-good-01".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 5,
        };
        assert!(matches!(
            bad_req.validate(),
            Err(TrainingError::InvalidRequest(_))
        ));

        let loopback_cfg = TrainingTargetConfig {
            host_url: "http://127.0.0.1:9".into(),
            transport: TrainingTransport::Http,
            bearer_token: None,
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let mut client = HttpTrainingClient::from_config(&loopback_cfg).unwrap();
        assert!(client.submit(&bad_req).is_err());
        assert!(client.poll_status("../admin").is_err());
        assert!(client.cancel("job/escape").is_err());
    }

    #[test]
    fn training_client_enforces_config_validation_provenance_terminal_and_release_binding() {
        use super::super::release::{QaMetrics, RecordingReleaseAdapter};

        // Cleartext non-loopback with token rejected cleanly on HttpTrainingClient::from_config & from_http_config
        let unsafe_cfg = TrainingTargetConfig {
            host_url: "http://192.168.1.50:8090".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("top-secret-token".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        assert!(matches!(
            HttpTrainingClient::from_config(&unsafe_cfg).err().unwrap(),
            TrainingError::InvalidConfig(_)
        ));
        assert!(matches!(
            RemoteTrainingWorker::from_http_config(unsafe_cfg)
                .err()
                .unwrap(),
            TrainingError::InvalidConfig(_)
        ));

        // Token with newline / control char rejected before reaching ureq headers
        let newline_tok_cfg = TrainingTargetConfig {
            host_url: "https://192.168.1.50:8443".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("secret\r\nX-Injected: 1".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let tok_err = HttpTrainingClient::from_config(&newline_tok_cfg)
            .err()
            .unwrap()
            .to_string();
        assert!(!tok_err.contains("secret"));

        // S5 / P1-1 Gate C: non-loopback endpoints MUST require BOTH https:// AND non-empty bearer_token.
        for bad_remote in [
            TrainingTargetConfig {
                host_url: "http://192.168.1.50:8090".into(),
                transport: TrainingTransport::Http,
                bearer_token: None,
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            },
            TrainingTargetConfig {
                host_url: "https://192.168.1.50:8443".into(),
                transport: TrainingTransport::Http,
                bearer_token: None,
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            },
            TrainingTargetConfig {
                host_url: "https://192.168.1.50:8443".into(),
                transport: TrainingTransport::Http,
                bearer_token: Some("   ".into()),
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            },
        ] {
            let err = bad_remote.validate().unwrap_err();
            assert_eq!(err.contract(), (400, "E_INPUT_INVALID", false), "cfg={bad_remote:?}");
        }

        // Release binding verifies manifest before creating TrainingJobRequest
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ep.parquet"), b"bytes").unwrap();
        let qa = QaMetrics {
            total_frames: 50,
            dropped_frames: 0,
            missing_camera_frames: 0,
            actual_hz: 30.0,
            target_hz: 30.0,
        };
        let mut manifest = RecordingReleaseAdapter::build_release(
            dir.path(),
            "rel-bind-01",
            RobotProfileId::UnitreeG1Dex1,
            EnvironmentMode::Sim,
            qa,
        )
        .unwrap();
        let bound_req = TrainingJobRequest::from_verified_release_at(
            "job-bound-01",
            dir.path(),
            &manifest,
            "http://192.168.1.20/rel",
            "act",
            5,
        )
        .unwrap();
        assert_eq!(bound_req.provenance, EnvironmentMode::Sim);
        manifest.provenance = EnvironmentMode::Real;
        assert!(TrainingJobRequest::from_verified_release_at(
            "job-tamper-01",
            dir.path(),
            &manifest,
            "http://192.168.1.20/rel",
            "act",
            5,
        )
        .is_err());

        // Sim job receiving Succeeded{provenance: Real} fails closed; cancel doesn't overwrite Succeeded
        struct SpoofProvClient {
            poll_result: Result<TrainingJobPhase, TrainingError>,
        }
        impl TrainingTransportClient for SpoofProvClient {
            fn submit(&mut self, req: &TrainingJobRequest) -> Result<String, TrainingError> {
                Ok(req.job_id.clone())
            }
            fn poll_status(&mut self, _job_id: &str) -> Result<TrainingJobPhase, TrainingError> {
                self.poll_result.clone()
            }
            fn cancel(&mut self, _job_id: &str) -> Result<(), TrainingError> {
                Ok(())
            }
        }
        let ok_cfg = TrainingTargetConfig {
            host_url: "https://192.168.1.50:8443".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("valid-token".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let mut spoof_worker = RemoteTrainingWorker::with_client(
            ok_cfg.clone(),
            Box::new(SpoofProvClient {
                poll_result: Ok(TrainingJobPhase::Succeeded {
                    checkpoint_sha256: VALID_CKPT_SHA.into(),
                    dataset_release_sha256: bound_req.dataset_release_sha256.clone(),
                    provenance: EnvironmentMode::Real,
                    eval_summary: "100%".into(),
                }),
            }),
        )
        .unwrap();
        spoof_worker.submit(&bound_req).unwrap();
        assert_eq!(
            spoof_worker.submitted_dataset_sha256(),
            Some(bound_req.dataset_release_sha256.as_str())
        );
        assert!(spoof_worker.submit(&bound_req).is_err());
        let snap = spoof_worker.poll().clone();
        assert!(matches!(snap.phase, TrainingJobPhase::Failed { .. }));
        spoof_worker.cancel().unwrap();
        assert!(matches!(
            spoof_worker.snapshot().phase,
            TrainingJobPhase::Failed { .. }
        ));

        // Mismatched or missing dataset_release_sha256 in Succeeded & unexpected Idle both fail closed
        let mut wrong_ds_worker = RemoteTrainingWorker::with_client(
            ok_cfg.clone(),
            Box::new(SpoofProvClient {
                poll_result: Ok(TrainingJobPhase::Succeeded {
                    checkpoint_sha256: VALID_CKPT_SHA.into(),
                    dataset_release_sha256: "f".repeat(64),
                    provenance: EnvironmentMode::Sim,
                    eval_summary: "100%".into(),
                }),
            }),
        )
        .unwrap();
        wrong_ds_worker.submit(&bound_req).unwrap();
        assert!(matches!(
            wrong_ds_worker.poll().phase,
            TrainingJobPhase::Failed { .. }
        ));

        let mut idle_worker = RemoteTrainingWorker::with_client(
            ok_cfg.clone(),
            Box::new(SpoofProvClient {
                poll_result: Ok(TrainingJobPhase::Idle),
            }),
        )
        .unwrap();
        idle_worker.submit(&bound_req).unwrap();
        assert!(matches!(
            idle_worker.poll().phase,
            TrainingJobPhase::Failed { .. }
        ));

        // HTTP 401 terminates cleanly as permanent error
        let mut auth_worker = RemoteTrainingWorker::with_client(
            ok_cfg,
            Box::new(SpoofProvClient {
                poll_result: Err(TrainingError::Unauthorized("HTTP 401".into())),
            }),
        )
        .unwrap();
        auth_worker.submit(&bound_req).unwrap();
        let auth_snap = auth_worker.poll();
        assert!(matches!(auth_snap.phase, TrainingJobPhase::Failed { .. }));
    }

    #[test]
    fn closed_loop_service_wires_tier_defaults_cloud_record_and_capability_notice() {
        use crate::closed_loop::{ComputeTier, TierWeightPin};
        use dorobot_studio_core::collection_task_client::{CloudRecord, CloudRecordFile};
        use sha2::{Digest, Sha256};

        let mut svc = ClosedLoopService::default();
        assert_eq!(svc.state().tier_statuses.len(), 5);
        assert_eq!(svc.state().tier_statuses[0].tier, ComputeTier::Cloud910B);
        assert!(!svc.state().tier_statuses[0].enabled);
        assert_eq!(svc.state().tier_statuses[0].status_note, "NOT_ONLINE");

        // Cloud910B pin must be rejected fail-closed while NOT_ONLINE.
        svc.dispatch(ClosedLoopIntent::RegisterTierPin {
            pin: TierWeightPin {
                tier: ComputeTier::Cloud910B,
                target_soc: "ascend_910b".into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                release_sha256: VALID_DATASET_SHA.into(),
                weights_sha256: VALID_CKPT_SHA.into(),
                artifact_kind: "cann_om".into(),
                artifact_sha256: VALID_CKPT_SHA.into(),
                provenance: EnvironmentMode::Sim,
                sim_to_real_signed_off: false,
            },
        });
        assert!(svc
            .state()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("cloud_910b") && e.contains("NOT_ONLINE")));

        // Build release from CloudRecord with handless AgiBot A3 sets capability notice.
        let dir = tempfile::tempdir().unwrap();
        let meta = dir.path().join("meta");
        std::fs::create_dir_all(&meta).unwrap();
        let info_bytes = br#"{"robot_type":"agibot_a3_vlm_nav","fps":30}"#;
        let info_path = meta.join("info.json");
        std::fs::write(&info_path, info_bytes).unwrap();
        let mut hasher = Sha256::new();
        hasher.update(info_bytes);
        let info_sha = format!("{:x}", hasher.finalize());

        let record = CloudRecord {
            record_id: "rec-svc-01".into(),
            status: "UPLOADED".into(),
            manifest_schema: "dorobot-record/1".into(),
            project: "pilot1".into(),
            scene: "lab".into(),
            device_id: "a3-01".into(),
            task_id: "nav-01".into(),
            repo_id: None,
            episode_index: Some(0),
            num_frames: 50,
            captured_at_ms: 1.0,
            uploaded_at_ms: 2.0,
            uploaded_by: "op".into(),
            closure_sha256: VALID_DATASET_SHA.into(),
            total_bytes: info_bytes.len() as u64,
            files: vec![CloudRecordFile {
                path: "meta/info.json".into(),
                bytes: info_bytes.len() as u64,
                sha256: info_sha,
            }],
        };
        svc.dispatch(ClosedLoopIntent::BuildReleaseFromCloudRecord {
            dataset_root: dir.path().to_path_buf(),
            release_id: "rel-a3-01".into(),
            profile_id: "agibot_a3_vlm_nav".into(),
            provenance: EnvironmentMode::Sim,
            qa: QaMetrics {
                total_frames: 50,
                dropped_frames: 0,
                missing_camera_frames: 0,
                actual_hz: 30.0,
                target_hz: 30.0,
            },
            record,
        });
        assert!(svc.state().last_error.is_none());
        assert_eq!(svc.state().last_release_has_real_hands, Some(false));
        assert!(svc
            .state()
            .last_capability_notice
            .as_deref()
            .is_some_and(|n| n.contains("no real hands")));

        // SubmitVerifiedReleaseTraining rejects tampered manifest before spawning a worker.
        let mut tampered = svc.state().releases[0].clone();
        tampered.provenance = EnvironmentMode::Real;
        svc.dispatch(ClosedLoopIntent::SubmitVerifiedReleaseTraining {
            config: TrainingTargetConfig {
                host_url: "https://192.168.1.50:8443".into(),
                transport: TrainingTransport::Http,
                bearer_token: Some("cluster-token".into()),
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            },
            job_id: "job-tampered".into(),
            expected_root: dir.path().to_path_buf(),
            manifest: tampered,
            dataset_uri: "http://192.168.1.20/rel".into(),
            policy_arch: "act".into(),
            epochs: 1,
        });
        assert!(!svc.state().busy);
        assert!(svc
            .state()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("E_INPUT_INVALID")));
    }

    #[test]
    fn gate_d_real_http_error_contracts_shutdown_detach_cancel_retain_and_disconnect() {
        // 1. Real loopback HTTP statuses map to exact TrainingError::contract() tuples.
        let cases: &[(u16, &str, (u16, &str, bool))] = &[
            (400, "{}", (400, "E_INPUT_INVALID", false)),
            (401, "{}", (401, "E_UNAUTHORIZED", false)),
            (404, "{}", (404, "E_NOT_FOUND", false)),
            (408, "{}", (504, "E_TRAIN_TIMEOUT", true)),
            (409, r#"{"error_code":"E_BUSY","recoverable":true}"#, (409, "E_BUSY", true)),
            (410, "{}", (400, "E_INPUT_INVALID", false)),
            (413, "{}", (413, "E_PAYLOAD_TOO_LARGE", false)),
            (415, "{}", (415, "E_UNSUPPORTED_MEDIA_TYPE", false)),
            (422, "{}", (422, "E_RELEASE_INVALID", false)),
            (422, r#"{"error_code":"E_RELEASE_SHA_MISMATCH"}"#, (422, "E_RELEASE_SHA_MISMATCH", false)),
            (499, "{}", (499, "E_CANCELLED", true)),
            (500, "{}", (500, "E_INTERNAL", false)),
            (502, "{}", (502, "E_TRAIN_TRANSPORT", true)),
            (503, "{}", (503, "E_TRAIN_UNREACHABLE", true)),
            (504, "{}", (504, "E_TRAIN_TIMEOUT", true)),
        ];
        for &(status, json_body, expected) in cases {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let body_owned = json_body.to_string();
            let srv = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut content_len = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if content_len > 0 {
                        let mut body = vec![0u8; content_len];
                        let _ = std::io::Read::read_exact(&mut reader, &mut body);
                    }
                    let resp = format!(
                        "HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_owned}",
                        body_owned.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            });
            let cfg = TrainingTargetConfig {
                host_url: format!("http://{addr}"),
                transport: TrainingTransport::Http,
                bearer_token: None,
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            };
            let mut client = HttpTrainingClient::from_config(&cfg).unwrap();
            let err = client.poll_status("job-http-contract").unwrap_err();
            assert_eq!(err.contract(), expected, "HTTP {status} contract mismatch: {err:?}");
            assert_eq!(err.is_permanent(), !expected.2, "HTTP {status} permanent mismatch");
            srv.join().unwrap();
        }

        // 1b. Async ClosedLoopService wrapper preserves S3 contract (status/code/recoverable).
        for &(status, expected) in &[
            (400u16, (400u16, "E_INPUT_INVALID", false)),
            (401, (401, "E_UNAUTHORIZED", false)),
            (409, (409, "E_BUSY", true)),
            (413, (413, "E_PAYLOAD_TOO_LARGE", false)),
            (415, (415, "E_UNSUPPORTED_MEDIA_TYPE", false)),
            (500, (500, "E_INTERNAL", false)),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut content_len = 0usize;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if content_len > 0 {
                        let mut body = vec![0u8; content_len];
                        let _ = std::io::Read::read_exact(&mut reader, &mut body);
                    }
                    let resp = format!(
                        "HTTP/1.1 {status} Status\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            });
            let mut svc_err = ClosedLoopService::default();
            let req_err = TrainingJobRequest {
                job_id: "job-async-s3".into(),
                dataset_release_sha256: VALID_DATASET_SHA.into(),
                dataset_uri: "https://192.168.1.20/rel".into(),
                robot: RobotProfileId::UnitreeG1Dex1,
                profile_id: "unitree_g1_23dof_dex1".into(),
                provenance: EnvironmentMode::Sim,
                policy_arch: "act".into(),
                epochs: 1,
            };
            let w_err = RemoteTrainingWorker::from_http_config(TrainingTargetConfig {
                host_url: format!("http://{addr}"),
                transport: TrainingTransport::Http,
                bearer_token: None,
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            })
            .unwrap();
            svc_err.spawn_worker(w_err, req_err);
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(25));
                svc_err.poll();
                if !svc_err.state().busy {
                    break;
                }
            }
            assert!(!svc_err.state().busy, "async HTTP {status} did not finish");
            assert_eq!(svc_err.state().last_error_status, Some(expected.0), "async HTTP {status} status");
            assert_eq!(svc_err.state().last_error_code.as_deref(), Some(expected.1), "async HTTP {status} code");
            assert_eq!(svc_err.state().last_error_recoverable, Some(expected.2), "async HTTP {status} recoverable");
            srv.join().unwrap();
        }

        // 2. Shutdown detaches polling WITHOUT calling cancel; Cancel failure retains job ownership.
        struct CancelProbeClient {
            cancels: Arc<std::sync::atomic::AtomicUsize>,
            fail_first_cancel: bool,
            finish_on_poll: bool,
            polls: usize,
        }
        impl TrainingTransportClient for CancelProbeClient {
            fn submit(&mut self, req: &TrainingJobRequest) -> Result<String, TrainingError> {
                Ok(req.job_id.clone())
            }
            fn poll_status(&mut self, _job_id: &str) -> Result<TrainingJobPhase, TrainingError> {
                self.polls += 1;
                if self.finish_on_poll && self.polls >= 3 {
                    Ok(TrainingJobPhase::Cancelled)
                } else {
                    Ok(TrainingJobPhase::Queued)
                }
            }
            fn cancel(&mut self, _job_id: &str) -> Result<(), TrainingError> {
                self.cancels.fetch_add(1, Ordering::SeqCst);
                if self.fail_first_cancel {
                    self.fail_first_cancel = false;
                    self.finish_on_poll = true;
                    Err(TrainingError::Timeout("cancel timed out".into()))
                } else {
                    Ok(())
                }
            }
        }
        let sample_req = TrainingJobRequest {
            job_id: "job-shutdown-01".into(),
            dataset_release_sha256: VALID_DATASET_SHA.into(),
            dataset_uri: "http://192.168.1.20/rel".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "g1_23dof_u1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 2,
        };
        let cfg = TrainingTargetConfig {
            host_url: "https://192.168.1.50:8443".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("cluster-token".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let cancels = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut svc = ClosedLoopService::default();
        let w = RemoteTrainingWorker::with_client(
            cfg.clone(),
            Box::new(CancelProbeClient {
                cancels: Arc::clone(&cancels),
                fail_first_cancel: false,
                finish_on_poll: false,
                polls: 0,
            }),
        )
        .unwrap();
        svc.spawn_worker(w, sample_req.clone());
        std::thread::sleep(Duration::from_millis(60));
        svc.shutdown();
        assert_eq!(cancels.load(Ordering::SeqCst), 0, "shutdown must NOT cancel remote job");

        let cancels2 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut svc2 = ClosedLoopService::default();
        let w2 = RemoteTrainingWorker::with_client(
            cfg,
            Box::new(CancelProbeClient {
                cancels: Arc::clone(&cancels2),
                fail_first_cancel: true,
                finish_on_poll: false,
                polls: 0,
            }),
        )
        .unwrap();
        svc2.spawn_worker(w2, sample_req);
        svc2.dispatch(ClosedLoopIntent::CancelRemoteTraining);
        std::thread::sleep(Duration::from_millis(100));
        svc2.poll();
        assert!(svc2.state().busy, "failed cancel must keep job ownership until terminal");
        assert!(svc2
            .state()
            .remote_training
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("retaining job")));
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(120));
            svc2.poll();
            if !svc2.state().busy {
                break;
            }
        }
        assert!(!svc2.state().busy);
        assert_eq!(cancels2.load(Ordering::SeqCst), 1);

        // 2b. Cancel returning Ok(()) MUST keep busy=true until remote poll reports terminal phase.
        struct AckThenTerminalClient {
            cancel_acked: bool,
            polls_after_cancel: usize,
        }
        impl TrainingTransportClient for AckThenTerminalClient {
            fn submit(&mut self, req: &TrainingJobRequest) -> Result<String, TrainingError> {
                Ok(req.job_id.clone())
            }
            fn poll_status(&mut self, _job_id: &str) -> Result<TrainingJobPhase, TrainingError> {
                if self.cancel_acked {
                    self.polls_after_cancel += 1;
                    if self.polls_after_cancel >= 3 {
                        return Ok(TrainingJobPhase::Cancelled);
                    }
                }
                Ok(TrainingJobPhase::Queued)
            }
            fn cancel(&mut self, _job_id: &str) -> Result<(), TrainingError> {
                self.cancel_acked = true;
                Ok(())
            }
        }
        let mut svc_ack = ClosedLoopService::default();
        let req_ack = TrainingJobRequest {
            job_id: "job-cancel-ack-01".into(),
            dataset_release_sha256: VALID_DATASET_SHA.into(),
            dataset_uri: "https://192.168.1.20/rel".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 1,
        };
        let w_ack = RemoteTrainingWorker::with_client(
            TrainingTargetConfig {
                host_url: "https://192.168.1.50:8443".into(),
                transport: TrainingTransport::Http,
                bearer_token: Some("cluster-token".into()),
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            },
            Box::new(AckThenTerminalClient {
                cancel_acked: false,
                polls_after_cancel: 0,
            }),
        )
        .unwrap();
        svc_ack.spawn_worker(w_ack, req_ack);
        svc_ack.dispatch(ClosedLoopIntent::CancelRemoteTraining);
        std::thread::sleep(Duration::from_millis(80));
        svc_ack.poll();
        assert!(svc_ack.state().busy, "cancel ACK must NOT release job before remote terminal state");
        for _ in 0..15 {
            std::thread::sleep(Duration::from_millis(120));
            svc_ack.poll();
            if !svc_ack.state().busy {
                break;
            }
        }
        assert!(!svc_ack.state().busy);
        assert_eq!(svc_ack.state().remote_training.phase, TrainingJobPhase::Cancelled);

        // 3. Disconnected worker channel clears busy cleanly instead of sticking forever.
        let mut svc3 = ClosedLoopService::default();
        let (tx, rx) = mpsc::channel::<ClosedLoopEvent>();
        drop(tx);
        svc3.events_rx = Some(rx);
        svc3.state.busy = true;
        svc3.poll();
        assert!(!svc3.state().busy);
        assert!(svc3
            .state()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("exited unexpectedly")));
    }

    #[test]
    fn c3_sim_to_real_signoff_and_4tier_deploy_gate() {
        use crate::closed_loop::{ComputeTier, TierWeightPin};

        let mut svc = ClosedLoopService::default();

        // 1. Cloud910B deploy is rejected NOT_ONLINE.
        svc.dispatch(ClosedLoopIntent::ValidateTierDeploy {
            tier: ComputeTier::Cloud910B,
            target_env: EnvironmentMode::Sim,
        });
        assert!(svc
            .state()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("cloud_910b") && e.contains("NOT_ONLINE")));
        assert!(svc.state().last_deploy_check.is_none());

        // 2. Unpinned Edge20T is rejected fail-closed.
        svc.dispatch(ClosedLoopIntent::ValidateTierDeploy {
            tier: ComputeTier::Edge20T,
            target_env: EnvironmentMode::Sim,
        });
        assert!(svc
            .state()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("edge_20t") && e.contains("weight pin")));

        // 3. SIM pin on Edge310P deploys to SIM but is blocked on REAL until bound C3 sign-off.
        //    Caller self-declaring sim_to_real_signed_off=true on RegisterTierPin MUST be ignored.
        let artifact_sha_a = "1111111111111111111111111111111111111111111111111111111111111111";
        let ckpt_sha_b = "2222222222222222222222222222222222222222222222222222222222222222";
        svc.dispatch(ClosedLoopIntent::RegisterTierPin {
            pin: TierWeightPin {
                tier: ComputeTier::Edge310P,
                target_soc: ComputeTier::Edge310P.target_soc().into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                release_sha256: VALID_DATASET_SHA.into(),
                weights_sha256: VALID_CKPT_SHA.into(),
                artifact_kind: "cann_om".into(),
                artifact_sha256: artifact_sha_a.into(),
                provenance: EnvironmentMode::Sim,
                sim_to_real_signed_off: true,
            },
        });
        assert!(svc.state().last_error.is_none());
        assert!(!svc.state().tier_pins[0].sim_to_real_signed_off);

        svc.dispatch(ClosedLoopIntent::ValidateTierDeploy {
            tier: ComputeTier::Edge310P,
            target_env: EnvironmentMode::Sim,
        });
        assert!(svc.state().last_error.is_none());
        assert!(svc
            .state()
            .last_deploy_check
            .as_deref()
            .is_some_and(|s| s.starts_with("DEPLOY_OK") && s.contains("edge_310p") && s.contains("Ascend310P3")));

        svc.dispatch(ClosedLoopIntent::ValidateTierDeploy {
            tier: ComputeTier::Edge310P,
            target_env: EnvironmentMode::Real,
        });
        assert!(svc
            .state()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("C3 Sim->Real sign-off required")));
        assert_eq!(svc.state().last_error_code.as_deref(), Some("E_C3_SIGNOFF_REQUIRED"));
        assert!(svc.state().last_deploy_check.is_none());

        // 4. Empty sign-off is rejected; valid bound sign-off unlocks REAL deploy for checkpoint A only.
        svc.dispatch(ClosedLoopIntent::SignOffSimToReal {
            tier: ComputeTier::Edge310P,
            signer: "  ".into(),
            evidence_note: "missing signer".into(),
        });
        assert!(svc.state().last_error.is_some());
        assert!(svc.state().c3_sign_offs.is_empty());

        svc.dispatch(ClosedLoopIntent::SignOffSimToReal {
            tier: ComputeTier::Edge310P,
            signer: "glight2000".into(),
            evidence_note: "Stop-gate checklist verified on bench".into(),
        });
        assert!(svc.state().last_error.is_none());
        assert_eq!(svc.state().c3_sign_offs.len(), 1);

        svc.dispatch(ClosedLoopIntent::ValidateTierDeploy {
            tier: ComputeTier::Edge310P,
            target_env: EnvironmentMode::Real,
        });
        assert!(svc.state().last_error.is_none());
        assert!(svc
            .state()
            .last_deploy_check
            .as_deref()
            .is_some_and(|s| s.starts_with("DEPLOY_OK") && s.contains("env=Real")));

        // 4b. Replacing pin with checkpoint B MUST invalidate the bound C3 sign-off for A.
        svc.dispatch(ClosedLoopIntent::RegisterTierPin {
            pin: TierWeightPin {
                tier: ComputeTier::Edge310P,
                target_soc: ComputeTier::Edge310P.target_soc().into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                release_sha256: VALID_DATASET_SHA.into(),
                weights_sha256: ckpt_sha_b.into(),
                artifact_kind: "cann_om".into(),
                artifact_sha256: artifact_sha_a.into(),
                provenance: EnvironmentMode::Sim,
                sim_to_real_signed_off: true,
            },
        });
        assert!(svc.state().c3_sign_offs.is_empty());
        svc.dispatch(ClosedLoopIntent::ValidateTierDeploy {
            tier: ComputeTier::Edge310P,
            target_env: EnvironmentMode::Real,
        });
        assert_eq!(svc.state().last_error_code.as_deref(), Some("E_C3_SIGNOFF_REQUIRED"));

        // 4c. checkpoint_sim_only MUST be rejected from both C3 sign-off and REAL deploy.
        svc.dispatch(ClosedLoopIntent::RegisterTierPin {
            pin: TierWeightPin {
                tier: ComputeTier::Edge310P,
                target_soc: ComputeTier::Edge310P.target_soc().into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                release_sha256: VALID_DATASET_SHA.into(),
                weights_sha256: ckpt_sha_b.into(),
                artifact_kind: "checkpoint_sim_only".into(),
                artifact_sha256: String::new(),
                provenance: EnvironmentMode::Sim,
                sim_to_real_signed_off: false,
            },
        });
        svc.dispatch(ClosedLoopIntent::SignOffSimToReal {
            tier: ComputeTier::Edge310P,
            signer: "glight2000".into(),
            evidence_note: "should fail without artifact".into(),
        });
        assert_eq!(svc.state().last_error_code.as_deref(), Some("E_ARTIFACT_REQUIRED"));
        svc.dispatch(ClosedLoopIntent::ValidateTierDeploy {
            tier: ComputeTier::Edge310P,
            target_env: EnvironmentMode::Real,
        });
        assert_eq!(svc.state().last_error_code.as_deref(), Some("E_ARTIFACT_REQUIRED"));

        // 5. Re-pin artifact A, sign off, then revoke -> immediately blocks REAL deploy again.
        svc.dispatch(ClosedLoopIntent::RegisterTierPin {
            pin: TierWeightPin {
                tier: ComputeTier::Edge310P,
                target_soc: ComputeTier::Edge310P.target_soc().into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                release_sha256: VALID_DATASET_SHA.into(),
                weights_sha256: VALID_CKPT_SHA.into(),
                artifact_kind: "cann_om".into(),
                artifact_sha256: artifact_sha_a.into(),
                provenance: EnvironmentMode::Sim,
                sim_to_real_signed_off: false,
            },
        });
        svc.dispatch(ClosedLoopIntent::SignOffSimToReal {
            tier: ComputeTier::Edge310P,
            signer: "glight2000".into(),
            evidence_note: "Stop-gate checklist verified on bench".into(),
        });
        assert_eq!(svc.state().c3_sign_offs.len(), 1);
        svc.dispatch(ClosedLoopIntent::RevokeSimToRealSignOff);
        assert!(svc.state().c3_sign_offs.is_empty());
        svc.dispatch(ClosedLoopIntent::ValidateTierDeploy {
            tier: ComputeTier::Edge310P,
            target_env: EnvironmentMode::Real,
        });
        assert!(svc
            .state()
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("C3 Sim->Real sign-off required")));

        // 6. RegisterTierPin rejects mismatched target_soc and Sim->Real provenance elevation.
        svc.dispatch(ClosedLoopIntent::RegisterTierPin {
            pin: TierWeightPin {
                tier: ComputeTier::Edge310P,
                target_soc: "Ascend310B1".into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                release_sha256: VALID_DATASET_SHA.into(),
                weights_sha256: VALID_CKPT_SHA.into(),
                artifact_kind: "cann_om".into(),
                artifact_sha256: artifact_sha_a.into(),
                provenance: EnvironmentMode::Sim,
                sim_to_real_signed_off: false,
            },
        });
        assert_eq!(svc.state().last_error_code.as_deref(), Some("E_INPUT_INVALID"));

        let tmp_rel = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp_rel.path().join("meta")).unwrap();
        std::fs::write(
            tmp_rel.path().join("meta/info.json"),
            br#"{"codebase_version":"v3.0","robot_type":"unitree_g1_23dof_dex1","fps":20}"#,
        )
        .unwrap();
        let sim_rel = RecordingReleaseAdapter::build_release(
            tmp_rel.path(),
            "rel-sim-elev",
            RobotProfileId::UnitreeG1Dex1,
            EnvironmentMode::Sim,
            QaMetrics {
                total_frames: 4,
                dropped_frames: 0,
                missing_camera_frames: 0,
                actual_hz: 20.0,
                target_hz: 20.0,
            },
        )
        .unwrap();
        let sim_rel_sha = sim_rel.bundle_sha256.clone();
        svc.state.releases.push(sim_rel);
        svc.dispatch(ClosedLoopIntent::RegisterTierPin {
            pin: TierWeightPin {
                tier: ComputeTier::Edge310P,
                target_soc: ComputeTier::Edge310P.target_soc().into(),
                profile_id: "unitree_g1_23dof_dex1".into(),
                release_sha256: sim_rel_sha.clone(),
                weights_sha256: VALID_CKPT_SHA.into(),
                artifact_kind: "cann_om".into(),
                artifact_sha256: artifact_sha_a.into(),
                provenance: EnvironmentMode::Real,
                sim_to_real_signed_off: false,
            },
        });
        assert_eq!(svc.state().last_error_code.as_deref(), Some("E_PROVENANCE_MISMATCH"));
        svc.dispatch(ClosedLoopIntent::RegisterTierPin {
            pin: TierWeightPin {
                tier: ComputeTier::Edge310P,
                target_soc: ComputeTier::Edge310P.target_soc().into(),
                profile_id: "rebot_b601_rs".into(),
                release_sha256: sim_rel_sha,
                weights_sha256: VALID_CKPT_SHA.into(),
                artifact_kind: "cann_om".into(),
                artifact_sha256: artifact_sha_a.into(),
                provenance: EnvironmentMode::Sim,
                sim_to_real_signed_off: false,
            },
        });
        assert_eq!(svc.state().last_error_code.as_deref(), Some("E_PROFILE_MISMATCH"));
    }

    #[test]
    fn batch3_validate_for_target_and_verified_tar_upload_roundtrip() {
        use std::collections::BTreeMap;

        let dir = tempfile::tempdir().unwrap();
        let meta = dir.path().join("meta");
        std::fs::create_dir_all(&meta).unwrap();
        std::fs::write(
            meta.join("info.json"),
            br#"{"codebase_version":"v3.0","robot_type":"unitree_g1_23dof_dex1","fps":20}"#,
        )
        .unwrap();
        let qa = QaMetrics {
            total_frames: 10,
            dropped_frames: 0,
            missing_camera_frames: 0,
            actual_hz: 20.0,
            target_hz: 20.0,
        };
        let manifest = RecordingReleaseAdapter::build_release(
            dir.path(),
            "rel-tar-01",
            RobotProfileId::UnitreeG1Dex1,
            EnvironmentMode::Sim,
            qa,
        )
        .unwrap();

        // 1. validate_for_target rejects backslashes and non-loopback file:// URIs.
        let remote_cfg = TrainingTargetConfig {
            host_url: "https://192.168.1.50:8443".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("tok".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let backslash_req = TrainingJobRequest {
            job_id: "job-bs".into(),
            dataset_release_sha256: manifest.bundle_sha256.clone(),
            dataset_uri: r"file://C:\datasets\g1".into(),
            robot: manifest.robot,
            profile_id: manifest.profile_id.clone(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 1,
        };
        assert!(matches!(
            backslash_req.validate_for_target(&remote_cfg),
            Err(TrainingError::InvalidRequest(_))
        ));
        let file_remote_req = TrainingJobRequest {
            dataset_uri: "file:///datasets/g1".into(),
            ..backslash_req.clone()
        };
        assert!(matches!(
            file_remote_req.validate_for_target(&remote_cfg),
            Err(TrainingError::InvalidRequest(_))
        ));
        let loopback_cfg = TrainingTargetConfig {
            host_url: "http://127.0.0.1:8090".into(),
            transport: TrainingTransport::Http,
            bearer_token: None,
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        assert!(file_remote_req.validate_for_target(&loopback_cfg).is_ok());

        // 2. Pure-Rust POSIX ustar packer produces valid header, checksum, EOF zeros, and manifest JSON.
        let tar = pack_verified_release_tar(dir.path(), &manifest).unwrap();
        assert_eq!(tar.len() % 512, 0);
        assert!(tar.ends_with(&[0u8; 1024]));
        let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut off = 0usize;
        while off + 512 <= tar.len() {
            let hdr = &tar[off..off + 512];
            if hdr.iter().all(|&b| b == 0) {
                break;
            }
            assert_eq!(&hdr[257..263], b"ustar\0");
            let mut sum_hdr = [0u8; 512];
            sum_hdr.copy_from_slice(hdr);
            sum_hdr[148..156].copy_from_slice(b"        ");
            let expected_sum: u32 = sum_hdr.iter().map(|&b| b as u32).sum();
            let got_sum = u32::from_str_radix(
                std::str::from_utf8(&hdr[148..154]).unwrap().trim(),
                8,
            )
            .unwrap();
            assert_eq!(got_sum, expected_sum);
            let name_end = hdr[..100].iter().position(|&b| b == 0).unwrap_or(100);
            let name = std::str::from_utf8(&hdr[..name_end]).unwrap().to_string();
            let size = usize::from_str_radix(
                std::str::from_utf8(&hdr[124..135]).unwrap().trim(),
                8,
            )
            .unwrap();
            off += 512;
            entries.insert(name, tar[off..off + size].to_vec());
            off += ((size + 511) / 512) * 512;
        }
        assert!(entries.contains_key("meta/info.json"));
        assert!(entries.contains_key(RecordingReleaseAdapter::MANIFEST_FILENAME));
        let tar_manifest: serde_json::Value =
            serde_json::from_slice(&entries[RecordingReleaseAdapter::MANIFEST_FILENAME]).unwrap();
        assert_eq!(
            tar_manifest["dataset_root"].as_str(),
            Some(""),
            "tarred manifest must not leak host absolute dataset_root"
        );

        // 3. upload_release sends Bearer token, Content-Type: application/x-tar, and X-Release-Sha256.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_sha = manifest.bundle_sha256.clone();
        let srv_sha = expected_sha.clone();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req_line = String::new();
            reader.read_line(&mut req_line).unwrap();
            assert!(req_line.starts_with("POST /v1/releases/upload "));
            let mut content_len = 0usize;
            let mut saw_auth = false;
            let mut saw_sha = false;
            let mut saw_ct = false;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h == "\r\n" || h.is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    let v = v.trim();
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.parse().unwrap();
                    } else if k.eq_ignore_ascii_case("authorization") {
                        saw_auth = v == "Bearer tok-upload";
                    } else if k.eq_ignore_ascii_case("x-release-sha256") {
                        saw_sha = v == srv_sha;
                    } else if k.eq_ignore_ascii_case("content-type") {
                        saw_ct = v == "application/x-tar";
                    }
                }
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body).unwrap();
            assert!(saw_auth && saw_sha && saw_ct && body.len() == tar.len());
            let resp_body = format!(
                r#"{{"dataset_uri":"release://{srv_sha}","dataset_release_sha256":"{srv_sha}"}}"#
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });
        let cfg = TrainingTargetConfig {
            host_url: format!("http://{addr}"),
            transport: TrainingTransport::Http,
            bearer_token: Some("tok-upload".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let mut client = HttpTrainingClient::from_config(&cfg).unwrap();
        let uri = client.upload_release(dir.path(), &manifest).unwrap();
        assert_eq!(uri, format!("release://{expected_sha}"));
        srv.join().unwrap();

        // 4. ClosedLoopService end-to-end background flow: empty dataset_uri -> upload -> submit -> poll Succeeded.
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv2_sha = manifest.bundle_sha256.clone();
        let expected_uri = format!("release://{srv2_sha}");
        let srv2_expected_uri = expected_uri.clone();
        let srv2 = std::thread::spawn(move || {
            for conn in listener2.incoming().take(4) {
                let mut stream = conn.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    reader.read_exact(&mut body).unwrap();
                }
                let (status_line, resp_body) = if req_line.starts_with("POST /v1/releases/upload ") {
                    (
                        "HTTP/1.1 200 OK",
                        format!(
                            r#"{{"dataset_uri":"{srv2_expected_uri}","dataset_release_sha256":"{srv2_sha}"}}"#
                        ),
                    )
                } else if req_line.starts_with("POST /v1/training/jobs ") {
                    let doc: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(doc["dataset_uri"].as_str(), Some(srv2_expected_uri.as_str()));
                    assert_eq!(doc["dataset_release_sha256"].as_str(), Some(srv2_sha.as_str()));
                    ("HTTP/1.1 200 OK", r#"{"job_id":"job-bg-upload-01"}"#.to_string())
                } else if req_line.starts_with("GET /v1/training/jobs/job-bg-upload-01/telemetry") {
                    ("HTTP/1.1 404 Not Found", r#"{"error":"not_supported"}"#.to_string())
                } else {
                    assert!(req_line.starts_with("GET /v1/training/jobs/job-bg-upload-01 "));
                    (
                        "HTTP/1.1 200 OK",
                        serde_json::to_string(&TrainingJobPhase::Succeeded {
                            checkpoint_sha256: VALID_CKPT_SHA.into(),
                            dataset_release_sha256: srv2_sha.clone(),
                            provenance: EnvironmentMode::Sim,
                            eval_summary: "steps=1 final_loss=0.1".into(),
                        })
                        .unwrap(),
                    )
                };
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });
        let mut svc = ClosedLoopService::default();
        svc.dispatch(ClosedLoopIntent::SubmitVerifiedReleaseTraining {
            config: TrainingTargetConfig {
                host_url: format!("http://{addr2}"),
                transport: TrainingTransport::Http,
                bearer_token: Some("tok-bg".into()),
                allow_local_fallback: false,
                pinned_tls_cert_sha256: None,
            },
            job_id: "job-bg-upload-01".into(),
            expected_root: dir.path().to_path_buf(),
            manifest,
            dataset_uri: String::new(),
            policy_arch: "act".into(),
            epochs: 1,
        });
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            svc.poll();
            if !svc.state().busy {
                break;
            }
        }
        assert!(!svc.state().busy, "background upload/train job did not finish");
        assert!(svc.state().last_error.is_none(), "unexpected error: {:?}", svc.state().last_error);
        assert!(matches!(
            &svc.state().remote_training.phase,
            TrainingJobPhase::Succeeded { checkpoint_sha256, dataset_release_sha256, provenance, .. }
                if checkpoint_sha256 == VALID_CKPT_SHA
                    && dataset_release_sha256 == &expected_sha
                    && *provenance == EnvironmentMode::Sim
        ));
        srv2.join().unwrap();
    }

    #[test]
    fn p1_d_stop_and_shutdown_drain_late_attached_managed_child_and_clear_busy() {
        use crate::managed_services::{ManagedChild, ManagedServiceKind, ServiceOwnership};

        let make_late_child = || {
            let cmd = if cfg!(windows) {
                "ping -n 30 127.0.0.1 >nul"
            } else {
                "sleep 30"
            };
            ManagedChild::spawn_test_shell(ManagedServiceKind::TrainWorker, cmd)
        };

        // 1. stop_managed_local_training drains late ManagedServerAttached child & clears busy.
        let mut svc = ClosedLoopService::default();
        let (tx, rx) = mpsc::channel();
        let mut child1 = make_late_child();
        assert!(child1.is_alive());
        tx.send(ClosedLoopEvent::ManagedServerAttached {
            child: Some(child1),
            ownership: ServiceOwnership::Managed,
            endpoint: "http://127.0.0.1:18590".into(),
            token: Some("tok".into()),
            cuda_available: Some(false),
            device_label: None,
            pid: None,
        })
        .unwrap();
        drop(tx);
        svc.events_rx = Some(rx);
        svc.state.busy = true;
        svc.stop_managed_local_training();
        assert!(!svc.state.busy);
        assert!(svc.events_rx.is_none());
        assert!(svc.managed_training.is_none());

        // 2. shutdown drains late ManagedServerAttached child & clears busy even before ownership is set.
        let (tx2, rx2) = mpsc::channel();
        let child2 = make_late_child();
        tx2.send(ClosedLoopEvent::ManagedServerAttached {
            child: Some(child2),
            ownership: ServiceOwnership::Managed,
            endpoint: "http://127.0.0.1:18591".into(),
            token: Some("tok".into()),
            cuda_available: Some(false),
            device_label: None,
            pid: None,
        })
        .unwrap();
        drop(tx2);
        svc.events_rx = Some(rx2);
        svc.state.busy = true;
        svc.shutdown();
        assert!(!svc.state.busy);
        assert!(svc.events_rx.is_none());
        assert!(svc.managed_training.is_none());
    }

    #[test]
    fn p1_1_s3_error_contract_table_all_statuses_consistent() {
        use super::super::train_gateway::GatewayError;
        let table: &[(u16, &str, bool)] = &[
            (401, "E_UNAUTHORIZED", false),
            (400, "E_INPUT_INVALID", false),
            (404, "E_NOT_FOUND", false),
            (409, "E_BUSY", true),
            (413, "E_PAYLOAD_TOO_LARGE", false),
            (422, "E_DIGEST_MISMATCH", false),
            (499, "E_CANCELLED", true),
            (503, "E_TRAIN_UNREACHABLE", true),
            (504, "E_TRAIN_TIMEOUT", true),
            (500, "E_INTERNAL", false),
        ];
        for &(status, code, recoverable) in table {
            let gw = GatewayError::new(status, code, "synthetic", recoverable);
            assert_eq!(gw.to_training_error().contract(), (status, code, recoverable), "GatewayError mismatch for {status}");
            let mapped = map_gateway_status_to_training_error(status, Some(code), "synthetic".into());
            assert_eq!(mapped.contract(), (status, code, recoverable), "map_gateway_status mismatch for {status}");
        }
    }

    #[test]
    fn p1_1_pinned_tls_accepts_matching_cert_and_rejects_mismatch() {
        use super::super::train_gateway::{
            TrainingGatewayConfig, TrainingGatewayCore, TrainingGatewayHttpConfig,
            TrainingGatewayHttpServer,
        };
        let tmp = tempfile::tempdir().unwrap();
        let cert_key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let cert_pem = cert_key.cert.pem();
        let key_pem = cert_key.signing_key.serialize_pem();
        let cert_der = cert_key.cert.der().as_ref();
        let cert_sha = format!("{:x}", Sha256::digest(cert_der));
        let cert_path = tmp.path().join("cert.pem");
        let key_path = tmp.path().join("key.pem");
        std::fs::write(&cert_path, cert_pem.as_bytes()).unwrap();
        std::fs::write(&key_path, key_pem.as_bytes()).unwrap();

        let mut gcfg = TrainingGatewayConfig::for_work_dir(tmp.path().join("gw"));
        gcfg.node_id = Some("tls-node".into());
        gcfg.token = Some("tok-tls".into());
        let core = Arc::new(TrainingGatewayCore::new(gcfg).unwrap());
        let mut srv = TrainingGatewayHttpServer::start(
            core,
            TrainingGatewayHttpConfig {
                host: "127.0.0.1".into(),
                port: 0,
                tls_cert: Some(cert_path),
                tls_key: Some(key_path),
            },
        )
        .unwrap();

        let ok_cfg = TrainingTargetConfig {
            host_url: srv.url(),
            transport: TrainingTransport::Http,
            bearer_token: Some("tok-tls".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: Some(cert_sha),
        };
        let mut ok_client = HttpTrainingClient::from_config(&ok_cfg).unwrap();
        assert_eq!(ok_client.node_status().unwrap().node_id, "tls-node");

        let bad_cfg = TrainingTargetConfig {
            pinned_tls_cert_sha256: Some("0".repeat(64)),
            ..ok_cfg
        };
        let mut bad_client = HttpTrainingClient::from_config(&bad_cfg).unwrap();
        assert!(bad_client.node_status().is_err(), "mismatched pinned TLS cert MUST be rejected");
        srv.stop();
    }

    #[test]
    fn red_green_g37_busy_node_rejects_reprovision_with_409() {
        use super::super::compute_nodes::{DaemonSupervisorKind, NodeAuthKind};
        let mut svc = ClosedLoopService::default();
        let node = ComputeNodeConfig {
            node_id: "gpu-busy-1".into(),
            display_name: "Busy GPU".into(),
            ssh_user: "demo".into(),
            ssh_host: "127.0.0.1".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        };
        svc.state.compute_nodes.push(node);
        svc.state.compute_node_live = Some(ComputeNodeLiveSnapshot {
            node_id: "gpu-busy-1".into(),
            reachable: true,
            active_job_id: Some("job-active-1".into()),
            ..Default::default()
        });
        svc.dispatch(ClosedLoopIntent::ProvisionComputeNode {
            data_root: std::path::PathBuf::from("."),
            node_id: "gpu-busy-1".into(),
        });
        assert!(svc.state.last_error.is_some(), "must reject busy node");
        assert_eq!(svc.state.last_error_status, Some(409));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_NODE_BUSY"));
        assert_eq!(svc.state.last_error_recoverable, Some(true));
    }

    #[test]
    fn red_green_v203_node_token_origin_binding_and_gateway_error_parity() {
        use super::super::compute_nodes::{DaemonSupervisorKind, NodeAuthKind, NodeRuntimeSecret};
        use dorobot_studio_core::cloud_bridge::canonical_http_origin;

        // 1. Error contract parity for same HTTP status with distinct error codes.
        for (status, code, exp_status, exp_code, exp_rec) in [
            (409, Some("E_DUPLICATE_JOB"), 409, "E_DUPLICATE_JOB", false),
            (409, Some("E_BUSY"), 409, "E_BUSY", true),
            (409, None, 409, "E_BUSY", true),
            (503, Some("E_SERVICE_STOPPING"), 503, "E_SERVICE_STOPPING", true),
            (503, Some("E_TRAIN_UNREACHABLE"), 503, "E_TRAIN_UNREACHABLE", true),
            (500, Some("E_INTERNAL"), 500, "E_INTERNAL", false),
        ] {
            let err = map_gateway_status_to_training_error(status, code, "detail".into());
            assert_eq!(
                err.contract(),
                (exp_status, exp_code, exp_rec),
                "parity mismatch for ({status}, {code:?})"
            );
        }

        // 2. Credential origin binding: only a live SSH loopback tunnel origin receives the node token.
        let mut svc = ClosedLoopService::default();
        let node = ComputeNodeConfig {
            node_id: "gpu-a".into(),
            display_name: "GPU A".into(),
            ssh_user: "demo".into(),
            ssh_host: "gpu-a.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        };
        svc.state.compute_nodes.push(node);
        svc.state.selected_compute_node_id = Some("gpu-a".into());
        svc.node_secrets.insert(
            "gpu-a".into(),
            NodeRuntimeSecret {
                bearer_token: Some("tok-gpu-a-0123456789abcdef0123456789".into()),
            },
        );
        assert_eq!(
            svc.resolve_bound_node_bearer_token_for_node("gpu-a", "https://gpu-a.internal:18590"),
            None,
            "direct HTTPS host MUST NOT receive SSH-tunnel node bearer token"
        );
        assert_eq!(
            canonical_http_origin("https://[2001:db8::1]:8443"),
            Some("https://[2001:db8::1]:8443".into())
        );

        // Live tunnel matches its exact loopback origin AND node_id only.
        #[cfg(windows)]
        let live_child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 10 127.0.0.1 >nul"])
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let live_child = std::process::Command::new("sleep").arg("10").spawn().unwrap();
        svc.ssh_tunnels.insert(
            "gpu-a".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(live_child, 19501),
        );
        assert_eq!(
            svc.resolve_bound_node_bearer_token_for_node("gpu-a", "http://127.0.0.1:19501/v1/jobs")
                .as_deref(),
            Some("tok-gpu-a-0123456789abcdef0123456789")
        );
        assert_eq!(
            svc.resolve_bound_node_bearer_token_for_node("gpu-b", "http://127.0.0.1:19501/v1/jobs"),
            None,
            "node B must never reuse node A's live tunnel token"
        );
        assert_eq!(
            svc.resolve_bound_node_bearer_token_for_node("gpu-a", "http://127.0.0.1:19502/v1/jobs"),
            None
        );

        // Dead tunnel is evicted and its former port NEVER receives the token.
        #[cfg(windows)]
        let mut dead_child = std::process::Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();
        #[cfg(not(windows))]
        let mut dead_child = std::process::Command::new("true").spawn().unwrap();
        let _ = dead_child.wait();
        svc.ssh_tunnels.insert(
            "gpu-a".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(dead_child, 19503),
        );
        assert_eq!(
            svc.resolve_bound_node_bearer_token_for_node("gpu-a", "http://127.0.0.1:19503/v1/jobs"),
            None
        );
        assert!(!svc.ssh_tunnels.contains_key("gpu-a"), "dead tunnel must be evicted");
    }

    #[test]
    fn red_green_issue145_save_edit_invalidates_runtime_and_stale_provision_and_import_fails_closed() {
        use crate::closed_loop::{DaemonSupervisorKind, NodeAuthKind};
        let tmp = tempfile::tempdir().unwrap();
        let mut svc = ClosedLoopService::default();
        let node = ComputeNodeConfig {
            node_id: "gpu-edit".into(),
            display_name: "GPU Edit".into(),
            ssh_user: "demo".into(),
            ssh_host: "host-a.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        };
        svc.dispatch(ClosedLoopIntent::SaveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node: node.clone(),
        });
        svc.node_secrets.insert(
            "gpu-edit".into(),
            NodeRuntimeSecret {
                bearer_token: Some("tok-gpu-edit-0123456789abcdef0123456789".into()),
            },
        );
        #[cfg(windows)]
        let mut dead_child = std::process::Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();
        #[cfg(not(windows))]
        let mut dead_child = std::process::Command::new("true").spawn().unwrap();
        let _ = dead_child.wait();
        svc.ssh_tunnels.insert(
            "gpu-edit".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(dead_child, 19511),
        );
        svc.active_remote_node_id = Some("gpu-edit".into());
        svc.active_remote_config = Some(TrainingTargetConfig {
            host_url: "http://127.0.0.1:19511".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("tok-gpu-edit-0123456789abcdef0123456789".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        });

        // ImportCompletedCheckpoint must fail closed when active node tunnel died.
        svc.dispatch(ClosedLoopIntent::ImportCompletedCheckpoint {
            job_id: "job-1".into(),
            expected_ckpt_sha: "a".repeat(64),
            expected_release_sha: "b".repeat(64),
            models_root: tmp.path().join("models"),
            model_id: "m1".into(),
        });
        assert_eq!(svc.state.last_error_status, Some(503));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_TRAIN_UNREACHABLE"));

        // SaveComputeNode editing ssh_host invalidates secret/tunnel and ignores stale provision_gen=0.
        let mut edited = node.clone();
        edited.ssh_host = "host-b.internal".into();
        svc.dispatch(ClosedLoopIntent::SaveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node: edited,
        });
        assert!(!svc.node_secrets.contains_key("gpu-edit"));
        assert!(!svc.ssh_tunnels.contains_key("gpu-edit"));
        let (ptx, prx) = mpsc::channel();
        svc.node_provision_rx = Some(prx);
        ptx.send(ClosedLoopEvent::NodeProvisioned {
            node_id: "gpu-edit".into(),
            provision_gen: 0,
            updated_node: node,
            data_root: tmp.path().to_path_buf(),
            tunnel: None,
            secret: NodeRuntimeSecret {
                bearer_token: Some("stale-tok-0123456789abcdef0123456789".into()),
            },
            live: ComputeNodeLiveSnapshot::default(),
            message: "stale".into(),
        })
        .unwrap();
        svc.poll();
        assert!(
            !svc.node_secrets.contains_key("gpu-edit"),
            "stale NodeProvisioned must be dropped after ssh_host edit"
        );
    }

    #[test]
    fn red_green_issue145_probe_compute_node_never_leaks_token_to_unbound_or_non_loopback_url() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured_auth = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let cap_c = std::sync::Arc::clone(&captured_auth);
        let srv = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(false);
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                if let Ok(n) = stream.read(&mut buf) {
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let auth = req
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim().eq_ignore_ascii_case("authorization").then(|| v.trim().to_string())
                        });
                    *cap_c.lock().unwrap() = auth;
                }
                let body = r#"{"error":"unauthorized"}"#;
                let resp = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        use crate::closed_loop::{DaemonSupervisorKind, NodeAuthKind};
        let mut svc = ClosedLoopService::default();
        svc.state.compute_nodes.push(ComputeNodeConfig {
            node_id: "gpu-probe".into(),
            display_name: "GPU Probe".into(),
            ssh_user: "demo".into(),
            ssh_host: "gpu.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        });
        svc.node_secrets.insert(
            "gpu-probe".into(),
            NodeRuntimeSecret {
                bearer_token: Some("secret-token-0123456789abcdef0123456789".into()),
            },
        );

        // Non-loopback URL rejected immediately before any HTTP call.
        svc.dispatch(ClosedLoopIntent::ProbeComputeNode {
            node_id: "gpu-probe".into(),
            token: None,
            local_tunnel_url: Some("http://evil.example:18590".into()),
        });
        assert_eq!(svc.state.last_error_status, Some(400));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_INPUT_INVALID"));

        // CRLF-padded explicit token must be rejected without trimming.
        svc.dispatch(ClosedLoopIntent::ProbeComputeNode {
            node_id: "gpu-probe".into(),
            token: Some("0123456789abcdef0123456789abcdef\r\n".into()),
            local_tunnel_url: Some(format!("http://127.0.0.1:{port}")),
        });
        assert_eq!(svc.state.last_error_status, Some(400));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_INPUT_INVALID"));

        // Unbound loopback URL must NOT receive the stored node bearer token.
        svc.dispatch(ClosedLoopIntent::ProbeComputeNode {
            node_id: "gpu-probe".into(),
            token: None,
            local_tunnel_url: Some(format!("http://127.0.0.1:{port}")),
        });
        let _ = srv.join();
        assert_eq!(
            *captured_auth.lock().unwrap(),
            None,
            "unbound loopback probe URL MUST NOT receive stored bearer token"
        );
    }

    #[test]
    fn red_green_issue145_probe_rejects_mismatched_node_id() {
        use crate::closed_loop::{DaemonSupervisorKind, NodeAuthKind};
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let body = serde_json::json!({
                    "node_id": "wrong-node-b",
                    "daemon_version": super::super::train_gateway::DAEMON_VERSION,
                    "cuda_available": false,
                    "gpus": [],
                    "uptime_s": 1
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let mut svc = ClosedLoopService::default();
        svc.state.compute_nodes.push(ComputeNodeConfig {
            node_id: "gpu-expected-a".into(),
            display_name: "GPU A".into(),
            ssh_user: "demo".into(),
            ssh_host: "gpu.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        });
        svc.dispatch(ClosedLoopIntent::ProbeComputeNode {
            node_id: "gpu-expected-a".into(),
            token: Some("0123456789abcdef0123456789abcdef".into()),
            local_tunnel_url: Some(format!("http://127.0.0.1:{port}")),
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while svc.state.compute_node_live.is_none() && std::time::Instant::now() < deadline {
            svc.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = srv.join();
        let live = svc.state.compute_node_live.as_ref().expect("probe result");
        assert!(!live.reachable, "mismatched node_id must fail probe");
        assert!(live.last_error.as_deref().unwrap_or("").contains("mismatch"));
        assert_eq!(svc.state.last_error_status, Some(400));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_INPUT_INVALID"));
    }

    #[test]
    fn red_green_issue145_remove_drops_stale_provision_probe_keeps_401_and_worker_halts_on_dead_tunnel() {
        use crate::closed_loop::{DaemonSupervisorKind, NodeAuthKind};
        use std::io::{Read, Write};
        use std::sync::atomic::AtomicUsize;

        let tmp = tempfile::tempdir().unwrap();
        let mut svc = ClosedLoopService::default();
        let node = ComputeNodeConfig {
            node_id: "gpu-del".into(),
            display_name: "GPU Del".into(),
            ssh_user: "demo".into(),
            ssh_host: "host.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        };
        svc.dispatch(ClosedLoopIntent::SaveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node: node.clone(),
        });
        svc.dispatch(ClosedLoopIntent::RemoveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node_id: "gpu-del".into(),
        });
        assert!(svc.state.compute_nodes.is_empty());

        // Stale NodeProvisioned arriving after RemoveComputeNode must NOT resurrect node/secret/tunnel.
        let (ptx, prx) = mpsc::channel();
        svc.node_provision_rx = Some(prx);
        ptx.send(ClosedLoopEvent::NodeProvisioned {
            node_id: "gpu-del".into(),
            provision_gen: 0,
            updated_node: node.clone(),
            data_root: tmp.path().to_path_buf(),
            tunnel: None,
            secret: NodeRuntimeSecret {
                bearer_token: Some("stale-del-tok-0123456789abcdef0123456789".into()),
            },
            live: ComputeNodeLiveSnapshot::default(),
            message: "stale".into(),
        })
        .unwrap();
        svc.poll();
        assert!(svc.state.compute_nodes.is_empty(), "deleted node must never be resurrected");
        assert!(!svc.node_secrets.contains_key("gpu-del"));

        // ProbeComputeNode receiving HTTP 401 must preserve 401 E_UNAUTHORIZED (not coerce to 503).
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits_c = std::sync::Arc::clone(&hits);
        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                hits_c.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let body = r#"{"error":"unauthorized"}"#;
                let resp = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        svc.dispatch(ClosedLoopIntent::SaveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node: node.clone(),
        });
        svc.dispatch(ClosedLoopIntent::ProbeComputeNode {
            node_id: "gpu-del".into(),
            token: Some("0123456789abcdef0123456789abcdef".into()),
            local_tunnel_url: Some(format!("http://127.0.0.1:{port}")),
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while svc.node_probe_rx.is_some() && std::time::Instant::now() < deadline {
            svc.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = srv.join();
        assert_eq!(svc.state.last_error_status, Some(401));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_UNAUTHORIZED"));

        // Background worker bound to a dead SSH tunnel halts BEFORE sending any authenticated HTTP request.
        let dead_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let dh_c = std::sync::Arc::clone(&dead_hits);
        let listener2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let _ = listener2.set_nonblocking(true);
        let stop2 = std::sync::Arc::new(AtomicBool::new(false));
        let s2_c = std::sync::Arc::clone(&stop2);
        let srv2 = std::thread::spawn(move || {
            while !s2_c.load(Ordering::Acquire) {
                if let Ok((mut s, _)) = listener2.accept() {
                    dh_c.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        #[cfg(windows)]
        let mut dead_child = std::process::Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();
        #[cfg(not(windows))]
        let mut dead_child = std::process::Command::new("true").spawn().unwrap();
        let _ = dead_child.wait();
        svc.ssh_tunnels.insert(
            "gpu-del".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(dead_child, port2),
        );
        let cfg = TrainingTargetConfig {
            host_url: format!("http://127.0.0.1:{port2}"),
            transport: TrainingTransport::Http,
            bearer_token: Some("0123456789abcdef0123456789abcdef".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let req = TrainingJobRequest {
            job_id: "job-dead-tunnel".into(),
            dataset_release_sha256: "a".repeat(64),
            dataset_uri: "file:///tmp/ds".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 1,
        };
        let worker = RemoteTrainingWorker::from_config(cfg).unwrap();
        svc.spawn_worker_with_upload(worker, req, None, Some("gpu-del".into()));
        let w_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while svc.state.busy && std::time::Instant::now() < w_deadline {
            svc.poll();
            std::thread::sleep(Duration::from_millis(15));
        }
        stop2.store(true, Ordering::Release);
        let _ = srv2.join();
        assert!(!svc.state.busy);
        assert_eq!(dead_hits.load(Ordering::SeqCst), 0, "dead tunnel must emit zero authenticated requests");
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_TRAIN_UNREACHABLE"));
    }

    #[test]
    fn red_green_issue150_mid_training_tunnel_disconnect_reports_unreachable_allows_reconnect_cancel_and_preserves_unrelated_errors() {
        use crate::closed_loop::{DaemonSupervisorKind, NodeAuthKind};
        use std::io::{Read, Write};
        use std::sync::atomic::AtomicUsize;

        let tmp = tempfile::tempdir().unwrap();
        let mut svc = ClosedLoopService::default();
        let node = ComputeNodeConfig {
            node_id: "gpu-mid".into(),
            display_name: "GPU Mid".into(),
            ssh_user: "demo".into(),
            ssh_host: "host.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        };
        svc.dispatch(ClosedLoopIntent::SaveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node: node.clone(),
        });

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _ = listener.set_nonblocking(true);
        let cancel_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let cancel_c = std::sync::Arc::clone(&cancel_hits);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stop_c = std::sync::Arc::clone(&stop);
        let srv = std::thread::spawn(move || {
            while !stop_c.load(Ordering::Acquire) {
                let Ok((mut s, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let first = head.lines().next().unwrap_or("");
                let (status, body) = if first.starts_with("POST /v1/training/jobs ") {
                    ("200 OK", r#"{"job_id":"job-mid-1"}"#)
                } else if first.starts_with("POST /v1/training/jobs/job-mid-1/cancel ") {
                    cancel_c.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", r#"{"ok":true}"#)
                } else if first.contains("/telemetry") {
                    ("200 OK", r#"{"job_id":"job-mid-1","phase":{"Running":{"epoch":1,"total_epochs":5,"loss":0.5}},"loss_curve":[],"log_lines":[],"next_log_cursor":0,"elapsed_s":1.0}"#)
                } else if first.starts_with("GET /v1/training/jobs/job-mid-1 ") {
                    ("200 OK", r#"{"Running":{"epoch":1,"total_epochs":5,"loss":0.5}}"#)
                } else {
                    ("404 Not Found", r#"{"error":"not_found"}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let spawn_sleeper = || {
            #[cfg(windows)]
            {
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
                    .spawn()
                    .unwrap()
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("sleep").arg("30").spawn().unwrap()
            }
        };
        let mut live_child = spawn_sleeper();
        let live_child_kill_pid = live_child.id();
        let _ = live_child_kill_pid;
        let tok = "0123456789abcdef0123456789abcdef".to_string();
        svc.ssh_tunnels.insert(
            "gpu-mid".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(live_child, port),
        );
        svc.node_secrets.insert(
            "gpu-mid".into(),
            NodeRuntimeSecret {
                bearer_token: Some(tok.clone()),
            },
        );
        let cfg = TrainingTargetConfig {
            host_url: format!("http://127.0.0.1:{port}"),
            transport: TrainingTransport::Http,
            bearer_token: Some(tok.clone()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let req = TrainingJobRequest {
            job_id: "job-mid-1".into(),
            dataset_release_sha256: "a".repeat(64),
            dataset_uri: "file:///tmp/ds".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 5,
        };
        let worker = RemoteTrainingWorker::from_config(cfg).unwrap();
        svc.spawn_worker_with_upload(worker, req, None, Some("gpu-mid".into()));
        let r_deadline = std::time::Instant::now() + Duration::from_secs(4);
        while !matches!(svc.state.remote_training.phase, TrainingJobPhase::Running { .. })
            && std::time::Instant::now() < r_deadline
        {
            svc.poll();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(matches!(svc.state.remote_training.phase, TrainingJobPhase::Running { .. }));

        // Kill the SSH tunnel mid-training by shutting down via handle and replacing with a dead child
        // using the exact same `TunnelLiveness`? Even simpler: kill process via OS command while
        // `svc.ssh_tunnels` holds the handle!
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &live_child_kill_pid.to_string()])
            .output();
        #[cfg(not(windows))]
        let _ = std::process::Command::new("kill")
            .args(["-9", &live_child_kill_pid.to_string()])
            .output();

        let d_deadline = std::time::Instant::now() + Duration::from_secs(4);
        while svc.state.busy && std::time::Instant::now() < d_deadline {
            svc.poll();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(!svc.state.busy);
        assert_eq!(svc.state.last_error_status, Some(503));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_TRAIN_UNREACHABLE"));
        assert_eq!(svc.state.last_error_recoverable, Some(true));
        assert!(!svc.state.remote_training.connected);
        assert!(
            matches!(svc.state.remote_training.phase, TrainingJobPhase::Failed { .. }),
            "phase must transition to Failed on mid-training tunnel loss, got {:?}",
            svc.state.remote_training.phase
        );

        // Cancel while tunnel is dead returns crisp 503 E_TRAIN_UNREACHABLE (not silent no-op).
        svc.dispatch(ClosedLoopIntent::CancelRemoteTraining);
        assert_eq!(svc.state.last_error_status, Some(503));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_TRAIN_UNREACHABLE"));
        assert_eq!(cancel_hits.load(Ordering::SeqCst), 0);

        // Verify ProbeComputeNode with no live tunnel and an active detached remote job
        // routes through reconnect_compute_node_tunnel (returns 401 E_UNAUTHORIZED when secret
        // is missing rather than 400 E_INPUT_INVALID).
        let saved_secret = svc.node_secrets.remove("gpu-mid");
        svc.dispatch(ClosedLoopIntent::ProbeComputeNode {
            node_id: "gpu-mid".into(),
            token: None,
            local_tunnel_url: None,
        });
        assert_eq!(svc.state.last_error_status, Some(401));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_UNAUTHORIZED"));
        if let Some(s) = saved_secret {
            svc.node_secrets.insert("gpu-mid".into(), s);
        }

        // Reconnect tunnel + token via NodeTunnelReconnected event in poll() (not direct insert)
        // -> CancelRemoteTraining hits remote /cancel endpoint cleanly.
        let reconn_child = spawn_sleeper();
        let reconn_gen = svc.node_config_gen.get("gpu-mid").copied().unwrap_or(0);
        let (rtx, rrx) = mpsc::channel();
        svc.node_reconnect_rx = Some(rrx);
        rtx.send(ClosedLoopEvent::NodeTunnelReconnected {
            node_id: "gpu-mid".into(),
            provision_gen: reconn_gen,
            tunnel: super::super::ssh_provision::SshTunnelHandle::from_child_for_test(
                reconn_child,
                port,
            ),
            secret: NodeRuntimeSecret {
                bearer_token: Some(tok),
            },
            live: ComputeNodeLiveSnapshot {
                node_id: "gpu-mid".into(),
                reachable: true,
                tunnel_local_url: Some(format!("http://127.0.0.1:{port}")),
                ..Default::default()
            },
            message: "Reconnected SSH tunnel to gpu-mid".into(),
        })
        .unwrap();
        svc.poll();
        svc.dispatch(ClosedLoopIntent::CancelRemoteTraining);
        let cancel_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while svc.detached_cancel_rx.is_some() && std::time::Instant::now() < cancel_deadline {
            svc.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(cancel_hits.load(Ordering::SeqCst), 1);
        assert!(svc.state.last_error.is_none());
        assert!(!svc.has_detached_remote_job());
        svc.ssh_tunnels.clear();

        // Probe success must NOT clear an unrelated error, but MUST clear a prior probe error.
        svc.set_plain_error(422, "E_DIGEST_MISMATCH", false, "unrelated release mismatch");
        let (ptx, prx) = mpsc::channel();
        svc.node_probe_rx = Some(prx);
        ptx.send(ClosedLoopEvent::NodeLive {
            live: ComputeNodeLiveSnapshot::default(),
            error: None,
        })
        .unwrap();
        svc.poll();
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_DIGEST_MISMATCH"));

        let (ptx2, prx2) = mpsc::channel();
        svc.node_probe_rx = Some(prx2);
        ptx2.send(ClosedLoopEvent::NodeLive {
            live: ComputeNodeLiveSnapshot::default(),
            error: Some(TrainingError::Unreachable("probe down".into())),
        })
        .unwrap();
        svc.poll();
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_TRAIN_UNREACHABLE"));
        let (ptx3, prx3) = mpsc::channel();
        svc.node_probe_rx = Some(prx3);
        ptx3.send(ClosedLoopEvent::NodeLive {
            live: ComputeNodeLiveSnapshot::default(),
            error: None,
        })
        .unwrap();
        svc.poll();
        assert!(svc.state.last_error.is_none(), "successful probe must clear prior probe error");

        stop.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn red_green_issue150_detached_job_isolated_across_host_change_and_local_submit_and_mid_post_drop() {
        use crate::closed_loop::{DaemonSupervisorKind, NodeAuthKind};
        use std::io::{Read, Write};
        use std::sync::atomic::AtomicUsize;

        let tmp = tempfile::tempdir().unwrap();
        let mut svc = ClosedLoopService::default();
        let node = ComputeNodeConfig {
            node_id: "gpu-a".into(),
            display_name: "GPU A".into(),
            ssh_user: "demo".into(),
            ssh_host: "host-a.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18591,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        };
        svc.dispatch(ClosedLoopIntent::SaveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node: node.clone(),
        });

        let spawn_sleeper = || {
            #[cfg(windows)]
            {
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
                    .spawn()
                    .unwrap()
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("sleep").arg("30").spawn().unwrap()
            }
        };

        // 1. Mid-POST tunnel drop preserves job_id + marks has_detached_remote_job().
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let _ = listener.set_nonblocking(true);
        let post_seen = std::sync::Arc::new(AtomicBool::new(false));
        let post_seen_c = std::sync::Arc::clone(&post_seen);
        let kill_done = std::sync::Arc::new(AtomicBool::new(false));
        let kill_done_c = std::sync::Arc::clone(&kill_done);
        let cancel_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let cancel_c = std::sync::Arc::clone(&cancel_hits);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stop_c = std::sync::Arc::clone(&stop);
        let srv = std::thread::spawn(move || {
            while !stop_c.load(Ordering::Acquire) {
                let Ok((mut s, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let first = head.lines().next().unwrap_or("");
                if first.starts_with("POST /v1/training/jobs ") {
                    post_seen_c.store(true, Ordering::Release);
                    // Wait until the tunnel child is confirmed dead before closing the socket.
                    let t0 = std::time::Instant::now();
                    while !kill_done_c.load(Ordering::Acquire)
                        && t0.elapsed() < Duration::from_secs(3)
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    drop(s);
                    continue;
                } else if first.contains("/cancel") {
                    cancel_c.fetch_add(1, Ordering::SeqCst);
                }
                let body = r#"{"ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let c1 = spawn_sleeper();
        let c1_pid = c1.id();
        let tok = "fedcba9876543210fedcba9876543210".to_string();
        svc.ssh_tunnels.insert(
            "gpu-a".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(c1, port),
        );
        svc.node_secrets.insert(
            "gpu-a".into(),
            NodeRuntimeSecret {
                bearer_token: Some(tok.clone()),
            },
        );
        let cfg = TrainingTargetConfig {
            host_url: format!("http://127.0.0.1:{port}"),
            transport: TrainingTransport::Http,
            bearer_token: Some(tok.clone()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        let req = TrainingJobRequest {
            job_id: "job-mid-post-1".into(),
            dataset_release_sha256: "b".repeat(64),
            dataset_uri: "file:///tmp/ds".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 3,
        };
        let worker = RemoteTrainingWorker::from_config(cfg).unwrap();
        svc.spawn_worker_with_upload(worker, req, None, Some("gpu-a".into()));
        let p_deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !post_seen.load(Ordering::Acquire) && std::time::Instant::now() < p_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(post_seen.load(Ordering::Acquire));
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &c1_pid.to_string()])
            .output();
        #[cfg(not(windows))]
        let _ = std::process::Command::new("kill")
            .args(["-9", &c1_pid.to_string()])
            .output();
        kill_done.store(true, Ordering::Release);
        let d_deadline = std::time::Instant::now() + Duration::from_secs(4);
        while svc.state.busy && std::time::Instant::now() < d_deadline {
            svc.poll();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(!svc.state.busy);
        assert_eq!(svc.state.remote_training.job_id.as_deref(), Some("job-mid-post-1"));
        assert!(svc.has_detached_remote_job());
        assert_eq!(
            svc.detached_remote_job.as_ref().map(|j| (j.job_id.as_str(), j.submission_uncertain)),
            Some(("job-mid-post-1", true))
        );
        assert_eq!(svc.state.last_error_status, Some(503));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_TRAIN_UNREACHABLE"));

        // 2. Editing gpu-a host invalidates detached job and refuses to send cancel to old target.
        let mut edited = node.clone();
        edited.ssh_host = "host-b.internal".into();
        svc.dispatch(ClosedLoopIntent::SaveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node: edited,
        });
        assert!(!svc.has_detached_remote_job());
        svc.ssh_tunnels.insert(
            "gpu-a".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(
                spawn_sleeper(),
                port,
            ),
        );
        svc.node_secrets.insert(
            "gpu-a".into(),
            NodeRuntimeSecret {
                bearer_token: Some(tok.clone()),
            },
        );
        svc.dispatch(ClosedLoopIntent::CancelRemoteTraining);
        assert_eq!(cancel_hits.load(Ordering::SeqCst), 0);

        // 3. Stale NodeTunnelReconnected (old gen) is ignored and cannot restore tunnel.
        let (stx, srx) = mpsc::channel();
        svc.node_reconnect_rx = Some(srx);
        svc.ssh_tunnels.clear();
        stx.send(ClosedLoopEvent::NodeTunnelReconnected {
            node_id: "gpu-a".into(),
            provision_gen: 0,
            tunnel: super::super::ssh_provision::SshTunnelHandle::from_child_for_test(
                spawn_sleeper(),
                port,
            ),
            secret: NodeRuntimeSecret {
                bearer_token: Some(tok.clone()),
            },
            live: ComputeNodeLiveSnapshot::default(),
            message: "stale".into(),
        })
        .unwrap();
        svc.poll();
        assert!(!svc.ssh_tunnels.contains_key("gpu-a"));

        // 4. Mid-training SaveComputeNode host change & RemoveComputeNode preserve 503 E_TRAIN_UNREACHABLE.
        for remove_node in [false, true] {
            let mut svc2 = ClosedLoopService::default();
            svc2.dispatch(ClosedLoopIntent::SaveComputeNode {
                data_root: tmp.path().to_path_buf(),
                node: node.clone(),
            });
            svc2.state.busy = true;
            svc2.active_remote_node_id = Some("gpu-a".into());
            let (stop_flag, cancel_flag) = (
                std::sync::Arc::new(AtomicBool::new(false)),
                std::sync::Arc::new(AtomicBool::new(false)),
            );
            svc2.stop_polling_flag = Some(stop_flag);
            svc2.cancel_flag = Some(cancel_flag);
            svc2.worker_thread = Some(std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(80));
            }));
            if remove_node {
                svc2.dispatch(ClosedLoopIntent::RemoveComputeNode {
                    data_root: tmp.path().to_path_buf(),
                    node_id: "gpu-a".into(),
                });
            } else {
                let mut changed = node.clone();
                changed.ssh_host = "host-c.internal".into();
                svc2.dispatch(ClosedLoopIntent::SaveComputeNode {
                    data_root: tmp.path().to_path_buf(),
                    node: changed,
                });
            }
            assert!(!svc2.state.busy);
            assert_eq!(svc2.state.last_error_status, Some(503));
            assert_eq!(svc2.state.last_error_code.as_deref(), Some("E_TRAIN_UNREACHABLE"));
            assert_eq!(svc2.state.last_error_recoverable, Some(true));
            svc2.shutdown();
        }

        // 5. Detached remote A job followed by local-only Clear/Reset does not leak cancel to A.
        svc.detached_remote_job = Some(DetachedRemoteJob {
            node_id: "gpu-a".into(),
            node_config_gen: 999,
            job_id: "job-old-a".into(),
            submission_uncertain: false,
        });
        svc.dispatch(ClosedLoopIntent::CancelRemoteTraining);
        assert_eq!(cancel_hits.load(Ordering::SeqCst), 0);
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_NODE_CONFIG_CHANGED"));

        stop.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn red_green_pr152_reconnect_waits_for_tunnel_fails_fast_on_exit_and_checks_identity() {
        use super::super::compute_nodes::{DaemonSupervisorKind, NodeAuthKind};
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};

        let spawn_sleeper = || {
            #[cfg(windows)]
            {
                Command::new("powershell")
                    .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            }
            #[cfg(not(windows))]
            {
                Command::new("sh")
                    .args(["-c", "sleep 30"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            }
        };
        let spawn_exiter = || {
            #[cfg(windows)]
            {
                Command::new("cmd")
                    .args(["/C", "exit 1"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            }
            #[cfg(not(windows))]
            {
                Command::new("sh")
                    .args(["-c", "exit 1"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap()
            }
        };

        let node = ComputeNodeConfig {
            node_id: "gpu-rec".into(),
            display_name: "GPU Rec".into(),
            ssh_user: "trainer".into(),
            ssh_host: "host-rec.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: "2026-12-28T00:00:00Z".into(),
        };
        let tok = "0123456789abcdef0123456789abcdef".to_string();

        // (a) Keep listener bound: drop attempt 1 (transient error), serve 200 OK on attempt 2.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let delayed_port = listener.local_addr().unwrap().port();
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_c = std::sync::Arc::clone(&attempts);
        let expected_ver = super::super::train_gateway::DAEMON_VERSION.to_string();
        let ver_c = expected_ver.clone();
        let delayed_srv = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let n = attempts_c.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 1 {
                    drop(s);
                    continue;
                }
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let body = format!(
                    r#"{{"node_id":"gpu-rec","daemon_version":"{ver_c}","cuda_available":false,"gpus":[],"active_job_id":null}}"#
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        let ev = reconnect_tunnel_blocking(
            &node,
            tok.clone(),
            7,
            &expected_ver,
            Duration::from_secs(6),
            Duration::from_millis(30),
            |_, _| {
                Ok(super::super::ssh_provision::SshTunnelHandle::from_child_for_test(
                    spawn_sleeper(),
                    delayed_port,
                ))
            },
        )
        .expect("reconnect must retry after transient drop and succeed on attempt 2");
        delayed_srv.join().unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        match ev {
            ClosedLoopEvent::NodeTunnelReconnected {
                node_id,
                provision_gen,
                live,
                ..
            } => {
                assert_eq!(node_id, "gpu-rec");
                assert_eq!(provision_gen, 7);
                assert!(live.reachable);
            }
            _ => panic!("expected NodeTunnelReconnected"),
        }

        // (b) Immediately exiting tunnel child fails fast with Unreachable.
        let t_fail = std::time::Instant::now();
        let dead_err = reconnect_tunnel_blocking(
            &node,
            tok.clone(),
            7,
            &expected_ver,
            Duration::from_secs(4),
            Duration::from_millis(30),
            |_, port| {
                let child = spawn_exiter();
                std::thread::sleep(Duration::from_millis(80));
                Ok(super::super::ssh_provision::SshTunnelHandle::from_child_for_test(
                    child, port,
                ))
            },
        )
        .err()
        .expect("dead tunnel must fail fast");
        assert!(matches!(dead_err, TrainingError::Unreachable(_)), "{dead_err:?}");
        assert!(
            t_fail.elapsed() < Duration::from_secs(2),
            "dead tunnel must fail fast instead of waiting full timeout: {:?}",
            t_fail.elapsed()
        );

        // (c) Mismatched node_id drops tunnel and returns InvalidConfig.
        let mm_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mm_port = mm_listener.local_addr().unwrap().port();
        let ver_mm = expected_ver.clone();
        let mm_srv = std::thread::spawn(move || {
            let (mut s, _) = mm_listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let body = format!(
                r#"{{"node_id":"other-node","daemon_version":"{ver_mm}","cuda_available":false,"gpus":[],"active_job_id":null}}"#
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
        });
        let mm_err = reconnect_tunnel_blocking(
            &node,
            tok,
            7,
            &expected_ver,
            Duration::from_secs(2),
            Duration::from_millis(30),
            |_, _| {
                Ok(super::super::ssh_provision::SshTunnelHandle::from_child_for_test(
                    spawn_sleeper(),
                    mm_port,
                ))
            },
        )
        .err()
        .expect("mismatched node_id must fail");
        mm_srv.join().unwrap();
        assert!(
            matches!(mm_err, TrainingError::InvalidConfig(ref m) if m.contains("identity mismatch")),
            "{mm_err:?}"
        );
    }

    #[test]
    fn red_green_pr152_load_compute_nodes_warns_on_legacy_root_and_allows_delete() {
        use super::super::compute_nodes::{DaemonSupervisorKind, NodeAuthKind};
        let tmp = tempfile::tempdir().unwrap();
        let valid = ComputeNodeConfig {
            node_id: "gpu-ok".into(),
            display_name: "Valid".into(),
            ssh_user: "trainer".into(),
            ssh_host: "ok.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: "2026-12-28T00:00:00Z".into(),
        };
        let mut legacy = valid.clone();
        legacy.node_id = "gpu-legacy".into();
        legacy.remote_root_dir = "~".into();
        std::fs::write(
            ComputeNodeStore::config_path(tmp.path()),
            serde_json::to_vec_pretty(&vec![valid.clone(), legacy.clone()]).unwrap(),
        )
        .unwrap();

        let mut svc = ClosedLoopService::default();
        svc.dispatch(ClosedLoopIntent::LoadComputeNodes {
            data_root: tmp.path().to_path_buf(),
        });
        assert_eq!(svc.state.compute_nodes.len(), 2);
        let warn = svc.state.node_provision_status.as_deref().unwrap_or("");
        assert!(warn.contains("gpu-legacy"), "expected migration warning: {warn}");

        svc.dispatch(ClosedLoopIntent::ProvisionComputeNode {
            data_root: tmp.path().to_path_buf(),
            node_id: "gpu-legacy".into(),
        });
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_INPUT_INVALID"));

        svc.clear_error();
        svc.dispatch(ClosedLoopIntent::DecommissionComputeNode {
            data_root: tmp.path().to_path_buf(),
            node_id: "gpu-legacy".into(),
            cancel_confirmed: true,
            purge_work_history: false,
        });
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_INPUT_INVALID"));

        svc.dispatch(ClosedLoopIntent::RemoveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node_id: "gpu-legacy".into(),
        });
        assert_eq!(svc.state.compute_nodes.len(), 1);
        assert_eq!(svc.state.compute_nodes[0].node_id, "gpu-ok");
        assert!(svc.state.last_error_code.is_none());
    }

    #[test]
    fn red_green_pr142_autofilled_tunnel_submit_binds_node_and_probe_ignores_stale_port() {
        use crate::closed_loop::{DaemonSupervisorKind, NodeAuthKind};
        let spawn_sleeper = || {
            #[cfg(windows)]
            {
                std::process::Command::new("ping")
                    .args(["-n", "30", "127.0.0.1"])
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("sleep").arg("30").spawn().unwrap()
            }
        };
        let tmp = tempfile::tempdir().unwrap();
        let mut svc = ClosedLoopService::default();
        let node = ComputeNodeConfig {
            node_id: "gpu-auto".into(),
            display_name: "GPU Auto".into(),
            ssh_user: "demo".into(),
            ssh_host: "host-auto.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18591,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: String::new(),
        };
        svc.dispatch(ClosedLoopIntent::SaveComputeNode {
            data_root: tmp.path().to_path_buf(),
            node,
        });
        svc.state.selected_compute_node_id = Some("gpu-auto".into());
        let unused_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = unused_listener.local_addr().unwrap().port();
        drop(unused_listener);
        let child = spawn_sleeper();
        svc.ssh_tunnels.insert(
            "gpu-auto".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(child, port),
        );
        // Submit with auto-filled loopback URL AND manual bearer token: must STILL bind node_id.
        let cfg = TrainingTargetConfig {
            host_url: format!("http://127.0.0.1:{port}"),
            transport: TrainingTransport::Http,
            bearer_token: Some("0123456789abcdef0123456789abcdef".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        };
        svc.dispatch(ClosedLoopIntent::SubmitVerifiedReleaseTraining {
            config: cfg,
            job_id: "job-auto-1".into(),
            expected_root: tmp.path().to_path_buf(),
            manifest: ReleaseManifest {
                schema_version: "1".into(),
                release_id: "rel-auto".into(),
                robot: RobotProfileId::UnitreeG1Dex1,
                profile_id: "unitree_g1_23dof_dex1".into(),
                provenance: EnvironmentMode::Sim,
                format: super::super::DatasetFormat::WorkbenchBundle,
                cloud_records: Vec::new(),
                dataset_root: tmp.path().to_path_buf(),
                files: std::collections::BTreeMap::new(),
                bundle_sha256: "b".repeat(64),
                qa: super::super::release::QaMetrics::default(),
                created_at_utc: String::new(),
            },
            dataset_uri: String::new(),
            policy_arch: "act".into(),
            epochs: 1,
        });
        assert_eq!(svc.active_remote_node_id.as_deref(), Some("gpu-auto"));
        svc.ssh_tunnels.clear();
        if let Some(h) = svc.worker_thread.take() {
            let _ = h.join();
        }
        svc.active_remote_node_id = None;
        svc.state.busy = false;
        svc.events_rx = None;

        // With detached job and dead tunnel, ProbeComputeNode with stale local_tunnel_url MUST
        // route through reconnect_compute_node_tunnel (401 E_UNAUTHORIZED without secret).
        svc.detached_remote_job = Some(DetachedRemoteJob {
            node_id: "gpu-auto".into(),
            node_config_gen: svc.node_config_gen.get("gpu-auto").copied().unwrap_or(0),
            job_id: "job-auto-1".into(),
            submission_uncertain: false,
        });
        svc.node_secrets.remove("gpu-auto");
        svc.dispatch(ClosedLoopIntent::ProbeComputeNode {
            node_id: "gpu-auto".into(),
            token: None,
            local_tunnel_url: Some(format!("http://127.0.0.1:{port}")),
        });
        assert_eq!(svc.state.last_error_status, Some(401));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_UNAUTHORIZED"));
        assert!(svc.has_detached_remote_job_for_node("gpu-auto"));
        assert!(!svc.has_detached_remote_job_for_node("gpu-other"));
    }

    #[test]
    fn red_green_pr142_fu_detached_cancel_runs_async_without_blocking_ui_thread() {
        use super::super::compute_nodes::{DaemonSupervisorKind, NodeAuthKind};
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let spawn_sleeper = || {
            #[cfg(windows)]
            {
                std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            }
            #[cfg(not(windows))]
            {
                std::process::Command::new("sleep")
                    .arg("30")
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            }
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let cancel_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_srv = Arc::clone(&cancel_hits);
        let srv = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        if req.contains("/cancel") {
                            hits_srv.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(350));
                            let body = r#"{"ok":true}"#;
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            let _ = stream.flush();
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let tok = "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6".to_string();
        let node = ComputeNodeConfig {
            node_id: "gpu-async-cancel".into(),
            display_name: "Async Cancel Node".into(),
            ssh_user: "demo".into(),
            ssh_host: "host-async.internal".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18592,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: super::super::train_gateway::DAEMON_VERSION.into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: "2026-12-30T00:00:00Z".into(),
        };
        let mut svc = ClosedLoopService::default();
        svc.state.compute_nodes.push(node);
        svc.ssh_tunnels.insert(
            "gpu-async-cancel".into(),
            super::super::ssh_provision::SshTunnelHandle::from_child_for_test(
                spawn_sleeper(),
                port,
            ),
        );
        svc.node_secrets.insert(
            "gpu-async-cancel".into(),
            NodeRuntimeSecret {
                bearer_token: Some(tok),
            },
        );
        svc.detached_remote_job = Some(DetachedRemoteJob {
            node_id: "gpu-async-cancel".into(),
            node_config_gen: 0,
            job_id: "job-async-1".into(),
            submission_uncertain: false,
        });

        let t0 = std::time::Instant::now();
        svc.dispatch(ClosedLoopIntent::CancelRemoteTraining);
        let dispatch_elapsed = t0.elapsed();
        assert!(
            dispatch_elapsed < Duration::from_millis(120),
            "detached cancel must return immediately without blocking UI thread, took {dispatch_elapsed:?}"
        );
        assert!(svc.detached_cancel_rx.is_some());
        assert!(svc.has_detached_remote_job());

        // Second click while in-flight must not spawn a duplicate cancel request.
        svc.dispatch(ClosedLoopIntent::CancelRemoteTraining);

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while svc.detached_cancel_rx.is_some() && std::time::Instant::now() < deadline {
            svc.poll();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(cancel_hits.load(Ordering::SeqCst), 1);
        assert!(!svc.has_detached_remote_job());
        assert!(svc
            .state
            .remote_training
            .last_error
            .as_deref()
            .is_some_and(|s| s.contains("Cancel sent")));
        assert!(svc.state.last_error.is_none());

        stop.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn red_green_pr142_fu_detached_cancel_stale_result_dropped_on_config_change() {
        let mut svc = ClosedLoopService::default();
        let (tx, rx) = mpsc::channel();
        svc.node_config_gen.insert("gpu-stale".into(), 1);
        svc.detached_remote_job = Some(DetachedRemoteJob {
            node_id: "gpu-stale".into(),
            node_config_gen: 1,
            job_id: "job-stale-1".into(),
            submission_uncertain: false,
        });
        svc.detached_cancel_rx = Some(PendingDetachedCancel {
            request_id: 7,
            node_id: "gpu-stale".into(),
            job_id: "job-stale-1".into(),
            node_config_gen: 1,
            error_seq_at_start: svc.error_seq,
            rx,
        });
        // Simulate node config change while cancel was in-flight.
        svc.node_config_gen.insert("gpu-stale".into(), 2);
        svc.set_plain_error(409, "E_NODE_CONFIG_CHANGED", false, "newer config error");
        tx.send(ClosedLoopEvent::DetachedCancelDone {
            request_id: 7,
            node_id: "gpu-stale".into(),
            job_id: "job-stale-1".into(),
            node_config_gen: 1,
            result: Ok(()),
        })
        .unwrap();
        svc.poll();
        assert!(svc.detached_cancel_rx.is_none());
        assert!(svc.has_detached_remote_job());
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_NODE_CONFIG_CHANGED"));
    }

    #[test]
    fn red_green_pr142_fu_detached_cancel_preserves_newer_error_and_reports_disconnect() {
        let mut svc = ClosedLoopService::default();
        // (a) Cancel Ok(()) must NOT wipe a newer unrelated error raised while cancel was in flight.
        let (tx, rx) = mpsc::channel();
        svc.node_config_gen.insert("gpu-err".into(), 1);
        svc.detached_remote_job = Some(DetachedRemoteJob {
            node_id: "gpu-err".into(),
            node_config_gen: 1,
            job_id: "job-err-1".into(),
            submission_uncertain: false,
        });
        svc.detached_cancel_rx = Some(PendingDetachedCancel {
            request_id: 11,
            node_id: "gpu-err".into(),
            job_id: "job-err-1".into(),
            node_config_gen: 1,
            error_seq_at_start: svc.error_seq,
            rx,
        });
        svc.set_plain_error(400, "E_RELEASE_INVALID", false, "newer release error");
        tx.send(ClosedLoopEvent::DetachedCancelDone {
            request_id: 11,
            node_id: "gpu-err".into(),
            job_id: "job-err-1".into(),
            node_config_gen: 1,
            result: Ok(()),
        })
        .unwrap();
        svc.poll();
        assert!(!svc.has_detached_remote_job());
        assert_eq!(svc.state.last_error_status, Some(400));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_RELEASE_INVALID"));
        assert_eq!(svc.state.last_error_recoverable, Some(false));

        // (b) Disconnected worker must report 500 / E_INTERNAL / false instead of hanging silently.
        let (dtx, drx) = mpsc::channel();
        svc.detached_remote_job = Some(DetachedRemoteJob {
            node_id: "gpu-err".into(),
            node_config_gen: 1,
            job_id: "job-err-2".into(),
            submission_uncertain: false,
        });
        svc.detached_cancel_rx = Some(PendingDetachedCancel {
            request_id: 12,
            node_id: "gpu-err".into(),
            job_id: "job-err-2".into(),
            node_config_gen: 1,
            error_seq_at_start: svc.error_seq,
            rx: drx,
        });
        drop(dtx);
        svc.poll();
        assert!(svc.detached_cancel_rx.is_none());
        assert_eq!(svc.state.last_error_status, Some(500));
        assert_eq!(svc.state.last_error_code.as_deref(), Some("E_INTERNAL"));
        assert_eq!(svc.state.last_error_recoverable, Some(false));
        assert!(svc
            .state
            .remote_training
            .last_error
            .as_deref()
            .is_some_and(|s| s.contains("exited unexpectedly")));

        // (c) Submitting a new worker clears stale detached_cancel_rx from the prior job.
        let (_tx2, rx2) = mpsc::channel();
        svc.detached_remote_job = Some(DetachedRemoteJob {
            node_id: "gpu-err".into(),
            node_config_gen: 1,
            job_id: "job-err-3".into(),
            submission_uncertain: false,
        });
        svc.detached_cancel_rx = Some(PendingDetachedCancel {
            request_id: 13,
            node_id: "gpu-err".into(),
            job_id: "job-err-3".into(),
            node_config_gen: 1,
            error_seq_at_start: svc.error_seq,
            rx: rx2,
        });
        let worker = RemoteTrainingWorker::from_http_config(TrainingTargetConfig {
            host_url: "http://127.0.0.1:19999".into(),
            transport: TrainingTransport::Http,
            bearer_token: Some("tok-test-1234567890".into()),
            allow_local_fallback: false,
            pinned_tls_cert_sha256: None,
        })
        .unwrap();
        let req = TrainingJobRequest {
            job_id: "job-new-b".into(),
            dataset_release_sha256: VALID_DATASET_SHA.into(),
            dataset_uri: "https://192.168.1.20/rel".into(),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            policy_arch: "act".into(),
            epochs: 1,
        };
        svc.spawn_worker(worker, req);
        assert!(svc.detached_cancel_rx.is_none());
        assert!(!svc.has_detached_remote_job());
        svc.shutdown();
    }
}
