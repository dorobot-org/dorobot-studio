use dorobot_flex::api::{mock::MockBackend, Backend, Intent};
use dorobot_plugin_control::screen::HardwareScreenWidgetRefExt;
use dorobot_studio_plugin::*;

fn is_isolated_child_invocation(test_name: &str) -> bool {
    const ISOLATED_ARG_PREFIX: &str = "__dorobot_flex_isolated_v1__=";
    let expected_skip = std::ffi::OsString::from(format!("{ISOLATED_ARG_PREFIX}{test_name}"));
    let expected_name = std::ffi::OsStr::new(test_name);
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let has_exact = args
        .windows(2)
        .any(|w| w[0] == std::ffi::OsStr::new("--exact") && w[1] == expected_name);
    let has_skip = args
        .windows(2)
        .any(|w| w[0] == std::ffi::OsStr::new("--skip") && w[1] == expected_skip);
    has_exact && has_skip
}

fn run_with_isolated_state_dir(test_name: &str, body: impl FnOnce()) {
    use std::io::Write;
    const ISOLATED_ARG_PREFIX: &str = "__dorobot_flex_isolated_v1__=";
    const READY_MARKER_NAME: &str = "isolated.ready";
    if is_isolated_child_invocation(test_name) {
        let state_dir = std::path::PathBuf::from(
            std::env::var_os("DOROBOT_STUDIO_STATE_DIR")
                .expect("isolated child missing DOROBOT_STUDIO_STATE_DIR"),
        );
        assert!(
            state_dir.is_dir(),
            "isolated child DOROBOT_STUDIO_STATE_DIR is not an existing directory: {}",
            state_dir.display()
        );
        let parent_dir = state_dir.parent().expect("isolated state dir parent");
        let ready = parent_dir.join(READY_MARKER_NAME);
        let ready_text = std::fs::read_to_string(&ready)
            .unwrap_or_else(|e| panic!("isolated child missing ready marker {}: {e}", ready.display()));
        assert_eq!(
            ready_text, test_name,
            "isolated child ready marker mismatch for {test_name}"
        );
        body();
        let marker = parent_dir.join("ran.marker");
        let mut f = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&marker)
            .expect("create isolated test execution marker");
        f.write_all(test_name.as_bytes())
            .expect("write isolated test execution marker");
        return;
    }
    let tmp = tempfile::tempdir().expect("isolated DOROBOT_STUDIO_STATE_DIR tempdir");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&state_dir).expect("create isolated state dir");
    let ready = tmp.path().join(READY_MARKER_NAME);
    {
        let mut rf = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&ready)
            .expect("create isolated ready marker");
        rf.write_all(test_name.as_bytes())
            .expect("write isolated ready marker");
    }
    let marker = tmp.path().join("ran.marker");
    let skip_arg = format!("{ISOLATED_ARG_PREFIX}{test_name}");
    let exe = std::env::current_exe().expect("current_exe");
    let status = std::process::Command::new(exe)
        .args([
            "--exact",
            test_name,
            "--skip",
            &skip_arg,
            "--nocapture",
            "--test-threads=1",
        ])
        .env_remove("DOROBOT_FLEX_PLUGIN_TEST_ISOLATED")
        .env_remove("DOROBOT_FLEX_BODY_RAN_MARKER")
        .env("DOROBOT_STUDIO_STATE_DIR", &state_dir)
        .status()
        .expect("spawn isolated plugin test");
    assert!(status.success(), "isolated test {test_name} failed: {status}");
    let recorded = std::fs::read_to_string(&marker)
        .unwrap_or_else(|_| panic!("isolated test {test_name} matched 0 tests (missing marker)"));
    assert_eq!(recorded, test_name, "isolated marker mismatch for {test_name}");
}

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
    run_with_isolated_state_dir("independent_panel_mounts_without_a_new_screen_variant_and_reuses_its_instance", || {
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
            language: dorobot_studio_core::i18n::Language::English,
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
            language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );
    assert!(!first.visible());
    });
}

