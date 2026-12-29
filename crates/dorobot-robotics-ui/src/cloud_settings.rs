//! Persistent Cloud endpoint & session settings stored strictly under
//! `<studio_state_dir>/cloud_auth.json` (never inside repo, `TaskDefinition`, or `state.json`).
//!
//! Raw custom passwords are NEVER persisted to disk. Only `saved_token`, `saved_username`,
//! `cloud_url`, `use_local_demo_server`, and `auto_login_preset_dev` are stored.

use dorobot_studio_core::cloud_bridge::{
    canonical_http_origin, load_persisted_cloud_auth_from, resolve_bound_token_for_url,
    save_persisted_cloud_auth_to, CloudEnvPreset, PersistedCloudAuth,
};
use dorobot_studio_core::collection_task_client::{
    AuthMeResponse, CloudEndpointPolicy, CloudProject, CloudTaskClient, CloudTaskError,
};
use dorobot_studio_core::preferences::studio_state_dir;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

pub const CLOUD_AUTH_FILE: &str = "cloud_auth.json";
pub const DEFAULT_DEMO_USER: &str = "dora";
pub const DEFAULT_DEMO_PASS: &str = "dora123";
pub const HEALTH_BACKOFF_MS: &[u64] = &[0, 50, 150, 350, 750, 1500];

pub const SELF_CLAIM_FORBIDDEN_ZH: &str =
    "无法领取自己发布的任务，请在本地列表中直接采集和训练";
pub const SELF_CLAIM_FORBIDDEN_EN: &str =
    "Cannot claim a task you published; collect and train it directly in the Local list.";

pub fn self_claim_forbidden_copy(en: bool) -> &'static str {
    if en {
        SELF_CLAIM_FORBIDDEN_EN
    } else {
        SELF_CLAIM_FORBIDDEN_ZH
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSettingsData {
    #[serde(default)]
    pub cloud_url: String,
    #[serde(default)]
    pub use_local_demo_server: bool,
    #[serde(default)]
    pub saved_username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_token_origin: Option<String>,
    #[serde(default)]
    pub auto_login_preset_dev: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_presets: Vec<CloudEnvPreset>,
}

impl std::fmt::Debug for CloudSettingsData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudSettingsData")
            .field("cloud_url", &self.cloud_url)
            .field("use_local_demo_server", &self.use_local_demo_server)
            .field("saved_username", &self.saved_username)
            .field("saved_token", &self.saved_token.as_ref().map(|_| "[REDACTED]"))
            .field("saved_token_origin", &self.saved_token_origin)
            .field("auto_login_preset_dev", &self.auto_login_preset_dev)
            .field("env_presets", &self.env_presets)
            .finish()
    }
}

impl CloudSettingsData {
    fn to_persisted(&self) -> PersistedCloudAuth {
        PersistedCloudAuth {
            cloud_url: self.cloud_url.clone(),
            use_local_demo_server: self.use_local_demo_server,
            saved_username: self.saved_username.clone(),
            saved_token: self.saved_token.clone(),
            saved_token_origin: self.saved_token_origin.clone(),
            auto_login_preset_dev: self.auto_login_preset_dev,
            env_presets: self.env_presets.clone(),
        }
    }

    fn from_persisted(p: PersistedCloudAuth) -> Self {
        Self {
            cloud_url: p.cloud_url,
            use_local_demo_server: p.use_local_demo_server,
            saved_username: p.saved_username,
            saved_token: p.saved_token,
            saved_token_origin: p.saved_token_origin,
            auto_login_preset_dev: p.auto_login_preset_dev,
            env_presets: p.env_presets,
        }
    }

    pub fn should_auto_login_preset_dora(&self) -> bool {
        self.use_local_demo_server
            && self.auto_login_preset_dev
            && (self.saved_username.is_empty() || self.saved_username == DEFAULT_DEMO_USER)
    }

    /// Return `saved_token` ONLY when `target_url` matches the exact canonical HTTP origin
    /// that issued the token (never forward Server A's bearer token to Server B).
    /// Legacy records lacking `saved_token_origin` are permitted only for non-local-demo
    /// configs whose stored `cloud_url` origin exactly matches `target_url`.
    pub fn token_for_url(&self, target_url: &str) -> Option<&str> {
        resolve_bound_token_for_url(
            self.saved_token.as_deref(),
            self.saved_token_origin.as_deref(),
            &self.cloud_url,
            self.use_local_demo_server,
            target_url,
        )
    }
}

pub struct CloudSettingsStore;

