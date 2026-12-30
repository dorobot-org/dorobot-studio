//! Process-wide Cloud session & local demo server bridge shared between the
//! `dorobot-flex` host topbar (`G01`) and plugin workspaces (`dorobot-robotics-ui`).
//!
//! Zero raw passwords are ever stored or persisted here. Only `cloud_url`,
//! `use_local_demo_server`, `saved_username`, `saved_token`, and
//! `auto_login_preset_dev` touch `<studio_state_dir>/cloud_auth.json`.

use crate::local_cloud_demo_server::LocalCloudDemoServer;
use crate::preferences::studio_state_dir;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const CLOUD_AUTH_FILE: &str = "cloud_auth.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudEnvPreset {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub is_local_test: bool,
}

pub fn default_env_presets() -> Vec<CloudEnvPreset> {
    vec![
        CloudEnvPreset {
            name: "本机测试".into(),
            url: "http://127.0.0.1:18080".into(),
            is_local_test: true,
        },
        CloudEnvPreset {
            name: "局域网".into(),
            url: "http://192.168.1.10:8000".into(),
            is_local_test: false,
        },
        CloudEnvPreset {
            name: "公网 HTTPS".into(),
            url: "https://cloud.dorobot.ai".into(),
            is_local_test: false,
        },
    ]
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedCloudAuth {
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

impl std::fmt::Debug for PersistedCloudAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistedCloudAuth")
            .field("cloud_url", &self.cloud_url)
            .field("use_local_demo_server", &self.use_local_demo_server)
            .field("saved_username", &self.saved_username)
            .field(
                "saved_token",
                &self.saved_token.as_ref().map(|t| {
                    if t.is_empty() {
                        ""
                    } else {
                        "[REDACTED]"
                    }
                }),
            )
            .field("saved_token_origin", &self.saved_token_origin)
            .field("auto_login_preset_dev", &self.auto_login_preset_dev)
            .field("env_presets", &self.env_presets)
            .finish()
    }
}

impl PersistedCloudAuth {
    pub fn effective_presets(&self) -> Vec<CloudEnvPreset> {
        if self.env_presets.is_empty() {
            default_env_presets()
        } else {
            self.env_presets.clone()
        }
    }
}

/// Return `saved_token` ONLY when `target_url` matches the exact canonical HTTP origin
/// that issued the token. Legacy records lacking `saved_token_origin` are accepted only
/// when `!use_local_demo_server` and `cloud_url` shares the exact canonical origin.
pub fn resolve_bound_token_for_url<'a>(
    saved_token: Option<&'a str>,
    saved_token_origin: Option<&str>,
    cloud_url: &str,
    use_local_demo_server: bool,
    target_url: &str,
) -> Option<&'a str> {
    let tok = saved_token.map(str::trim).filter(|t| !t.is_empty())?;
    let target_origin = canonical_http_origin(target_url)?;
    if let Some(bound) = saved_token_origin {
        return (canonical_http_origin(bound).as_deref() == Some(target_origin.as_str()))
            .then_some(tok);
    }
    if !use_local_demo_server
        && canonical_http_origin(cloud_url).as_deref() == Some(target_origin.as_str())
    {
        return Some(tok);
    }
    None
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct HostCloudSessionSnapshot {
    pub cloud_url: String,
    pub active_token: String,
    pub signed_in_user: Option<String>,
    pub is_local_test: bool,
    pub use_local_demo_server: bool,
    pub status_text: String,
    pub status_tone: u8,
    pub revision: u64,
    pub auth_epoch: u64,
}

impl std::fmt::Debug for HostCloudSessionSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostCloudSessionSnapshot")
            .field("cloud_url", &self.cloud_url)
            .field(
                "active_token",
                &if self.active_token.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field("signed_in_user", &self.signed_in_user)
            .field("is_local_test", &self.is_local_test)
            .field("use_local_demo_server", &self.use_local_demo_server)
            .field("status_text", &self.status_text)
            .field("status_tone", &self.status_tone)
            .field("revision", &self.revision)
            .field("auth_epoch", &self.auth_epoch)
            .finish()
    }
}

