//! Persistent Cloud endpoint & session settings stored strictly under
//! `<studio_state_dir>/cloud_auth.json` (never inside repo, `TaskDefinition`, or `state.json`).
//!
//! Raw custom passwords are NEVER persisted to disk. Only `saved_token`, `saved_username`,
//! `cloud_url`, `use_local_demo_server`, and `auto_login_preset_dev` are stored.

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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSettingsData {
    #[serde(default)]
    pub cloud_url: String,
    #[serde(default)]
    pub use_local_demo_server: bool,
    #[serde(default)]
    pub saved_username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_token: Option<String>,
    #[serde(default)]
    pub auto_login_preset_dev: bool,
}

impl CloudSettingsData {
    pub fn should_auto_login_preset_dora(&self) -> bool {
        self.use_local_demo_server
            && self.auto_login_preset_dev
            && (self.saved_username.is_empty() || self.saved_username == DEFAULT_DEMO_USER)
    }
}

pub struct CloudSettingsStore;

impl CloudSettingsStore {
    pub fn default_path() -> Option<PathBuf> {
        studio_state_dir().map(|d| d.join(CLOUD_AUTH_FILE))
    }

    pub fn load_from(state_dir: &Path) -> CloudSettingsData {
        let p = state_dir.join(CLOUD_AUTH_FILE);
        let Ok(raw) = fs::read_to_string(&p) else {
            return CloudSettingsData::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn load_default() -> CloudSettingsData {
        studio_state_dir()
            .map(|d| Self::load_from(&d))
            .unwrap_or_default()
    }

    pub fn save_to(state_dir: &Path, data: &CloudSettingsData) -> Result<PathBuf, String> {
        fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
        let target = state_dir.join(CLOUD_AUTH_FILE);
        let tmp = state_dir.join(format!("{CLOUD_AUTH_FILE}.tmp"));
        let json = serde_json::to_string_pretty(data)
            .map_err(|e| format!("serialize cloud_auth: {e}"))?;
        fs::write(&tmp, json.as_bytes()).map_err(|e| format!("write cloud_auth tmp: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, &target).map_err(|e| format!("commit cloud_auth: {e}"))?;
        Ok(target)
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

#[derive(Clone, Debug)]
pub struct StartupOutcome {
    pub phase: CloudBootPhase,
    pub cloud_url: String,
    pub token: Option<String>,
    pub principal: Option<AuthMeResponse>,
    pub projects: Vec<CloudProject>,
    pub projects_crud_supported: bool,
    pub detail: String,
}

pub fn poll_health_backoff_ms(attempt: usize) -> Option<u64> {
    HEALTH_BACKOFF_MS.get(attempt).copied()
}

/// Deterministic startup sequence:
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

#[derive(Clone, Debug, Default)]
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

impl CloudSessionManager {
    pub fn load_default() -> Self {
        let settings = CloudSettingsStore::load_default();
        let active_cloud_url = settings.cloud_url.clone();
        let active_token = settings.saved_token.clone().unwrap_or_default();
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
            if let Some(ref p) = self.principal {
                self.settings.saved_username = p.subject.clone();
            }
            self.status_tone = 1;
            self.status_text = outcome.detail;
        } else {
            self.active_token.clear();
            self.settings.saved_token = None;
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
            auto_login_preset_dev: false,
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
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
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
        assert_eq!(outcome.phase, CloudBootPhase::Ready);
        assert_eq!(outcome.principal.unwrap().subject, "dora");
        assert_eq!(outcome.projects.len(), 1);
    }
}