impl CloudSettingsStore {
    pub fn default_path() -> Option<PathBuf> {
        studio_state_dir().map(|d| d.join(CLOUD_AUTH_FILE))
    }

    pub fn load_from(state_dir: &Path) -> CloudSettingsData {
        CloudSettingsData::from_persisted(load_persisted_cloud_auth_from(state_dir))
    }

    pub fn load_default() -> CloudSettingsData {
        studio_state_dir()
            .map(|d| Self::load_from(&d))
            .unwrap_or_default()
    }

    pub fn save_to(state_dir: &Path, data: &CloudSettingsData) -> Result<PathBuf, String> {
        save_persisted_cloud_auth_to(state_dir, &data.to_persisted())
    }

    pub fn save_default(data: &CloudSettingsData) -> Result<PathBuf, String> {
        let dir = studio_state_dir()
            .ok_or_else(|| "Unable to resolve Studio state directory".to_string())?;
        Self::save_to(&dir, data)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloudBootPhase {
    #[default]
    Idle,
    StartingLocalServer,
    WaitingForHealth,
    Authenticating,
    Ready,
    AuthRequired,
}

impl CloudBootPhase {
    pub fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Idle, false) => "未连接",
            (Self::Idle, true) => "Disconnected",
            (Self::StartingLocalServer, false) => "正在启动本机测试服务…",
            (Self::StartingLocalServer, true) => "Starting local test server…",
            (Self::WaitingForHealth, false) => "正在等待 /health 就绪…",
            (Self::WaitingForHealth, true) => "Waiting for /health…",
            (Self::Authenticating, false) => "正在验证登录会话…",
            (Self::Authenticating, true) => "Authenticating…",
            (Self::Ready, false) => "已连接",
            (Self::Ready, true) => "Ready",
            (Self::AuthRequired, false) => "需要登录",
            (Self::AuthRequired, true) => "Sign-in required",
        }
    }
}

#[derive(Clone)]
pub struct StartupOutcome {
    pub phase: CloudBootPhase,
    pub cloud_url: String,
    pub token: Option<String>,
    pub principal: Option<AuthMeResponse>,
    pub projects: Vec<CloudProject>,
    pub projects_crud_supported: bool,
    pub detail: String,
}

impl std::fmt::Debug for StartupOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartupOutcome")
            .field("phase", &self.phase)
            .field("cloud_url", &self.cloud_url)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("principal", &self.principal)
            .field("projects", &self.projects)
            .field("projects_crud_supported", &self.projects_crud_supported)
            .field("detail", &self.detail)
            .finish()
    }
}

pub fn poll_health_backoff_ms(attempt: usize) -> Option<u64> {
    HEALTH_BACKOFF_MS.get(attempt).copied()
}

/// Deterministic startup sequence using origin-bound token resolution from `settings`:
/// never forwards Server A's cached token to Server B or a local demo server.
pub fn run_startup_sequence_for_settings(
    base_url: &str,
    policy: CloudEndpointPolicy,
    settings: &CloudSettingsData,
    allow_preset_dora_login: bool,
    on_phase: impl FnMut(CloudBootPhase),
) -> StartupOutcome {
    let bound_token = settings.token_for_url(base_url);
    run_startup_sequence(base_url, policy, bound_token, allow_preset_dora_login, on_phase)
}