#[test]
fn every_builtin_factory_and_toolbox_has_no_script_errors() {
    run_with_isolated_state_dir("every_builtin_factory_and_toolbox_has_no_script_errors", || {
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
    let labels: Vec<_> = children.iter().map(|(_, child)| child.text()).collect();
    assert_eq!(labels, [
        "Robot Library",
        "Scenes",
        "Training",
        "Assembly",
        "AISLE Studio",
        "Dviz",
        "SLAM Nav",
        "Run diagnostics",
        "Component debug",
    ]);
}

/// D-091：侧栏少一格，能力不能少。
///
/// 只关掉侧栏按钮，插件仍须注册、面板仍须能创建——底部的「详情」正是靠
/// `create("node_status")` 打开缓存详情与离线历史导入。这条测试同时钉住
/// 两件事：工具箱里没有它，注册表里还有它。
#[test]
fn node_status_leaves_the_toolbox_but_keeps_its_panel() {
    let (mut cx, mut registry) = setup();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let children = container.borrow::<View>().unwrap().children.clone();
    assert!(
        !children.iter().any(|(_, w)| w.text() == "Node status"),
        "侧栏不该再有节点状态这一格"
    );
    assert_eq!(registry.panel_owner("node_status"), Some("dorobot.node_status"));
    let instance = cx
        .with_vm(|vm| registry.create_instance("node_status", vm))
        .expect("底部「详情」要能创建这个面板");
    assert!(!instance.root().is_empty());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn policy_leaves_the_toolbox_but_keeps_its_panels() {
    let (mut cx, mut registry) = setup();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let children = container.borrow::<View>().unwrap().children.clone();
    assert!(
        !children.iter().any(|(_, w)| w.text() == "Training & inference"),
        "merged Training & inference entry must be hidden from toolbox"
    );
    for panel in ["nexus_train", "nexus_rollout"] {
        assert_eq!(registry.panel_owner(panel), Some("dorobot.policy"));
        let instance = cx
            .with_vm(|vm| registry.create_instance(panel, vm))
            .expect("policy panel must remain instantiable");
        assert!(!instance.root().is_empty());
    }
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn collection_leaves_the_toolbox_but_keeps_its_panel() {
    let (mut cx, mut registry) = setup();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let children = container.borrow::<View>().unwrap().children.clone();
    assert!(
        !children.iter().any(|(_, w)| w.text() == "Data collection"),
        "merged Data collection entry must be hidden from toolbox"
    );
    assert_eq!(registry.panel_owner("page_record"), Some("dorobot.collection"));
    let instance = cx
        .with_vm(|vm| registry.create_instance("page_record", vm))
        .expect("collection panel must remain instantiable");
    assert!(!instance.root().is_empty());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn control_leaves_the_toolbox_but_keeps_its_panels() {
    let (mut cx, mut registry) = setup();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let children = container.borrow::<View>().unwrap().children.clone();
    assert!(
        !children.iter().any(|(_, w)| w.text() == "Robot control"),
        "merged Robot control entry must be hidden from toolbox"
    );
    for panel in ["page_hardware", "hardware_teleop", "nexus_setup", "hardware_live_mirror"] {
        assert_eq!(registry.panel_owner(panel), Some("dorobot.control"));
        let instance = cx
            .with_vm(|vm| registry.create_instance(panel, vm))
            .expect("control panel must remain instantiable");
        assert!(!instance.root().is_empty());
    }
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn orchestration_leaves_the_toolbox_but_keeps_its_panel() {
    let (mut cx, mut registry) = setup();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let children = container.borrow::<View>().unwrap().children.clone();
    assert!(
        !children.iter().any(|(_, w)| w.text() == "Live teleop capture"),
        "sidebar should no longer show overlapping Live teleop capture entry"
    );
    assert_eq!(registry.panel_owner("orchestration"), Some("dorobot.orchestration"));
    let instance = cx
        .with_vm(|vm| registry.create_instance("orchestration", vm))
        .expect("hidden orchestration panel must remain instantiable");
    assert!(!instance.root().is_empty());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn dviz_panel_is_registered_and_creates_independent_views() {
    let (mut cx, registry) = setup();
    assert_eq!(registry.panel_owner("dviz_view"), Some("dorobot.dviz"));
    let first = cx
        .with_vm(|vm| registry.create_instance("dviz_view", vm))
        .unwrap();
    let second = cx
        .with_vm(|vm| registry.create_instance("dviz_view", vm))
        .unwrap();
    assert_ne!(first.root().widget_uid(), second.root().widget_uid());
}

#[test]
fn slam_nav_console_registers_alongside_dviz() {
    let (mut cx, registry) = setup();
    assert_eq!(registry.panel_owner("dviz_view"), Some("dorobot.dviz"));
    assert_eq!(registry.panel_owner("dviz_nav"), Some("dorobot.dviz"));
    assert_eq!(
        registry.panel_owner("slam_nav_console"),
        Some("dorobot.slam_nav_console"),
    );
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("slam_nav_console", vm))
        .unwrap();
    let independent = cx
        .with_vm(|vm| registry.create_instance("slam_nav_console", vm))
        .unwrap();
    let root = panel.root();
    assert_ne!(root.widget_uid(), independent.root().widget_uid());
    let mapping = root.button(&mut cx, ids!(mapping_tab));
    let navigation = root.button(&mut cx, ids!(navigation_tab));
    assert!(!mapping.is_empty());
    assert!(!navigation.is_empty());
    let replay = root.button(&mut cx, ids!(start_replay));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(replay.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
    });
    let mut backend = MockBackend::new();
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    assert!(root.label(&mut cx, ids!(mapping_summary)).text().contains("map points"));
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            navigation.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    assert!(root.widget(&cx, ids!(navigation_page)).visible());
    assert!(!root.widget(&cx, ids!(mapping_page)).visible());
    assert!(root.widget(&cx, ids!(replay_notice)).visible());
    assert!(!root.widget(&cx, ids!(live_navigation)).visible());
    let e_stop = root.button(&mut cx, ids!(estop));
    let e_stop_actions = cx.capture_actions(|cx| {
        cx.widget_action(e_stop.widget_uid(), ButtonAction::Pressed(KeyModifiers::default()))
    });
    assert!(!panel.handle_actions(&mut cx, &e_stop_actions, &mut backend));
    let live = root.button(&mut cx, ids!(use_live_navigation));
    let live_actions = cx.capture_actions(|cx| {
        cx.widget_action(live.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(panel.handle_actions(&mut cx, &live_actions, &mut backend));
    assert!(root.widget(&cx, ids!(live_navigation)).visible());
    let form = root.widget(&cx, ids!(connection));
    assert!(!form.visible());
    let settings = root.button(&mut cx, ids!(connection_settings));
    assert!(!settings.is_empty());
    let settings_actions = cx.capture_actions(|cx| {
        cx.widget_action(
            settings.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(&mut cx, &settings_actions, &mut backend));
    assert!(form.visible());
    let mode = root.text_input(&mut cx, ids!(nav_mode));
    let applied_mode = mode.text();
    mode.set_text(&mut cx, "invalid-mode");
    let connect = root.button(&mut cx, ids!(nav_connect));
    let invalid_connect = cx.capture_actions(|cx| {
        cx.widget_action(connect.widget_uid(), ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(panel.handle_actions(&mut cx, &invalid_connect, &mut backend));
    assert_eq!(mode.text(), applied_mode);
    let error = root.widget(&cx, ids!(connection_error));
    assert!(error.visible() && error.text().contains("mode"));
    assert!(panel.handle_actions(&mut cx, &settings_actions, &mut backend));
    assert!(!form.visible());
    assert!(!error.visible());
    for light in [1.0, 0.0] {
        dorobot_flex::ui::frame::set_light_mode(light);
        panel.sync(&mut cx, &PanelContext {
            language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        });
    }
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
fn slam_nav_console_exposes_the_complete_sidebar_and_settings() {
    let (mut cx, registry) = setup();
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("slam_nav_console", vm))
        .unwrap();
    let root = panel.root();
    let mut backend = MockBackend::new();
    let click = |cx: &mut Cx, panel: &mut dyn PluginPanel, backend: &mut MockBackend, path| {
        let button = root.button(cx, path);
        assert!(!button.is_empty(), "{path:?}");
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                button.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(panel.handle_actions(cx, &actions, backend), "{path:?}");
    };
    let pages = [
        (ids!(mapping_tab), ids!(mapping_page), "Mapping"),
        (ids!(playback_tab), ids!(playback_page), "Playback"),
        (ids!(maps_tab), ids!(maps_page), "Maps"),
        (ids!(navigation_tab), ids!(navigation_page), "Navigation"),
        (ids!(evaluation_tab), ids!(evaluation_page), "Evaluation"),
        (ids!(monitor_tab), ids!(monitor_page), "Monitor"),
        (ids!(plugins_tab), ids!(plugins_page), "Plugins"),
        (ids!(settings_tab), ids!(settings_page), "Settings"),
    ];
    let sidebar = root.widget(&cx, ids!(sidebar));
    let rail_width = sidebar.borrow::<View>().unwrap().walk.width;
    for (tab, page, text) in pages {
        assert_eq!(root.button(&mut cx, tab).text(), text);
        click(&mut cx, panel.as_mut(), &mut backend, tab);
        panel.sync(&mut cx, &PanelContext {
            language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        });
        for (_, widget, _) in pages {
            assert_eq!(root.widget(&cx, widget).visible(), widget == page, "{widget:?}");
        }
        assert_eq!(sidebar.borrow::<View>().unwrap().walk.width, rail_width);
    }
    assert_eq!(root.label(&cx, ids!(mapping_number)).text(), "01");
    assert_eq!(root.label(&cx, ids!(evaluation_number)).text(), "05");
    let show_numbers = root.check_box(&cx, ids!(show_numbers));
    for show in [false, true] {
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(show_numbers.widget_uid(), CheckBoxAction::Change(show));
        });
        assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
        assert_eq!(root.widget(&cx, ids!(mapping_number)).visible(), show);
        assert_eq!(root.widget(&cx, ids!(evaluation_number)).visible(), show);
    }
    click(&mut cx, panel.as_mut(), &mut backend, ids!(settings_network_tab));
    assert!(root.widget(&cx, ids!(settings_network_section)).visible());
    assert!(!root.widget(&cx, ids!(settings_general_section)).visible());
    click(&mut cx, panel.as_mut(), &mut backend, ids!(settings_back));
    assert!(root.widget(&cx, ids!(plugins_page)).visible());
    assert!(!root.widget(&cx, ids!(settings_page)).visible());
    click(&mut cx, panel.as_mut(), &mut backend, ids!(mapping_tab));
    click(&mut cx, panel.as_mut(), &mut backend, ids!(start_replay));
    click(&mut cx, panel.as_mut(), &mut backend, ids!(settings_tab));
    click(&mut cx, panel.as_mut(), &mut backend, ids!(settings_network_tab));
    click(&mut cx, panel.as_mut(), &mut backend, ids!(settings_open_connection));
    assert!(root.widget(&cx, ids!(navigation_page)).visible());
    assert!(root.widget(&cx, ids!(connection)).visible());
    assert!(root.widget(&cx, ids!(replay_notice)).visible());
    assert!(!root.widget(&cx, ids!(live_navigation)).visible());
    let live_navigation = root.widget(&cx, ids!(live_navigation));
    assert!(live_navigation
        .borrow::<View>()
        .unwrap()
        .children
        .iter()
        .all(|(id, _)| *id != live_id!(connection)));
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

#[test]
fn slam_nav_attaches_ros_without_routing_dviz_commands() {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        time::{Duration, Instant},
    };

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "GET /api/status HTTP/1.1");
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        let body = r#"{"type":"status","stacks":[]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let (mut cx, registry) = setup();
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("slam_nav_console", vm))
        .unwrap();
    let root = panel.root();
    let mut backend = MockBackend::new();
    let click = |cx: &mut Cx, panel: &mut dyn PluginPanel, backend: &mut MockBackend, path| {
        let button = root.button(cx, path);
        assert!(!button.is_empty());
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(
                button.widget_uid(),
                ButtonAction::Clicked(KeyModifiers::default()),
            )
        });
        assert!(panel.handle_actions(cx, &actions, backend));
    };
    click(&mut cx, panel.as_mut(), &mut backend, ids!(settings_tab));
    click(
        &mut cx,
        panel.as_mut(),
        &mut backend,
        ids!(settings_network_tab),
    );
    root.text_input(&mut cx, ids!(nav_address))
        .set_text(&mut cx, &endpoint);
    click(&mut cx, panel.as_mut(), &mut backend, ids!(nav_attach));
    let app = root.widget(&cx, ids!(service_navigation));
    let legacy = root.widget(&cx, ids!(live_navigation));
    let until = Instant::now() + Duration::from_secs(3);
    while !app.visible() && Instant::now() < until {
        panel.sync(
            &mut cx,
            &PanelContext {
                language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            },
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.visible());
    assert!(!legacy.visible());
    server.join().unwrap();
    click(&mut cx, panel.as_mut(), &mut backend, ids!(settings_back));
    click(&mut cx, panel.as_mut(), &mut backend, ids!(navigation_tab));
    let estop = legacy.button(&cx, ids!(estop));
    assert!(!estop.is_empty());
    let pressed = cx.capture_actions(|cx| {
        cx.widget_action(
            estop.widget_uid(),
            ButtonAction::Pressed(KeyModifiers::default()),
        )
    });
    assert!(!panel.handle_actions(&mut cx, &pressed, &mut backend));
}

#[test]
fn dviz_panel_syncs_in_both_themes_without_script_errors() {
    let (mut cx, registry) = setup();
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("dviz_view", vm))
        .unwrap();
    let backend = MockBackend::new();
    for light in [1.0, 0.0] {
        dorobot_flex::ui::frame::set_light_mode(light);
        panel.sync(
            &mut cx,
            &PanelContext {
                language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            },
        );
    }
    let root = panel.root();
    for path in [ids!(connect), ids!(disconnect), ids!(open_viewer)] {
        assert!(!root.button(&mut cx, path).is_empty(), "{path:?}");
    }
    assert_eq!(root.text_input(&mut cx, ids!(mode)).text(), "peer");
    assert_eq!(root.text_input(&mut cx, ids!(endpoint)).text(), "");
    assert_eq!(root.text_input(&mut cx, ids!(prefix)).text(), "dviz");
    let status = root.widget(&mut cx, ids!(status)).text();
    assert!(status.starts_with("Not connected"), "{status}");
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

/// The `light` instance one draw holds, as its shader reads it; NaN when the
/// draw declares no `light`, that is when the theme cannot reach it.
fn light_of(cx: &mut Cx, draw: &DrawVars) -> f32 {
    let mut light = [f32::NAN];
    draw.get_instance(cx, live_id!(light), &mut light);
    light[0]
}

/// Where the theme reached the dviz panel: the `connection` card, the
/// `status` label, the `connect` button and, given an entity, the count label
/// of its row.
fn dviz_theme(cx: &mut Cx, root: &WidgetRef, entity: Option<&str>) -> Vec<(&'static str, f32)> {
    let mut seen = Vec::new();
    let card = root.widget(cx, ids!(connection));
    seen.push((
        "connection card",
        light_of(cx, &card.borrow::<View>().unwrap().draw_bg),
    ));
    let status = root.widget(cx, ids!(status));
    seen.push((
        "status label",
        light_of(cx, &status.borrow::<Label>().unwrap().draw_text),
    ));
    let connect = root.widget(cx, ids!(connect));
    seen.push((
        "connect button",
        light_of(cx, &connect.borrow::<Button>().unwrap().draw_bg),
    ));
    if let Some(entity) = entity {
        let count = root.widget(
            cx,
            &[
                live_id!(entities),
                LiveId::from_str(entity),
                live_id!(count),
            ],
        );
        let count = count
            .borrow::<Label>()
            .unwrap_or_else(|| panic!("no row for {entity}"));
        seen.push(("entity row count", light_of(cx, &count.draw_text)));
    }
    seen
}

fn assert_dviz_theme(cx: &mut Cx, root: &WidgetRef, entity: Option<&str>, light: f64) {
    for (part, value) in dviz_theme(cx, root, entity) {
        assert_eq!(value, light as f32, "{part} at light {light}");
    }
    // The connection fields are the stylesheet's own TextInput, as in P1
    // (white field, dark text, in either theme): a themed field could not be
    // typed into on the desktop. They carry no `light`.
    for path in [ids!(mode), ids!(endpoint), ids!(prefix)] {
        let field = root.widget(cx, path);
        let input = field.borrow::<TextInput>().unwrap();
        let (well, text) = (light_of(cx, &input.draw_bg), light_of(cx, &input.draw_text));
        assert!(well.is_nan() && text.is_nan(), "{path:?} carries light {well} / {text}");
    }
}

#[test]
fn dviz_panel_follows_theme_round_trip() {
    let (mut cx, registry) = setup();
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("dviz_view", vm))
        .unwrap();
    let backend = MockBackend::new();
    // Entities in the panel's (shared) session give it rows, as their first
    // messages would. The second arrives with the switch to light, so the
    // rows are made anew in the same sync that changes the theme.
    let session = dorobot_plugin_dviz::DvizSession::global();
    for (light, arriving) in [
        (0.0, Some("theme/first")),
        (1.0, Some("theme/second")),
        (0.0, None),
    ] {
        if let Some(entity) = arriving {
            session.set_entity_enabled(entity, true);
        }
        dorobot_flex::ui::frame::set_light_mode(light);
        panel.sync(
            &mut cx,
            &PanelContext {
                language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            },
        );
        assert_dviz_theme(&mut cx, &panel.root(), Some("theme/first"), light);
    }
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

/// A theme switch reloads the stylesheet. The host syncs the visible panel at
/// once; the reload (`Event::LiveEdit`, a new `reload_generation`) then
/// replays every panel's source (`PluginRegistry::reapply`), which puts each
/// `light` back to its default, and the host syncs again. The panel must come
/// out of that in the new theme, the List / Graph buttons included.
#[test]
fn dviz_panel_keeps_its_theme_across_the_style_reload() {
    run_with_isolated_state_dir("dviz_panel_keeps_its_theme_across_the_style_reload", || {
    let (mut cx, mut registry) = setup();
    let pages = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount(&mut cx, &pages).unwrap();
    registry.select("dviz_view").unwrap();
    let root = pages.widget(&cx, ids!(dviz_view));
    let backend = MockBackend::new();
    let context = PanelContext {
        language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    for light in [1.0, 0.0, 1.0] {
        dorobot_flex::ui::frame::set_light_mode(light);
        registry.sync(&mut cx, &context);
        cx.reload_generation += 1;
        registry.reapply(&mut cx);
        registry.sync(&mut cx, &context);
        assert_dviz_theme(&mut cx, &root, None, light);
        let list = root.widget(&cx, ids!(node_list));
        let list = list.borrow::<Button>().unwrap();
        let mut on = [f32::NAN];
        list.draw_bg.get_instance(&mut cx, live_id!(on), &mut on);
        assert_eq!(on[0], 1.0, "List shows as selected at light {light}");
        drop(list);
    }
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
    });
}

#[test]
fn nav_panel_registered_and_independent() {
    let (mut cx, registry) = setup();
    let dviz = registry
        .descriptors()
        .into_iter()
        .find(|plugin| plugin.id == "dorobot.dviz")
        .unwrap();
    // The dviz plugin now has two panels: the P1 view and the 2D map.
    let panels: Vec<_> = dviz.panels.iter().map(|p| (p.id, p.title)).collect();
    assert_eq!(
        panels,
        [("dviz_view", "Visualization"), ("dviz_nav", "Navigation")]
    );
    assert!(dviz.panels.iter().all(|p| p.legacy_screen.is_none()));
    assert_eq!(registry.panel_owner("dviz_nav"), Some("dorobot.dviz"));
    let first = cx
        .with_vm(|vm| registry.create_instance("dviz_nav", vm))
        .unwrap();
    let second = cx
        .with_vm(|vm| registry.create_instance("dviz_nav", vm))
        .unwrap();
    assert_ne!(first.root().widget_uid(), second.root().widget_uid());
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
}

/// Where the theme reached the nav panel: the legend card and its label, the
/// heading, the status line, the disclaimer and the two buttons. The map is
/// not themed: its canvas is the same dark grey in both themes, as RViz's.
fn nav_theme(cx: &mut Cx, root: &WidgetRef) -> Vec<(&'static str, f32)> {
    let mut seen = Vec::new();
    let legend = root.widget(cx, ids!(legend));
    seen.push((
        "legend card",
        light_of(cx, &legend.borrow::<View>().unwrap().draw_bg),
    ));
    for (part, path) in [
        ("heading", ids!(heading)),
        ("status line", ids!(status)),
        ("disclaimer", ids!(disclaimer)),
        ("legend label", ids!(legend_label)),
    ] {
        let label = root.widget(cx, path);
        let label = label
            .borrow::<Label>()
            .unwrap_or_else(|| panic!("no label {part}"));
        seen.push((part, light_of(cx, &label.draw_text)));
    }
    for (part, path) in [("fit button", ids!(fit)), ("follow button", ids!(follow))] {
        let button = root.widget(cx, path);
        let button = button.borrow::<Button>().unwrap();
        seen.push((part, light_of(cx, &button.draw_bg)));
        seen.push((part, light_of(cx, &button.draw_text)));
    }
    seen
}

/// Like the dviz view: the theme is on every part after a switch, and again
/// after the style reload that replays the panel's source.
#[test]
fn nav_panel_syncs_in_both_themes() {
    run_with_isolated_state_dir("nav_panel_syncs_in_both_themes", || {
    let (mut cx, mut registry) = setup();
    let pages = cx.with_vm(|vm| {
        let value = script_eval!(vm, { use mod.prelude.widgets.* use mod.widgets.* View{} });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount(&mut cx, &pages).unwrap();
    registry.select("dviz_nav").unwrap();
    let root = pages.widget(&cx, ids!(dviz_nav));
    assert!(!root.is_empty());
    let backend = MockBackend::new();
    let context = PanelContext {
        language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    for light in [1.0, 0.0, 1.0] {
        dorobot_flex::ui::frame::set_light_mode(light);
        registry.sync(&mut cx, &context);
        for (part, value) in nav_theme(&mut cx, &root) {
            assert_eq!(value, light as f32, "{part} at light {light}");
        }
        cx.reload_generation += 1;
        registry.reapply(&mut cx);
        registry.sync(&mut cx, &context);
        for (part, value) in nav_theme(&mut cx, &root) {
            assert_eq!(
                value, light as f32,
                "{part} at light {light} after the reload"
            );
        }
        // The session is not connected: the line says so, and where to connect.
        // The Dviz session is process-wide, so a test running in parallel
        // (the SLAM Nav console's invalid-mode Connect) may have left its
        // last error on it; the line then names that error before the hint.
        let status = root.widget(&cx, ids!(status)).text();
        assert!(
            status.starts_with("Not connected")
                && status.ends_with("Mode and Endpoint on the Visualization tab and press Connect"),
            "{status}"
        );
    }
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });
    });
}

#[test]
fn plugin_tabs_follow_navigation_and_group_entries_restore_the_last_tab() {
    run_with_isolated_state_dir("plugin_tabs_follow_navigation_and_group_entries_restore_the_last_tab", || {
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
    registry.select("dviz_view").unwrap();
    registry.sync_navigation(&mut cx, Screen::Play);
    let dviz_nav = root.widget(&cx, ids!(plugin_tab_dviz_nav));
    let nav_click = cx.capture_actions(|cx| {
        cx.widget_action(
            dviz_nav.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert_eq!(registry.tab_selection(&nav_click).unwrap().id, "dviz_nav");
    registry.select("dviz_nav").unwrap();
    registry.sync_navigation(&mut cx, Screen::Play);
    registry.select("robot_manager").unwrap();
    registry.sync_navigation(&mut cx, Screen::Play);
    let dviz = root.widget(&cx, &[LiveId::from_str("toolbox_dorobot.dviz")]);
    let group_click = cx.capture_actions(|cx| {
        cx.widget_action(
            dviz.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert_eq!(
        registry
            .toolbox_selection(&mut cx, &group_click)
            .unwrap()
            .id,
        "dviz_nav"
    );
    registry.sync_navigation(&mut cx, Screen::Play);
    assert!(!setup.visible() && !operate.visible() && !record.visible());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    });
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
    run_with_isolated_state_dir("toolbox_controls_cannot_shadow_panel_paths", || {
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
    });
}

#[test]
fn remount_after_container_reapply_restores_the_same_panel_instances() {
    run_with_isolated_state_dir("remount_after_container_reapply_restores_the_same_panel_instances", || {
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
    });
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
        language: dorobot_studio_core::i18n::Language::English,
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
fn sidebar_hides_merged_legacy_plugins_and_keeps_primary_and_teammate_entries() {
    let (mut cx, mut registry) = setup();
    let container = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{width:Fill height:Fit flow:Down}
        });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount_toolbox(&mut cx, &container).unwrap();
    let view = container.borrow::<View>().unwrap();
    let mounted_ids: Vec<LiveId> = view.children.iter().map(|(id, _)| *id).collect();
    let labels: Vec<String> = view
        .children
        .iter()
        .map(|(_, w)| w.text())
        .collect();
    assert!(!mounted_ids.is_empty());
    for hidden_label in [
        "Robot control",
        "机器人控制",
        "Data collection",
        "数据采集",
        "Training & inference",
        "训练与推理",
        "Task orchestration",
        "任务编排",
    ] {
        assert!(
            !labels.iter().any(|l| l.contains(hidden_label)),
            "expected {hidden_label} hidden from toolbox, got {labels:?}"
        );
    }
    for visible_label in [
        "Robot Library",
        "Scenes",
        "Training",
        "Assembly",
        "AISLE Studio",
        "Dviz",
        "SLAM Nav",
        "Run diagnostics",
        "Component debug",
    ] {
        assert!(
            labels.iter().any(|l| l == visible_label),
            "expected {visible_label} visible in toolbox, got {labels:?}"
        );
    }
}

/// The panel mounted and drawn as the host does it, headless (no window): the
/// root holding every mounted panel, the panel selected, a pass to draw into.
/// Input goes through `Cx::dispatch_studio_msg`, the platform's own path for
/// a hosted app's mouse and keyboard: the finger bookkeeping before and after
/// each event, the event to the app (here: the root), then the key focus
/// asked for while handling it.
struct Drawn {
    cx: Cx,
    registry: PluginRegistry,
    pages: WidgetRef,
    target: ui_checks::UiCheckTarget,
    time: f64,
}

const DRAWN_SIZE: Vec2d = Vec2d { x: 1200.0, y: 900.0 };

impl Drawn {
    fn new(panel: &str) -> Drawn {
        let slot: std::rc::Rc<std::cell::RefCell<Option<WidgetRef>>> = Default::default();
        let app = slot.clone();
        let mut cx = Cx::new(Box::new(move |cx, event| {
            let root = app.borrow().clone();
            if let Some(root) = root {
                root.handle_event(cx, event, &mut Scope::empty());
            }
        }));
        cx.init_cx_os();
        let mut registry = dorobot_flex::plugins::builtin_plugins();
        cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            registry.register_widgets(vm);
            assert!(vm.take_errors().is_empty());
        });
        let pages = cx.with_vm(|vm| {
            let value = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.* View{width: Fill height: Fill}
            });
            WidgetRef::script_from_value(vm, value)
        });
        registry.mount(&mut cx, &pages).unwrap();
        registry.select(panel).unwrap();
        *slot.borrow_mut() = Some(pages.clone());
        let target = ui_checks::UiCheckTarget::new(&mut cx);
        let mut drawn = Drawn { cx, registry, pages, target, time: 1.0 };
        drawn.frame();
        drawn
    }

    /// One host frame: the visible panel's sync, then a draw.
    fn frame(&mut self) {
        let backend = MockBackend::new();
        let context = PanelContext {
            language: dorobot_studio_core::i18n::Language::English,
            backend: &backend,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        };
        self.registry.sync(&mut self.cx, &context);
        self.target.draw(&mut self.cx, &self.pages, DRAWN_SIZE);
        self.target.draw(&mut self.cx, &self.pages, DRAWN_SIZE);
    }

    fn send(&mut self, msg: studio::StudioToApp) {
        self.cx.dispatch_studio_msg(msg, CxWindowPool::id_zero(), Vec2d::default());
    }

    /// A left click in the middle of `path` (from the panel's root).
    fn click(&mut self, panel: &[LiveId], path: &[LiveId]) {
        let root = self.pages.widget(&self.cx, panel);
        let rect = root.widget(&self.cx, path).area().rect(&self.cx);
        assert!(rect.size.x > 0.0 && rect.size.y > 0.0, "{path:?} not drawn: {rect:?}");
        let at = rect.pos + rect.size / 2.0;
        // Well apart, so no click counts as a double click.
        self.time += 2.0;
        let button_raw_bits = MouseButton::PRIMARY.bits();
        self.send(studio::StudioToApp::MouseDown(studio::RemoteMouseDown {
            button_raw_bits,
            x: at.x,
            y: at.y,
            time: self.time,
            modifiers: Default::default(),
        }));
        self.send(studio::StudioToApp::MouseUp(studio::RemoteMouseUp {
            time: self.time + 0.05,
            button_raw_bits,
            x: at.x,
            y: at.y,
            modifiers: Default::default(),
        }));
    }

    fn type_text(&mut self, text: &str) {
        self.send(studio::StudioToApp::TextInput(TextInputEvent {
            input: text.into(),
            ..Default::default()
        }));
    }

    /// What the host does on `Event::LiveEdit` / `ScriptReapply` (a theme
    /// switch, or the appearance sync at startup): a new reload generation,
    /// every mounted panel's source replayed, the panels mounted again.
    fn style_reload(&mut self) {
        self.cx.reload_generation += 1;
        self.registry.reapply(&mut self.cx);
        self.registry.mount(&mut self.cx, &self.pages).unwrap();
        self.frame();
    }
}

/// The user's desktop check: a click on a connection field, then typing,
/// must change its text, with the host's syncs and draws in between, in both
/// themes, before and after a style reload.
#[test]
fn dviz_connection_fields_take_typed_text() {
    run_with_isolated_state_dir("dviz_connection_fields_take_typed_text", || {
    for (light, reload) in [(0.0, false), (1.0, false), (1.0, true), (0.0, true)] {
        dorobot_flex::ui::frame::set_light_mode(light);
        let mut host = Drawn::new("dviz_view");
        if reload {
            host.style_reload();
        }
        let panel = ids!(dviz_view);
        for (field, typed) in [
            (ids!(endpoint), "tcp/192.168.1.160:7450"),
            (ids!(mode), "x"),
            (ids!(prefix), "y"),
        ] {
            host.click(panel, field);
            host.frame();
            host.type_text(typed);
            host.frame();
            let root = host.pages.widget(&host.cx, panel);
            let text = root.text_input(&mut host.cx, field).text();
            assert!(text.contains(typed), "{field:?} at light {light}, reload {reload}: {text:?}");
        }
        host.cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }
    });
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
        language: dorobot_studio_core::i18n::Language::English,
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
        language: dorobot_studio_core::i18n::Language::English,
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
        language: dorobot_studio_core::i18n::Language::English,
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
        language: dorobot_studio_core::i18n::Language::English,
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
        language: dorobot_studio_core::i18n::Language::English,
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
            language: dorobot_studio_core::i18n::Language::English,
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
        language: dorobot_studio_core::i18n::Language::English,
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
    let pid = loop {
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
                break trimmed.to_string();
            }
        }
        if std::time::Instant::now() >= deadline {
            break std::fs::read_to_string(&pid_file)
                .unwrap_or_default()
                .trim()
                .to_string();
        }
        registry.sync(&mut cx, &context);
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(alive(&pid), "echo child was not started (pid={pid:?})");

    // Leaving the panel for another page must call on_disable via
    // PluginHost::sync and stop the stream.
    registry.select("page_record").unwrap();
    registry.sync(&mut cx, &context);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline && alive(&pid) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !alive(&pid),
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
        language: dorobot_studio_core::i18n::Language::English,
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
            language: dorobot_studio_core::i18n::Language::English,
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

/// 与测试记录仓 `pilot-1`（单独检出）`tests/F-07.2/inputs/` 里的两份板验导出
/// 同形：成功样本全 Running，故障样本的 `f071_sink` 为 Failed 且日志尾部有
/// correlation_id mismatch。这里内联写出而不是读那份记录仓，测试不依赖它是否已检出。
fn write_export(dir: &std::path::Path, mismatch: bool) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("meta.json"),
        if mismatch {
            r#"{"schema":"dorobot-run-record/1","created_at":"2026-11-23T08:29:32+00:00","hostname":"tdpi","coordinator":{"addr":"127.0.0.1","port":"6013"},"flow":"f071_mismatch-20261123T082925Z-984a9f","tail":200,"code":{"sha":"dc186fc435bbdcc74a774a76d3fab27f970fe78a","dirty":false}}"#
        } else {
            r#"{"schema":"dorobot-run-record/1","created_at":"2026-11-23T08:29:18+00:00","hostname":"tdpi","coordinator":{"addr":"127.0.0.1","port":"6013"},"flow":"f071_success-20261123T082911Z-e9000c","tail":200,"code":{"sha":"dc186fc435bbdcc74a774a76d3fab27f970fe78a","dirty":false}}"#
        },
    )
    .unwrap();
    std::fs::write(
        dir.join("summary.json"),
        r#"{"capture_status":"ok","run_outcome":"not_evaluated","run_outcome_note":"the exporter never infers a dataflow pass/fail.","failed_commands":[],"complete":true}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("nodes.txt"),
        if mismatch {
            concat!(
                r#"{"node":"f071_echo","status":"Running","pid":"229277","cpu":"0.0%","memory":"136 MB","restarts":"0"}"#, "\n",
                r#"{"node":"f071_sink","status":"Failed","pid":"0","cpu":"0.0%","memory":"0 MB","restarts":"0"}"#, "\n",
                r#"{"node":"f071_source","status":"Running","pid":"229280","cpu":"1.5%","memory":"135 MB","restarts":"0"}"#, "\n",
            )
        } else {
            concat!(
                r#"{"node":"f071_echo","status":"Running","pid":"227103","cpu":"0.0%","memory":"135 MB","restarts":"0"}"#, "\n",
                r#"{"node":"f071_sink","status":"Running","pid":"227105","cpu":"0.0%","memory":"136 MB","restarts":"0"}"#, "\n",
                r#"{"node":"f071_source","status":"Running","pid":"227106","cpu":"1.0%","memory":"135 MB","restarts":"0"}"#, "\n",
            )
        },
    )
    .unwrap();
    std::fs::write(
        dir.join("logs.txt"),
        if mismatch {
            concat!(
                "16:29:27 stdout f071_echo: [echo] relayed seq=9 hop=1\n",
                "16:29:27 stdout f071_sink: [sink] FAIL seq=0 mismatch_on=['correlation_id']\n",
                "16:29:27 stdout f071_sink: RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']\n",
            )
        } else {
            concat!(
                "16:29:12 stdout f071_echo: [echo] run_id=success inject_mismatch=False\n",
                "16:29:13 stdout f071_sink: [sink] complete status=pass received=10\n",
            )
        },
    )
    .unwrap();
    std::fs::write(dir.join("commands.json"), "[]").unwrap();
    std::fs::write(dir.join("artifacts.json"), "{}").unwrap();
    std::fs::write(dir.join("dora-version.txt"), "dora-cli 1.1.0\n").unwrap();
}

#[test]
fn node_status_panel_imports_an_export_and_shows_the_failed_node_and_its_logs() {
    let (mut cx, registry) = setup();
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("node_status", vm))
        .unwrap();
    let first_root = panel.root().widget_uid();
    let second = cx
        .with_vm(|vm| registry.create_instance("node_status", vm))
        .unwrap();
    assert_ne!(first_root, second.root().widget_uid(), "实例之间不共享状态");

    let base = std::env::temp_dir().join(format!("dorobot-node-status-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let bad = base.join("mismatch");
    let good = base.join("success");
    write_export(&bad, true);
    write_export(&good, false);

    let mut backend = MockBackend::new();
    // 两个主题下都要渲染出来，且不产生脚本错误（配色成对下发的回归）。
    for light in [0.0_f64, 1.0] {
        dorobot_studio_core::ui::frame::set_light_mode(light);
        panel
            .root()
            .text_input(&mut cx, ids!(path_input))
            .set_text(&mut cx, &bad.to_string_lossy());
        let load_uid = panel.root().button(&mut cx, ids!(load_path)).widget_uid();
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(load_uid, ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
        panel.sync(
            &mut cx,
            &PanelContext {
                backend: &backend,
                language: dorobot_studio_core::i18n::Language::English,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            },
        );
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "light={light} {errors:?}");
        });

        let nodes = panel.root().label(&mut cx, ids!(nodes)).text();
        assert!(nodes.contains("f071_sink"), "{nodes}");
        assert!(nodes.contains("Failed"), "{nodes}");
        let failure = panel.root().label(&mut cx, ids!(failure)).text();
        assert!(failure.contains("correlation_id"), "{failure}");
        let logs = panel.root().label(&mut cx, ids!(logs)).text();
        assert!(logs.contains("[sink] FAIL seq=0"), "{logs}");
        let source = panel.root().label(&mut cx, ids!(source)).text();
        assert!(source.contains("Offline export"), "{source}");
    }

    // 换源：成功样本全 Running，不能残留上一份的 Failed。
    panel
        .root()
        .text_input(&mut cx, ids!(path_input))
        .set_text(&mut cx, &good.to_string_lossy());
    let load_uid = panel.root().button(&mut cx, ids!(load_path)).widget_uid();
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(load_uid, ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    panel.sync(
        &mut cx,
        &PanelContext {
            backend: &backend,
            language: dorobot_studio_core::i18n::Language::English,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );
    assert!(!panel.root().label(&mut cx, ids!(nodes)).text().contains("Failed"));
    // 换源后不能残留上一份的失败节点：卡片隐藏，文案也换成「本记录没有失败节点」。
    let failure = panel.root().label(&mut cx, ids!(failure)).text();
    assert!(failure.contains("No node reports a failed status"), "{failure}");
    assert!(!failure.contains("correlation_id"), "{failure}");
    assert!(
        !panel.root().widget(&cx, ids!(failure_card)).visible(),
        "成功记录上失败卡片应隐藏"
    );

    // 损坏目录：清空旧结果并写出原因。
    let empty = base.join("empty-folder");
    std::fs::create_dir_all(&empty).unwrap();
    panel
        .root()
        .text_input(&mut cx, ids!(path_input))
        .set_text(&mut cx, &empty.to_string_lossy());
    let load_uid = panel.root().button(&mut cx, ids!(load_path)).widget_uid();
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(load_uid, ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    panel.sync(
        &mut cx,
        &PanelContext {
            backend: &backend,
            language: dorobot_studio_core::i18n::Language::English,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );
    assert!(panel.root().label(&mut cx, ids!(source)).text().contains("Import failed"));
    assert_eq!(panel.root().label(&mut cx, ids!(nodes)).text(), "");
    assert_eq!(panel.root().label(&mut cx, ids!(logs)).text(), "");

    dorobot_studio_core::ui::frame::set_light_mode(0.0);
    std::fs::remove_dir_all(&base).unwrap();
}

/// 实时订阅的整条链路：一块**真的 Zenoh 板**（pub/sub + 存活令牌 + 具体 key
/// 的 `snapshot` queryable）→ 面板 `sync` 读共享订阅 → 用与离线导入相同的
/// 根标签路径写字。
///
/// 这条测试针对真实联验暴露的故障：连接建立、数据到达，但面板一直停在
/// `OFFLINE`。它不依赖真实板端，只依赖一个遵守 D-090 协议的 Zenoh 对端，因此
/// 在宿主机上跑得通；板端程序与板端测试仍只由外环在板上执行。
///
/// 早先这条用例自己写了一个裸 TCP 中继喂 `dorobot-live-status/1` 四行。D-090
/// 把那条通道整个撤掉了，用例却还在跑：绿灯只证明旧路还在，证明不了产品用的那
/// 条路通——所以这里改成真 Zenoh peer，接线方式与 `zenoh_board.py` 相同。
mod zenoh_board {
    use serde_json::{json, Value};
    use std::{
        any::Any,
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };
    use zenoh::{qos::CongestionControl, Wait};

    /// 订阅与查询都要一点时间在 peer 之间传播。
    const SETTLE: Duration = Duration::from_secs(5);

    fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if done() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// 一块冒充板子的 Zenoh peer：监听一个端口，并按 D-090 的 key 约定开三个出口。
    pub struct Board {
        session: zenoh::Session,
        port: u16,
        robot: String,
        /// 存活令牌与快照 queryable 的句柄。
        ///
        /// **必须留着**：Zenoh 的声明在句柄被丢弃时隐式撤销。当临时值丢掉，
        /// 板子就只剩一个空的监听端口——查询回不了话、令牌也不存在。
        _handles: Vec<Box<dyn Any>>,
    }

    impl Board {
        pub fn new(robot: &str) -> Self {
            let port = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let mut config = zenoh::Config::default();
            config.insert_json5("mode", r#""peer""#).unwrap();
            config
                .insert_json5("listen/endpoints", &format!(r#"["tcp/127.0.0.1:{port}"]"#))
                .unwrap();
            config.insert_json5("connect/endpoints", "[]").unwrap();
            config
                .insert_json5("scouting/multicast/enabled", "false")
                .unwrap();
            config
                .insert_json5("transport/shared_memory/enabled", "false")
                .unwrap();
            let session = zenoh::open(config).wait().unwrap();

            let router = format!("dviz/{robot}/f072");
            let mut handles: Vec<Box<dyn Any>> = Vec::new();

            // 存活令牌：板端发布器在跑。PC 靠它区分「没人发」与「安静」。
            let token = session
                .liveliness()
                .declare_token(format!("{router}/alive"))
                .wait()
                .unwrap();
            handles.push(Box::new(token));

            // 快照：一份空摘要。所有事实都走实时消息，两种来源不会在同一组断言
            // 里打架；快照这条路径另有专门的用例。
            let key = format!("{router}/snapshot");
            let body = json!({
                "schema": "dorobot-live-status/2",
                "host": robot,
                "state": "streaming",
                "runs": [],
                "notices": [],
            })
            .to_string();
            // 回包用自己声明的那个具体 key：PC 会校验回复 key 是不是本设备的。
            let reply_key = key.clone();
            let queryable = session
                .declare_queryable(key)
                .callback(move |query| {
                    let _ = query
                        .reply(reply_key.clone(), body.clone().into_bytes())
                        .wait();
                })
                .wait()
                .unwrap();
            handles.push(Box::new(queryable));

            Self {
                session,
                port,
                robot: robot.to_string(),
                _handles: handles,
            }
        }

        /// 面板要填的地址：设备名写死，不让面板去猜这个 endpoint 上还有谁。
        pub fn address(&self) -> String {
            format!("{}@127.0.0.1:{}", self.robot, self.port)
        }

        /// 一条 dora 记录 → dviz `log` 信封，发到这块板的 `.../logs`。
        ///
        /// 等订阅者出现再发：订阅是面板连上之后才声明的，早发就打在空气里。
        pub fn log(&self, node: &str, flow: &str, level: &str, message: &str) {
            let key = format!("dviz/{}/f072/logs", self.robot);
            let publisher = self
                .session
                .declare_publisher(key.clone())
                .congestion_control(CongestionControl::Block)
                .wait()
                .unwrap();
            assert!(
                wait_until(SETTLE, || publisher
                    .matching_status()
                    .wait()
                    .is_ok_and(|status| status.matching())),
                "日志订阅者没有出现：{key}"
            );
            let daemon = level.eq_ignore_ascii_case("ERROR");
            let payload = json!({
                "type": "log",
                "timestamp": Value::Null,
                "data": {
                    "level": level,
                    "message": message,
                    "node_id": node,
                    "metadata": {
                        "dataflow_id": flow,
                        "target": if daemon { "daemon" } else { "node" },
                        "timestamp": "2026-12-03T07:29:10.264Z",
                        "stream": if daemon { "stderr" } else { "stdout" },
                    },
                },
            })
            .to_string();
            publisher.put(payload.into_bytes()).wait().unwrap();
        }

        /// 在 `.../state` 上宣告：还在跑 / 结束了 / 关掉了。
        ///
        /// stdin EOF 之后发布器还会留着快照一段时间，那段安静是正常收尾；板端
        /// 讲清楚，PC 才不用靠「多久没消息」去猜。
        pub fn announce(&self, state: &str, ended_by: Option<&str>) {
            let key = format!("dviz/{}/f072/state", self.robot);
            let publisher = self.session.declare_publisher(key.clone()).wait().unwrap();
            assert!(
                wait_until(SETTLE, || publisher
                    .matching_status()
                    .wait()
                    .is_ok_and(|status| status.matching())),
                "状态订阅者没有出现：{key}"
            );
            let mut body = json!({ "schema": "dorobot-live-status/2", "state": state });
            if let Some(ended_by) = ended_by {
                body["ended_by"] = json!(ended_by);
            }
            publisher.put(body.to_string().into_bytes()).wait().unwrap();
        }
    }
}

/// 面板从 `OFFLINE` 走到 `LIVE`，再到「已结束但内容留着」，最后交还离线导入。
#[test]
fn node_status_panel_follows_a_live_board_and_shows_the_failed_node() {
    let (mut cx, registry) = setup();
    let mut panel = cx
        .with_vm(|vm| registry.create_instance("node_status", vm))
        .unwrap();
    let mut backend = MockBackend::new();
    // 写成自由函数而不是闭包：闭包推断不出「返回值里的引用来自参数」，
    // 会被要求 `'1: '2`（宿主报 `lifetime may not live long enough`）。
    fn context(backend: &MockBackend) -> PanelContext<'_> {
        PanelContext {
            backend,
            language: dorobot_studio_core::i18n::Language::English,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        }
    }

    // 未连接：离线空态，且不申请帧（空闲不得空转）。
    panel.sync(&mut cx, &context(&backend));
    let badge = panel.root().label(&mut cx, ids!(badge)).text();
    assert!(badge.contains("OFFLINE"), "{badge}");
    assert!(!panel.wants_frame(), "空闲时不该向宿主申请帧");

    // 板子先起来：`Board::new` 的 `open().wait()` 返回时监听已经就位。
    let board = zenoh_board::Board::new("tdpi");
    panel
        .root()
        .text_input(&mut cx, ids!(live_addr))
        .set_text(&mut cx, &board.address());
    let connect_uid = panel.root().button(&mut cx, ids!(live_connect)).widget_uid();
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(connect_uid, ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    panel.sync(&mut cx, &context(&backend));

    // 板端发三条记录：源节点的一行、失败节点自己的一行、daemon 的退出记录。
    // 每条都等订阅者匹配上再发——订阅是面板连上之后才声明的。
    const FLOW: &str = "01a23ace-97cf-7260-a9ad-56d03a6f09df";
    board.log("f071_source", FLOW, "INFO", "[source] emitted seq=0");
    board.log(
        "f071_sink",
        FLOW,
        "INFO",
        "[sink] FAIL seq=0 mismatch_on=['correlation_id']",
    );
    board.log(
        "f071_sink",
        FLOW,
        "ERROR",
        "exited with code 1 with stderr output:\nTraceback (most recent call last):\n  File \"/root/f071_sink.py\", line 42, in <module>\n    raise RuntimeError(f\"sink verification failed: mismatch on {mismatch}\")\nRuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']\n",
    );

    // 泵线程 100 ms 一轮、Zenoh 建链还要传播一会儿，所以有界轮询而不是假定一帧就到。
    let mut seen = String::new();
    for _ in 0..300 {
        panel.sync(&mut cx, &context(&backend));
        seen = panel.root().label(&mut cx, ids!(badge)).text();
        if seen.contains("LIVE") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        seen.contains("LIVE"),
        "读到数据后徽标必须变成实时，实际是 {seen:?}"
    );
    let source = panel.root().label(&mut cx, ids!(source)).text();
    assert!(source.contains("tdpi"), "来源行要写出这块板：{source}");
    assert!(
        source.contains("01a23ace-97cf-7260-a9ad-56d03a6f09df"),
        "来源行要写出这次运行的 flow：{source}"
    );
    let nodes = panel.root().label(&mut cx, ids!(nodes)).text();
    assert!(nodes.contains("f071_sink"), "{nodes}");
    assert!(nodes.contains("Failed"), "{nodes}");
    // 摘要行（`detail`）里的 mismatch 必须是**实值那一行**：traceback 先出现的
    // 是源码模板 `raise RuntimeError(f"... mismatch on {mismatch}")`，把模板当
    // 结论等于给用户看一句没填参数的代码。
    let detail = panel.root().label(&mut cx, ids!(detail)).text();
    assert!(detail.contains("mismatch"), "{detail}");
    assert!(
        detail.contains("['correlation_id']"),
        "摘要要给实值，不是模板：{detail}"
    );
    assert!(
        !detail.contains("{mismatch}"),
        "摘要不许带未填参数的模板：{detail}"
    );
    // 但原始日志**一个字都不删**：失败卡片里的日志尾巴与日志区都是原文，traceback
    // 的源码行、`raise` 那一行都照旧保留——用户要能对着原始输出自己判断。
    let failure = panel.root().label(&mut cx, ids!(failure)).text();
    assert!(failure.contains("f071_sink"), "{failure}");
    assert!(
        failure.contains("raise RuntimeError"),
        "失败卡片里的原始 traceback 不该被删：{failure}"
    );
    assert!(
        failure.contains("RuntimeError: sink verification failed"),
        "{failure}"
    );
    let logs = panel.root().label(&mut cx, ids!(logs)).text();
    assert!(logs.contains("[sink] FAIL seq=0"), "{logs}");
    assert!(
        logs.contains("raise RuntimeError"),
        "日志区保留原始输出：{logs}"
    );
    cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "{errors:?}");
    });

    // 板端宣告结束：内容保留，但不得再宣称实时。
    board.announce("ended", Some("upstream ended · stdin EOF"));
    let mut ended = String::new();
    for _ in 0..300 {
        panel.sync(&mut cx, &context(&backend));
        ended = panel.root().label(&mut cx, ids!(badge)).text();
        if !ended.contains("LIVE") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !ended.contains("LIVE"),
        "板端说结束后不得继续标实时，实际是 {ended:?}"
    );
    assert!(
        panel
            .root()
            .label(&mut cx, ids!(nodes))
            .text()
            .contains("f071_sink"),
        "结束前的失败节点仍要留在屏幕上"
    );

    // 用户断开之后不再需要新帧。
    let stop_uid = panel.root().button(&mut cx, ids!(live_stop)).widget_uid();
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(stop_uid, ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    assert!(!panel.wants_frame(), "断开并画完之后不该再申请帧");

    // 交还离线导入：实时内容清空，回到离线空态。
    panel
        .root()
        .text_input(&mut cx, ids!(path_input))
        .set_text(&mut cx, "");
    let load_uid = panel.root().button(&mut cx, ids!(load_path)).widget_uid();
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(load_uid, ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    panel.sync(&mut cx, &context(&backend));
    let badge = panel.root().label(&mut cx, ids!(badge)).text();
    assert!(badge.contains("OFFLINE"), "{badge}");
    assert_eq!(panel.root().label(&mut cx, ids!(nodes)).text(), "");
    assert_eq!(panel.root().label(&mut cx, ids!(live_state)).text(), "");
}

#[test]
fn robot_manager_is_an_independent_sdk_page_with_its_own_preview_and_context() {
    run_with_isolated_state_dir("robot_manager_is_an_independent_sdk_page_with_its_own_preview_and_context", || {
    let (mut cx,registry)=setup();
    assert_eq!(registry.panel_owner("robot_manager"),Some("dorobot.robot_manager"));
    let first=cx.with_vm(|vm|registry.create_instance("robot_manager",vm)).unwrap();
    let second=cx.with_vm(|vm|registry.create_instance("robot_manager",vm)).unwrap();
    assert_ne!(first.root().widget_uid(),second.root().widget_uid());
    for path in [ids!(rm_viewport) as &[LiveId],ids!(rm_context),ids!(rm_assets)] {assert!(!first.root().widget(&cx,path).is_empty());}
    assert!(!first.root().button(&mut cx,ids!(rm_new)).is_empty());
    assert!(first.root().text_input(&mut cx,ids!(robotics_json_editor)).is_empty());
    cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
    });
}
#[test]
fn builtin_periodic_sync_is_panel_capability_and_not_a_new_host_id_whitelist() {
    run_with_isolated_state_dir("builtin_periodic_sync_is_panel_capability_and_not_a_new_host_id_whitelist", || {
    let (mut cx,registry)=setup();
    for name in ["robot_manager","robotics_training_lab","robotics_assembly_lab"] {
        let panel=cx.with_vm(|vm|registry.create_instance(name,vm)).unwrap();assert!(panel.wants_periodic_sync(),"{name}");
    }
    let original=cx.with_vm(|vm|registry.create_instance("page_hardware",vm)).unwrap();assert!(!original.wants_periodic_sync());
    assert!(!registry.wants_periodic_sync(),"Creating detached instances must not activate timer sync");
    });
}

/// A local Nexus state lets the policy panels reach their charts and simulation
/// stage instead of returning through the remote-backend fallback.
struct AppearanceBackend {
    mock: MockBackend,
    nexus: dorobot_flex::api::nexus::NexusState,
}

impl AppearanceBackend {
    fn new() -> Self {
        let mut nexus = dorobot_flex::api::nexus::NexusState::default();
        nexus.kind = Some(dorobot_flex::api::nexus::NexusKind::Rollout);
        nexus.loss_history = vec![(1, 0.25), (2, 0.125)];
        Self { mock: MockBackend::new(), nexus }
    }
}

impl Backend for AppearanceBackend {
    fn screen(&self) -> dorobot_flex::api::Screen {
        self.mock.screen()
    }
    fn library(&self) -> &dorobot_flex::api::LibraryState {
        self.mock.library()
    }
    fn hardware(&self) -> &dorobot_flex::api::HardwareState {
        self.mock.hardware()
    }
    fn record(&self) -> &dorobot_flex::api::RecordState {
        self.mock.record()
    }
    fn playback(&self) -> &dorobot_flex::api::PlaybackState {
        self.mock.playback()
    }
    fn eval(&self) -> &dorobot_flex::api::EvalState {
        self.mock.eval()
    }
    fn dispatch(&mut self, intent: Intent) {
        self.mock.dispatch(intent);
    }
    fn nexus(&self) -> Option<&dorobot_flex::api::nexus::NexusState> {
        Some(&self.nexus)
    }
}

fn appearance_context(backend: &dyn Backend) -> PanelContext<'_> {
    PanelContext {
        backend,
        language: dorobot_studio_core::i18n::Language::English,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    }
}

fn appearance_pages(cx: &mut Cx, registry: &mut PluginRegistry) -> WidgetRef {
    let pages = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.* View{}
        });
        WidgetRef::script_from_value(vm, value)
    });
    registry.mount(cx, &pages).unwrap();
    pages
}

fn appearance_reload(cx: &mut Cx, registry: &mut PluginRegistry, pages: &WidgetRef) {
    cx.reload_generation += 1;
    registry.reapply(cx);
    registry.mount(cx, pages).unwrap();
}

fn assert_appearance_card(cx: &mut Cx, root: &WidgetRef, path: &[LiveId], light: f64) {
    let card = root.widget(cx, path);
    let card = card.borrow::<View>().unwrap_or_else(|| panic!("missing card {path:?}"));
    assert_eq!(light_of(cx, &card.draw_bg), light as f32, "card {path:?}");
}

fn assert_appearance_button(cx: &mut Cx, root: &WidgetRef, path: &[LiveId], light: f64) {
    let button = root.widget(cx, path);
    let button = button.borrow::<Button>().unwrap_or_else(|| panic!("missing button {path:?}"));
    assert_eq!(light_of(cx, &button.draw_bg), light as f32, "button background {path:?}");
    assert_eq!(light_of(cx, &button.draw_text), light as f32, "button text {path:?}");
}

fn assert_policy_appearance(cx: &mut Cx, root: &WidgetRef, panel: &str, light: f64) {
    if panel == "nexus_train" {
        for path in [ids!(options), ids!(progress_card), ids!(log_card)] {
            assert_appearance_card(cx, root, path, light);
        }
        for path in [ids!(current), ids!(train), ids!(stop), ids!(run_checkpoint)] {
            assert_appearance_button(cx, root, path, light);
        }
    } else {
        for path in [
            ids!(result_card) as &[LiveId],
            ids!(stage.front),
            ids!(stage.follower),
            ids!(stage.front.head),
            ids!(stage.follower.head),
        ] {
            assert_appearance_card(cx, root, path, light);
        }
        for path in [ids!(run), ids!(stop), ids!(replay)] {
            assert_appearance_button(cx, root, path, light);
        }
        for path in [ids!(stage.front.head.title), ids!(stage.follower.head.title)] {
            let title = root.widget(cx, path);
            let title = title.borrow::<Label>().expect("Nexus stage title");
            assert_eq!(light_of(cx, &title.draw_text), light as f32, "stage title {path:?}");
        }
    }
}

#[test]
fn policy_appearance_reload_restores_both_panel_themes() {
    run_with_isolated_state_dir("policy_appearance_reload_restores_both_panel_themes", || {
    let (mut cx, mut registry) = setup();
    let pages = appearance_pages(&mut cx, &mut registry);
    let backend = AppearanceBackend::new();
    let context = appearance_context(&backend);
    for panel in ["nexus_train", "nexus_rollout"] {
        registry.select(panel).unwrap();
        let root = pages.widget(&cx, &[LiveId::from_str(panel)]);
        let uid = root.widget_uid();
        for light in [1.0, 0.0, 1.0] {
            dorobot_flex::ui::frame::set_light_mode(light);
            registry.sync(&mut cx, &context);
            assert_policy_appearance(&mut cx, &root, panel, light);
            appearance_reload(&mut cx, &mut registry, &pages);
            registry.sync(&mut cx, &context);
            assert_eq!(pages.widget(&cx, &[LiveId::from_str(panel)]).widget_uid(), uid);
            assert_policy_appearance(&mut cx, &root, panel, light);
            // A further ordinary sync must keep the repaired appearance.
            registry.sync(&mut cx, &context);
            assert_policy_appearance(&mut cx, &root, panel, light);
            cx.with_vm(|vm| {
                let errors = vm.take_errors();
                assert!(errors.is_empty(), "{panel}, light {light}: {errors:?}");
            });
        }
    }
    dorobot_flex::ui::frame::set_light_mode(0.0);
    });
}

#[test]
fn policy_appearance_reload_restores_hidden_panels_at_same_light() {
    run_with_isolated_state_dir("policy_appearance_reload_restores_hidden_panels_at_same_light", || {
    let (mut cx, mut registry) = setup();
    let pages = appearance_pages(&mut cx, &mut registry);
    let backend = AppearanceBackend::new();
    let context = appearance_context(&backend);
    for panel in ["nexus_train", "nexus_rollout"] {
        dorobot_flex::ui::frame::set_light_mode(1.0);
        registry.select(panel).unwrap();
        registry.sync(&mut cx, &context);
        let root = pages.widget(&cx, &[LiveId::from_str(panel)]);
        let uid = root.widget_uid();
        assert_policy_appearance(&mut cx, &root, panel, 1.0);
        registry.select("aisle_task").unwrap();
        registry.sync(&mut cx, &context);
        assert!(!root.visible());
        // The hidden panel last saw light=1; leave and return to that same
        // target while its source is replayed on both appearance changes.
        for light in [0.0, 1.0] {
            dorobot_flex::ui::frame::set_light_mode(light);
            appearance_reload(&mut cx, &mut registry, &pages);
            registry.sync(&mut cx, &context);
            assert!(!root.visible());
        }
        registry.select(panel).unwrap();
        registry.sync(&mut cx, &context);
        assert!(root.visible());
        assert_eq!(pages.widget(&cx, &[LiveId::from_str(panel)]).widget_uid(), uid);
        assert_policy_appearance(&mut cx, &root, panel, 1.0);
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{panel} after hidden reload: {errors:?}");
        });
    }
    dorobot_flex::ui::frame::set_light_mode(0.0);
    });
}

#[test]
fn aisle_appearance_reload_themes_all_four_pages_without_local_backend() {
    run_with_isolated_state_dir("aisle_appearance_reload_themes_all_four_pages_without_local_backend", || {
    let (mut cx, mut registry) = setup();
    let pages = appearance_pages(&mut cx, &mut registry);
    let backend = MockBackend::new();
    let context = appearance_context(&backend);
    let cases: &[(&str, &[&[LiveId]], &[&[LiveId]])] = &[
        ("aisle_task", &[ids!(editor), ids!(model_card)], &[ids!(nano), ids!(octos)]),
        ("aisle_scene", &[ids!(model_card), ids!(photo_card), ids!(joint_card), ids!(inspector)],
            &[ids!(robot_mode), ids!(inspect), ids!(import_survey)]),
        ("aisle_run", &[ids!(viewport), ids!(fleet_controls), ids!(inspector)],
            &[ids!(local_run), ids!(start_run), ids!(stop_run)]),
        ("aisle_evidence", &[ids!(device), ids!(cohort), ids!(summary), ids!(plot), ids!(decision_card)],
            &[ids!(trial_mode), ids!(verify_archive), ids!(export)]),
    ];
    for &(panel, cards, buttons) in cases {
        registry.select(panel).unwrap();
        let root = pages.widget(&cx, &[LiveId::from_str(panel)]);
        for light in [1.0, 0.0, 1.0] {
            dorobot_flex::ui::frame::set_light_mode(light);
            registry.sync(&mut cx, &context);
            for &path in cards {
                assert_appearance_card(&mut cx, &root, path, light);
            }
            for &path in buttons {
                assert_appearance_button(&mut cx, &root, path, light);
            }
            appearance_reload(&mut cx, &mut registry, &pages);
            registry.sync(&mut cx, &context);
            for &path in cards {
                assert_appearance_card(&mut cx, &root, path, light);
            }
            for &path in buttons {
                assert_appearance_button(&mut cx, &root, path, light);
            }
            cx.with_vm(|vm| {
                let errors = vm.take_errors();
                assert!(errors.is_empty(), "{panel}, light {light}: {errors:?}");
            });
        }
    }
    dorobot_flex::ui::frame::set_light_mode(0.0);
    });
}

/// Keep the real factories and registry lifecycle while pinning their external
/// inputs to an empty directory and a CLI path that cannot start a real command.
enum AppearanceReadonlyPlugin {
    Diagnostics(std::path::PathBuf),
    DoraCli(std::path::PathBuf),
}

impl StudioPlugin for AppearanceReadonlyPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        match self {
            Self::Diagnostics(_) => dorobot_plugin_diagnostics::DiagnosticsPlugin.descriptor(),
            Self::DoraCli(_) => dorobot_plugin_dora_cli::DoraCliPlugin.descriptor(),
        }
    }
    fn register(&self, vm: &mut ScriptVm) {
        match self {
            Self::Diagnostics(_) => dorobot_plugin_diagnostics::DiagnosticsPlugin.register(vm),
            Self::DoraCli(_) => dorobot_plugin_dora_cli::DoraCliPlugin.register(vm),
        }
    }
    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        match self {
            Self::Diagnostics(runs) => dorobot_plugin_diagnostics::DiagnosticsPlugin
                .create_with_runs_dir(panel, vm, Some(runs.clone())),
            Self::DoraCli(binary) => dorobot_plugin_dora_cli::DoraCliPlugin
                .create_with_binary(panel, vm, binary.clone()),
        }
    }
}

#[test]
fn remaining_plugins_appearance_reload_restores_capture_setup_and_readonly_tools() {
    let (mut cx, _) = setup();
    let temp = tempfile::tempdir().unwrap();
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(dorobot_plugin_collection::CollectionPlugin)).unwrap();
    registry.register(Box::new(dorobot_plugin_control::ControlPlugin)).unwrap();
    registry.register(Box::new(dorobot_plugin_node_status::NodeStatusPlugin)).unwrap();
    registry.register(Box::new(AppearanceReadonlyPlugin::Diagnostics(temp.path().to_path_buf()))).unwrap();
    registry.register(Box::new(AppearanceReadonlyPlugin::DoraCli(temp.path().join("missing-dora-cli")))).unwrap();
    let pages = appearance_pages(&mut cx, &mut registry);
    let mut backend = AppearanceBackend::new();
    // A snapshot only: no StartCapture intent or hardware action is dispatched.
    backend.nexus.kind = Some(dorobot_flex::api::nexus::NexusKind::Capture);
    backend.nexus.busy = true;
    backend.nexus.snapshot.phase = "ready".into();
    let cases: &[(&str, &[&[LiveId]], &[&[LiveId]])] = &[
        ("page_record", &[
            ids!(nexus_capture.stage.front), ids!(nexus_capture.stage.follower),
            ids!(nexus_capture.stage.front.head), ids!(nexus_capture.stage.follower.head),
        ], &[
            ids!(nexus_capture.reset), ids!(nexus_capture.pause), ids!(nexus_capture.record),
            ids!(nexus_capture.finish), ids!(nexus_capture.save), ids!(nexus_capture.discard),
            ids!(nexus_capture.replay), ids!(nexus_capture.stop),
        ]),
        ("nexus_setup", &[ids!(settings)], &[ids!(start), ids!(stop), ids!(open_saved)]),
        ("node_status", &[ids!(failure_card), ids!(nodes_card), ids!(logs_card)],
            &[ids!(load_path), ids!(browse), ids!(reload), ids!(live_connect), ids!(live_stop)]),
        ("page_diagnostics", &[ids!(runs_card), ids!(log_card)],
            &[ids!(refresh), ids!(lv_all), ids!(lv_warn), ids!(export), ids!(replay), ids!(run_0)]),
        ("page_dora_cli", &[ids!(topics_card), ids!(output_card), ids!(nodes_card), ids!(params_card)],
            &[ids!(cli_refresh), ids!(coord_refresh), ids!(topic_refresh), ids!(echo), ids!(stream_stop),
                ids!(topic_0), ids!(node_0), ids!(param_0)]),
    ];
    for &(panel, cards, buttons) in cases {
        registry.select(panel).unwrap();
        let root = pages.widget(&cx, &[LiveId::from_str(panel)]);
        let uid = root.widget_uid();
        for light in [1.0, 0.0, 1.0] {
            dorobot_flex::ui::frame::set_light_mode(light);
            registry.sync(&mut cx, &appearance_context(&backend));
            for &path in cards {
                assert_appearance_card(&mut cx, &root, path, light);
            }
            for &path in buttons {
                assert_appearance_button(&mut cx, &root, path, light);
            }
            appearance_reload(&mut cx, &mut registry, &pages);
            registry.sync(&mut cx, &appearance_context(&backend));
            assert_eq!(pages.widget(&cx, &[LiveId::from_str(panel)]).widget_uid(), uid);
            for &path in cards {
                assert_appearance_card(&mut cx, &root, path, light);
            }
            for &path in buttons {
                assert_appearance_button(&mut cx, &root, path, light);
            }
            cx.with_vm(|vm| {
                let errors = vm.take_errors();
                assert!(errors.is_empty(), "{panel}, light {light}: {errors:?}");
            });
        }
    }
    dorobot_flex::ui::frame::set_light_mode(0.0);
}

#[test]
fn remaining_plugins_appearance_reload_restores_slam_mapping_and_maps() {
    let (mut cx, _) = setup();
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(dorobot_plugin_slam_nav_console::SlamNavConsolePlugin)).unwrap();
    let pages = appearance_pages(&mut cx, &mut registry);
    registry.select("slam_nav_console").unwrap();
    let root = pages.widget(&cx, ids!(slam_nav_console));
    let uid = root.widget_uid();
    let mut backend = MockBackend::new();
    registry.sync(&mut cx, &appearance_context(&backend));
    let cases: &[(&[LiveId], &[&[LiveId]], &[&[LiveId]])] = &[
        (ids!(mapping_tab), &[
            ids!(mapping_page.mapping_inspector), ids!(mapping_page.mapping_viewport),
        ], &[
            ids!(mapping_page.live_connect), ids!(mapping_page.start_replay),
            ids!(mapping_page.mapping_viewport.camera_fit),
            ids!(mapping_page.mapping_viewport.camera_orbit),
        ]),
        (ids!(maps_tab), &[
            ids!(maps_page.map_catalog), ids!(maps_page.current_map),
            ids!(maps_page.grid_preview), ids!(maps_page.cloud_preview), ids!(maps_page.map_details),
        ], &[
            ids!(maps_page.import_map), ids!(maps_page.open_navigation), ids!(maps_page.grid_fit),
            ids!(maps_page.cloud_preview.camera_fit), ids!(maps_page.cloud_preview.camera_orbit),
        ]),
    ];
    for &(tab, cards, buttons) in cases {
        // Only switch the console's local subpage. No connect, replay, import,
        // map-editing or robot-control action is sent.
        let tab_uid = root.button(&mut cx, tab).widget_uid();
        let actions = cx.capture_actions(|cx| {
            cx.widget_action(tab_uid, ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert!(registry.handle_actions(&mut cx, &actions, &mut backend));
        for light in [1.0, 0.0, 1.0] {
            dorobot_flex::ui::frame::set_light_mode(light);
            registry.sync(&mut cx, &appearance_context(&backend));
            for &path in cards {
                assert_appearance_card(&mut cx, &root, path, light);
            }
            for &path in buttons {
                assert_appearance_button(&mut cx, &root, path, light);
            }
            appearance_reload(&mut cx, &mut registry, &pages);
            registry.sync(&mut cx, &appearance_context(&backend));
            assert_eq!(pages.widget(&cx, ids!(slam_nav_console)).widget_uid(), uid);
            for &path in cards {
                assert_appearance_card(&mut cx, &root, path, light);
            }
            for &path in buttons {
                assert_appearance_button(&mut cx, &root, path, light);
            }
            cx.with_vm(|vm| {
                let errors = vm.take_errors();
                assert!(errors.is_empty(), "SLAM {tab:?}, light {light}: {errors:?}");
            });
        }
    }
    dorobot_flex::ui::frame::set_light_mode(0.0);
}

// Real stylesheet reloads complement the custom light-instance regressions.
// The headless host follows app_main's module reload and widget lifecycle.

fn full_framework_appearance_reapply(host: &mut Drawn, light: bool) {
    dorobot_flex::ui::frame::set_light_mode(if light { 1.0 } else { 0.0 });
    dorobot_ux::sync_appearance(&mut host.cx, light);
    assert!(
        std::mem::take(&mut host.cx.pending_style_reload),
        "the appearance change did not request a real stylesheet reload"
    );
    host.cx.pending_live_edit_request = false;
    host.cx.reload_generation += 1;
    let registry = &host.registry;
    host.cx.with_vm(|vm| {
        vm.capture_errors();
        vm.with_reload(|vm| {
            // The same registration order as AppMain::script_mod: framework
            // templates and app prototypes must be evaluated in the NEW sheet.
            dorobot_studio_core::register_ui(vm);
            registry.register_widgets(vm);
            // app_main!'s Event::LiveEdit handler also re-evaluates retained
            // runtime modules; omitting this would exercise a different path.
            makepad_widgets::makepad_platform::script::reload::ScriptVmReload::run_kept_for_reload(vm);
        });
        let errors = vm.take_errors();
        assert!(errors.is_empty(), "framework stylesheet reload: {errors:?}");
    });
    host.registry.reapply(&mut host.cx);
}

fn full_framework_appearance_reload(host: &mut Drawn, light: bool) {
    full_framework_appearance_reapply(host, light);
    host.registry.mount(&mut host.cx, &host.pages).unwrap();
    host.frame();
    dorobot_ux::sync_appearance(&mut host.cx, light);
    assert!(!host.cx.pending_style_reload, "the applied sheet did not remain current");
}

fn full_framework_control_colors(cx: &mut Cx, root: &WidgetRef, input_path: &[LiveId]) -> [[f32; 4]; 3] {
    let status = root.widget(cx, ids!(status));
    let label = status.borrow::<Label>().expect("plain AISLE status Label");
    let instruction = root.widget(cx, input_path);
    let input = instruction.borrow::<TextInput>().expect("plain framework TextInput");
    let label_ink = label.draw_text.color;
    let input_ink = input.draw_text.color;
    let input_well = input.draw_bg.color;
    [
        [label_ink.x as f32, label_ink.y as f32, label_ink.z as f32, label_ink.w as f32],
        [input_ink.x as f32, input_ink.y as f32, input_ink.z as f32, input_ink.w as f32],
        [input_well.x as f32, input_well.y as f32, input_well.z as f32, input_well.w as f32],
    ]
}

fn full_framework_luminance(color: [f32; 4]) -> f64 {
    let channel = |value: f32| {
        let value = value as f64;
        if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(color[0]) + 0.7152 * channel(color[1]) + 0.0722 * channel(color[2])
}

#[test]
fn aisle_full_framework_appearance_reload_rethemes_plain_controls_and_preserves_input() {
    run_with_isolated_state_dir("aisle_full_framework_appearance_reload_rethemes_plain_controls_and_preserves_input", || {
    dorobot_flex::ui::frame::set_light_mode(1.0);
    let mut host = Drawn::new("aisle_task");
    // Make the starting framework appearance explicit before typing. Depending
    // on register_ui's startup choice this can request the initial real reload.
    dorobot_ux::sync_appearance(&mut host.cx, true);
    if host.cx.pending_style_reload {
        // The helper owns the landing of a reload; sync_appearance sees that
        // the light sheet is already installed and leaves this request intact.
        full_framework_appearance_reload(&mut host, true);
    }
    let root = host.pages.widget(&host.cx, ids!(aisle_task));
    let uid = root.widget_uid();
    host.click(ids!(aisle_task), ids!(instruction));
    host.frame();
    host.type_text("keep this task through theme changes");
    host.frame();
    let entered = root.text_input(&mut host.cx, ids!(instruction)).text();
    assert!(entered.contains("keep this task through theme changes"));
    let mut previous = full_framework_control_colors(&mut host.cx, &root, ids!(instruction));

    for light in [false, true, false] {
        full_framework_appearance_reload(&mut host, light);
        assert_eq!(host.pages.widget(&host.cx, ids!(aisle_task)).widget_uid(), uid);
        assert_eq!(root.text_input(&mut host.cx, ids!(instruction)).text(), entered);
        let colors = full_framework_control_colors(&mut host.cx, &root, ids!(instruction));
        assert_ne!(colors[0], previous[0], "plain Label ink did not change at light={light}");
        assert_ne!(colors[1], previous[1], "TextInput ink did not change at light={light}");
        assert_ne!(colors[2], previous[2], "TextInput well did not change at light={light}");
        let label_ink = full_framework_luminance(colors[0]);
        let input_ink = full_framework_luminance(colors[1]);
        let input_well = full_framework_luminance(colors[2]);
        if light {
            assert!(label_ink < 0.2, "plain Label needs dark ink in light appearance: {colors:?}");
            assert!(input_ink < 0.2 && input_well > 0.6,
                "TextInput needs dark ink and a light well: {colors:?}");
        } else {
            assert!(label_ink > 0.6, "plain Label needs light ink in dark appearance: {colors:?}");
            assert!(input_ink > 0.6 && input_well < 0.2,
                "TextInput needs light ink and a dark well: {colors:?}");
        }
        let contrast = (input_ink.max(input_well) + 0.05) / (input_ink.min(input_well) + 0.05);
        assert!(contrast >= 4.5, "TextInput contrast {contrast:.2}: {colors:?}");
        host.cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "light={light}: {errors:?}");
        });
        previous = colors;
    }
    dorobot_flex::ui::frame::set_light_mode(0.0);
    });
}

#[test]
fn policy_full_framework_appearance_reload_preserves_input_and_readable_text() {
    run_with_isolated_state_dir("policy_full_framework_appearance_reload_preserves_input_and_readable_text", || {
    for (panel, input_path) in [
        ("nexus_train", ids!(dataset) as &[LiveId]),
        ("nexus_rollout", ids!(checkpoint)),
    ] {
        dorobot_flex::ui::frame::set_light_mode(1.0);
        let mut host = Drawn::new(panel);
        dorobot_ux::sync_appearance(&mut host.cx, true);
        if host.cx.pending_style_reload {
            full_framework_appearance_reload(&mut host, true);
        }
        let root = host.pages.widget(&host.cx, &[LiveId::from_str(panel)]);
        let uid = root.widget_uid();
        let input_uid = root.widget(&host.cx, input_path).widget_uid();
        host.click(&[LiveId::from_str(panel)], input_path);
        host.type_text("keep-policy-path");
        host.frame();
        let entered = root.text_input(&mut host.cx, input_path).text();
        assert!(entered.contains("keep-policy-path"), "{panel}");
        for light in [false, true, false] {
            full_framework_appearance_reload(&mut host, light);
            assert_eq!(root.widget_uid(), uid);
            assert_eq!(root.widget(&host.cx, input_path).widget_uid(), input_uid);
            assert_eq!(root.text_input(&mut host.cx, input_path).text(), entered);
            let colors = full_framework_control_colors(&mut host.cx, &root, input_path);
            let label = full_framework_luminance(colors[0]);
            let ink = full_framework_luminance(colors[1]);
            let well = full_framework_luminance(colors[2]);
            if light {
                assert!(label < 0.2 && ink < 0.2 && well > 0.6, "{panel}: {colors:?}");
            } else {
                assert!(label > 0.6 && ink > 0.6 && well < 0.2, "{panel}: {colors:?}");
            }
        }
    }
    dorobot_flex::ui::frame::set_light_mode(0.0);
    });
}

// Template refresh must retain the Rust panel and dynamically mounted children.
// Exercise the real Drawn input and framework stylesheet reload paths.

fn lifecycle_template(vm: &mut ScriptVm) -> ScriptValue {
    script_eval!(vm, {
        use mod.prelude.widgets.* use mod.widgets.*
        View{width: Fill height: Fill flow: Down padding: 16.0 spacing: 12.0
            caption := Label{text: "Template lifecycle"}
            count := Label{text: "Count 0"}
            field := TextInput{width: Fill height: 44.0 empty_text: "Type a task"}
            advance := Button{text: "Advance"}
            runtime_slot := View{width: Fill height: 32.0}
        }
    })
}

struct LifecycleFactory(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl StudioPlugin for LifecycleFactory {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "lifecycle.fixture",
            title: "Lifecycle fixture",
            api_version: API_VERSION,
            panels: &[PanelDescriptor {
                id: "lifecycle_panel",
                title: "Lifecycle",
                legacy_screen: None,
            }],
        }
    }
    fn register(&self, _: &mut ScriptVm) {}
    fn create(&self, panel: &str, vm: &mut ScriptVm) -> Result<Box<dyn PluginPanel>, String> {
        assert_eq!(panel, "lifecycle_panel");
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let value = lifecycle_template(vm);
        let root = WidgetRef::script_from_value(vm, value);
        // This child is intentionally absent from lifecycle_template. A style
        // reload must keep a view mounted by the existing panel's constructor.
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.* Label{text: "Runtime child"}
        });
        let child = WidgetRef::script_from_value(vm, value);
        let slot = root.widget(vm.cx(), ids!(runtime_slot));
        slot.borrow_mut::<View>().unwrap().children.push((live_id!(dynamic_caption), child));
        vm.cx_mut().widget_tree_mark_dirty(slot.widget_uid());
        Ok(Box::new(LifecyclePanel { root, counter: 0 }))
    }
}

