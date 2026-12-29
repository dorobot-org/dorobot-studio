//! Shared, page-scoped robotics workspaces. The service is the sole resource authority.
mod cameras;
pub mod closed_loop;
pub mod cloud_settings;
pub mod curation;
mod display_adapter;
#[cfg(windows)]
mod display_job;
pub mod managed_services;
pub mod model_metadata;
pub mod plugin_runtime;
pub mod policy_rollout;
mod presets;
pub mod qr_code;
pub mod scene_editor;
pub mod scene_thumbnail;
pub mod stable_id;
mod style;
pub mod task_lifecycle;
pub mod unified_orchestration;
mod viewport;
mod workspace;
use makepad_widgets::ScriptVm;
pub use workspace::{Lab, RoboticsPanel};
pub use workspace::select_robot_scene;

pub fn register(vm: &mut ScriptVm) {
    style::script_mod(vm);
    viewport::script_mod(vm);
}

/// Apply the shared local controls palette without changing the host chrome.
pub fn apply_page_theme(
    cx: &mut makepad_widgets::Cx,
    root: &makepad_widgets::WidgetRef,
    current: bool,
) {
    style::apply_theme(cx, root, current);
}

/// Idempotent renderer + plugin-runtime shutdown; the Studio service separately owns robot workers.
pub fn shutdown() {
    display_adapter::shutdown();
    plugin_runtime::shutdown_shared();
}

#[cfg(test)]
pub(crate) static HOST_ESTOP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct HostEstopTestGuard(
    #[allow(dead_code)] std::sync::MutexGuard<'static, ()>,
);

#[cfg(test)]
impl HostEstopTestGuard {
    pub(crate) fn acquire() -> Self {
        let guard = HOST_ESTOP_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        dorobot_studio_core::whole_body::clear_host_estop();
        Self(guard)
    }
}

#[cfg(test)]
impl Drop for HostEstopTestGuard {
    fn drop(&mut self) {
        dorobot_studio_core::whole_body::clear_host_estop();
    }
}

#[cfg(test)]
pub(crate) static CLOUD_BRIDGE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct CloudBridgeTestGuard(
    #[allow(dead_code)] std::sync::MutexGuard<'static, ()>,
);

#[cfg(test)]
impl CloudBridgeTestGuard {
    pub(crate) fn acquire() -> Self {
        let guard = CLOUD_BRIDGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Self(guard)
    }
}

#[cfg(test)]
pub(crate) static REAL_TELEOP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct RealTeleopTestGuard(
    #[allow(dead_code)] std::sync::MutexGuard<'static, ()>,
);

#[cfg(test)]
impl RealTeleopTestGuard {
    pub(crate) fn acquire() -> Self {
        let guard = REAL_TELEOP_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Self(guard)
    }
}