/// Deterministic startup sequence.
/// Callers holding persisted settings MUST prefer `run_startup_sequence_for_settings` (or pass
/// `settings.token_for_url(base_url)`) so cached bearer tokens never leak across origins.
/// 1. Poll `GET /health` with bounded backoff (`[0, 50, 150, 350, 750, 1500]` ms).
///    No `/auth/login` or task request is sent before `/health` returns `200 OK`.
/// 2. Validate `saved_token` via `GET /api/v1/auth/me`.
/// 3. If token is missing/expired and `allow_preset_dora_login` is true (local demo server only),
///    call `POST /api/v1/auth/login` with `dora` / `dora123`.
/// 4. Fetch visible projects via `list_projects()` (with legacy `404` derivation fallback).
pub fn run_startup_sequence(
    base_url: &str,
    policy: CloudEndpointPolicy,
    saved_token: Option<&str>,
    allow_preset_dora_login: bool,
    mut on_phase: impl FnMut(CloudBootPhase),
) -> StartupOutcome {
    let url = base_url.trim().trim_end_matches('/').to_string();
    if url.is_empty() {
        return StartupOutcome {
            phase: CloudBootPhase::AuthRequired,
            cloud_url: url,
            token: None,
            principal: None,
            projects: Vec::new(),
            projects_crud_supported: false,
            detail: "Cloud URL is empty".into(),
        };
    }

    on_phase(CloudBootPhase::WaitingForHealth);
    let mut healthy = false;
    let mut last_health_err = String::new();
    for attempt in 0..HEALTH_BACKOFF_MS.len() {
        if let Some(wait_ms) = poll_health_backoff_ms(attempt) {
            if wait_ms > 0 {
                thread::sleep(Duration::from_millis(wait_ms));
            }
        }
        match CloudTaskClient::probe_health(&url, policy) {
            Ok(info) if info.ok => {
                healthy = true;
                break;
            }
            Ok(_) => {
                last_health_err = "Health endpoint returned ok=false".into();
            }
            Err(e) => {
                last_health_err = e.to_string();
                if matches!(e, CloudTaskError::InvalidUrl | CloudTaskError::InsecureEndpoint) {
                    return StartupOutcome {
                        phase: CloudBootPhase::AuthRequired,
                        cloud_url: url,
                        token: None,
                        principal: None,
                        projects: Vec::new(),
                        projects_crud_supported: false,
                        detail: last_health_err,
                    };
                }
            }
        }
    }
    if !healthy {
        return StartupOutcome {
            phase: CloudBootPhase::AuthRequired,
            cloud_url: url,
            token: None,
            principal: None,
            projects: Vec::new(),
            projects_crud_supported: false,
            detail: format!("Health check timed out: {last_health_err}"),
        };
    }

    on_phase(CloudBootPhase::Authenticating);
    if let Some(tok) = saved_token.map(str::trim).filter(|t| !t.is_empty()) {
        if let Ok(client) = CloudTaskClient::new_checked(&url, tok, policy) {
            if let Ok(me) = client.auth_me() {
                let (projects, crud) = client.list_projects().unwrap_or_else(|_| (Vec::new(), false));
                return StartupOutcome {
                    phase: CloudBootPhase::Ready,
                    cloud_url: url,
                    token: Some(tok.to_string()),
                    principal: Some(me),
                    projects,
                    projects_crud_supported: crud,
                    detail: String::new(),
                };
            }
        }
    }

    if allow_preset_dora_login {
        match CloudTaskClient::login_password(&url, DEFAULT_DEMO_USER, DEFAULT_DEMO_PASS, policy) {
            Ok((client, login)) => {
                let me = AuthMeResponse {
                    subject: login.subject,
                    role: login.role,
                    projects: login.projects,
                    local_test_server: true,
                };
                let (projects, crud) = client.list_projects().unwrap_or_else(|_| (Vec::new(), false));
                return StartupOutcome {
                    phase: CloudBootPhase::Ready,
                    cloud_url: url,
                    token: Some(login.token),
                    principal: Some(me),
                    projects,
                    projects_crud_supported: crud,
                    detail: String::new(),
                };
            }
            Err(e) => {
                return StartupOutcome {
                    phase: CloudBootPhase::AuthRequired,
                    cloud_url: url,
                    token: None,
                    principal: None,
                    projects: Vec::new(),
                    projects_crud_supported: false,
                    detail: e.to_string(),
                };
            }
        }
    }

    StartupOutcome {
        phase: CloudBootPhase::AuthRequired,
        cloud_url: url,
        token: None,
        principal: None,
        projects: Vec::new(),
        projects_crud_supported: false,
        detail: "Sign in to access Cloud tasks and datasets".into(),
    }
}

pub fn localize_startup_detail(detail: &str, en: bool) -> String {
    if en {
        return detail.to_string();
    }
    match detail.trim() {
        "Sign in to access Cloud tasks and datasets" => "请先登录以访问云端任务与数据集".into(),
        "Cloud URL is empty" => "Cloud URL 为空".into(),
        _ => detail.to_string(),
    }
}

#[derive(Clone, Default)]
pub(crate) struct CloudSessionManager {
    pub boot_phase: CloudBootPhase,
    pub settings: CloudSettingsData,
    pub active_cloud_url: String,
    pub active_token: String,
    pub principal: Option<AuthMeResponse>,
    pub projects: Vec<CloudProject>,
    pub projects_crud_supported: bool,
    pub status_text: String,
    pub status_tone: u8,
    pub auto_boot_started: bool,
    pub persist_enabled: bool,
}

