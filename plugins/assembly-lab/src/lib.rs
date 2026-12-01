//! Assembly UI. Definitions, resources and invocations remain distinct.
use dorobot_robotics_ui::{Lab, RoboticsPanel};
use dorobot_studio_plugin::*;

pub struct AssemblyLabPlugin;
impl StudioPlugin for AssemblyLabPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.assembly_lab",
            title: "装配 / Assembly",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "robotics_assembly_lab",
                title: "Assembly / 装配",
                legacy_screen: None,
            }],
        }
    }
    fn register(&self, vm: &mut ScriptVm) {
        dorobot_robotics_ui::register(vm);
    }
    fn on_shutdown(&self) {
        dorobot_robotics_ui::shutdown();
    }
    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        match panel {
            "robotics_assembly_lab" => Ok(Box::new(RoboticsPanel::create(vm, Lab::Assembly))),
            _ => Err(format!("Unknown assembly lab panel: {panel}")),
        }
    }
}