struct LifecyclePanel {
    root: WidgetRef,
    counter: usize,
}

impl PluginPanel for LifecyclePanel {
    fn root(&self) -> WidgetRef { self.root.clone() }
    fn reapply_source(&self, vm: &mut ScriptVm) -> Option<ScriptValue> {
        Some(lifecycle_template(vm))
    }
    fn sync(&mut self, _: &mut Cx, _: &PanelContext<'_>) {}
    fn handle_actions(&mut self, cx: &mut Cx, actions: &Actions, _: &mut dyn Backend) -> bool {
        if self.root.button(cx, ids!(advance)).clicked(actions) {
            self.counter += 1;
            self.root.label(cx, ids!(count)).set_text(cx, &format!("Count {}", self.counter));
            return true;
        }
        false
    }
}

fn lifecycle_click(host: &mut Drawn) {
    let root = host.pages.widget(&host.cx, ids!(lifecycle_panel));
    let uid = root.button(&mut host.cx, ids!(advance)).widget_uid();
    let actions = host.cx.capture_actions(|cx| {
        cx.widget_action(uid, ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(host.registry.handle_actions(&mut host.cx, &actions, &mut MockBackend::new()));
    host.frame();
}

fn lifecycle_label_color(cx: &Cx, root: &WidgetRef) -> [f32; 4] {
    let caption = root.widget(cx, ids!(caption));
    let color = caption.borrow::<Label>().unwrap().draw_text.color;
    [color.x as f32, color.y as f32, color.z as f32, color.w as f32]
}

#[test]
fn pure_template_appearance_reload_preserves_panel_lifecycle_state_and_children() {
    run_with_isolated_state_dir("pure_template_appearance_reload_preserves_panel_lifecycle_state_and_children", || {
    use std::sync::{atomic::{AtomicUsize, Ordering}, Arc};
    let creates = Arc::new(AtomicUsize::new(0));
    let slot: std::rc::Rc<std::cell::RefCell<Option<WidgetRef>>> = Default::default();
    let app = slot.clone();
    let mut cx = Cx::new(Box::new(move |cx, event| {
        if let Some(root) = app.borrow().clone() {
            root.handle_event(cx, event, &mut Scope::empty());
        }
    }));
    cx.init_cx_os();
    let mut registry = PluginRegistry::default();
    registry.register(Box::new(LifecycleFactory(creates.clone()))).unwrap();
    cx.with_vm(|vm| {
        dorobot_studio_core::register_ui(vm);
        registry.register_widgets(vm);
        assert!(vm.take_errors().is_empty());
    });
    let pages = appearance_pages(&mut cx, &mut registry);
    registry.select("lifecycle_panel").unwrap();
    *slot.borrow_mut() = Some(pages.clone());
    let target = ui_checks::UiCheckTarget::new(&mut cx);
    let mut host = Drawn { cx, registry, pages, target, time: 1.0 };
    host.frame();
    dorobot_ux::sync_appearance(&mut host.cx, true);
    if host.cx.pending_style_reload {
        full_framework_appearance_reload(&mut host, true);
    }

    let root = host.pages.widget(&host.cx, ids!(lifecycle_panel));
    let root_uid = root.widget_uid();
    let paths: &[&[LiveId]] = &[
        ids!(caption), ids!(count), ids!(field), ids!(advance),
        ids!(runtime_slot), ids!(runtime_slot.dynamic_caption),
    ];
    let child_uids: Vec<_> = paths.iter().map(|path| {
        let child = root.widget(&host.cx, path);
        assert!(!child.is_empty(), "missing initial child {path:?}");
        child.widget_uid()
    }).collect();
    host.click(ids!(lifecycle_panel), ids!(field));
    host.frame();
    host.type_text("preserve my task");
    host.frame();
    let typed = root.text_input(&mut host.cx, ids!(field)).text();
    assert!(typed.contains("preserve my task"));
    lifecycle_click(&mut host);
    let mut count = 1;
    let mut previous_color = lifecycle_label_color(&host.cx, &root);

    for light in [false, true, false] {
        full_framework_appearance_reload(&mut host, light);
        assert_eq!(creates.load(Ordering::Relaxed), 1, "stylesheet reload called the factory");
        let current = host.pages.widget(&host.cx, ids!(lifecycle_panel));
        assert_eq!(current.widget_uid(), root_uid);
        for (&path, &uid) in paths.iter().zip(&child_uids) {
            assert_eq!(current.widget(&host.cx, path).widget_uid(), uid, "replaced child {path:?}");
        }
        assert_eq!(current.text_input(&mut host.cx, ids!(field)).text(), typed);
        assert_eq!(current.label(&mut host.cx, ids!(count)).text(), format!("Count {count}"));
        assert_eq!(current.label(&mut host.cx, ids!(runtime_slot.dynamic_caption)).text(), "Runtime child");
        let color = lifecycle_label_color(&host.cx, &current);
        assert_ne!(color, previous_color, "plain Label retained the previous stylesheet");
        let luminance = full_framework_luminance(color);
        assert!(if light { luminance < 0.2 } else { luminance > 0.6 },
            "wrong framework Label ink at light={light}: {color:?}");
        previous_color = color;
        // A further action proves the Rust counter itself survived; retaining
        // only the previously drawn label would not make the next value right.
        lifecycle_click(&mut host);
        count += 1;
        assert_eq!(current.label(&mut host.cx, ids!(count)).text(), format!("Count {count}"));
        host.cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "lifecycle reload: {errors:?}");
        });
    }
    assert_eq!(creates.load(Ordering::Relaxed), 1);
    dorobot_flex::ui::frame::set_light_mode(0.0);
    });
}


fn claims_hidden_dviz_round_trip(panel: &str) {
    let previous_light = dorobot_flex::ui::frame::light_mode();
    dorobot_flex::ui::frame::set_light_mode(1.0);
    let mut host = Drawn::new(panel);
    dorobot_ux::sync_appearance(&mut host.cx, true);
    if host.cx.pending_style_reload {
        full_framework_appearance_reload(&mut host, true);
    }
    let path = [LiveId::from_str(panel)];
    let root = host.pages.widget(&host.cx, &path);
    let uid = root.widget_uid();
    let assert_theme = |cx: &mut Cx, root: &WidgetRef| {
        if panel == "dviz_view" {
            assert_dviz_theme(cx, root, None, 1.0);
        } else {
            for (part, value) in nav_theme(cx, root) {
                assert_eq!(value, 1.0, "{panel}: {part} after returning to light");
            }
        }
    };
    assert_theme(&mut host.cx, &root);

    // The Dviz panel last synchronized in light appearance. Both real sheet
    // changes happen while another panel is selected, so Dviz cannot repair
    // its theme until it becomes visible again at that same light value.
    host.registry.select("aisle_task").unwrap();
    host.frame();
    assert!(!root.visible(), "{panel} was not hidden");
    for light in [false, true] {
        full_framework_appearance_reload(&mut host, light);
        assert!(!root.visible(), "{panel} became visible during the reload");
    }

    host.registry.select(panel).unwrap();
    host.frame();
    assert!(root.visible(), "{panel} did not become visible again");
    assert_eq!(host.pages.widget(&host.cx, &path).widget_uid(), uid);
    assert_theme(&mut host.cx, &root);
    host.cx.with_vm(|vm| {
        let errors = vm.take_errors();
        assert!(
            errors.is_empty(),
            "{panel} after hidden round trip: {errors:?}"
        );
    });
    dorobot_flex::ui::frame::set_light_mode(previous_light);
}

#[test]
fn review_appearance_dviz_view_hidden_round_trip() {
    run_with_isolated_state_dir("review_appearance_dviz_view_hidden_round_trip", || {
        claims_hidden_dviz_round_trip("dviz_view");
    });
}

#[test]
fn review_appearance_dviz_nav_hidden_round_trip() {
    run_with_isolated_state_dir("review_appearance_dviz_nav_hidden_round_trip", || {
        claims_hidden_dviz_round_trip("dviz_nav");
    });
}

#[test]
fn review_appearance_survey_controls_no_background() {
    run_with_isolated_state_dir("review_appearance_survey_controls_no_background", || {
    let previous_light = dorobot_flex::ui::frame::light_mode();
    dorobot_flex::ui::frame::set_light_mode(1.0);
    let mut host = Drawn::new("aisle_scene");
    dorobot_ux::sync_appearance(&mut host.cx, true);
    if host.cx.pending_style_reload {
        full_framework_appearance_reload(&mut host, true);
    }
    let root = host.pages.widget(&host.cx, ids!(aisle_scene));
    let survey = root.widget(&host.cx, ids!(survey_card));
    let uid = survey.widget_uid();

    for (step, light) in [true, false, true].into_iter().enumerate() {
        if step > 0 {
            full_framework_appearance_reload(&mut host, light);
        }
        assert_eq!(root.widget(&host.cx, ids!(survey_card)).widget_uid(), uid);
        {
            let view = survey.borrow::<View>().expect("survey ScrollYView");
            assert!(!view.show_bg, "the survey scroll view draws a background");
            assert_eq!(
                dorobot_flex::ui::frame::read_light(&mut host.cx, &view.draw_bg),
                None,
                "the survey scroll view unexpectedly declares a light shader"
            );
        }
        let input = survey.widget(&host.cx, ids!(survey_path));
        let rect = input.area().rect(&host.cx);
        assert!(
            rect.size.x > 0.0 && rect.size.y > 0.0,
            "survey input is not drawn: {rect:?}"
        );
        let colors = full_framework_control_colors(&mut host.cx, &root, ids!(survey_path));
        let ink = full_framework_luminance(colors[1]);
        let well = full_framework_luminance(colors[2]);
        if light {
            assert!(ink < 0.2 && well > 0.6, "light survey input: {colors:?}");
        } else {
            assert!(ink > 0.6 && well < 0.2, "dark survey input: {colors:?}");
        }
        let contrast = (ink.max(well) + 0.05) / (ink.min(well) + 0.05);
        assert!(
            contrast >= 4.5,
            "survey input contrast {contrast:.2}: {colors:?}"
        );
        let value = if light { 1.0 } else { 0.0 };
        for path in [ids!(import_survey), ids!(photo_octos), ids!(photo_codex)] {
            assert_appearance_button(&mut host.cx, &survey, path, value);
        }
        host.cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(
                errors.is_empty(),
                "survey controls at light={light}: {errors:?}"
            );
        });
    }
    dorobot_flex::ui::frame::set_light_mode(previous_light);
    });
}

