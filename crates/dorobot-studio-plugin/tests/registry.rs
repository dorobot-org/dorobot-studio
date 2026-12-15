use dorobot_studio_plugin::*;

struct Example;
impl StudioPlugin for Example {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "example",
            title: "Example",
            api_version: 1,
            panels: &[PanelDescriptor {
                id: "example.panel",
                title: "Example panel",
                legacy_screen: None,
            }],
        }
    }
    fn register(&self, _: &mut ScriptVm) {}
    fn create(&self, _: &str, _: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        Err("没有界面工厂".into())
    }
}

#[test]
fn duplicate_plugin_does_not_replace_the_registered_factory() {
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(Example)).unwrap();
    assert!(registry.register(Box::new(Example)).is_err());
    assert_eq!(registry.descriptors().len(), 1);
    assert_eq!(registry.panel_owner("example.panel"), Some("example"));
}

#[test]
fn unknown_panel_cannot_be_selected() {
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(Example)).unwrap();
    assert!(registry.select("missing.panel").is_err());
    registry.select("example.panel").unwrap();
    assert_eq!(registry.selected(), Some("example.panel"));
}

#[test]
fn disabled_plugin_cannot_be_opened_and_can_be_reenabled() {
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(Example)).unwrap();
    let backend = dorobot_studio_core::api::mock::MockBackend::new();
    registry.set_enabled("example", false, &backend).unwrap();
    assert!(registry.select("example.panel").is_err());
    registry.set_enabled("example", true, &backend).unwrap();
    registry.select("example.panel").unwrap();
}

struct Other;
impl StudioPlugin for Other {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "other",
            title: "Other",
            api_version: 1,
            panels: &[PanelDescriptor {
                id: "example.panel",
                title: "Collision",
                legacy_screen: None,
            }],
        }
    }
    fn register(&self, _: &mut ScriptVm) {}
    fn create(&self, _: &str, _: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        unreachable!()
    }
}
#[test]
fn panel_id_collision_is_rejected_without_partial_registration() {
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(Example)).unwrap();
    assert!(registry.register(Box::new(Other)).is_err());
    assert_eq!(registry.descriptors().len(), 1);
    assert_eq!(registry.panel_owner("example.panel"), Some("example"));
}

/// 契约兼容：`Example` 上面的写法就是第三方插件的历史写法——只实现
/// `descriptor`/`register`/`create`，`PluginDescriptor` 字面量里没有额外字段。
/// 它必须照旧出现在侧栏里，一行代码都不用改。
#[test]
fn old_style_plugin_still_gets_a_toolbox_entry() {
    let mut cx = Cx::new(Box::new(|_, _| {}));
    cx.init_cx_os();
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(Example)).unwrap();
    cx.with_vm(|vm| dorobot_studio_core::register_ui(vm));
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let children = container.borrow::<View>().unwrap().children.clone();
    assert_eq!(children.len(), 1, "默认仍进侧栏");
    assert_eq!(children[0].1.text(), "Example");
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

/// 新开关只关侧栏按钮，不动插件本身：面板仍能创建、仍能被选中。
#[test]
fn show_in_toolbox_false_hides_only_the_button() {
    struct Quiet;
    impl StudioPlugin for Quiet {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "quiet",
                title: "Quiet",
                api_version: 1,
                panels: &[PanelDescriptor {
                    id: "quiet.panel",
                    title: "Quiet panel",
                    legacy_screen: None,
                }],
            }
        }
        fn register(&self, _: &mut ScriptVm) {}
        fn create(&self, _: &str, _: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
            Err("没有界面工厂".into())
        }
        fn show_in_toolbox(&self) -> bool {
            false
        }
    }
    let mut cx = Cx::new(Box::new(|_, _| {}));
    cx.init_cx_os();
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(Quiet)).unwrap();
    cx.with_vm(|vm| dorobot_studio_core::register_ui(vm));
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    assert!(container.borrow::<View>().unwrap().children.is_empty());
    // 面板与驱动方法都还在：这正是「入口变了、能力没变」。
    assert_eq!(registry.panel_owner("quiet.panel"), Some("quiet"));
    registry.select("quiet.panel").unwrap();
    assert_eq!(registry.selected(), Some("quiet.panel"));
}
