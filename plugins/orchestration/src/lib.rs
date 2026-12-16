//! Cloud task guidance, G1 control and onboard recorder review.

mod connection;
mod live_preview;
mod live_view;
mod safety;
#[cfg(test)]
mod recorded;
#[cfg(test)]
mod test_robot;

use dorobot_studio_plugin::*;

pub struct OrchestrationPlugin;

const PANEL: PanelDescriptor = PanelDescriptor {
    id: "orchestration",
    title: "任务编排 / Orchestration",
    legacy_screen: None,
};

impl StudioPlugin for OrchestrationPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "dorobot.orchestration",
            title: PANEL.title,
            api_version: API_VERSION,
            panels: &[PANEL],
        }
    }

    fn register(&self, vm: &mut ScriptVm) {
        screen::script_mod(vm);
    }

    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        if panel != PANEL.id {
            return Err(format!("Unknown orchestration panel {panel}"));
        }
        Ok(Box::new(screen::OrchestrationPanel::new(vm)))
    }
}

mod screen;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_and_creates_a_sidebar_panel() {
        let mut registry = PluginRegistry::default();
        registry.register(Box::new(OrchestrationPlugin)).unwrap();
        assert_eq!(
            registry.panel_owner("orchestration"),
            Some("dorobot.orchestration")
        );
        assert!(OrchestrationPlugin.show_in_toolbox());
        assert_eq!(
            OrchestrationPlugin.descriptor().title,
            "任务编排 / Orchestration"
        );

        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            registry.register_widgets(vm);
            let panel = registry.create_instance("orchestration", vm).unwrap();
            assert!(!panel.root().is_empty());
            assert!(vm.take_errors().is_empty());
        });
    }
}
