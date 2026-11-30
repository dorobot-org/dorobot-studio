use dorobot_flex::api::{mock::MockBackend, Backend, Intent};
use dorobot_plugin_control::screen::HardwareScreenWidgetRefExt;
use dorobot_studio_plugin::*;

fn setup() -> (Cx, PluginRegistry) {
    let mut cx = Cx::new(Box::new(|_, _| {}));
    cx.init_cx_os();
    let registry = dorobot_flex::plugins::builtin_plugins();
    cx.with_vm(|vm| {
        dorobot_studio_core::register_ui(vm);
        registry.register_widgets(vm);
        assert!(vm.take_errors().is_empty());
    });
    (cx, registry)
}

#[test]
fn collection_factory_creates_independent_real_views_and_routes_record_stop_save() {
    let (mut cx, registry) = setup();
    let mut first = cx
        .with_vm(|vm| registry.create_instance("page_record", vm))
        .unwrap();
    let second = cx
        .with_vm(|vm| registry.create_instance("page_record", vm))
        .unwrap();
    assert_ne!(first.root().widget_uid(), second.root().widget_uid());
    let mut backend = MockBackend::new();
    backend.dispatch(Intent::DiscardLast);
    if backend.record().recording {
        backend.dispatch(Intent::RecordStop);
        backend.dispatch(Intent::DiscardLast);
    }
    for (path, recording, saved_delta) in [
        (ids!(transport.btn_record) as &[LiveId], true, 0),
        (ids!(transport.btn_record), false, 0),
        (ids!(transport.btn_save), false, 1),
    ] {
        let previous = backend.record().saved;
        let button = first.root().button(&mut cx, path);
        assert!(!button.is_empty());
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                button.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(first.handle_actions(&mut cx, &actions, &mut backend));
        assert_eq!(backend.record().recording, recording);
        assert_eq!(backend.record().saved, previous + saved_delta);
    }
}

#[test]
fn collection_cannot_be_disabled_with_unsaved_take() {
    let mut registry = dorobot_flex::plugins::builtin_plugins();
    let mut backend = MockBackend::new();
    backend.dispatch(Intent::RecordStart);
    assert!(registry
        .set_enabled("dorobot.collection", false, &backend)
        .is_err());
    backend.dispatch(Intent::RecordStop);
    assert!(registry
        .set_enabled("dorobot.collection", false, &backend)
        .is_err());
    backend.dispatch(Intent::SaveEpisode);
    registry
        .set_enabled("dorobot.collection", false, &backend)
        .unwrap();
    assert!(!registry.enabled("dorobot.collection"));
    assert!(registry.enabled("dorobot.control"));
}

#[test]
fn control_factory_preserves_the_hardware_wizard_action() {
    let (mut cx, registry) = setup();
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("page_hardware", vm))
        .unwrap();
    let mut backend = MockBackend::new();
    let before = backend
        .hardware()
        .steps
        .iter()
        .position(|s| s.state == dorobot_flex::api::StepState::Active)
        .unwrap();
    let button = panel.root().button(
        &mut cx,
        ids!(content.camera_a_panel.content.calib.actions.btn_continue),
    );
    assert!(!button.is_empty());
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            button.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    assert_eq!(
        backend.hardware().steps[before].state,
        dorobot_flex::api::StepState::Done
    );
}

