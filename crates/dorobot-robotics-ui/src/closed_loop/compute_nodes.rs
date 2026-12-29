//! Remote Linux GPU compute node models, Gate C validators, and secret-free persistence.
//!
//! `compute_nodes.json` strictly excludes SSH passwords and `bearer_token` secrets.

use super::is_valid_sha256_hex;
use super::training::TrainingJobPhase;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const COMPUTE_NODES_FILE: &str = "compute_nodes.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeAuthKind {
    SshAgent,
    SshKeyFile { key_path: PathBuf },
}

impl Default for NodeAuthKind {
    fn default() -> Self {
        Self::SshAgent
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeTransportMode {
    #[default]
    SshLoopbackTunnel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonSupervisorKind {
    #[default]
    SystemdUser,
    ManagedPidFile,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputeNodeConfig {
    pub node_id: String,
    pub display_name: String,
    pub ssh_user: String,
    pub ssh_host: String,
    pub ssh_port: u16,
    pub auth: NodeAuthKind,
    pub transport_mode: NodeTransportMode,
    pub remote_daemon_port: u16,
    pub remote_root_dir: String,
    #[serde(default)]
    pub remote_python_override: Option<String>,
    #[serde(default)]
    pub supervisor: DaemonSupervisorKind,
    #[serde(default)]
    pub daemon_version: String,
    #[serde(default)]
    pub pinned_tls_cert_sha256: Option<String>,
    #[serde(default)]
    pub added_at_utc: String,
}

/// Ephemeral in-memory credentials for a single SSH/daemon operation. Never implements `Serialize`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct NodeRuntimeSecret {
    pub bearer_token: Option<String>,
}

impl std::fmt::Debug for NodeRuntimeSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeRuntimeSecret")
            .field("bearer_token", &self.bearer_token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl Drop for NodeRuntimeSecret {
    fn drop(&mut self) {
        if let Some(ref mut tok) = self.bearer_token {
            for b in unsafe { tok.as_bytes_mut() } {
                *b = 0;
            }
            tok.clear();
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeGpuTelemetry {
    pub gpu_index: u32,
    pub gpu_name: String,
    pub vram_used_mib: u64,
    pub vram_total_mib: u64,
    pub gpu_util_pct: u8,
    pub temp_celsius: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ComputeNodeLiveSnapshot {
    pub node_id: String,
    pub reachable: bool,
    pub tunnel_local_url: Option<String>,
    pub last_heartbeat_utc: Option<String>,
    pub heartbeat_rtt_ms: Option<u32>,
    pub daemon_version_remote: Option<String>,
    pub version_compatible: bool,
    pub gpus: Vec<NodeGpuTelemetry>,
    pub disk_free_gib: Option<f64>,
    pub disk_total_gib: Option<f64>,
    pub active_job_id: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LossCurvePoint {
    pub step: u64,
    pub epoch: u32,
    pub loss: f64,
    pub lr: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobTelemetrySnapshot {
    pub job_id: String,
    pub phase: TrainingJobPhase,
    #[serde(default)]
    pub loss_curve: Vec<LossCurvePoint>,
    #[serde(default)]
    pub log_lines: Vec<String>,
    #[serde(default)]
    pub next_log_cursor: usize,
    #[serde(default)]
    pub elapsed_s: f64,
    #[serde(default)]
    pub eta_s: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeStatusResponse {
    pub node_id: String,
    pub daemon_version: String,
    pub cuda_available: bool,
    #[serde(default)]
    pub gpus: Vec<NodeGpuTelemetry>,
    #[serde(default)]
    pub disk_free_bytes: Option<u64>,
    #[serde(default)]
    pub disk_total_bytes: Option<u64>,
    #[serde(default)]
    pub active_job_id: Option<String>,
    #[serde(default)]
    pub uptime_s: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactFileEntry {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobArtifactsResponse {
    pub job_id: String,
    pub dataset_release_sha256: String,
    pub checkpoint_sha256: String,
    #[serde(default)]
    pub files: Vec<ArtifactFileEntry>,
}

pub fn validate_node_id(id: &str) -> Result<(), String> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("node_id must be 1..=64 characters".into());
    }
    if trimmed.starts_with('-') {
        return Err("node_id must not start with '-'".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("node_id may only contain ASCII alphanumeric, '_', '-', '.'".into());
    }
    Ok(())
}

pub fn validate_ssh_user(user: &str) -> Result<(), String> {
    if user.is_empty() || user.len() > 64 {
        return Err("ssh_user must be 1..=64 characters".into());
    }
    let bytes = user.as_bytes();
    if !(bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_') {
        return Err("ssh_user must start with ASCII alphanumeric or '_' (never '-')".into());
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err("ssh_user contains disallowed characters".into());
    }
    Ok(())
}

pub fn validate_ssh_host(host: &str) -> Result<(), String> {
    if host.is_empty() || host.len() > 253 {
        return Err("ssh_host must be 1..=253 characters".into());
    }
    if host.starts_with('-') {
        return Err("ssh_host must not start with '-'".into());
    }
    if host.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(
                c,
                '@' | '/' | '\\' | ';' | '|' | '&' | '$' | '`' | '\'' | '"' | '(' | ')' | '<' | '>'
            )
    }) {
        return Err("ssh_host contains forbidden characters".into());
    }
    let valid = host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    if !valid {
        return Err("ssh_host must be a valid IPv4, IPv6, or DNS hostname".into());
    }
    Ok(())
}

pub fn validate_remote_root(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return Err("remote_root_dir must be 1..=512 characters".into());
    }
    if trimmed.starts_with('-') {
        return Err("remote_root_dir must not start with '-'".into());
    }
    if trimmed.contains('\\') || trimmed.split('/').any(|s| s == "..") {
        return Err("remote_root_dir must not contain '..' or backslashes".into());
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                ';' | '|' | '&' | '$' | '`' | '\'' | '"' | '(' | ')' | '<' | '>' | '\n' | '\r'
            )
    }) {
        return Err("remote_root_dir contains forbidden shell characters".into());
    }
    Ok(())
}

/// Strictly validate that `path` is a dedicated deployment subdirectory (never `~`, `~/`, `/`,
/// `/home/<user>`, `~/.local`, `~/.config`, `~/bin`, or a bare relative path) safe for remote
/// provisioning and decommission cleanup.
pub fn validate_remote_deploy_root(path: &str) -> Result<(), String> {
    validate_remote_root(path)?;
    let trimmed = path.trim();
    if trimmed.chars().any(|c| {
        c.is_whitespace() || matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '!' | '#' | '%')
    }) {
        return Err("remote_root_dir must not contain whitespace or shell glob/expansion chars".into());
    }
    if trimmed == "~" || trimmed == "~/" || trimmed == "/" {
        return Err("remote_root_dir must point to a dedicated deployment subdirectory".into());
    }
    let (is_home_rel, rest) = if let Some(r) = trimmed.strip_prefix("~/") {
        if r.contains('~') {
            return Err("remote_root_dir '~' is only allowed as leading '~/' prefix".into());
        }
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix('/') {
        if r.contains('~') {
            return Err("remote_root_dir '~' is only allowed as leading '~/' prefix".into());
        }
        (false, r)
    } else {
        return Err("remote_root_dir must start with '~/' or '/'".into());
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return Err("remote_root_dir must point to a dedicated deployment subdirectory".into());
    }
    let segments: Vec<&str> = rest.split('/').collect();
    if segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return Err("remote_root_dir must not contain empty, '.', or '..' path segments".into());
    }
    if !is_home_rel {
        const SYSTEM_TOP_DIRS: &[&str] = &[
            "tmp", "opt", "usr", "var", "etc", "home", "root", "bin", "sbin", "lib", "lib64",
            "srv", "run", "dev", "proc", "sys", "boot", "Users", "System", "Library",
            "Applications",
        ];
        if segments.len() == 1 && SYSTEM_TOP_DIRS.contains(&segments[0]) {
            return Err("remote_root_dir must not target a top-level system directory".into());
        }
        if matches!(segments[0], "home" | "Users") && segments.len() < 3 {
            return Err("remote_root_dir must not target a user home directory directly".into());
        }
        if segments[0] == "etc"
            || (segments[0] == "usr" && segments.get(1) == Some(&"local") && segments.len() <= 3)
            || (segments[0] == "usr" && segments.get(1) == Some(&"bin"))
            || (segments[0] == "var" && segments.get(1) == Some(&"tmp") && segments.len() == 2)
        {
            return Err("remote_root_dir must not target a shared system directory".into());
        }
    }
    const FORBIDDEN_LEAVES: &[&str] = &[
        "bin", "worker", "work", ".local", ".config", ".cache", ".ssh", "share", "tmp",
        "Desktop", "Documents", "Downloads", "root", "home", "Users", "opt", "usr", "var", "etc",
        "srv", "local",
    ];
    let leaf = *segments.last().unwrap_or(&"");
    if FORBIDDEN_LEAVES.contains(&leaf) {
        return Err(format!(
            "remote_root_dir leaf '{leaf}' is too generic; use a dedicated directory such as ~/.local/share/dorobot-node"
        ));
    }
    Ok(())
}

impl ComputeNodeConfig {
    /// Storage-safe structural check allowing legacy `remote_root_dir` entries to load and be
    /// edited or deleted after upgrading to stricter deploy-root validation.
    pub fn validate_for_storage(&self) -> Result<(), String> {
        validate_node_id(&self.node_id)?;
        if self.display_name.trim().is_empty() || self.display_name.len() > 128 {
            return Err("display_name must be 1..=128 characters".into());
        }
        validate_ssh_user(&self.ssh_user)?;
        validate_ssh_host(&self.ssh_host)?;
        if self.ssh_port == 0 {
            return Err("ssh_port must be 1..=65535".into());
        }
        if self.remote_daemon_port == 0 {
            return Err("remote_daemon_port must be 1..=65535".into());
        }
        validate_remote_root(&self.remote_root_dir)?;
        if let Some(ref py) = self.remote_python_override {
            let p = py.trim();
            if !p.is_empty() {
                validate_remote_root(p)?;
            }
        }
        if let NodeAuthKind::SshKeyFile { ref key_path } = self.auth {
            let raw = key_path.to_string_lossy();
            if raw.trim().is_empty() || !key_path.is_absolute() || raw.starts_with('-') {
                return Err("ssh key_path must be an absolute path not starting with '-'".into());
            }
        }
        match self.transport_mode {
            NodeTransportMode::SshLoopbackTunnel => {
                if let Some(ref pin) = self.pinned_tls_cert_sha256 {
                    let trimmed = pin.trim();
                    if !trimmed.is_empty() && !is_valid_sha256_hex(trimmed) {
                        return Err("pinned_tls_cert_sha256 must be 64-hex lowercase".into());
                    }
                }
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        self.validate_for_storage()?;
        validate_remote_deploy_root(&self.remote_root_dir)?;
        Ok(())
    }

    /// Return true only for canonical plain HTTP loopback URLs (`127.0.0.1`, `localhost`, `[::1]`)
    /// carrying no userinfo, path, query, or fragment.
    pub(crate) fn is_loopback_http_url(raw: &str) -> bool {
        let Ok(parsed) = url::Url::parse(raw.trim()) else {
            return false;
        };
        if parsed.scheme() != "http"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || parsed.port().is_none()
            || !matches!(parsed.path(), "" | "/")
        {
            return false;
        }
        matches!(
            parsed.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
        )
    }

    /// Build a safe `TrainingTargetConfig` for this node using an ephemeral in-memory bearer token.
    pub fn to_target_config(
        &self,
        local_tunnel_url: Option<&str>,
        bearer_token: Option<String>,
    ) -> Result<super::training::TrainingTargetConfig, String> {
        self.validate()?;
        let (host_url, pinned) = match self.transport_mode {
            NodeTransportMode::SshLoopbackTunnel => {
                let url = match local_tunnel_url.map(str::trim).filter(|s| !s.is_empty()) {
                    Some(u) => {
                        if !Self::is_loopback_http_url(u) {
                            return Err(format!(
                                "SSH loopback tunnel URL must be http://127.0.0.1:<port>, localhost, or [::1]: {u:?}"
                            ));
                        }
                        u.to_string()
                    }
                    None => format!("http://127.0.0.1:{}", self.remote_daemon_port),
                };
                (url, None)
            }
        };
        Ok(super::training::TrainingTargetConfig {
            host_url,
            transport: super::training::TrainingTransport::Http,
            bearer_token,
            allow_local_fallback: false,
            pinned_tls_cert_sha256: pinned,
        })
    }
}

pub struct ComputeNodeStore;

impl ComputeNodeStore {
    pub fn config_path(data_root: &Path) -> PathBuf {
        data_root.join(COMPUTE_NODES_FILE)
    }

    pub fn load(data_root: &Path) -> Result<Vec<ComputeNodeConfig>, String> {
        let path = Self::config_path(data_root);
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("read {} failed: {e}", path.display()))?;
        let nodes: Vec<ComputeNodeConfig> = serde_json::from_str(&raw).map_err(|e| {
            if raw.contains("pinned_tls_direct") || raw.contains("interactive_password_prompt") {
                format!(
                    "parse {} failed: {e} (legacy pinned_tls_direct / interactive_password_prompt modes were removed; migrate transport_mode to ssh_loopback_tunnel and auth to ssh_agent or ssh_key_file)",
                    path.display()
                )
            } else {
                format!("parse {} failed: {e}", path.display())
            }
        })?;
        for n in &nodes {
            n.validate_for_storage()?;
        }
        Ok(nodes)
    }

    pub fn save_atomic(data_root: &Path, nodes: &[ComputeNodeConfig]) -> Result<PathBuf, String> {
        for n in nodes {
            n.validate_for_storage()?;
        }
        fs::create_dir_all(data_root)
            .map_err(|e| format!("create data_root {} failed: {e}", data_root.display()))?;
        let target = Self::config_path(data_root);
        let serialized = serde_json::to_vec_pretty(nodes)
            .map_err(|e| format!("serialize compute nodes failed: {e}"))?;
        // Defense in depth: ensure no secret field names ever appear on disk.
        let txt = std::str::from_utf8(&serialized).unwrap_or("");
        if txt.contains("bearer_token") || txt.contains("ssh_password") || txt.contains("\"password\"") {
            return Err("Refusing to persist secret fields in compute_nodes.json".into());
        }
        let tmp = data_root.join(format!(".{COMPUTE_NODES_FILE}.{}.tmp", std::process::id()));
        fs::write(&tmp, &serialized).map_err(|e| format!("write temp nodes file failed: {e}"))?;
        fs::rename(&tmp, &target).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("rename temp nodes file failed: {e}")
        })?;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_node() -> ComputeNodeConfig {
        ComputeNodeConfig {
            node_id: "node-lab-5090-01".into(),
            display_name: "Lab RTX 5090".into(),
            ssh_user: "ubuntu".into(),
            ssh_host: "192.168.1.50".into(),
            ssh_port: 22,
            auth: NodeAuthKind::SshAgent,
            transport_mode: NodeTransportMode::SshLoopbackTunnel,
            remote_daemon_port: 18590,
            remote_root_dir: "~/.local/share/dorobot-node".into(),
            remote_python_override: None,
            supervisor: DaemonSupervisorKind::SystemdUser,
            daemon_version: "0.1.0-rc.2".into(),
            pinned_tls_cert_sha256: None,
            added_at_utc: "2026-12-23T00:00:00Z".into(),
        }
    }

    #[test]
    fn p1_1_compute_node_rejects_option_injection_and_secret_persistence() {
        let mut bad_user = sample_node();
        bad_user.ssh_user = "-oProxyCommand=id".into();
        assert!(bad_user.validate().is_err());

        let mut bad_host = sample_node();
        bad_host.ssh_host = "-Jevil".into();
        assert!(bad_host.validate().is_err());

        let mut bad_root = sample_node();
        bad_root.remote_root_dir = "/tmp;rm -rf /".into();
        assert!(bad_root.validate().is_err());

        for unsafe_dir in [
            "~",
            "~/",
            "/",
            "/tmp",
            "/opt",
            "/home/ubuntu",
            "~/.local",
            "~/.config",
            "~/bin",
            "~/work",
            "/usr/local",
            "/usr/local/bin",
            "/var/tmp",
            "/opt/my dir",
            "/opt/dorobot*",
            "relative/dir",
            "/opt//dorobot-node",
        ] {
            let err = validate_remote_deploy_root(unsafe_dir);
            assert!(err.is_err(), "expected reject for unsafe deploy root {unsafe_dir:?}");
        }
        for safe_dir in [
            "~/.local/share/dorobot-node",
            "~/dorobot-node",
            "/opt/dorobot-node",
            "/srv/dorobot-train",
            "/home/ubuntu/dorobot-node",
            "/tmp/dorobot-node-test",
        ] {
            assert!(
                validate_remote_deploy_root(safe_dir).is_ok(),
                "expected accept for safe deploy root {safe_dir:?}"
            );
        }

        let node = sample_node();
        assert!(node.to_target_config(Some("http://127.0.0.1:18590"), None).is_ok());
        assert!(node.to_target_config(Some("http://evil.example:18590"), None).is_err());
        assert!(node.to_target_config(Some("https://127.0.0.1:18590"), None).is_err());
        assert!(node.to_target_config(Some("http://127.0.0.1:18590/?x=1"), None).is_err());
        assert!(node.to_target_config(Some("http://user@127.0.0.1:18590"), None).is_err());

        let tmp = tempfile::tempdir().unwrap();
        let saved = ComputeNodeStore::save_atomic(tmp.path(), &[node.clone()]).unwrap();
        let raw = fs::read_to_string(&saved).unwrap();
        assert!(!raw.contains("bearer_token"));
        assert!(!raw.contains("ssh_password"));
        assert!(!raw.contains("password"));
        assert_eq!(ComputeNodeStore::load(tmp.path()).unwrap(), vec![node]);

        let sec = NodeRuntimeSecret {
            bearer_token: Some("super-secret-token".into()),
        };
        let dbg = format!("{sec:?}");
        assert!(!dbg.contains("super-secret-token"));
        assert!(dbg.contains("[REDACTED]"));

        // Legacy removed transport/auth modes fail with an explicit migration hint.
        let legacy_tmp = tempfile::tempdir().unwrap();
        let legacy_path = ComputeNodeStore::config_path(legacy_tmp.path());
        fs::write(&legacy_path, r#"[{"transport_mode":"pinned_tls_direct"}]"#).unwrap();
        let leg_err = ComputeNodeStore::load(legacy_tmp.path()).unwrap_err();
        assert!(leg_err.contains("ssh_loopback_tunnel"), "{leg_err}");
    }

    #[test]
    fn red_green_pr152_legacy_remote_root_nodes_load_and_allow_delete_while_strict_ops_reject() {
        let valid = sample_node();
        let mut nodes = vec![valid.clone()];
        for (id, root) in [
            ("legacy-tilde", "~"),
            ("legacy-tmp", "/tmp"),
            ("legacy-space", "~/my dir"),
        ] {
            let mut n = sample_node();
            n.node_id = id.into();
            n.remote_root_dir = root.into();
            assert!(n.validate_for_storage().is_ok(), "storage validation should accept {root:?}");
            assert!(n.validate().is_err(), "strict validation must reject {root:?}");
            nodes.push(n);
        }

        let tmp = tempfile::tempdir().unwrap();
        let path = ComputeNodeStore::config_path(tmp.path());
        fs::write(&path, serde_json::to_vec_pretty(&nodes).unwrap()).unwrap();

        let loaded = ComputeNodeStore::load(tmp.path()).expect("legacy store must load cleanly");
        assert_eq!(loaded.len(), 4);

        // Saving updated list after removing legacy nodes succeeds.
        let mut edited = loaded;
        edited.retain(|n| n.node_id == valid.node_id);
        edited[0].display_name = "Updated RTX 5090".into();
        ComputeNodeStore::save_atomic(tmp.path(), &edited).expect("editing valid + deleting legacy must save");
        let reloaded = ComputeNodeStore::load(tmp.path()).unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].display_name, "Updated RTX 5090");

        // Strict target config rejects legacy nodes.
        let mut legacy = sample_node();
        legacy.remote_root_dir = "~/my dir".into();
        assert!(legacy.to_target_config(Some("http://127.0.0.1:18590"), None).is_err());
    }
}
