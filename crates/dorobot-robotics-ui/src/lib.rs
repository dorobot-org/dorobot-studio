//! Shared, page-scoped robotics workspaces. The service is the sole resource authority.
mod cameras;
mod display_adapter;
#[cfg(windows)]
mod display_job;
mod model_metadata;
mod presets;
mod style;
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

/// Idempotent renderer shutdown; the Studio service separately owns robot workers.
pub fn shutdown() {
    display_adapter::shutdown();
}
