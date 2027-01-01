//! Shared, page-scoped robotics workspaces. The service is the sole resource authority.
pub mod anim_timeline;
mod cameras;
pub mod closed_loop;
pub mod cloud_settings;
pub mod curation;
mod display_adapter;
#[cfg(windows)]
mod display_job;
pub mod help_cards;
pub mod managed_services;
pub mod model_metadata;
pub mod model_registry_ui;
pub mod plugin_runtime;
pub mod policy_rollout;
mod presets;
pub mod qr_code;
pub mod real_teleop_ui;
pub mod scene_editor;
pub mod scene_thumbnail;
pub mod stable_id;
mod style;
pub mod task_lifecycle;
pub mod unified_orchestration;
mod viewport;
pub mod web_kit;
mod workspace;
use makepad_widgets::ScriptVm;
pub use style::{
    append_web_child, clear_web_children, compact_display_path, make_web_inspector_header,
    make_web_kv_row, make_web_subcard, make_web_surface_card, set_button_enabled, set_chip_tone,
    set_disclosure_open, truncate_display_units,
};
pub use web_kit::{
    current_host_sub_nav_for, make_kpi_card, make_mono_chip, make_outline_tag, make_web_hairline,
    publish_host_sub_nav, push_sidebar_sub_nav_command, rebuild_web_grid,
    take_sidebar_sub_nav_commands_for, HostSubNavSnapshot, SidebarSubNavCommand,
};
pub use workspace::{open_training_capture, select_robot_scene, Lab, RoboticsPanel};

pub use plugin_runtime::HostRearmTicket;

/// Unified operator-authorized host E-STOP rearm gate shared across workspaces and plugins.
/// Caller passes the `host_estop_epoch()` observed by the UI to preserve ABA safety through
/// backend confirmation.
pub fn request_authorized_host_rearm(expected_epoch: u64) -> Result<bool, String> {
    plugin_runtime::PluginRuntimeHandle::shared_live().request_authorized_host_rearm(expected_epoch)
}

/// Request host E-STOP rearm and return a per-request completion ticket when queued on the
/// active orchestration worker (`Ok(Some(ticket))`), or `Ok(None)` when cleared immediately.
pub fn request_tracked_host_rearm(expected_epoch: u64) -> Result<Option<HostRearmTicket>, String> {
    plugin_runtime::PluginRuntimeHandle::shared_live().request_tracked_host_rearm(expected_epoch)
}

/// Latest completed backend rearm sequence number and optional `[ERROR_CODE] message` failure,
/// read directly from the worker's published snapshot so callers stay fresh even when
/// `RoboticsPanel` is not the active tab.
pub fn host_rearm_outcome() -> (u64, Option<String>) {
    plugin_runtime::PluginRuntimeHandle::shared_live().host_rearm_outcome()
}

pub fn register(vm: &mut ScriptVm) {
    style::script_mod(vm);
    web_kit::script_mod(vm);
    anim_timeline::script_mod(vm);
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

/// Idempotent renderer + plugin-runtime shutdown; host calls plugin `on_shutdown()`
/// and `RoboticsPage` also triggers this on `Event::Shutdown` / `Event::WindowClosed`.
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
