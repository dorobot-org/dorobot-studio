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
    let labels: Vec<_> = children.iter().map(|(_, child)| child.text()).collect();
    assert_eq!(labels, [
        "Robot control",
        "Data collection",
        "任务编排 / Orchestration",
        "Training & inference",
        "AISLE Studio",
        "Dviz",
        "SLAM Nav",
        "Run diagnostics",
        "Training",
        "Assembly",
        "Robots",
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
    let (mut cx,registry)=setup();
    assert_eq!(registry.panel_owner("robot_manager"),Some("dorobot.robot_manager"));
    let first=cx.with_vm(|vm|registry.create_instance("robot_manager",vm)).unwrap();
    let second=cx.with_vm(|vm|registry.create_instance("robot_manager",vm)).unwrap();
    assert_ne!(first.root().widget_uid(),second.root().widget_uid());
    for path in [ids!(rm_viewport) as &[LiveId],ids!(rm_context),ids!(rm_assets)] {assert!(!first.root().widget(&cx,path).is_empty());}
    assert!(!first.root().button(&mut cx,ids!(rm_new)).is_empty());
    assert!(first.root().text_input(&mut cx,ids!(robotics_json_editor)).is_empty());
    cx.with_vm(|vm|assert!(vm.take_errors().is_empty()));
}
#[test]
fn builtin_periodic_sync_is_panel_capability_and_not_a_new_host_id_whitelist() {
    let (mut cx,registry)=setup();
    for name in ["robot_manager","robotics_training_lab","robotics_assembly_lab"] {
        let panel=cx.with_vm(|vm|registry.create_instance(name,vm)).unwrap();assert!(panel.wants_periodic_sync(),"{name}");
    }
    let original=cx.with_vm(|vm|registry.create_instance("page_hardware",vm)).unwrap();assert!(!original.wants_periodic_sync());
    assert!(!registry.wants_periodic_sync(),"Creating detached instances must not activate timer sync");
}