struct ExtraPlugin;
impl StudioPlugin for ExtraPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "independent.example",
            title: "Example",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "independent_panel",
                title: "Independent panel",
                legacy_screen: None,
            }],
        }
    }
    fn register(&self, _: &mut ScriptVm) {}
    fn create(&self, _: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{width: Fill height: Fill} });
        Ok(Box::new(ExtraPanel {
            root: WidgetRef::script_from_value(vm, value),
        }))
    }
}
struct ExtraPanel {
    root: WidgetRef,
}
impl PluginPanel for ExtraPanel {
    fn root(&self) -> WidgetRef {
        self.root.clone()
    }
    fn sync(&mut self, _: &mut Cx, _: &PanelContext<'_>) {}
    fn handle_actions(&mut self, _: &mut Cx, _: &Actions, _: &mut dyn Backend) -> bool {
        false
    }
}

#[test]
fn independent_panel_mounts_without_a_new_screen_variant_and_reuses_its_instance() {
    let (mut cx, mut registry) = setup();
    registry.register(Box::new(ExtraPlugin)).unwrap();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount(&mut cx, &container).unwrap();
    let first = container.widget(&cx, ids!(independent_panel));
    assert!(!first.is_empty());
    registry.mount(&mut cx, &container).unwrap();
    assert_eq!(
        first.widget_uid(),
        container.widget(&cx, ids!(independent_panel)).widget_uid()
    );
    let backend = MockBackend::new();
    registry.select("independent_panel").unwrap();
    registry.sync(
        &mut cx,
        &PanelContext {
            backend: &backend,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );
    assert!(first.visible());
    assert!(!container.widget(&cx, ids!(page_record)).visible());
    registry
        .set_enabled("independent.example", false, &backend)
        .unwrap();
    registry.sync(
        &mut cx,
        &PanelContext {
            backend: &backend,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );
    assert!(!first.visible());
}

#[test]
fn every_builtin_factory_and_toolbox_has_no_script_errors() {
    let (mut cx, mut registry) = setup();
    for descriptor in registry.descriptors() {
        for panel in descriptor.panels {
            cx.with_vm(|vm| {
                registry.create_instance(panel.id, vm).unwrap();
                let errors = vm.take_errors();
                assert!(errors.is_empty(), "{}: {errors:?}", panel.id);
            });
        }
    }
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let tabs = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_tabs(&mut cx, &tabs).unwrap();
    registry.sync_navigation(&mut cx, dorobot_flex::api::Screen::Hardware);
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
fn toolbox_has_one_entry_per_plugin_instead_of_one_per_panel() {
    let (mut cx, mut registry) = setup();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let children = container.borrow::<View>().unwrap().children.clone();
    assert_eq!(children.len(), 6, "侧栏应按插件分组，不逐个展开面板");
    assert_eq!(children[0].1.text(), "Robot control");
    assert_eq!(children[1].1.text(), "Data collection");
    assert_eq!(children[2].1.text(), "Training & inference");
    assert_eq!(children[3].1.text(), "AISLE Studio");
    assert_eq!(children[4].1.text(), "Run diagnostics");
    assert_eq!(children[5].1.text(), "Component debug");
}

#[test]
fn plugin_tabs_follow_navigation_and_group_entries_restore_the_last_tab() {
    use dorobot_flex::api::Screen;
    let (mut cx, mut registry) = setup();
    let root = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{toolbox := View{} tabs := View{}} });
        WidgetRef::script_from_value(vm, value)
    });
    let toolbox = root.widget(&cx, ids!(toolbox));
    let tabs = root.widget(&cx, ids!(tabs));
    registry.mount_toolbox(&mut cx, &toolbox).unwrap();
    registry.mount_tabs(&mut cx, &tabs).unwrap();
    let setup = root.widget(&cx, ids!(plugin_tab_page_hardware));
    let operate = root.widget(&cx, ids!(plugin_tab_hardware_teleop));
    let record = root.widget(&cx, ids!(plugin_tab_page_record));
    registry.sync_navigation(&mut cx, Screen::Hardware);
    assert!(setup.visible() && operate.visible());
    assert!(!record.visible());
    let operate_click = cx.capture_actions(|cx| {
        cx.widget_action(
            operate.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert_eq!(
        registry
            .tab_selection(&operate_click)
            .unwrap()
            .legacy_screen,
        Some(Screen::Live)
    );
    registry.sync_navigation(&mut cx, Screen::Live);
    registry.sync_navigation(&mut cx, Screen::Record);
    assert!(!setup.visible() && !operate.visible());
    assert!(record.visible());
    assert!(
        registry.tab_selection(&operate_click).is_none(),
        "隐藏标签不能触发跳转"
    );
    let control = root.widget(&cx, &[LiveId::from_str("toolbox_dorobot.control")]);
    let group_click = cx.capture_actions(|cx| {
        cx.widget_action(
            control.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert_eq!(
        registry
            .toolbox_selection(&mut cx, &group_click)
            .unwrap()
            .id,
        "hardware_teleop"
    );
    registry.sync_navigation(&mut cx, Screen::Play);
    assert!(!setup.visible() && !operate.visible() && !record.visible());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn independent_plugin_navigation_survives_theme_reapply_and_blocks_disabled_entries() {
    use dorobot_flex::api::Screen;
    let (mut cx, mut registry) = setup();
    registry.register(Box::new(ExtraPlugin)).unwrap();
    let root = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{toolbox := View{} tabs := View{}} });
        WidgetRef::script_from_value(vm, value)
    });
    let toolbox = root.widget(&cx, ids!(toolbox));
    let tabs = root.widget(&cx, ids!(tabs));
    registry.mount_toolbox(&mut cx, &toolbox).unwrap();
    registry.mount_tabs(&mut cx, &tabs).unwrap();
    registry.select("independent_panel").unwrap();
    registry.sync_navigation(&mut cx, Screen::Play);
    assert_eq!(
        registry.active_plugin(Screen::Play).unwrap().id,
        "independent.example"
    );
    let tab = root.widget(&cx, ids!(plugin_tab_independent_panel));
    assert!(tab.visible());
    registry.reapply(&mut cx);
    toolbox.borrow_mut::<View>().unwrap().children.clear();
    tabs.borrow_mut::<View>().unwrap().children.clear();
    registry.mount_toolbox(&mut cx, &toolbox).unwrap();
    registry.mount_tabs(&mut cx, &tabs).unwrap();
    registry.sync_navigation(&mut cx, Screen::Play);
    assert_eq!(
        root.widget(&cx, ids!(plugin_tab_independent_panel))
            .widget_uid(),
        tab.widget_uid()
    );
    assert!(tab.visible());
    let group = root.widget(&cx, &[LiveId::from_str("toolbox_independent.example")]);
    let click = cx.capture_actions(|cx| {
        cx.widget_action(
            group.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert_eq!(
        registry.toolbox_selection(&mut cx, &click).unwrap().id,
        "independent_panel"
    );
    registry
        .set_enabled("independent.example", false, &MockBackend::new())
        .unwrap();
    registry.sync_navigation(&mut cx, Screen::Play);
    assert!(!tab.visible());
    assert!(registry.toolbox_selection(&mut cx, &click).is_none());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn plugin_panel_named_play_cannot_shadow_the_hosts_replay_tab() {
    struct NamedPlay;
    impl StudioPlugin for NamedPlay {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "example.play",
                title: "Example",
                api_version: API_VERSION,
                panels: &[PanelDescriptor {
                    id: "play",
                    title: "Example play",
                    legacy_screen: None,
                }],
            }
        }
        fn register(&self, _: &mut ScriptVm) {}
        fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
            ExtraPlugin.create(panel, vm)
        }
    }
    let (mut cx, mut registry) = setup();
    registry.register(Box::new(NamedPlay)).unwrap();
    let root = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{plugin_tabs := View{} data_tabs := View{tab_play := mod.widgets.ux.WorkspaceTab{text: "Replay"}}}
        });
        WidgetRef::script_from_value(vm, value)
    });
    let tabs = root.widget(&cx, ids!(plugin_tabs));
    registry.mount_tabs(&mut cx, &tabs).unwrap();
    let replay = root.widget(&cx, ids!(data_tabs.tab_play));
    assert_eq!(
        root.widget(&cx, ids!(tab_play)).widget_uid(),
        replay.widget_uid()
    );
}