#[test]
fn review_appearance_light_is_thread_local() {
    use dorobot_flex::ui::frame;
    use std::sync::{Arc, Barrier};

    let caller_before = frame::light_mode();
    let ready = Arc::new(Barrier::new(3));
    let workers: Vec<_> = [0.0, 1.0]
        .into_iter()
        .map(|expected| {
            let ready = Arc::clone(&ready);
            std::thread::spawn(move || {
                frame::set_light_mode(expected);
                let before = frame::light_mode();
                ready.wait();
                let after = frame::light_mode();
                (expected, before, after)
            })
        })
        .collect();

    // Neither worker writes after this barrier. If the setting ever becomes
    // process-wide, both distinct expectations cannot hold after both writes.
    // Collect every reading before asserting, so a failed assertion cannot
    // strand another participant at the barrier.
    ready.wait();
    let caller_during = frame::light_mode();
    let readings: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().expect("theme worker panicked"))
        .collect();
    let caller_after = frame::light_mode();

    assert_eq!(caller_during, caller_before);
    assert_eq!(caller_after, caller_before);
    for (expected, before, after) in readings {
        assert_eq!(before, expected);
        assert_eq!(after, expected);
    }
}

mod stateful_review_tests {
    use super::*;
    use dorobot_studio_core::widgets::video_player::VideoPlayerWidgetRefExt;
    use makepad_urdf_player::robot_view::RobotView;
    use std::hash::{Hash, Hasher};