impl HostCloudSessionSnapshot {
    pub fn badge_text(&self, en: bool) -> String {
        if let Some(user) = self.signed_in_user.as_deref().filter(|u| !u.trim().is_empty()) {
            let env = if self.is_local_test || self.use_local_demo_server {
                if en {
                    "Local Test"
                } else {
                    "本机测试"
                }
            } else {
                "Cloud"
            };
            format!("● {user} · {env}")
        } else if self.is_local_test || self.use_local_demo_server {
            if en {
                "○ Local Test · Signed out".into()
            } else {
                "○ 本机测试 · 未登录".into()
            }
        } else if en {
            "Cloud signed out".into()
        } else {
            "Cloud 未登录".into()
        }
    }
}

#[derive(Default)]
struct CloudBridgeInner {
    snapshot: HostCloudSessionSnapshot,
    local_demo_server: Option<LocalCloudDemoServer>,
}

fn bridge() -> &'static Mutex<CloudBridgeInner> {
    static BRIDGE: OnceLock<Mutex<CloudBridgeInner>> = OnceLock::new();
    BRIDGE.get_or_init(|| Mutex::new(CloudBridgeInner::default()))
}

static OPEN_HOST_SETTINGS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Ask the `dorobot-flex` host shell to open its single canonical Global Settings modal.
pub fn request_open_host_settings() {
    OPEN_HOST_SETTINGS.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Consume a pending request from a plugin to open the host Global Settings modal.
pub fn take_open_host_settings_request() -> bool {
    OPEN_HOST_SETTINGS.swap(false, std::sync::atomic::Ordering::SeqCst)
}

/// Lightweight cross-crate command queued by `dorobot-flex`'s 2-level sidebar sub-navigation
/// and consumed by the active unified plugin (`robot_manager`, `scene_lab`, `training_lab`,
/// `assembly_lab`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarSubNavCommand {
    /// Switch `robot_manager` tab (`0=list, 1=models, 2=physical, 3=teleop, 4=hw_tools`).
    RobotTab(u8),
    /// Open `robot_manager`'s physical robot onboarding wizard directly.
    OpenRobotWizard,
    /// Return `robotics_scene_lab` to the Scene Asset Library (`list_mode=true`).
    SceneLibrary,
    /// Switch `robotics_training_lab` (`0=tasks_list, 1=rl`).
    TrainingTab(u8),
    /// Switch `robotics_assembly_lab` (`0=library, 1=components_ledger`).
    AssemblyTab(u8),
}

impl SidebarSubNavCommand {
    /// Plugin ID that owns this sub-navigation command so sibling mounted panels
    /// running `sync()` never drain or discard each other's queued commands.
    pub fn target_plugin_id(&self) -> &'static str {
        match self {
            Self::RobotTab(_) | Self::OpenRobotWizard => "robot_manager",
            Self::SceneLibrary => "robotics_scene_lab",
            Self::TrainingTab(_) => "robotics_training_lab",
            Self::AssemblyTab(_) => "robotics_assembly_lab",
        }
    }
}

/// Active sub-page & breadcrumb state reported by a unified plugin to `dorobot-flex`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostSubNavSnapshot {
    pub plugin_id: &'static str,
    pub leaf_zh: String,
    pub leaf_en: String,
    pub active_sub_idx: u8,
    pub active_item_label: Option<String>,
}

fn nav_cmd_slot() -> &'static Mutex<Vec<SidebarSubNavCommand>> {
    static Q: OnceLock<Mutex<Vec<SidebarSubNavCommand>>> = OnceLock::new();
    Q.get_or_init(|| Mutex::new(Vec::new()))
}

fn nav_snap_slot() -> &'static Mutex<std::collections::BTreeMap<&'static str, HostSubNavSnapshot>> {
    static S: OnceLock<Mutex<std::collections::BTreeMap<&'static str, HostSubNavSnapshot>>> =
        OnceLock::new();
    S.get_or_init(|| Mutex::new(std::collections::BTreeMap::new()))
}

pub fn push_sidebar_sub_nav_command(cmd: SidebarSubNavCommand) {
    let target = cmd.target_plugin_id();
    let mut queue = nav_cmd_slot().lock().unwrap_or_else(|e| e.into_inner());
    queue.retain(|existing| existing.target_plugin_id() != target);
    queue.push(cmd);
}

pub fn take_sidebar_sub_nav_commands_for(plugin_id: &str) -> Vec<SidebarSubNavCommand> {
    let mut queue = nav_cmd_slot().lock().unwrap_or_else(|e| e.into_inner());
    let mut matched = Vec::new();
    let mut remaining = Vec::with_capacity(queue.len());
    for cmd in queue.drain(..) {
        if cmd.target_plugin_id() == plugin_id {
            matched.push(cmd);
        } else {
            remaining.push(cmd);
        }
    }
    *queue = remaining;
    matched
}

