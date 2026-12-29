//! Compile-time SDK plugin. Robot descriptions are separate from learned policy models.
mod panel;
mod physical_tab;
mod preview;
mod sim_runner;
mod style;
use dorobot_studio_plugin::*;
pub use panel::RobotManagerPanel;
pub struct RobotManagerPlugin;
impl StudioPlugin for RobotManagerPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.robot_manager",
            title: "Robot Library",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "robot_manager",
                title: "Robot Library",
                legacy_screen: None,
            }],
        }
    }
    fn register(&self, vm: &mut ScriptVm) {
        style::script_mod(vm);
    }
    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        match panel {
            "robot_manager" => Ok(Box::new(RobotManagerPanel::create(vm))),
            _ => Err(format!("Unknown robot manager panel: {panel}")),
        }
    }
}