    #[derive(Debug, PartialEq)]
    struct NativeRobotSnapshot {
        name: String,
        // Link name, vertex/index counts, the actual native buffer allocations,
        // and their contents. A surviving WidgetUid alone cannot establish this.
        meshes: Vec<(String, usize, usize, usize, usize, u64)>,
        joint_names: Vec<String>,
        angles: Vec<f32>,
        base_pose: [f32; 16],
        link_transforms: Vec<[f32; 16]>,
        camera_angles: [f32; 2],
        camera_distance: f32,
        camera_target: [f32; 3],
    }

    fn native_robot_snapshot(widget: &WidgetRef) -> NativeRobotSnapshot {
        let view = widget.borrow::<RobotView>().expect("real plugin RobotView");
        let robot = view.robot().expect("loaded native robot survived the reload");
        let meshes = robot.links.iter().map(|link| {
            let mesh = link.mesh_data.as_ref().expect("fixture link has a box mesh");
            assert!(!mesh.vertices.is_empty() && !mesh.indices.is_empty());
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            for value in &mesh.vertices {
                value.to_bits().hash(&mut hash);
            }
            mesh.indices.hash(&mut hash);
            (
                link.name.clone(),
                mesh.vertices.len(),
                mesh.indices.len(),
                mesh.vertices.as_ptr() as usize,
                mesh.indices.as_ptr() as usize,
                hash.finish(),
            )
        }).collect();
        NativeRobotSnapshot {
            name: robot.name.clone(),
            meshes,
            joint_names: robot.joints.iter().map(|joint| joint.name.clone()).collect(),
            angles: view.joint_angles(),
            base_pose: robot.base_pose.to_cols_array(),
            link_transforms: robot.link_transforms.iter().map(|m| m.to_cols_array()).collect(),
            camera_angles: view.view_angles(),
            camera_distance: view.view_distance(),
            camera_target: view.camera_target(),
        }
    }