pub fn publish_host_sub_nav(snap: HostSubNavSnapshot) {
    let key = snap.plugin_id;
    nav_snap_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, snap);
}

pub fn current_host_sub_nav_for(plugin_id: &str) -> HostSubNavSnapshot {
    nav_snap_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(plugin_id)
        .cloned()
        .unwrap_or_default()
}

pub fn snapshot() -> HostCloudSessionSnapshot {
    bridge()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .snapshot
        .clone()
}

pub fn badge_text(en: bool) -> String {
    snapshot().badge_text(en)
}

#[allow(clippy::too_many_arguments)]
pub fn publish_session(
    cloud_url: String,
    active_token: String,
    signed_in_user: Option<String>,
    is_local_test: bool,
    use_local_demo_server: bool,
    status_text: String,
    status_tone: u8,
) -> HostCloudSessionSnapshot {
    let mut g = bridge().lock().unwrap_or_else(|e| e.into_inner());
    let next_url = cloud_url.trim().trim_end_matches('/').to_string();
    let prev_auth = (
        canonical_http_origin(&g.snapshot.cloud_url),
        g.snapshot.signed_in_user.clone(),
        g.snapshot.active_token.clone(),
        g.snapshot.is_local_test,
        g.snapshot.use_local_demo_server,
    );
    let next_auth = (
        canonical_http_origin(&next_url),
        signed_in_user.clone(),
        active_token.clone(),
        is_local_test,
        use_local_demo_server,
    );
    let auth_changed = prev_auth != next_auth;
    let changed = auth_changed
        || g.snapshot.cloud_url != next_url
        || g.snapshot.status_text != status_text
        || g.snapshot.status_tone != status_tone;
    if changed {
        g.snapshot.cloud_url = next_url;
        g.snapshot.active_token = active_token;
        g.snapshot.signed_in_user = signed_in_user;
        g.snapshot.is_local_test = is_local_test;
        g.snapshot.use_local_demo_server = use_local_demo_server;
        g.snapshot.status_text = status_text;
        g.snapshot.status_tone = status_tone;
        g.snapshot.revision = g.snapshot.revision.wrapping_add(1);
        if auth_changed {
            g.snapshot.auth_epoch = g.snapshot.auth_epoch.wrapping_add(1);
        }
    }
    g.snapshot.clone()
}

pub fn reset_session(status_text: String) -> HostCloudSessionSnapshot {
    let mut g = bridge().lock().unwrap_or_else(|e| e.into_inner());
    let keep_local = g.local_demo_server.is_some();
    if !keep_local && is_ephemeral_local_url(&g.snapshot.cloud_url) {
        g.snapshot.cloud_url.clear();
    }
    g.snapshot.active_token.clear();
    g.snapshot.signed_in_user = None;
    g.snapshot.is_local_test = keep_local;
    g.snapshot.use_local_demo_server = keep_local;
    g.snapshot.status_text = status_text;
    g.snapshot.status_tone = 0;
    g.snapshot.revision = g.snapshot.revision.wrapping_add(1);
    g.snapshot.auth_epoch = g.snapshot.auth_epoch.wrapping_add(1);
    g.snapshot.clone()
}

/// Canonical `scheme://host[:port]` origin parsed via `url::Url`, normalizing default ports
/// (`:80` / `:443`), hostname case, and IPv6 literals. Rejects non-HTTP(S) schemes.
pub fn canonical_http_origin(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    parsed.host_str()?;
    let origin = parsed.origin();
    if !origin.is_tuple() {
        return None;
    }
    Some(origin.ascii_serialization())
}

/// Sanitize an HTTP(S) URL by removing userinfo (`user:pass@`), query parameters, and fragment,
/// and trimming a redundant trailing slash on root paths.
pub fn sanitize_http_url(raw: &str) -> Option<String> {
    let mut parsed = url::Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    parsed.host_str()?;
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    let mut out = parsed.to_string();
    if parsed.path() == "/" {
        out = out.trim_end_matches('/').to_string();
    }
    Some(out)
}