#[test]
fn toolbox_controls_cannot_shadow_panel_paths() {
    let (mut cx, mut registry) = setup();
    let root = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{ toolbox := View{} pages := View{} } });
        WidgetRef::script_from_value(vm, value)
    });
    let toolbox = root.widget(&cx, ids!(toolbox));
    let pages = root.widget(&cx, ids!(pages));
    registry.mount_toolbox(&mut cx, &toolbox).unwrap();
    registry.mount(&mut cx, &pages).unwrap();
    assert!(root
        .widget(&cx, ids!(page_hardware))
        .borrow::<dorobot_plugin_control::screen::HardwareScreen>()
        .is_some());
    assert!(root
        .widget(&cx, ids!(page_record))
        .borrow::<dorobot_plugin_collection::screen::RecordScreen>()
        .is_some());
}

#[test]
fn remount_after_container_reapply_restores_the_same_panel_instances() {
    let (mut cx, mut registry) = setup();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount(&mut cx, &container).unwrap();
    let original = container.widget(&cx, ids!(page_record));
    container.borrow_mut::<View>().unwrap().children.clear();
    cx.widget_tree_mark_dirty(container.widget_uid());
    registry.mount(&mut cx, &container).unwrap();
    assert_eq!(
        container.widget(&cx, ids!(page_record)).widget_uid(),
        original.widget_uid()
    );
}

#[test]
fn disconnected_operate_panel_respects_the_hosts_setup_gate() {
    let (mut cx, registry) = setup();
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("hardware_teleop", vm))
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let mut backend = dorobot_flex::api::files::FileBackend::new(temp.path().join("root"));
    backend.dispatch(Intent::Navigate(dorobot_flex::api::Screen::Live));
    assert!(backend.playback().live.is_some());
    let context = PanelContext {
        backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    assert_eq!(panel.visible_in(&context), Some(false));
    panel.sync(&mut cx, &context);
}