    #[test]
    fn review_appearance_native_robots_preserve_loaded_state() {
        run_with_isolated_state_dir("stateful_review_tests::review_appearance_native_robots_preserve_loaded_state", || {
        let temp = tempfile::tempdir().unwrap();
        let cases: &[(&str, &[LiveId])] = &[
            ("hardware_live_mirror", ids!(viewer)),
            ("aisle_task", ids!(model_card.robot)),
            ("aisle_scene", ids!(model_card.robot)),
            ("nexus_rollout", ids!(stage.robot)),
            ("page_hardware", ids!(content.robot_panel.content.mirror.viewport)),
            ("hardware_teleop", ids!(upper.grid.robot_panel.stage_3d)),
            ("hardware_teleop", ids!(upper.grid.error_panel.control_body.control_3d)),
            ("robot_manager", ids!(rm_viewport)),
        ];
        for &(panel, path) in cases {
            // MockBackend supplies no AISLE/Nexus/telemetry session. Those
            // panels can be drawn without another model or pose being supplied.
            // The setup panel is kept mounted and hidden: its ordinary sync
            // deliberately owns the model choice, independent of appearance.
            let visible = if matches!(panel, "page_hardware" | "hardware_teleop" | "robot_manager") { "aisle_task" } else { panel };
            dorobot_flex::ui::frame::set_light_mode(1.0);
            let mut host = Drawn::new(visible);
            dorobot_ux::sync_appearance(&mut host.cx, true);
            if host.cx.pending_style_reload {
                full_framework_appearance_reload(&mut host, true);
            }
            let root = host.pages.widget(&host.cx, &[LiveId::from_str(panel)]);
            let widget = root.widget(&host.cx, path);
            assert!(!widget.is_empty(), "{panel}: missing {path:?}");
            let uid = widget.widget_uid();
            let model_name = format!("appearance_{panel}");
            let urdf = temp.path().join(format!("{panel}.urdf"));
            std::fs::write(&urdf, format!(r#"
                <robot name="{model_name}">
                    <link name="base"><visual><geometry><box size="0.2 0.3 0.1"/></geometry></visual></link>
                    <link name="arm"><visual><origin xyz="0 0 0.15"/><geometry><box size="0.1 0.1 0.3"/></geometry></visual></link>
                    <joint name="review_joint" type="revolute">
                        <parent link="base"/><child link="arm"/>
                        <origin xyz="0.1 0 0.1"/><axis xyz="0 0 1"/>
                        <limit lower="-1.5" upper="1.5" effort="1" velocity="1"/>
                    </joint>
                </robot>
            "#)).unwrap();
            {
                let mut view = widget.borrow_mut::<RobotView>().unwrap();
                view.load_robot(urdf.to_str().unwrap(), temp.path().to_str().unwrap()).unwrap();
                view.set_joint_angles(&mut host.cx, &[0.63]);
                view.set_base_pose(&mut host.cx, [1.25, -0.5, 0.2], [0.0, 0.0, 0.0, 1.0]);
                view.set_view_angles(&mut host.cx, 0.37, 0.41);
                view.set_view_distance(&mut host.cx, 2.75);
                view.set_camera_target(&mut host.cx, [0.6, -0.2, 0.4]);
            }
            host.frame();
            let before = native_robot_snapshot(&widget);
            assert_eq!(before.name, model_name);
            assert_eq!(before.meshes.len(), 2);
            assert_eq!(before.joint_names, ["review_joint"]);
            assert_eq!(before.angles, [0.63]);
            assert_eq!(&before.base_pose[12..15], &[1.25, -0.5, 0.2]);
            assert_eq!(before.camera_angles, [0.37, 0.41]);
            assert_eq!(before.camera_distance, 2.75);
            assert_eq!(before.camera_target, [0.6, -0.2, 0.4]);
            // A reload must retain the loaded model without reopening the file.
            std::fs::remove_file(&urdf).unwrap();
            for light in [false, true, false] {
                full_framework_appearance_reload(&mut host, light);
                let current = host.pages.widget(&host.cx, &[LiveId::from_str(panel)])
                    .widget(&host.cx, path);
                assert_eq!(current.widget_uid(), uid, "{panel}, light={light}");
                assert_eq!(native_robot_snapshot(&current), before, "{panel}, light={light}");
            }
        }
        dorobot_flex::ui::frame::set_light_mode(0.0);
        });
    }

    #[derive(Debug, PartialEq)]
    struct LiveFrameSnapshot {
        image_uid: WidgetUid,
        texture_id: TextureId,
        size: (usize, usize),
        pixels: Vec<u32>,
        frame_visible: bool,
        placeholder_visible: bool,
    }

    fn live_frame_snapshot(cx: &mut Cx, player: &WidgetRef) -> LiveFrameSnapshot {
        let image_widget = player.widget(cx, ids!(video_area.frame_image));
        let image = image_widget.borrow::<Image>().expect("VideoPlayer's real Image");
        let texture = makepad_widgets::ImageCacheImpl::get_texture(&*image, 0)
            .clone().expect("the uploaded live texture survived the reload");
        let (size, pixels) = match texture.get_format(cx) {
            TextureFormat::VecBGRAu8_32 { width, height, data, .. } => {
                ((*width, *height), data.as_ref().expect("retained CPU pixels").to_vec())
            }
            _ => panic!("live frame changed texture format"),
        };
        LiveFrameSnapshot {
            image_uid: image_widget.widget_uid(),
            texture_id: texture.texture_id(),
            size,
            pixels,
            frame_visible: image_widget.visible(),
            placeholder_visible: player.widget(cx, ids!(video_area.placeholder)).visible(),
        }
    }

    #[test]
    fn review_appearance_video_preserves_texture_pixels() {
        run_with_isolated_state_dir("stateful_review_tests::review_appearance_video_preserves_texture_pixels", || {
        const PIXELS: [u32; 6] = [
            0xff112233, 0xff223344, 0xff334455,
            0xff445566, 0xff556677, 0xff667788,
        ];
        for (panel, path) in [
            ("aisle_run", ids!(viewport.camera) as &[LiveId]),
            ("nexus_rollout", ids!(stage.camera)),
        ] {
            dorobot_flex::ui::frame::set_light_mode(1.0);
            let mut host = Drawn::new(panel);
            dorobot_ux::sync_appearance(&mut host.cx, true);
            if host.cx.pending_style_reload {
                full_framework_appearance_reload(&mut host, true);
            }
            let root = host.pages.widget(&host.cx, &[LiveId::from_str(panel)]);
            let widget = root.widget(&host.cx, path);
            let player = widget.as_video_player();
            assert!(!player.is_empty(), "{panel}: missing VideoPlayer");
            let uid = widget.widget_uid();
            player.set_live_frame(&mut host.cx, 3, 2, &PIXELS);
            host.frame();
            let before = live_frame_snapshot(&mut host.cx, &widget);
            assert_eq!(before.size, (3, 2));
            assert_eq!(before.pixels, PIXELS);
            assert!(before.frame_visible && !before.placeholder_visible);
            for light in [false, true, false] {
                full_framework_appearance_reload(&mut host, light);
                let current = host.pages.widget(&host.cx, &[LiveId::from_str(panel)])
                    .widget(&host.cx, path);
                assert_eq!(current.widget_uid(), uid, "{panel}, light={light}");
                assert_eq!(live_frame_snapshot(&mut host.cx, &current), before,
                    "{panel}, light={light}");
            }
        }
        dorobot_flex::ui::frame::set_light_mode(0.0);
        });
    }
    #[test]
    fn review_appearance_camera_defaults_and_explicit_reload_remain_effective() {
        let (mut cx, _) = setup();
        let mut widget = cx.with_vm(|vm| {
            let value = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                RobotView{camera +: {distance: 1.9}}
            });
            WidgetRef::script_from_value(vm, value)
        });
        assert_eq!(widget.borrow::<RobotView>().unwrap().view_distance(), 1.9);
        widget.borrow_mut::<RobotView>().unwrap().set_view_distance(&mut cx, 2.75);
        cx.with_vm(|vm| {
            let value = script_eval!(vm, {
                use mod.prelude.widgets.* use mod.widgets.*
                RobotView{camera +: {distance: 4.25}}
            });
            widget.script_apply(vm, &Apply::Reload, &mut Scope::empty(), value);
        });
        assert_eq!(widget.borrow::<RobotView>().unwrap().view_distance(), 4.25);
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }

}