impl std::fmt::Debug for CloudSessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudSessionManager")
            .field("boot_phase", &self.boot_phase)
            .field("settings", &self.settings)
            .field("active_cloud_url", &self.active_cloud_url)
            .field(
                "active_token",
                &if self.active_token.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field("principal", &self.principal)
            .field("projects", &self.projects)
            .field("projects_crud_supported", &self.projects_crud_supported)
            .field("status_text", &self.status_text)
            .field("status_tone", &self.status_tone)
            .field("auto_boot_started", &self.auto_boot_started)
            .field("persist_enabled", &self.persist_enabled)
            .finish()
    }
}

impl CloudSessionManager {
    pub fn load_default() -> Self {
        let settings = CloudSettingsStore::load_default();
        let active_cloud_url = settings.cloud_url.clone();
        let active_token = settings
            .token_for_url(&active_cloud_url)
            .unwrap_or_default()
            .to_string();
        Self {
            boot_phase: CloudBootPhase::Idle,
            settings,
            active_cloud_url,
            active_token,
            principal: None,
            projects: Vec::new(),
            projects_crud_supported: false,
            status_text: String::new(),
            status_tone: 0,
            auto_boot_started: false,
            persist_enabled: true,
        }
    }

    pub(crate) fn run_startup(
        &self,
        base_url: &str,
        policy: CloudEndpointPolicy,
        allow_preset_dora_login: bool,
        on_phase: impl FnMut(CloudBootPhase),
    ) -> StartupOutcome {
        run_startup_sequence_for_settings(
            base_url,
            policy,
            &self.settings,
            allow_preset_dora_login,
            on_phase,
        )
    }

    pub fn current_subject(&self) -> Option<&str> {
        self.principal.as_ref().map(|p| p.subject.as_str())
    }

    pub fn is_own_task(&self, created_by: Option<&str>) -> bool {
        match (self.current_subject(), created_by) {
            (Some(me), Some(owner)) => !me.is_empty() && me == owner,
            _ => false,
        }
    }

    pub fn apply_startup_outcome(&mut self, outcome: StartupOutcome, persist: bool) {
        self.boot_phase = outcome.phase;
        self.active_cloud_url = outcome.cloud_url.clone();
        self.principal = outcome.principal;
        self.projects = outcome.projects;
        self.projects_crud_supported = outcome.projects_crud_supported;
        if let Some(tok) = outcome.token {
            self.active_token = tok.clone();
            self.settings.saved_token = Some(tok);
            self.settings.saved_token_origin = canonical_http_origin(&outcome.cloud_url);
            if let Some(ref p) = self.principal {
                self.settings.saved_username = p.subject.clone();
            }
            self.status_tone = 1;
            self.status_text = outcome.detail;
        } else {
            self.active_token.clear();
            self.settings.saved_token = None;
            self.settings.saved_token_origin = None;
            self.status_tone = if outcome.phase == CloudBootPhase::AuthRequired {
                2
            } else {
                0
            };
            self.status_text = outcome.detail;
        }
        if !outcome.cloud_url.is_empty() && !self.settings.use_local_demo_server {
            self.settings.cloud_url = outcome.cloud_url;
        }
        if persist && self.persist_enabled {
            let _ = CloudSettingsStore::save_default(&self.settings);
        }
    }