#[test]
fn hardware_model_switch_returns_before_parsing_and_only_displays_the_latest_choice() {
    let (mut cx, registry) = setup();
    let panel = cx
        .with_vm(|vm| registry.create_instance("page_hardware", vm))
        .unwrap();
    let root = panel.root();
    let stage = root.widget(&cx, ids!(content.robot_panel.content.mirror.viewport));
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["first", "latest"] {
        std::fs::write(dir.join(format!("{name}.urdf")), format!(
            "<robot name=\"{name}\"><link name=\"base\"/><link name=\"arm\"><visual><geometry><box size=\"0.1 0.1 0.1\"/></geometry></visual></link><joint name=\"joint\" type=\"revolute\"><parent link=\"base\"/><child link=\"arm\"/><axis xyz=\"0 0 1\"/><limit lower=\"-1\" upper=\"1\" effort=\"1\" velocity=\"1\"/></joint></robot>"
        )).unwrap();
    }
    let mut state = MockBackend::new().hardware().clone();
    state.robot_urdf = Some((dir.join("first.urdf"), dir.clone()));
    root.as_hardware_screen().sync(&mut cx, &state);
    let status = root.widget(&cx, ids!(content.robot_panel.content.mirror.model_status));
    assert!(!status.is_empty() && status.visible());
    assert!(
        stage
            .borrow::<makepad_urdf_player::robot_view::RobotView>()
            .unwrap()
            .robot()
            .is_none(),
        "界面同步必须先返回，模型解析不能阻塞按钮反馈"
    );
    state.robot_urdf = Some((dir.join("latest.urdf"), dir.clone()));
    state.live_angles = vec![0.7];
    root.as_hardware_screen().sync(&mut cx, &state);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        root.handle_event(&mut cx, &Event::Signal, &mut Scope::empty());
        let ready = stage
            .borrow::<makepad_urdf_player::robot_view::RobotView>()
            .unwrap()
            .robot()
            .map(|r| r.name.clone());
        assert!(
            ready.is_none() || ready.as_deref() == Some("latest"),
            "不应挂载过期模型：{ready:?}"
        );
        if ready.as_deref() == Some("latest") {
            assert_eq!(
                stage
                    .borrow::<makepad_urdf_player::robot_view::RobotView>()
                    .unwrap()
                    .joint_angles(),
                [0.7]
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "最新模型未完成后台加载：{ready:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

fn check_submenu_model_loading(panel_id: &str) {
    use dorobot_flex::ui::play::PlayScreenWidgetRefExt;
    use dorobot_plugin_collection::screen::RecordScreenWidgetRefExt;
    let (mut cx, registry) = setup();
    let panel = cx
        .with_vm(|vm| registry.create_instance(panel_id, vm))
        .unwrap();
    let root = panel.root();
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("model.urdf");
    std::fs::write(
        &path,
        "<robot name=\"submenu\"><link name=\"base\"/><link name=\"arm\"><visual><geometry><box size=\"0.1 0.1 0.1\"/></geometry></visual></link><joint name=\"joint\" type=\"revolute\"><parent link=\"base\"/><child link=\"arm\"/><axis xyz=\"0 0 1\"/><limit lower=\"-1\" upper=\"1\" effort=\"1\" velocity=\"1\"/></joint></robot>",
    )
    .unwrap();
    let model = Some((path.clone(), path.parent().unwrap().to_path_buf()));
    let backend = MockBackend::new();
    let stage = if panel_id == "page_record" {
        let mut state = backend.record().clone();
        state.robot_urdf = model;
        state.last_take = None;
        state.pose = vec![0.4];
        root.as_record_screen().sync(&mut cx, &state);
        root.widget(&cx, ids!(body.right.view3d.v3_body.robot_view))
    } else {
        let mut state = backend.playback().clone();
        state.robot_urdf = model;
        use dorobot_flex::api::scene::{BasePose, SceneFrame, SceneReplay};
        state.current_time = 0.0;
        state.stats.frames = 1;
        state.state_names = vec!["joint".into()];
        state.joint_frames = vec![vec![0.4]];
        state.scene = Some(SceneReplay {
            version: 2,
            objects: Vec::new(),
            frames: vec![SceneFrame {
                timestamp: 0.,
                sim_time_ns: 0,
                transforms: Vec::new(),
                base_pose: Some(BasePose {
                    position: [1., 2., 0.],
                    quat_xyzw: [0., 0., 0., 1.],
                }),
            }],
        });
        state.video_paths.clear();
        root.as_play_screen().sync(&mut cx, &state);
        root.widget(&cx, ids!(stage_3d))
    };
    assert!(
        stage
            .borrow::<makepad_urdf_player::robot_view::RobotView>()
            .unwrap()
            .robot()
            .is_none(),
        "{panel_id} 的首次同步不应阻塞解析模型"
    );
    assert!(!stage.visible(), "后台加载时应显示占位提示");
    let camera_before = stage
        .borrow::<makepad_urdf_player::robot_view::RobotView>()
        .unwrap()
        .camera_target();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        root.handle_event(&mut cx, &Event::Signal, &mut Scope::empty());
        if stage
            .borrow::<makepad_urdf_player::robot_view::RobotView>()
            .unwrap()
            .robot()
            .is_some()
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let viewer = stage
        .borrow::<makepad_urdf_player::robot_view::RobotView>()
        .unwrap();
    assert_eq!(viewer.joint_angles(), [0.4], "模型首帧应立即使用当前姿态");
    if panel_id != "page_record" {
        assert_eq!(
            viewer.camera_target(),
            camera_before,
            "异步加载不能重置场景相机"
        );
        assert_eq!(
            &viewer.robot().unwrap().base_pose.to_cols_array()[12..15],
            &[1., 2., 0.]
        );
    }
    drop(viewer);
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn collection_submenu_loads_models_without_blocking_its_first_sync() {
    check_submenu_model_loading("page_record");
}

#[test]
fn operate_and_replay_submenu_loads_models_without_blocking_its_first_sync() {
    check_submenu_model_loading("hardware_teleop");
}

#[test]
fn live_mirror_registers_without_replacing_operate() {
    let (mut cx, registry) = setup();
    assert!(cx
        .with_vm(|vm| registry.create_instance("hardware_teleop", vm))
        .is_ok());
    let mirror = cx
        .with_vm(|vm| registry.create_instance("hardware_live_mirror", vm))
        .unwrap();
    assert!(!mirror.root().button(&mut cx, ids!(next_source)).is_empty());
}

#[test]
fn one_policy_plugin_contains_training_and_rollout_with_native_actions() {
    let (mut cx, registry) = setup();
    let plugins = registry.descriptors();
    let policy = plugins
        .iter()
        .find(|descriptor| descriptor.id == "dorobot.policy")
        .expect("policy toolbox is registered");
    let tabs: Vec<_> = policy.panels.iter().map(|panel| panel.id).collect();
    assert_eq!(tabs, ["nexus_train", "nexus_rollout"]);
    for (id, action) in [
        ("nexus_train", ids!(train) as &[LiveId]),
        ("nexus_rollout", ids!(run)),
    ] {
        let panel = cx.with_vm(|vm| registry.create_instance(id, vm)).unwrap();
        assert!(!panel.root().button(&mut cx, action).is_empty());
    }
}

#[test]
#[cfg(unix)]
fn dora_cli_panel_syncs_empty_state_without_script_errors() {
    use std::os::unix::fs::PermissionsExt;

    // A fake CLI keeps this test offline: --version succeeds, `dora list`
    // behaves like a coordinator that is not running. The path is injected
    // into the panel, so no other test observes a process-wide env change.
    let temp = tempfile::tempdir().unwrap();
    let binary = temp.path().join("fake-dora");
    std::fs::write(
        &binary,
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'dora-cli 9.9.9-test'; exit 0;;\n  list) printf '[ERROR]\\ncannot connect to coordinator 127.0.0.1:6013\\n' >&2; exit 1;;\n  *) exit 0;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (mut cx, _registry) = setup();
    let plugin = dorobot_plugin_dora_cli::DoraCliPlugin;
    let mut panel = cx
        .with_vm(|vm| plugin.create_with_binary("page_dora_cli", vm, binary.clone()))
        .unwrap();
    assert!(!panel.root().is_empty());
    let backend = MockBackend::new();
    let context = PanelContext {
        backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    // The first sync only starts background commands; poll until the list
    // result is applied and the banner renders.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut coordinator = String::new();
    while std::time::Instant::now() < deadline {
        panel.sync(&mut cx, &context);
        coordinator = panel.root().label(&mut cx, ids!(coord_meta)).text();
        if coordinator.contains("not reachable") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        coordinator.contains("not reachable"),
        "coordinator banner was {coordinator:?}"
    );
    assert!(
        coordinator.contains("cannot connect to coordinator 127.0.0.1:6013"),
        "the real reason must survive the `[ERROR]` tag: {coordinator:?}"
    );
    let cli_meta = panel.root().label(&mut cx, ids!(cli_meta)).text();
    assert!(cli_meta.contains("9.9.9-test"), "cli meta was {cli_meta:?}");
    assert!(
        cli_meta.contains(&binary.display().to_string()),
        "cli meta was {cli_meta:?}"
    );
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
#[cfg(unix)]
fn dora_cli_panel_does_not_block_sync_on_a_slow_cli() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let binary = temp.path().join("slow-dora");
    // `--version` sleeps for a second; `list` then fails fast. The old
    // synchronous implementation froze the first frame for the whole second.
    std::fs::write(
        &binary,
        "#!/bin/sh\ncase \"$1\" in\n  --version) sleep 1; echo 'dora-cli slow-test'; exit 0;;\n  list) exit 1;;\n  *) exit 0;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (mut cx, _registry) = setup();
    let plugin = dorobot_plugin_dora_cli::DoraCliPlugin;
    let mut panel = cx
        .with_vm(|vm| plugin.create_with_binary("page_dora_cli", vm, binary))
        .unwrap();
    let backend = MockBackend::new();
    let context = PanelContext {
        backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    let started = std::time::Instant::now();
    panel.sync(&mut cx, &context);
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "first sync blocked for {elapsed:?}"
    );

    // Let the background worker finish so the test does not leave a child
    // process behind.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        panel.sync(&mut cx, &context);
        let meta = panel.root().label(&mut cx, ids!(cli_meta)).text();
        if meta.contains("slow-test") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let meta = panel.root().label(&mut cx, ids!(cli_meta)).text();
    assert!(meta.contains("slow-test"), "cli meta was {meta:?}");
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
#[cfg(unix)]
fn dora_cli_panel_pages_past_eight_topics_and_selects_by_id() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let binary = temp.path().join("paged-dora");
    // Real table shape: tabwriter renders the columns as 2+ spaces; the topic
    // id is node/name, not the first column. Ten rows force the second page.
    let mut topics = String::from("Node    Name     Subscribers\n");
    for index in 0..10 {
        topics.push_str(&format!("node{index}  out{index}  node{index}/sink\n"));
    }
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'dora-cli 9.9.9-test'; exit 0;;\n  list) echo 'UUID Name Status'; exit 0;;\n  topic) printf '%s' '{}'; exit 0;;\n  node) printf 'NODE     STATUS\\nnode0    Running\\n'; exit 0;;\n  *) exit 0;;\nesac\n",
        topics.replace('\'', "'\\''")
    );
    std::fs::write(&binary, script).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (mut cx, _registry) = setup();
    let plugin = dorobot_plugin_dora_cli::DoraCliPlugin;
    let mut panel = cx
        .with_vm(|vm| plugin.create_with_binary("page_dora_cli", vm, binary))
        .unwrap();
    let backend = MockBackend::new();
    let context = PanelContext {
        backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut status = String::new();
    while std::time::Instant::now() < deadline {
        panel.sync(&mut cx, &context);
        status = panel.root().label(&mut cx, ids!(topic_status)).text();
        if status.contains("10 topic(s)") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        status.contains("10 topic(s)"),
        "topic status was {status:?}"
    );
    assert!(
        status.contains("page 1/2"),
        "page indicator missing: {status:?}"
    );
    let first = panel.root().button(&mut cx, ids!(topic_0)).text();
    assert!(first.contains("node0/out0"), "first slot was {first:?}");

    let next = panel.root().button(&mut cx, ids!(topic_next));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            next.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut MockBackend::new()));
    panel.sync(&mut cx, &context);
    let first = panel.root().button(&mut cx, ids!(topic_0)).text();
    assert!(first.contains("node8/out8"), "page 2 slot was {first:?}");
    let page = panel.root().label(&mut cx, ids!(topic_page_label)).text();
    assert_eq!(page, "2/2");

    let slot = panel.root().button(&mut cx, ids!(topic_0));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            slot.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut MockBackend::new()));
    panel.sync(&mut cx, &context);
    let notice = panel.root().label(&mut cx, ids!(notice)).text();
    assert!(
        notice.contains("node8/out8"),
        "selection notice was {notice:?}"
    );
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
#[cfg(unix)]
fn dora_cli_panel_disable_stops_a_running_stream() {
    use std::os::unix::fs::PermissionsExt;

    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    let temp = tempfile::tempdir().unwrap();
    let pid_file = temp.path().join("echo-pid");
    let binary = temp.path().join("stream-dora");
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'dora-cli 9.9.9-test'; exit 0;;\n  list) echo 'UUID Name Status'; exit 0;;\n  topic)\n    if [ \"$2\" = list ]; then printf 'Node    Name     Subscribers\\narm     out\\n'; exit 0; fi\n    if [ \"$2\" = echo ]; then echo $$ > '{}'; exec sleep 30; fi\n    exit 0;;\n  node) printf 'NODE     STATUS\\narm      Running\\n'; exit 0;;\n  *) exit 0;;\nesac\n",
        pid_file.display()
    );
    std::fs::write(&binary, script).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (mut cx, _registry) = setup();
    let plugin = dorobot_plugin_dora_cli::DoraCliPlugin;
    let mut panel = cx
        .with_vm(|vm| plugin.create_with_binary("page_dora_cli", vm, binary))
        .unwrap();
    let backend = MockBackend::new();
    let context = PanelContext {
        backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        panel.sync(&mut cx, &context);
        let first = panel.root().button(&mut cx, ids!(topic_0)).text();
        if first.contains("arm/out") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let topic = panel.root().button(&mut cx, ids!(topic_0));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            topic.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut MockBackend::new()));
    let echo = panel.root().button(&mut cx, ids!(echo));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            echo.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut MockBackend::new()));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !pid_file.exists() {
        panel.sync(&mut cx, &context);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert!(alive(pid.trim()), "echo child was not started");

    // Hiding the panel calls on_disable; it must stop the stream, not leave
    // `dora topic echo` running in the background.
    panel.on_disable(&mut cx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline && alive(pid.trim()) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!alive(pid.trim()), "echo child survived on_disable");
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
#[cfg(unix)]
fn dora_cli_panel_blocks_streaming_while_recording() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let binary = temp.path().join("guard-dora");
    std::fs::write(
        &binary,
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'dora-cli 9.9.9-test'; exit 0;;\n  list) echo 'UUID Name Status'; exit 0;;\n  *) exit 0;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (mut cx, _registry) = setup();
    let plugin = dorobot_plugin_dora_cli::DoraCliPlugin;
    let mut panel = cx
        .with_vm(|vm| plugin.create_with_binary("page_dora_cli", vm, binary))
        .unwrap();
    let idle = MockBackend::new();
    let context = PanelContext {
        backend: &idle,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    panel.sync(&mut cx, &context);

    let mut recording = MockBackend::new();
    recording.dispatch(Intent::RecordStart);
    let echo = panel.root().button(&mut cx, ids!(echo));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            echo.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut recording));
    panel.sync(
        &mut cx,
        &PanelContext {
            backend: &recording,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );
    let notice = panel.root().label(&mut cx, ids!(notice)).text();
    assert!(
        notice.contains("recording is active"),
        "notice was {notice:?}"
    );
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
#[cfg(unix)]
fn dora_cli_panel_page_switch_stops_a_running_stream() {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    struct InjectedDoraPlugin(PathBuf);
    impl StudioPlugin for InjectedDoraPlugin {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "test.dora-cli",
                title: "Test component debug",
                api_version: API_VERSION,
                panels: &[PanelDescriptor {
                    id: "page_dora_cli",
                    title: "Component debug",
                    legacy_screen: None,
                }],
            }
        }
        fn register(&self, _: &mut ScriptVm) {}
        fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
            dorobot_plugin_dora_cli::DoraCliPlugin.create_with_binary(panel, vm, self.0.clone())
        }
    }

    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    let temp = tempfile::tempdir().unwrap();
    let pid_file = temp.path().join("page-switch-echo-pid");
    let binary = temp.path().join("page-switch-dora");
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  --version) echo 'dora-cli 9.9.9-test'; exit 0;;\n  list) echo 'UUID Name Status'; exit 0;;\n  topic)\n    if [ \"$2\" = list ]; then printf 'Node    Name     Subscribers\\narm     out\\n'; exit 0; fi\n    if [ \"$2\" = echo ]; then echo $$ > '{}'; exec sleep 30; fi\n    exit 0;;\n  node) printf 'NODE     STATUS\\narm      Running\\n'; exit 0;;\n  *) exit 0;;\nesac\n",
        pid_file.display()
    );
    std::fs::write(&binary, script).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();

    // A custom registry keeps the builtin dora-cli plugin out and injects the
    // fake binary without touching the process environment. Collection is
    // registered so there is a second page to switch to.
    let (mut cx, _builtin) = setup();
    let mut registry = PluginRegistry::default();
    registry
        .register(Box::new(dorobot_plugin_collection::CollectionPlugin))
        .unwrap();
    registry
        .register(Box::new(InjectedDoraPlugin(binary)))
        .unwrap();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount(&mut cx, &container).unwrap();
    registry.select("page_dora_cli").unwrap();
    let backend = MockBackend::new();
    let context = PanelContext {
        backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    let dora_root = container.widget(&cx, ids!(page_dora_cli));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        registry.sync(&mut cx, &context);
        let first = dora_root.button(&mut cx, ids!(topic_0)).text();
        if first.contains("arm/out") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let topic = dora_root.button(&mut cx, ids!(topic_0));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            topic.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(registry.handle_actions(&mut cx, &actions, &mut MockBackend::new()));
    let echo = dora_root.button(&mut cx, ids!(echo));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            echo.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(registry.handle_actions(&mut cx, &actions, &mut MockBackend::new()));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline && !pid_file.exists() {
        registry.sync(&mut cx, &context);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert!(alive(pid.trim()), "echo child was not started");

    // Leaving the panel for another page must call on_disable via
    // PluginHost::sync and stop the stream.
    registry.select("page_record").unwrap();
    registry.sync(&mut cx, &context);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline && alive(pid.trim()) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !alive(pid.trim()),
        "echo child survived switching from page_dora_cli to page_record"
    );
}