pub fn start_local_demo_server() -> Result<(String, String), String> {
    let mut g = bridge().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(srv) = g.local_demo_server.as_ref() {
        let srv_url = srv.base_url().to_string();
        let srv_tok = srv.token().to_string();
        if canonical_http_origin(&g.snapshot.cloud_url) != canonical_http_origin(&srv_url) {
            g.snapshot.cloud_url = srv_url.clone();
            g.snapshot.active_token.clear();
            g.snapshot.signed_in_user = None;
            g.snapshot.is_local_test = true;
            g.snapshot.use_local_demo_server = true;
            g.snapshot.revision = g.snapshot.revision.wrapping_add(1);
            g.snapshot.auth_epoch = g.snapshot.auth_epoch.wrapping_add(1);
        }
        return Ok((srv_url, srv_tok));
    }
    let srv = LocalCloudDemoServer::start()?;
    let info = (srv.base_url().to_string(), srv.token().to_string());
    g.local_demo_server = Some(srv);
    let auth_changed = canonical_http_origin(&g.snapshot.cloud_url) != canonical_http_origin(&info.0)
        || !g.snapshot.is_local_test
        || !g.snapshot.use_local_demo_server;
    if canonical_http_origin(&g.snapshot.cloud_url) != canonical_http_origin(&info.0) {
        g.snapshot.active_token.clear();
        g.snapshot.signed_in_user = None;
    }
    g.snapshot.cloud_url = info.0.clone();
    g.snapshot.is_local_test = true;
    g.snapshot.use_local_demo_server = true;
    g.snapshot.revision = g.snapshot.revision.wrapping_add(1);
    if auth_changed {
        g.snapshot.auth_epoch = g.snapshot.auth_epoch.wrapping_add(1);
    }
    Ok(info)
}

pub fn stop_local_demo_server() {
    let mut g = bridge().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut srv) = g.local_demo_server.take() {
        let stopped_url = srv.base_url().to_string();
        srv.stop();
        let mut auth_changed = g.snapshot.is_local_test || g.snapshot.use_local_demo_server;
        if canonical_http_origin(&g.snapshot.cloud_url) == canonical_http_origin(&stopped_url)
            || is_ephemeral_local_url(&g.snapshot.cloud_url)
        {
            auth_changed |= !g.snapshot.active_token.is_empty()
                || g.snapshot.signed_in_user.is_some()
                || !g.snapshot.cloud_url.is_empty();
            g.snapshot.cloud_url.clear();
            g.snapshot.active_token.clear();
            g.snapshot.signed_in_user = None;
        }
        g.snapshot.is_local_test = false;
        g.snapshot.use_local_demo_server = false;
        g.snapshot.revision = g.snapshot.revision.wrapping_add(1);
        if auth_changed {
            g.snapshot.auth_epoch = g.snapshot.auth_epoch.wrapping_add(1);
        }
    }
}

/// Returns `true` for loopback HTTP URLs with an explicit port (e.g. `http://127.0.0.1:35649`),
/// representing ephemeral local test servers that must not persist after stop/reset.
pub fn is_ephemeral_local_url(url: &str) -> bool {
    let trimmed = url.trim().trim_end_matches('/');
    let Some(rest) = trimmed
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| trimmed.strip_prefix("http://localhost:"))
    else {
        return false;
    };
    let port_str = rest.split('/').next().unwrap_or("");
    matches!(port_str.parse::<u16>(), Ok(p) if p > 0)
}

pub fn local_demo_info() -> Option<(String, String)> {
    bridge()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .local_demo_server
        .as_ref()
        .map(|srv| (srv.base_url().to_string(), srv.token().to_string()))
}

pub fn is_local_demo_url(url: &str) -> bool {
    bridge()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .local_demo_server
        .as_ref()
        .is_some_and(|srv| srv.matches_url(url))
}

pub fn default_cloud_auth_path() -> Option<PathBuf> {
    studio_state_dir().map(|d| d.join(CLOUD_AUTH_FILE))
}