    pub fn clear_session(&mut self, persist: bool) {
        self.active_token.clear();
        self.principal = None;
        self.projects.clear();
        self.boot_phase = CloudBootPhase::AuthRequired;
        self.settings.saved_token = None;
        self.settings.saved_token_origin = None;
        self.status_tone = 0;
        self.status_text.clear();
        if persist && self.persist_enabled {
            let _ = CloudSettingsStore::save_default(&self.settings);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn cloud_auth_persists_outside_repo_and_state_json() {
        let dir = std::env::temp_dir().join(format!("dorobot_cloud_auth_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let data = CloudSettingsData {
            cloud_url: "https://cloud.example.com".into(),
            use_local_demo_server: false,
            saved_username: "dora".into(),
            saved_token: Some("drc_opaque_test_token".into()),
            saved_token_origin: Some("https://cloud.example.com".into()),
            auto_login_preset_dev: false,
            env_presets: Vec::new(),
        };
        let saved_path = CloudSettingsStore::save_to(&dir, &data).unwrap();
        assert!(saved_path.ends_with(CLOUD_AUTH_FILE));
        assert_ne!(saved_path.file_name().unwrap(), "state.json");
        let raw = fs::read_to_string(&saved_path).unwrap();
        assert!(!raw.contains("password"), "raw passwords must never appear in cloud_auth.json");
        let loaded = CloudSettingsStore::load_from(&dir);
        assert_eq!(loaded, data);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn red_green_issue141_cloud_settings_redacts_debug_binds_origin_and_sets_0600() {
        let secret = "drc_super_secret_bearer_token_987654";
        let data = CloudSettingsData {
            cloud_url: "https://cloud-a.example.com:8443/api".into(),
            use_local_demo_server: false,
            saved_username: "dora".into(),
            saved_token: Some(secret.into()),
            saved_token_origin: Some("https://cloud-a.example.com:8443".into()),
            auto_login_preset_dev: false,
            env_presets: Vec::new(),
        };
        assert!(!format!("{data:?}").contains(secret));
        assert!(format!("{data:?}").contains("[REDACTED]"));

        let outcome = StartupOutcome {
            phase: CloudBootPhase::Ready,
            cloud_url: "https://cloud-a.example.com:8443".into(),
            token: Some(secret.into()),
            principal: None,
            projects: Vec::new(),
            projects_crud_supported: false,
            detail: String::new(),
        };
        assert!(!format!("{outcome:?}").contains(secret));
        assert!(format!("{outcome:?}").contains("[REDACTED]"));

        let mut mgr = CloudSessionManager {
            persist_enabled: false,
            ..Default::default()
        };
        mgr.apply_startup_outcome(outcome, false);
        assert!(!format!("{mgr:?}").contains(secret));
        assert_eq!(
            mgr.settings.saved_token_origin.as_deref(),
            Some("https://cloud-a.example.com:8443")
        );

        // Origin binding checks: exact origin allowed; host/port/scheme mismatch rejected.
        assert_eq!(
            data.token_for_url("https://cloud-a.example.com:8443/other"),
            Some(secret)
        );
        assert_eq!(data.token_for_url("https://cloud-b.example.com:8443"), None);
        assert_eq!(data.token_for_url("https://cloud-a.example.com:9443"), None);
        assert_eq!(data.token_for_url("http://cloud-a.example.com:8443"), None);

        // Legacy unbound local-demo token fails closed.
        let legacy_demo = CloudSettingsData {
            cloud_url: "http://127.0.0.1:8080".into(),
            use_local_demo_server: true,
            saved_username: "dora".into(),
            saved_token: Some(secret.into()),
            saved_token_origin: None,
            auto_login_preset_dev: false,
            env_presets: Vec::new(),
        };
        assert_eq!(legacy_demo.token_for_url("http://127.0.0.1:8080"), None);

        // Repeated atomic save leaves no temp file and enforces 0o600 on Unix.
        let dir = std::env::temp_dir().join(format!("dorobot_cloud_auth_perm_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let saved1 = CloudSettingsStore::save_to(&dir, &data).unwrap();
        let saved2 = CloudSettingsStore::save_to(&dir, &data).unwrap();
        assert_eq!(saved1, saved2);
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file leaked: {leftovers:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&saved2).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "cloud_auth.json must be 0o600, got {mode:o}");
        }
        let _ = fs::remove_dir_all(&dir);

        mgr.clear_session(false);
        assert!(mgr.settings.saved_token.is_none());
        assert!(mgr.settings.saved_token_origin.is_none());
    }

    #[test]
    fn startup_waits_for_delayed_health_before_sending_any_login_request() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let health_hits = Arc::new(AtomicUsize::new(0));
        let login_before_health = Arc::new(AtomicBool::new(false));
        let health_ready = Arc::new(AtomicBool::new(false));

        let hh = Arc::clone(&health_hits);
        let lbh = Arc::clone(&login_before_health);
        let hr = Arc::clone(&health_ready);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let srv = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut s) = stream else { break };
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end: Option<usize> = None;
                let mut content_len = 0usize;
                loop {
                    let n = match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    raw.extend_from_slice(&buf[..n]);
                    if raw.len() > 64 * 1024 {
                        break;
                    }
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdr = String::from_utf8_lossy(&raw[..pos]);
                            content_len = hdr
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                        }
                    }
                    if let Some(he) = header_end {
                        if raw.len() >= he + content_len {
                            break;
                        }
                    }
                }
                if raw.is_empty() {
                    continue;
                }
                let req = String::from_utf8_lossy(&raw);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.starts_with("GET /health ") {
                    let count = hh.fetch_add(1, Ordering::AcqRel) + 1;
                    if count < 3 {
                        ("503 Service Unavailable", r#"{"ok":false}"#.to_string())
                    } else {
                        hr.store(true, Ordering::Release);
                        (
                            "200 OK",
                            r#"{"ok":true,"local_test_server":true,"version":"0.1.0","capabilities":["auth_login","projects"]}"#.to_string(),
                        )
                    }
                } else if first_line.starts_with("POST /api/v1/auth/login ") {
                    if !hr.load(Ordering::Acquire) {
                        lbh.store(true, Ordering::Release);
                    }
                    (
                        "200 OK",
                        r#"{"token":"drc_demo","subject":"dora","role":"developer","projects":["g1-tabletop"],"expires_at_ms":1999999999000}"#.to_string(),
                    )
                } else if first_line.starts_with("GET /api/v1/projects ") {
                    (
                        "200 OK",
                        r#"{"items":[{"project_id":"g1-tabletop","name":"G1 Tabletop","created_by":"dora","task_count":1}],"total":1}"#.to_string(),
                    )
                } else {
                    ("404 Not Found", r#"{"error_code":"E_CLOUD_NOT_FOUND"}"#.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
                let _ = s.shutdown(std::net::Shutdown::Write);
            }
        });

        let mut phases = Vec::new();
        let outcome = run_startup_sequence(
            &base_url,
            CloudEndpointPolicy::default(),
            None,
            true,
            |p| phases.push(p),
        );
        stop.store(true, Ordering::Release);
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        let _ = srv.join();

        assert!(!login_before_health.load(Ordering::Acquire), "must NEVER call /auth/login before /health 200 OK");
        assert!(health_hits.load(Ordering::Acquire) >= 3);
        assert_eq!(phases, vec![CloudBootPhase::WaitingForHealth, CloudBootPhase::Authenticating]);
        assert_eq!(
            outcome.phase,
            CloudBootPhase::Ready,
            "unexpected phase; detail={}",
            outcome.detail
        );
        assert_eq!(outcome.principal.unwrap().subject, "dora");
        assert_eq!(outcome.projects.len(), 1);
    }