#[test]
fn review_appearance_navigation_keeps_sidebar_and_tab_templates() {
    run_with_isolated_state_dir("review_appearance_navigation_keeps_sidebar_and_tab_templates", || {
    use dorobot_flex::api::Screen;

    dorobot_flex::ui::frame::set_light_mode(1.0);
    let mut host = Drawn::new("dviz_nav");
    let chrome = host.cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{toolbox := View{} tabs := View{}}
        });
        WidgetRef::script_from_value(vm, value)
    });
    let toolbox = chrome.widget(&host.cx, ids!(toolbox));
    let tabs = chrome.widget(&host.cx, ids!(tabs));
    host.registry.mount_toolbox(&mut host.cx, &toolbox).unwrap();
    host.registry.mount_tabs(&mut host.cx, &tabs).unwrap();
    host.registry.sync_navigation(&mut host.cx, Screen::Play);
    let sidebar_path = [LiveId::from_str("toolbox_dorobot.dviz")];
    let sidebar = chrome.widget(&host.cx, &sidebar_path);
    let tab = chrome.widget(&host.cx, ids!(plugin_tab_dviz_nav));
    let sidebar_uid = sidebar.widget_uid();
    let tab_uid = tab.widget_uid();
    let sidebar_text = sidebar.as_button().text();
    let tab_text = tab.as_button().text();

    // Returning through a plugin entry restores its last panel via the registry,
    // while that entry must retain the sidebar treatment rather than tab styling.
    host.registry.select("aisle_task").unwrap();
    host.frame();
    for light in [false, true, false] {
        full_framework_appearance_reload(&mut host, light);
        host.registry.mount_toolbox(&mut host.cx, &toolbox).unwrap();
        host.registry.mount_tabs(&mut host.cx, &tabs).unwrap();
        host.registry.sync_navigation(&mut host.cx, Screen::Play);
        let sidebar = chrome.widget(&host.cx, &sidebar_path);
        let tab = chrome.widget(&host.cx, ids!(plugin_tab_dviz_nav));
        assert_eq!(sidebar.widget_uid(), sidebar_uid);
        assert_eq!(tab.widget_uid(), tab_uid);
        assert_eq!(sidebar.as_button().text(), sidebar_text);
        assert_eq!(tab.as_button().text(), tab_text);
        let sidebar_walk = sidebar.borrow_mut::<Button>().unwrap().walk(&mut host.cx);
        let tab_walk = tab.borrow_mut::<Button>().unwrap().walk(&mut host.cx);
        assert!(matches!(sidebar_walk.width, Size::Fill { .. }));
        assert_eq!(sidebar_walk.height, Size::Fixed(36.0));
        assert!(matches!(tab_walk.width, Size::Fit { .. }));
        assert_eq!(tab_walk.height, Size::Fixed(38.0));
        assert_appearance_button(&mut host.cx, &chrome, &sidebar_path, if light { 1.0 } else { 0.0 });
        assert_appearance_button(&mut host.cx, &chrome, ids!(plugin_tab_dviz_nav), if light { 1.0 } else { 0.0 });
        let actions = host.cx.capture_actions(|cx| {
            cx.widget_action(sidebar_uid, ButtonAction::Clicked(KeyModifiers::default()))
        });
        assert_eq!(host.registry.toolbox_selection(&mut host.cx, &actions).unwrap().id, "dviz_nav");
        host.cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "navigation reload: {errors:?}");
        });
    }
    dorobot_flex::ui::frame::set_light_mode(0.0);
    });
}

mod capture_review_tests {
    use super::*;
    use dorobot_flex::api::{
        nexus::{NexusKind, NexusState},
        RecordState, Screen,
    };

    struct RestoreLightMode(f64);

    impl Drop for RestoreLightMode {
        fn drop(&mut self) {
            dorobot_flex::ui::frame::set_light_mode(self.0);
        }
    }

    struct CaptureSnapshotBackend {
        mock: MockBackend,
        record: RecordState,
        nexus: Option<NexusState>,
    }

    impl CaptureSnapshotBackend {
        fn new() -> Self {
            Self {
                mock: MockBackend::new(),
                record: RecordState::default(),
                nexus: None,
            }
        }
    }

    impl Backend for CaptureSnapshotBackend {
        fn screen(&self) -> Screen {
            Screen::Record
        }
        fn library(&self) -> &dorobot_flex::api::LibraryState {
            self.mock.library()
        }
        fn hardware(&self) -> &dorobot_flex::api::HardwareState {
            self.mock.hardware()
        }
        fn record(&self) -> &RecordState {
            &self.record
        }
        fn playback(&self) -> &dorobot_flex::api::PlaybackState {
            self.mock.playback()
        }
        fn eval(&self) -> &dorobot_flex::api::EvalState {
            self.mock.eval()
        }
        fn nexus(&self) -> Option<&NexusState> {
            self.nexus.as_ref()
        }
        fn dispatch(&mut self, _: Intent) {
            panic!("appearance regression must not dispatch a capture command");
        }
    }

    #[derive(Debug, PartialEq)]
    struct CaptureButtonState {
        uid: WidgetUid,
        enabled: bool,
        visible: bool,
        text: String,
    }

    fn capture_button_state(cx: &Cx, root: &WidgetRef, path: &[LiveId]) -> CaptureButtonState {
        let widget = root.widget(cx, path);
        let enabled = {
            let button = widget
                .borrow::<Button>()
                .unwrap_or_else(|| panic!("missing capture button {path:?}"));
            button.enabled()
        };
        CaptureButtonState {
            uid: widget.widget_uid(),
            enabled,
            visible: widget.visible(),
            text: widget.as_button().text(),
        }
    }

    fn sync_capture_panel(host: &mut Drawn, panel: &str, backend: &CaptureSnapshotBackend) {
        host.registry.select(panel).unwrap();
        host.registry
            .sync(&mut host.cx, &appearance_context(backend));
        host.target.draw(&mut host.cx, &host.pages, DRAWN_SIZE);
        host.target.draw(&mut host.cx, &host.pages, DRAWN_SIZE);
    }

    fn reload_capture_controls(
        host: &mut Drawn,
        panel: &str,
        backend: &CaptureSnapshotBackend,
        expected: &[(&[LiveId], bool, bool)],
        case: &str,
    ) {
        sync_capture_panel(host, panel, backend);
        let root = host.pages.widget(&host.cx, &[LiveId::from_str(panel)]);
        let before: Vec<_> = expected
            .iter()
            .map(|(path, enabled, visible)| {
                let state = capture_button_state(&host.cx, &root, path);
                assert_eq!(
                    (state.enabled, state.visible),
                    (*enabled, *visible),
                    "{panel} {case} initial {path:?}"
                );
                state
            })
            .collect();

        let root_uid = root.widget_uid();
        for active in [true, false] {
            if !active {
                sync_capture_panel(host, "aisle_task", backend);
            }
            // Each snapshot makes a complete light -> dark -> light round trip,
            // first while selected, then while mounted behind another panel.
            for light in [false, true] {
                assert_capture_controls(
                    host, panel, root_uid, expected, &before, active, case,
                    "before fresh template reapply",
                );
                let root = host.pages.widget(&host.cx, &[LiveId::from_str(panel)]);
                let source = root.script_source();
                assert_ne!(source, ScriptObject::ZERO, "{panel} {case}: missing root template");
                let button_sources: Vec<_> = expected.iter().map(|(path, _, _)| {
                    let source = root.widget(&host.cx, path).script_source();
                    assert_ne!(source, ScriptObject::ZERO, "{panel} {case} {path:?}: missing button template");
                    source
                }).collect();
                let generation = host.cx.reload_generation;
                full_framework_appearance_reapply(host, light);
                // No mount, business sync or draw can repair these controls
                // before this assertion, including the currently visible panel.
                assert_capture_controls(
                    host, panel, root_uid, expected, &before, active, case,
                    "immediately after fresh template reapply",
                );
                assert_eq!(host.cx.reload_generation, generation + 1);
                let root = host.pages.widget(&host.cx, &[LiveId::from_str(panel)]);
                assert_ne!(root.script_source(), source, "{panel} {case}: root template was not refreshed");
                for ((path, _, _), source) in expected.iter().zip(button_sources) {
                    assert_ne!(
                        root.widget(&host.cx, path).script_source(), source,
                        "{panel} {case} {path:?}: button template was not refreshed"
                    );
                }

                host.registry.mount(&mut host.cx, &host.pages).unwrap();
                host.registry
                    .sync(&mut host.cx, &appearance_context(backend));
                host.target.draw(&mut host.cx, &host.pages, DRAWN_SIZE);
                host.target.draw(&mut host.cx, &host.pages, DRAWN_SIZE);
                assert_capture_controls(
                    host, panel, root_uid, expected, &before, active, case,
                    "after the same busy snapshot sync and draw",
                );
                dorobot_ux::sync_appearance(&mut host.cx, light);
                assert!(!host.cx.pending_style_reload, "capture {case}: stylesheet stayed pending");
            }
        }
        sync_capture_panel(host, panel, backend);
        assert_capture_controls(
            host, panel, root_uid, expected, &before, true, case,
            "after returning with the same busy snapshot",
        );
        host.cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "capture {case}: {errors:?}");
        });
    }

    fn assert_capture_controls(
        host: &Drawn,
        panel: &str,
        root_uid: WidgetUid,
        expected: &[(&[LiveId], bool, bool)],
        before: &[CaptureButtonState],
        active: bool,
        case: &str,
        stage: &str,
    ) {
        assert_eq!(host.registry.selected(), Some(if active { panel } else { "aisle_task" }));
        // Read the currently mounted root again so an obsolete handle cannot
        // make a replacement or a changed parent visibility pass unnoticed.
        let root = host.pages.widget(&host.cx, &[LiveId::from_str(panel)]);
        assert_eq!(root.widget_uid(), root_uid, "{panel} {case} {stage}: root identity");
        assert_eq!(root.visible(), active, "{panel} {case} {stage}: root visibility");
        let other = host.pages.widget(&host.cx, ids!(aisle_task));
        assert_eq!(other.visible(), !active, "{panel} {case} {stage}: other panel visibility");
        if panel == "page_record" {
            let nexus = expected[0].0[0] == live_id!(nexus_capture);
            assert_eq!(root.widget(&host.cx, ids!(nexus_capture)).visible(), nexus,
                "{panel} {case} {stage}: Nexus controls parent visibility");
            assert_eq!(root.widget(&host.cx, ids!(transport)).visible(), !nexus,
                "{panel} {case} {stage}: native controls parent visibility");
        }
        for ((path, _, _), previous) in expected.iter().zip(before) {
            assert_eq!(
                capture_button_state(&host.cx, &root, path),
                *previous,
                "{panel} {case} {path:?} {stage}, active={active}"
            );
        }
    }

    fn capture_host() -> Drawn {
        dorobot_flex::ui::frame::set_light_mode(1.0);
        let mut host = Drawn::new("aisle_task");
        dorobot_ux::sync_appearance(&mut host.cx, true);
        if host.cx.pending_style_reload {
            full_framework_appearance_reload(&mut host, true);
        }
        host
    }

    #[test]
    fn nexus_capture_appearance_reload_preserves_busy_record_review_and_stop_controls() {
        run_with_isolated_state_dir("capture_review_tests::nexus_capture_appearance_reload_preserves_busy_record_review_and_stop_controls", || {
        let _light = RestoreLightMode(dorobot_flex::ui::frame::light_mode());
        let mut host = capture_host();
        let mut backend = CaptureSnapshotBackend::new();
        let mut nexus = NexusState::default();
        nexus.kind = Some(NexusKind::Capture);
        nexus.busy = true;
        backend.nexus = Some(nexus);
        for (phase, pending) in [
            ("ready", false),
            ("ready", true),
            ("recording", false),
            ("recording", true),
            ("review", false),
            ("review", true),
            ("saving", false),
            ("saved", false),
            ("stopping", true),
        ] {
            let nexus = backend.nexus.as_mut().unwrap();
            nexus.snapshot.phase = phase.into();
            nexus.command_pending = pending;
            let ready = phase == "ready" && !pending;
            let recording = phase == "recording" && !pending;
            let review = phase == "review" && !pending;
            let expected: &[(&[LiveId], bool, bool)] = &[
                (ids!(nexus_capture.record), ready, phase == "ready"),
                (ids!(nexus_capture.finish), recording, phase == "recording"),
                (ids!(nexus_capture.save), review, phase == "review"),
                (ids!(nexus_capture.discard), review, phase == "review"),
                (ids!(nexus_capture.stop), phase != "stopping", true),
            ];
            reload_capture_controls(
                &mut host,
                "page_record",
                &backend,
                expected,
                &format!("{phase}, pending={pending}"),
            );
        }
        });
    }

    #[test]
    fn nexus_setup_appearance_reload_preserves_busy_start_and_stop_controls() {
        run_with_isolated_state_dir("capture_review_tests::nexus_setup_appearance_reload_preserves_busy_start_and_stop_controls", || {
        let _light = RestoreLightMode(dorobot_flex::ui::frame::light_mode());
        let mut host = capture_host();
        let mut backend = CaptureSnapshotBackend::new();
        backend.nexus = Some(NexusState::default());
        for (kind, busy, phase, pending) in [
            (Some(NexusKind::Capture), true, "recording", false),
            (Some(NexusKind::Capture), true, "recording", true),
            (Some(NexusKind::Capture), true, "review", false),
            (Some(NexusKind::Capture), true, "saving", false),
            (Some(NexusKind::Capture), true, "stopping", true),
            (Some(NexusKind::Train), true, "training", false),
            (None, false, "stopped", false),
        ] {
            let nexus = backend.nexus.as_mut().unwrap();
            nexus.kind = kind;
            nexus.busy = busy;
            nexus.snapshot.phase = phase.into();
            nexus.command_pending = pending;
            let capture = kind == Some(NexusKind::Capture);
            let expected: &[(&[LiveId], bool, bool)] = &[
                (ids!(start), !busy, true),
                (
                    ids!(stop),
                    capture && busy && phase != "stopping",
                    capture && busy,
                ),
            ];
            reload_capture_controls(
                &mut host,
                "nexus_setup",
                &backend,
                expected,
                &format!("{kind:?}, busy={busy}, {phase}, pending={pending}"),
            );
        }
        });
    }

    #[test]
    fn native_capture_appearance_reload_preserves_record_save_and_discard_guards() {
        run_with_isolated_state_dir("capture_review_tests::native_capture_appearance_reload_preserves_record_save_and_discard_guards", || {
        use dorobot_flex::api::{TakeReview, TakeVerdict};

        let _light = RestoreLightMode(dorobot_flex::ui::frame::light_mode());
        let mut host = capture_host();
        let mut backend = CaptureSnapshotBackend::new();
        backend.record.profile_label = "Offline test rig".into();
        let paths: &[&[LiveId]] = &[
            ids!(transport.btn_record),
            ids!(transport.btn_save),
            ids!(transport.btn_discard),
            ids!(transport.btn_rerecord),
        ];
        // Expected permissions are explicit for each user-visible capture state.
        // An ongoing recording keeps its Stop button available, including while
        // background work is busy. Saving a reviewed take disables every action.
        for (case, ready, recording, busy, take, permissions) in [
            (
                "not ready",
                false,
                false,
                false,
                false,
                [false, false, false, false],
            ),
            (
                "ready",
                true,
                false,
                false,
                false,
                [true, false, false, false],
            ),
            (
                "recording",
                true,
                true,
                false,
                false,
                [true, false, false, false],
            ),
            (
                "recording and busy",
                true,
                true,
                true,
                false,
                [true, false, false, false],
            ),
            (
                "finishing",
                true,
                false,
                true,
                false,
                [false, false, false, false],
            ),
            (
                "review",
                true,
                false,
                false,
                true,
                [false, true, true, true],
            ),
            (
                "saving",
                true,
                false,
                true,
                true,
                [false, false, false, false],
            ),
            (
                "saved",
                true,
                false,
                false,
                false,
                [true, false, false, false],
            ),
        ] {
            backend.record.ready_to_record = ready;
            backend.record.recording = recording;
            backend.record.busy = busy;
            backend.record.last_take = take.then(|| TakeReview {
                thumbnails: Vec::new(),
                verdict: TakeVerdict::ReadyToSave,
                warnings: Vec::new(),
            });
            let expected: Vec<_> = paths
                .iter()
                .zip(permissions)
                .map(|(path, enabled)| (*path, enabled, true))
                .collect();
            sync_capture_panel(&mut host, "page_record", &backend);
            let root = host.pages.widget(&host.cx, ids!(page_record));
            assert_eq!(
                root.button(&host.cx, ids!(transport.btn_record)).text(),
                if recording { "Stop" } else { "Record" }
            );
            reload_capture_controls(
                &mut host,
                "page_record",
                &backend,
                &expected,
                case,
            );
        }
        });
    }
}