pub fn load_persisted_cloud_auth_from(state_dir: &Path) -> PersistedCloudAuth {
    let p = state_dir.join(CLOUD_AUTH_FILE);
    let Ok(raw) = fs::read_to_string(&p) else {
        return PersistedCloudAuth::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn load_persisted_cloud_auth() -> PersistedCloudAuth {
    default_cloud_auth_path()
        .and_then(|p| p.parent().map(load_persisted_cloud_auth_from))
        .unwrap_or_default()
}

pub fn save_persisted_cloud_auth_to(
    state_dir: &Path,
    data: &PersistedCloudAuth,
) -> Result<PathBuf, String> {
    use std::io::Write;
    fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
    let target = state_dir.join(CLOUD_AUTH_FILE);
    let tmp = state_dir.join(format!(
        ".{CLOUD_AUTH_FILE}.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let json = serde_json::to_string_pretty(data)
        .map_err(|e| format!("serialize cloud_auth: {e}"))?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("create cloud_auth tmp: {e}"))?;
    let write_and_sync = (|| -> Result<(), String> {
        file.write_all(json.as_bytes())
            .map_err(|e| format!("write cloud_auth tmp: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("sync cloud_auth tmp: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("chmod 0600 cloud_auth tmp: {e}"))?;
        }
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_and_sync {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("commit cloud_auth: {e}"));
    }
    Ok(target)
}

pub fn save_persisted_cloud_auth(data: &PersistedCloudAuth) -> Result<PathBuf, String> {
    let path = default_cloud_auth_path()
        .ok_or_else(|| "Unable to resolve Studio state directory".to_string())?;
    let dir = path
        .parent()
        .ok_or_else(|| "Unable to resolve Studio state directory".to_string())?;
    save_persisted_cloud_auth_to(dir, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn cloud_bridge_formats_badges_and_bumps_revision_on_change() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = snapshot();
        let updated = publish_session(
            "http://127.0.0.1:18080/".into(),
            "tok-test".into(),
            Some("dora".into()),
            true,
            true,
            "Signed in".into(),
            1,
        );
        assert!(updated.revision > before.revision);
        assert_eq!(updated.cloud_url, "http://127.0.0.1:18080");
        assert_eq!(updated.badge_text(false), "● dora · 本机测试");
        assert_eq!(updated.badge_text(true), "● dora · Local Test");

        let same = publish_session(
            "http://127.0.0.1:18080".into(),
            "tok-test".into(),
            Some("dora".into()),
            true,
            true,
            "Signed in".into(),
            1,
        );
        assert_eq!(same.revision, updated.revision);

        let cleared = publish_session(
            "https://cloud.example.com".into(),
            String::new(),
            None,
            false,
            false,
            String::new(),
            0,
        );
        assert_eq!(cleared.badge_text(false), "Cloud 未登录");
        assert_eq!(cleared.badge_text(true), "Cloud signed out");
    }

    #[test]
    fn cloud_bridge_persists_auth_without_password_field() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let data = PersistedCloudAuth {
            cloud_url: "https://cloud.example.com".into(),
            use_local_demo_server: false,
            saved_username: "bob".into(),
            saved_token: Some("drc_opaque_token".into()),
            saved_token_origin: Some("https://cloud.example.com".into()),
            auto_login_preset_dev: false,
            env_presets: default_env_presets(),
        };
        let path = save_persisted_cloud_auth_to(dir.path(), &data).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.to_ascii_lowercase().contains("password"));
        assert_eq!(load_persisted_cloud_auth_from(dir.path()), data);
        assert_eq!(data.effective_presets().len(), 3);
        let reset = reset_session("Signed out".into());
        assert!(reset.active_token.is_empty());
        assert!(reset.signed_in_user.is_none());
    }

    #[test]
    fn stop_and_reset_clear_ephemeral_local_cloud_url() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(is_ephemeral_local_url("http://127.0.0.1:35649"));
        assert!(is_ephemeral_local_url("http://localhost:18080/"));
        assert!(!is_ephemeral_local_url("https://cloud.example.com"));
        assert!(!is_ephemeral_local_url("http://127.0.0.1:0"));
        assert!(!is_ephemeral_local_url(""));

        let _ = publish_session(
            "https://cloud.example.com".into(),
            "remote-secret-token".into(),
            Some("alice".into()),
            false,
            false,
            "ok".into(),
            1,
        );
        let (url, _tok) = start_local_demo_server().unwrap();
        assert!(is_ephemeral_local_url(&url));
        let during_local = snapshot();
        assert!(
            during_local.active_token.is_empty(),
            "switching to local demo server must atomically clear remote token"
        );
        assert!(during_local.signed_in_user.is_none());
        let _ = publish_session(
            url.clone(),
            "local-secret-token".into(),
            Some("dora".into()),
            true,
            true,
            "local".into(),
            1,
        );
        stop_local_demo_server();
        let after_stop = snapshot();
        assert!(
            after_stop.cloud_url.is_empty(),
            "stopping local demo server must clear ephemeral loopback URL"
        );
        assert!(after_stop.active_token.is_empty());
        assert!(after_stop.signed_in_user.is_none());

        let _ = publish_session(
            "http://127.0.0.1:41234".into(),
            "tok".into(),
            Some("dora".into()),
            false,
            false,
            "stale".into(),
            0,
        );
        let reset = reset_session("reset".into());
        assert!(
            reset.cloud_url.is_empty(),
            "reset_session must clear stale ephemeral local URL when server is stopped"
        );

        let _ = publish_session(
            "https://cloud.example.com".into(),
            "tok".into(),
            Some("dora".into()),
            false,
            false,
            "ok".into(),
            1,
        );
        let reset_remote = reset_session("reset".into());
        assert_eq!(reset_remote.cloud_url, "https://cloud.example.com");
    }

    #[test]
    fn red_green_v203_canonical_origin_sanitize_and_debug_redaction() {
        assert_eq!(
            canonical_http_origin("https://CLOUD.dorobot.ai:443/api?token=secret"),
            Some("https://cloud.dorobot.ai".to_string())
        );
        assert_eq!(
            canonical_http_origin("http://example.com:80/v1"),
            canonical_http_origin("http://example.com")
        );
        assert_eq!(
            canonical_http_origin("http://[2001:0db8::1]:8080/x"),
            canonical_http_origin("http://[2001:db8::1]:8080/y")
        );
        assert_ne!(
            canonical_http_origin("http://127.0.0.1:18080"),
            canonical_http_origin("http://127.0.0.1:18081")
        );
        assert_eq!(canonical_http_origin("ftp://example.com"), None);
        assert_eq!(
            sanitize_http_url("https://user:pass@cloud.dorobot.ai/v1?api_key=abc#frag"),
            Some("https://cloud.dorobot.ai/v1".to_string())
        );
        assert_eq!(
            sanitize_http_url("https://user:pass@cloud.dorobot.ai/?api_key=abc"),
            Some("https://cloud.dorobot.ai".to_string())
        );
        assert_eq!(sanitize_http_url("javascript:alert(1)"), None);

        let persisted = PersistedCloudAuth {
            cloud_url: "https://cloud.dorobot.ai".into(),
            saved_token: Some("super-secret-saved-tok".into()),
            ..Default::default()
        };
        let p_dbg = format!("{persisted:?}");
        assert!(!p_dbg.contains("super-secret-saved-tok"));
        assert!(p_dbg.contains("[REDACTED]"));

        let snap = HostCloudSessionSnapshot {
            cloud_url: "https://cloud.dorobot.ai".into(),
            active_token: "super-secret-active-tok".into(),
            ..Default::default()
        };
        let s_dbg = format!("{snap:?}");
        assert!(!s_dbg.contains("super-secret-active-tok"));
        assert!(s_dbg.contains("[REDACTED]"));
    }

    #[test]
    fn red_green_v202_subnav_queue_is_bounded_per_plugin() {
        let _ = take_sidebar_sub_nav_commands_for("robotics_training_lab");
        for i in 0..10u8 {
            push_sidebar_sub_nav_command(SidebarSubNavCommand::TrainingTab(i % 2));
        }
        let drained = take_sidebar_sub_nav_commands_for("robotics_training_lab");
        assert_eq!(drained, vec![SidebarSubNavCommand::TrainingTab(1)]);
    }

    #[test]
    fn red_green_pr142_fu_auth_epoch_ignores_signed_out_status_and_tracks_relogin() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let s0 = publish_session(
            "http://127.0.0.1:18080".into(),
            String::new(),
            None,
            true,
            true,
            "signed out".into(),
            0,
        );
        let s1 = publish_session(
            "http://127.0.0.1:18080".into(),
            String::new(),
            None,
            true,
            true,
            "retrying connection...".into(),
            2,
        );
        assert!(s1.revision > s0.revision);
        assert_eq!(
            s1.auth_epoch, s0.auth_epoch,
            "status-only updates while signed out must not bump auth_epoch"
        );
        let s2 = publish_session(
            "http://127.0.0.1:18080".into(),
            "tok-alice-1".into(),
            Some("alice".into()),
            true,
            true,
            "ok".into(),
            1,
        );
        assert!(s2.auth_epoch > s1.auth_epoch);
        let s3 = reset_session("logged out".into());
        assert!(s3.auth_epoch > s2.auth_epoch);
        let s4 = publish_session(
            "http://127.0.0.1:18080".into(),
            "tok-alice-1".into(),
            Some("alice".into()),
            true,
            true,
            "ok".into(),
            1,
        );
        assert!(
            s4.auth_epoch > s3.auth_epoch,
            "same-user logout+relogin must advance auth_epoch even with identical token/origin"
        );
    }
}