    #[test]
    fn red_green_issue150_cross_store_roundtrip_and_startup_token_origin_isolation() {
        use dorobot_studio_core::cloud_bridge::{
            default_env_presets, load_persisted_cloud_auth_from,
        };

        // 1. Cross-store roundtrip between CloudSettingsStore and cloud_bridge preserves
        //    saved_token_origin and env_presets losslessly.
        let dir = std::env::temp_dir().join(format!("dorobot_150_cs_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let data = CloudSettingsData {
            cloud_url: "https://server-a.example.com".into(),
            use_local_demo_server: false,
            saved_username: "dora".into(),
            saved_token: Some("tok_server_a_secret".into()),
            saved_token_origin: Some("https://server-a.example.com".into()),
            auto_login_preset_dev: false,
            env_presets: default_env_presets(),
        };
        CloudSettingsStore::save_to(&dir, &data).unwrap();
        let bridged = load_persisted_cloud_auth_from(&dir);
        assert_eq!(bridged.saved_token_origin.as_deref(), Some("https://server-a.example.com"));
        assert_eq!(bridged.env_presets.len(), 3);
        let reloaded = CloudSettingsStore::load_from(&dir);
        assert_eq!(reloaded, data);
        let _ = fs::remove_dir_all(&dir);

        // 2. run_startup_sequence_for_settings targeting local demo server NEVER forwards
        //    Server A's saved bearer token.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let leaked_auth = Arc::new(AtomicBool::new(false));
        let leaked_c = Arc::clone(&leaked_auth);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        let srv = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_c.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut s) = stream else { break };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.contains("tok_server_a_secret") {
                    leaked_c.store(true, Ordering::Release);
                }
                let first = req.lines().next().unwrap_or("");
                let (status, body) = if first.starts_with("GET /health ") {
                    (
                        "200 OK",
                        r#"{"ok":true,"local_test_server":true,"version":"0.1.0","capabilities":["auth_login","projects"]}"#,
                    )
                } else {
                    ("401 Unauthorized", r#"{"error_code":"E_CLOUD_UNAUTHORIZED"}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        let outcome = run_startup_sequence_for_settings(
            &base_url,
            CloudEndpointPolicy::default(),
            &data,
            false,
            |_| {},
        );
        stop.store(true, Ordering::Release);
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        let _ = srv.join();
        assert!(!leaked_auth.load(Ordering::Acquire), "Server A bearer token leaked to Server B!");
        assert_eq!(outcome.phase, CloudBootPhase::AuthRequired);
    }
}
