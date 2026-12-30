//! 修改这一处组合清单即可接入另一个独立 Rust 插件包。
use dorobot_studio_plugin::PluginRegistry;
pub fn builtin_plugins() -> PluginRegistry {
    let mut registry = PluginRegistry::default();
    registry
        .register(Box::new(dorobot_plugin_robot_manager::RobotManagerPlugin))
        .expect("Robot manager plugin registration");
    registry
        .register(Box::new(dorobot_plugin_control::ControlPlugin))
        .expect("控制插件注册失败");
    registry
        .register(Box::new(dorobot_plugin_collection::CollectionPlugin))
        .expect("采集插件注册失败");
    registry
        .register(Box::new(dorobot_plugin_orchestration::OrchestrationPlugin))
        .expect("Orchestration plugin registration failed");
    registry
        .register(Box::new(dorobot_plugin_policy::PolicyPlugin))
        .expect("训练与推理插件注册失败");
    registry.register(Box::new(dorobot_plugin_aisle::AislePlugin)).expect("AISLE plugin registration");
    registry
        .register(Box::new(dorobot_plugin_dviz::DvizPlugin))
        .expect("3D 可视化插件注册失败");
    registry
        .register(Box::new(dorobot_plugin_slam_nav_console::SlamNavConsolePlugin))
        .expect("SLAM Nav Console registration failed");
    registry.register(Box::new(dorobot_plugin_training_lab::TrainingLabPlugin)).expect("Training plugin registration");
    registry.register(Box::new(dorobot_plugin_assembly_lab::AssemblyLabPlugin)).expect("Assembly plugin registration");
    registry
        .register(Box::new(dorobot_plugin_diagnostics::DiagnosticsPlugin))
        .expect("run diagnostics plugin registration");
    registry
        .register(Box::new(dorobot_plugin_node_status::NodeStatusPlugin))
        .expect("节点状态插件注册失败");
    registry
        .register(Box::new(dorobot_plugin_dora_cli::DoraCliPlugin))
        .expect("dora-cli debug plugin registration");
    registry
}