#[test]
fn diagnostics_panel_syncs_read_only_without_script_errors() {
    let (mut cx, _registry) = setup();
    // Pin an empty temp runs directory: without the override this test would
    // read (and potentially race) the developer's real runs/ directory.
    // `TempDir` removes it on drop, even when an assertion fails.
    let temp = tempfile::tempdir().unwrap();
    let runs_dir = temp.path().to_path_buf();

    let plugin = dorobot_plugin_diagnostics::DiagnosticsPlugin;
    let mut panel = cx
        .with_vm(|vm| plugin.create_with_runs_dir("page_diagnostics", vm, Some(runs_dir.clone())))
        .unwrap();
    assert!(!panel.root().is_empty());
    let backend = MockBackend::new();
    let context = PanelContext {
        backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    // An empty or missing runs directory is the first-launch path: it must
    // render guidance instead of reading files or failing the frame.
    panel.sync(&mut cx, &context);
    let head = panel.root().label(&mut cx, ids!(head_status)).text();
    assert!(head.contains("0 runs"), "head status was {head:?}");
    assert!(
        head.contains(&runs_dir.display().to_string()),
        "head status was {head:?}"
    );
    let log = panel.root().label(&mut cx, ids!(log_view)).text();
    assert!(
        log.contains("No studio-* runs found"),
        "log view was {log:?}"
    );
    assert!(
        log.contains(&runs_dir.display().to_string()),
        "log view was {log:?}"
    );
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
fn diagnostics_blocks_replay_while_a_session_is_active() {
    let (mut cx, _registry) = setup();
    let temp = tempfile::tempdir().unwrap();
    let runs_dir = temp.path().join("runs");
    let run_dir = runs_dir.join("studio-1");
    let dataset = temp.path().join("dataset");
    std::fs::create_dir_all(dataset.join("meta")).unwrap();
    std::fs::write(dataset.join("meta/info.json"), "{}").unwrap();
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(run_dir.join("dora.log"), "").unwrap();
    std::fs::write(
        run_dir.join("recording-status.json"),
        serde_json::json!({
            "phase": "recording",
            "saved": 1,
            "dataset": dataset,
        })
        .to_string(),
    )
    .unwrap();

    let plugin = dorobot_plugin_diagnostics::DiagnosticsPlugin;
    let mut panel = cx
        .with_vm(|vm| plugin.create_with_runs_dir("page_diagnostics", vm, Some(runs_dir)))
        .unwrap();
    let idle = MockBackend::new();
    panel.sync(
        &mut cx,
        &PanelContext {
            backend: &idle,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );

    // A running recording must not replace the library root mid-session.
    let mut recording = MockBackend::new();
    recording.dispatch(Intent::RecordStart);
    let button = panel.root().button(&mut cx, ids!(replay));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            button.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut recording));
    let notice = panel.root().label(&mut cx, ids!(notice)).text();
    assert!(
        notice.contains("Stop the running session before opening replay"),
        "notice was {notice:?}"
    );

    // An idle backend may open the saved dataset.
    let mut idle = MockBackend::new();
    let button = panel.root().button(&mut cx, ids!(replay));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            button.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut idle));
    let notice = panel.root().label(&mut cx, ids!(notice)).text();
    assert!(notice.contains("Opening"), "notice was {notice:?}");
}
