//! Training UI. Jobs and versioned resources belong to the Studio robotics service.
use dorobot_robotics_ui::{Lab, RoboticsPanel};
use dorobot_studio_plugin::*;

pub struct TrainingLabPlugin;
impl StudioPlugin for TrainingLabPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.training_lab",
            title: "Training",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "robotics_training_lab",
                title: "Training",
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
            "robotics_training_lab" => Ok(Box::new(RoboticsPanel::create(vm, Lab::Training))),
            _ => Err(format!("Unknown training lab panel: {panel}")),
        }
    }
}

/// Top-level Scenes plugin (`Lab::Scene`) reusing `dorobot_robotics_ui` with zero extra crates.
pub struct SceneLabPlugin;
impl StudioPlugin for SceneLabPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.scene_lab",
            title: "Scenes",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "robotics_scene_lab",
                title: "Scenes",
                legacy_screen: None,
            }],
        }
    }
    fn register(&self, vm: &mut ScriptVm) {
        dorobot_robotics_ui::register(vm);
    }
    fn on_shutdown(&self) {}
    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        match panel {
            "robotics_scene_lab" => Ok(Box::new(RoboticsPanel::create(vm, Lab::Scene))),
            _ => Err(format!("Unknown scene lab panel: {panel}")),
        }
    }
}