#[test]
fn robot_manager_cfg_section_stays_top_aligned_and_accepts_typed_text() {
    run_with_isolated_state_dir("robot_manager_cfg_section_stays_top_aligned_and_accepts_typed_text", || {
    use dorobot_flex::api::robotics::*;

    struct RoboticsMock {
        mock: MockBackend,
        state: RoboticsSnapshot,
    }
    impl Backend for RoboticsMock {
        fn robotics(&self) -> Option<&RoboticsSnapshot> {
            Some(&self.state)
        }
        fn screen(&self) -> dorobot_flex::api::Screen {
            self.mock.screen()
        }
        fn library(&self) -> &dorobot_flex::api::LibraryState {
            self.mock.library()
        }
        fn hardware(&self) -> &dorobot_flex::api::HardwareState {
            self.mock.hardware()
        }
        fn record(&self) -> &dorobot_flex::api::RecordState {
            self.mock.record()
        }
        fn playback(&self) -> &dorobot_flex::api::PlaybackState {
            self.mock.playback()
        }
        fn eval(&self) -> &dorobot_flex::api::EvalState {
            self.mock.eval()
        }
        fn dispatch(&mut self, intent: Intent) {
            self.mock.dispatch(intent);
        }
    }

    let mut state = RoboticsSnapshot::default();
    let unavailable = serde_json::json!({"available":false,"missing":["No adapter"]});
    let asset: std::sync::Arc<RobotAsset> = std::sync::Arc::new(
        serde_json::from_value(serde_json::json!({
            "schema":"dorobot.robot-asset.v1",
            "meta":{"reference":{"id":"g1.asset","version":1},"name":"Unitree G1","description":""},
            "content_sha256":"abc",
            "archive":"imports/robots/g1",
            "urdf":"g1.urdf",
            "srdf":null,
            "category":"humanoid",
            "source":"Unitree",
            "license":"BSD",
            "files":[],
            "robot_name":"g1_29dof",
            "root_link":"pelvis",
            "links":["pelvis"],
            "joints":[],
            "sensors":[],
            "control_interfaces":[],
            "semantic_groups":[],
            "import":{"available":true,"missing":[]},
            "preview":unavailable,
            "simulation":unavailable,
            "training":unavailable
        }))
        .unwrap(),
    );
    state
        .resources
        .robot_assets
        .insert(asset.meta.reference.key(), asset);
    let backend = std::rc::Rc::new(std::cell::RefCell::new(RoboticsMock {
        mock: MockBackend::new(),
        state,
    }));

    let slot: std::rc::Rc<std::cell::RefCell<Option<WidgetRef>>> = Default::default();
    let reg_rc: std::rc::Rc<std::cell::RefCell<Option<PluginRegistry>>> = Default::default();
    let app = slot.clone();
    let reg_cb = reg_rc.clone();
    let bk_cb = backend.clone();
    let mut cx = Cx::new(Box::new(move |cx, event| {
        if let Event::Actions(actions) = event {
            if let Some(ref mut reg) = *reg_cb.borrow_mut() {
                reg.handle_actions(cx, actions, &mut *bk_cb.borrow_mut());
            }
        }
        let root = app.borrow().clone();
        if let Some(root) = root {
            root.handle_event(cx, event, &mut Scope::empty());
        }
    }));
    cx.init_cx_os();
    let mut registry = dorobot_flex::plugins::builtin_plugins();
    cx.with_vm(|vm| {
        dorobot_studio_core::register_ui(vm);
        registry.register_widgets(vm);
        assert!(vm.take_errors().is_empty());
    });
    let host_root = cx.with_vm(|vm| {
        let value = script_eval!(vm, {
            use mod.prelude.widgets.* use mod.widgets.*
            View{
                width: Fill height: Fill flow: Down
                pages := View{width: Fill height: Fill}
            }
        });
        WidgetRef::script_from_value(vm, value)
    });
    let pages = host_root.widget(&cx, ids!(pages));
    registry.mount(&mut cx, &pages).unwrap();
    registry.select("robot_manager").unwrap();
    *reg_rc.borrow_mut() = Some(registry);
    *slot.borrow_mut() = Some(host_root.clone());
    let mut target = ui_checks::UiCheckTarget::new(&mut cx);
    let mut localizer = dorobot_flex::i18n::Localizer::default();

    let sync_and_draw = |cx: &mut Cx, reg_rc: &std::rc::Rc<std::cell::RefCell<Option<PluginRegistry>>>, host_root: &WidgetRef, target: &mut ui_checks::UiCheckTarget, backend: &std::rc::Rc<std::cell::RefCell<RoboticsMock>>, localizer: &mut dorobot_flex::i18n::Localizer| {
        let bk = backend.borrow();
        let context = PanelContext {
            language: dorobot_studio_core::i18n::Language::Chinese,
            backend: &*bk,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        };
        reg_rc.borrow_mut().as_mut().unwrap().sync(cx, &context);
        drop(bk);
        let mut protected = std::collections::HashSet::new();
        let rm = host_root.widget(cx, ids!(robot_manager));
        if !rm.is_empty() {
            protected.insert(rm.widget_uid());
        }
        localizer.apply(cx, host_root, dorobot_studio_core::i18n::Language::Chinese, &protected);
        target.draw(cx, host_root, DRAWN_SIZE);
        target.draw(cx, host_root, DRAWN_SIZE);
    };

    sync_and_draw(&mut cx, &reg_rc, &host_root, &mut target, &backend, &mut localizer);

    let click_at = |cx: &mut Cx, x: f64, y: f64, t: f64| {
        let button_raw_bits = MouseButton::PRIMARY.bits();
        cx.dispatch_studio_msg(
            studio::StudioToApp::MouseDown(studio::RemoteMouseDown {
                button_raw_bits,
                x,
                y,
                time: t,
                modifiers: Default::default(),
            }),
            CxWindowPool::id_zero(),
            Vec2d::default(),
        );
        cx.dispatch_studio_msg(
            studio::StudioToApp::MouseUp(studio::RemoteMouseUp {
                button_raw_bits,
                x,
                y,
                time: t + 0.05,
                modifiers: Default::default(),
            }),
            CxWindowPool::id_zero(),
            Vec2d::default(),
        );
    };

    // Switch to the Sim Library tab (rm_models_page) before selecting the first robot asset.
    let root = pages.widget(&cx, ids!(robot_manager));
    let tab_rect = root.widget(&cx, ids!(rm_tab_models)).area().rect(&cx);
    click_at(&mut cx, tab_rect.pos.x + tab_rect.size.x / 2.0, tab_rect.pos.y + tab_rect.size.y / 2.0, 0.5);
    sync_and_draw(&mut cx, &reg_rc, &host_root, &mut target, &backend, &mut localizer);

    // Select first robot asset in left list
    let asset_rect = root.widget(&cx, ids!(rm_assets.rm_asset_0.btn)).area().rect(&cx);
    click_at(&mut cx, asset_rect.pos.x + asset_rect.size.x / 2.0, asset_rect.pos.y + asset_rect.size.y / 2.0, 1.0);
    sync_and_draw(&mut cx, &reg_rc, &host_root, &mut target, &backend, &mut localizer);

    // Base & scene header must sit immediately below rm_context (never shoved to bottom-right).
    let ctx_rect = root.widget(&cx, ids!(rm_context)).area().rect(&cx);
    let toggle_rect = root.widget(&cx, ids!(rm_cfg_toggle)).area().rect(&cx);
    let gap = toggle_rect.pos.y - (ctx_rect.pos.y + ctx_rect.size.y);
    assert!(
        gap >= 0.0 && gap <= 20.0,
        "rm_cfg_toggle drifted below rm_context: ctx={ctx_rect:?}, toggle={toggle_rect:?}, gap={gap}"
    );

    // Expand Base & scene config via real click
    click_at(&mut cx, toggle_rect.pos.x + toggle_rect.size.x / 2.0, toggle_rect.pos.y + toggle_rect.size.y / 2.0, 3.0);
    sync_and_draw(&mut cx, &reg_rc, &host_root, &mut target, &backend, &mut localizer);
    assert!(root.widget(&cx, ids!(rm_cfg_body)).visible());

    // Hover ? badge then leave
    let help_rect = root.widget(&cx, ids!(rm_cfg_help)).area().rect(&cx);
    cx.dispatch_studio_msg(
        studio::StudioToApp::MouseMove(studio::RemoteMouseMove {
            x: help_rect.pos.x + 5.0,
            y: help_rect.pos.y + 5.0,
            time: 4.0,
            modifiers: Default::default(),
        }),
        CxWindowPool::id_zero(),
        Vec2d::default(),
    );
    cx.dispatch_studio_msg(
        studio::StudioToApp::MouseMove(studio::RemoteMouseMove {
            x: 10.0,
            y: 10.0,
            time: 4.1,
            modifiers: Default::default(),
        }),
        CxWindowPool::id_zero(),
        Vec2d::default(),
    );

    // Click rm_cfg_name and type Chinese + ASCII text
    let input_rect = root.widget(&cx, ids!(rm_cfg_name)).area().rect(&cx);
    assert!(input_rect.size.x > 100.0 && input_rect.size.y >= 28.0);
    click_at(&mut cx, input_rect.pos.x + input_rect.size.x / 2.0, input_rect.pos.y + input_rect.size.y / 2.0, 6.0);
    assert!(cx.has_key_focus(root.widget(&cx, ids!(rm_cfg_name)).area()));
    sync_and_draw(&mut cx, &reg_rc, &host_root, &mut target, &backend, &mut localizer);
    cx.dispatch_studio_msg(
        studio::StudioToApp::TextInput(TextInputEvent {
            input: "G1 抓木块".into(),
            ..Default::default()
        }),
        CxWindowPool::id_zero(),
        Vec2d::default(),
    );
    sync_and_draw(&mut cx, &reg_rc, &host_root, &mut target, &backend, &mut localizer);
    assert_eq!(root.text_input(&mut cx, ids!(rm_cfg_name)).text(), "G1 抓木块");
    cx.with_vm(|vm| {
        let errs = vm.take_errors();
        assert!(errs.is_empty(), "{errs:?}");
    });
    });
}

#[test]
fn ambient_isolated_env_flag_cannot_bypass_subprocess_isolation() {
    const SELF_NAME: &str = "ambient_isolated_env_flag_cannot_bypass_subprocess_isolation";
    const OUTER_ARG: &str = "__dorobot_flex_env_decoy_outer__=1";
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args.iter().any(|a| a == OUTER_ARG) {
        let decoy = std::path::PathBuf::from(
            std::env::var_os("DOROBOT_FLEX_PLUGIN_TEST_ISOLATED").expect("decoy env set"),
        );
        run_with_isolated_state_dir(SELF_NAME, || {
            let state_dir = std::path::PathBuf::from(
                std::env::var_os("DOROBOT_STUDIO_STATE_DIR").expect("isolated state dir"),
            );
            assert_ne!(
                state_dir,
                decoy.parent().unwrap(),
                "must run in fresh isolated state dir, not decoy parent"
            );
        });
        assert!(
            !decoy.exists(),
            "ambient DOROBOT_FLEX_PLUGIN_TEST_ISOLATED must NOT be treated as child marker"
        );
        return;
    }
    if is_isolated_child_invocation(SELF_NAME) {
        run_with_isolated_state_dir(SELF_NAME, || {
            use std::io::Write;
            let state_dir = std::path::PathBuf::from(
                std::env::var_os("DOROBOT_STUDIO_STATE_DIR").expect("isolated state dir"),
            );
            let body_ran = state_dir.parent().expect("state dir parent").join("body.ran");
            let mut f = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&body_ran)
                .expect("create internal body.ran marker");
            f.write_all(b"ran").expect("write internal body.ran marker");
            assert!(std::env::var_os("DOROBOT_FLEX_PLUGIN_TEST_ISOLATED").is_none());
            assert!(std::env::var_os("DOROBOT_FLEX_BODY_RAN_MARKER").is_none());
        });
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let decoy = tmp.path().join("decoy.marker");
    let env_sentinel = tmp.path().join("sentinel.txt");
    std::fs::write(&env_sentinel, b"untouched").unwrap();
    let exe = std::env::current_exe().unwrap();
    let status = std::process::Command::new(&exe)
        .args(["--exact", SELF_NAME, "--skip", OUTER_ARG, "--nocapture", "--test-threads=1"])
        .env("DOROBOT_FLEX_PLUGIN_TEST_ISOLATED", &decoy)
        .env("DOROBOT_FLEX_BODY_RAN_MARKER", &env_sentinel)
        .status()
        .unwrap();
    assert!(status.success(), "env decoy outer check failed: {status}");
    assert!(!decoy.exists(), "ambient env flag bypassed isolation and wrote decoy");
    assert_eq!(
        std::fs::read(&env_sentinel).unwrap(),
        b"untouched",
        "ambient DOROBOT_FLEX_BODY_RAN_MARKER must NOT be written by isolated child"
    );

    // Verify manually passing exact+skip without parent-created ready marker panics BEFORE body().
    let bad_tmp = tempfile::tempdir().unwrap();
    let bad_state = bad_tmp.path().join("state");
    let body_ran = bad_tmp.path().join("body.ran");
    std::fs::create_dir_all(&bad_state).unwrap();
    let skip_self = format!("__dorobot_flex_isolated_v1__={SELF_NAME}");
    let bad_status = std::process::Command::new(&exe)
        .args(["--exact", SELF_NAME, "--skip", &skip_self, "--nocapture", "--test-threads=1"])
        .env("DOROBOT_STUDIO_STATE_DIR", &bad_state)
        .status()
        .unwrap();
    assert!(
        !bad_status.success(),
        "manual child args without parent ready marker must be rejected before body()"
    );
    assert!(
        !body_ran.exists(),
        "body() must NOT execute before isolated.ready validation"
    );
}
