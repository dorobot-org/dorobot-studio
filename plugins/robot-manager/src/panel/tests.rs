use super::*;
use dorobot_studio_core::api::{
    mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState, Screen,
};
static SUBNAV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Recorder {
    inner: MockBackend,
    state: RoboticsSnapshot,
    intents: Vec<Intent>,
    _subnav_lock: std::sync::MutexGuard<'static, ()>,
}
impl Backend for Recorder {
    fn robotics(&self) -> Option<&RoboticsSnapshot> {
        Some(&self.state)
    }
    fn screen(&self) -> Screen {
        self.inner.screen()
    }
    fn library(&self) -> &LibraryState {
        self.inner.library()
    }
    fn hardware(&self) -> &HardwareState {
        self.inner.hardware()
    }
    fn record(&self) -> &RecordState {
        self.inner.record()
    }
    fn playback(&self) -> &PlaybackState {
        self.inner.playback()
    }
    fn eval(&self) -> &EvalState {
        self.inner.eval()
    }
    fn dispatch(&mut self, intent: Intent) {
        self.intents.push(intent);
    }
}
fn setup() -> (Cx, RobotManagerPanel, Recorder) {
    let subnav_lock = SUBNAV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cx = Cx::new(Box::new(|_, _| {}));
    cx.init_cx_os();
    let panel = cx.with_vm(|vm| {
        vm.capture_errors();
        dorobot_studio_core::register_ui(vm);
        style::script_mod(vm);
        let panel = RobotManagerPanel::create_with_physical(
            vm,
            crate::physical_tab::PhysicalTabState::default(),
        );
        assert!(vm.take_errors().is_empty());
        panel
    });
    (
        cx,
        panel,
        Recorder {
            inner: MockBackend::new(),
            state: RoboticsSnapshot::default(),
            intents: vec![],
            _subnav_lock: subnav_lock,
        },
    )
}
#[test]
fn dynamic_widgets_evaluate_in_an_independent_app_scope_and_empty_preview_never_draws_3d() {
    let (mut cx, mut panel, backend) = setup();
    // A fresh eval parent has no imported Fill. The broken expression must fail here,
    // establishing that the real widget factory is not borrowing a previous UI import.
    cx.with_vm(|vm| {
        vm.capture_errors();
        let isolated = vm.new_object();
        let _ = vm.eval_in_scope(
            script! {mod.widgets.robotmanager.Action{width:Fill}},
            isolated,
        );
        let errors = vm.take_errors();
        assert!(
            !errors.is_empty(),
            "Negative control unexpectedly inherited Fill"
        );
        assert!(format!("{errors:?}").contains("Fill"));
        for kind in [
            DynamicWidget::Body,
            DynamicWidget::Input,
            DynamicWidget::Action,
            DynamicWidget::Pick,
        ] {
            let isolated = vm.new_object();
            let value = vm.eval_in_scope(dynamic_script(kind), isolated);
            let widget = WidgetRef::script_from_value(vm, value);
            assert!(!widget.is_empty());
            assert!(vm.take_errors().is_empty());
        }
    });
    assert!(!panel.root.widget(&cx, ids!(rm_viewport)).visible());
    assert!(panel.root.widget(&cx, ids!(rm_empty)).visible());
    panel.switch(&mut cx, &backend.state, Mode::Import);
    panel.switch(&mut cx, &backend.state, Mode::Browse);
    let robot=robot_assets::robot::load_robot_from_string("<robot name='box'><link name='base'><visual><geometry><box size='1 1 1'/></geometry></visual></link></robot>","").unwrap();
    assert!(panel.adopt_preview(&mut cx, robot));
    assert!(panel.preview_loaded);
    assert!(panel.root.widget(&cx, ids!(rm_viewport)).visible());
    assert!(!panel.root.widget(&cx, ids!(rm_empty)).visible());
    panel.hide_preview(&mut cx, "Load failed".into());
    assert!(!panel.preview_loaded);
    assert!(!panel.root.widget(&cx, ids!(rm_viewport)).visible());
    assert!(panel.root.widget(&cx, ids!(rm_empty)).visible());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
fn click(cx: &mut Cx, panel: &mut RobotManagerPanel, backend: &mut Recorder, path: &[LiveId]) {
    let button = panel.root.button(cx, path);
    assert!(!button.is_empty(), "Missing button path: {path:?}");
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(
            button.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    });
    assert!(panel.handle_actions(cx, &actions, backend));
}
#[test]
fn contexts_localization_drafts_and_confirmation_do_not_dispatch_early() {
    let (mut cx, mut panel, mut backend) = setup();
    for language in [Language::Chinese, Language::English] {
        panel.sync(
            &mut cx,
            &PanelContext {
                backend: &backend,
                language,
                rig_editing: false,
                show_help: false,
                show_details: false,
                live_controls: false,
            },
        );
        assert!(panel.fields.is_empty());
        click(&mut cx, &mut panel, &mut backend, ids!(rm_new));
        panel.fields["name"]
            .as_text_input()
            .set_text(&mut cx, "User robot / 用户本体");
        panel.fields["source"]
            .as_text_input()
            .set_text(&mut cx, "Fixture");
        panel.fields["license"]
            .as_text_input()
            .set_text(&mut cx, "unknown");
        click(&mut cx, &mut panel, &mut backend, ids!(rm_browse));
        click(&mut cx, &mut panel, &mut backend, ids!(rm_new));
        assert_eq!(panel.input("name"), "User robot / 用户本体");
        let request = panel.import_request(&backend.state).unwrap();
        panel.confirm(&mut cx, request);
        assert!(backend.intents.is_empty());
        click(&mut cx, &mut panel, &mut backend, ids!(rm_cancel));
        assert!(backend.intents.is_empty());
        panel.switch(&mut cx, &backend.state, Mode::Browse);
    }
    let a = unique("robot");
    let b = unique("robot");
    assert_ne!(a, b);
    let previous = dorobot_studio_core::ui::frame::light_mode();
    for light in [0., 1.] {
        dorobot_studio_core::ui::frame::set_light_mode(light);
        panel.switch(&mut cx, &backend.state, Mode::Import);
        panel.fields["name"]
            .as_text_input()
            .set_text(&mut cx, "Untranslated user name");
        let intent = panel.import_request(&backend.state).unwrap();
        panel.confirm(&mut cx, intent);
        panel.theme = None;
        style::theme(&mut cx, &panel.root, &mut panel.theme);
        assert_eq!(
            panel.fields["name"].as_text_input().text(),
            "Untranslated user name"
        );
        panel.root.modal(&mut cx, ids!(rm_confirm)).close(&mut cx);
    }
    dorobot_studio_core::ui::frame::set_light_mode(previous);
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn confirmed_import_has_automatic_identity_and_single_explicit_dispatch() {
    let (mut cx, mut panel, mut backend) = setup();
    panel.switch(&mut cx, &backend.state, Mode::Import);
    panel.fields["name"]
        .as_text_input()
        .set_text(&mut cx, "Fixture");
    let intent = panel.import_request(&backend.state).unwrap();
    assert!(
        matches!(&intent,RoboticsIntent::ImportRobot(r) if r.meta.reference.id.starts_with("robot.")&&r.meta.reference.version==1)
    );
    panel.confirm(&mut cx, intent);
    assert!(backend.intents.is_empty());
    click(&mut cx, &mut panel, &mut backend, ids!(rm_accept));
    assert_eq!(backend.intents.len(), 1);
    assert!(matches!(
        &backend.intents[0],
        Intent::Robotics(RoboticsIntent::ImportRobot(_))
    ));
}
#[test]
fn registry_timer_route_adopts_real_background_preview_and_locale_without_user_actions() {
    use std::{fs,sync::Arc,time::{Duration,Instant}};
    let scratch=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tmp/robot-manager-periodic-tests");fs::create_dir_all(&scratch).unwrap();
    let temp=tempfile::Builder::new().prefix("case-").tempdir_in(scratch).unwrap();let source=temp.path().join("description");let data=temp.path().join("data");fs::create_dir_all(&source).unwrap();fs::create_dir_all(&data).unwrap();
    let urdf=source.join("box.urdf");fs::write(&urdf,"<robot name='periodic_box'><link name='base'><visual><geometry><box size='1 1 1'/></geometry></visual></link></robot>").unwrap();
    let reference=ResourceRef{id:"periodic.box".into(),version:1};
    let asset=robot_assets::import(&data,RobotImportRequest{meta:ResourceMeta{reference:reference.clone(),name:"Opaque model name".into(),description:String::new()},package_root:source,urdf,srdf:None,category:"other".into(),source:"isolated CPU fixture".into(),license:"Fixture".into()}).unwrap();
    let mut backend=Recorder{inner:MockBackend::new(),state:RoboticsSnapshot::default(),intents:vec![],_subnav_lock:SUBNAV_TEST_LOCK.lock().unwrap_or_else(|e|e.into_inner())};backend.state.data_root=data;backend.state.revision=1;backend.state.resources.robot_assets.insert(reference.key(),Arc::new(asset));
    backend.state.robot_import=Some(RobotImportState{generation:1,reference,phase:"completed".into(),message:"Imported".into()});
    let mut cx=Cx::new(Box::new(|_,_|{}));cx.init_cx_os();let mut registry=PluginRegistry::default();registry.register(Box::new(crate::RobotManagerPlugin)).unwrap();
    cx.with_vm(|vm|{vm.capture_errors();dorobot_studio_core::register_ui(vm);registry.register_widgets(vm);});
    let container=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{}});WidgetRef::script_from_value(vm,value)});
    registry.mount(&mut cx,&container).unwrap();registry.select("robot_manager").unwrap();
    let context=|language|PanelContext{backend:&backend,language,rig_editing:false,show_help:false,show_details:false,live_controls:false};
    registry.sync(&mut cx,&context(Language::English));assert!(registry.wants_periodic_sync());
    let root=container.widget(&cx,ids!(robot_manager));let viewport=root.widget(&cx,ids!(rm_viewport));let deadline=Instant::now()+Duration::from_secs(5);
    loop {
        assert!(registry.sync_periodic(&mut cx,&context(Language::English)));
        if viewport.borrow::<RobotView>().unwrap().robot().is_some(){break;}
        assert!(Instant::now()<deadline,"Periodic route did not adopt completed preview");std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(viewport.borrow::<RobotView>().unwrap().robot().unwrap().name,"periodic_box");assert!(viewport.visible());assert!(!root.widget(&cx,ids!(rm_empty)).visible());assert!(backend.intents.is_empty());
    let inspector=root.widget(&cx,ids!(rm_context));let first=inspector.borrow::<View>().unwrap().children[0].1.widget_uid();
    for _ in 0..3 {assert!(registry.sync_periodic(&mut cx,&context(Language::English)));}
    assert_eq!(inspector.borrow::<View>().unwrap().children[0].1.widget_uid(),first,"Idle ticks rebuilt the page");
    assert!(registry.sync_periodic(&mut cx,&context(Language::Chinese)));assert_eq!(root.label(&mut cx,ids!(rm_title)).text(),"机器人库");
    cx.with_vm(|vm|{let errors=vm.take_errors();assert!(errors.is_empty(),"{errors:?}");});
}
fn description(id: &str, category: &str) -> std::sync::Arc<RobotAsset> {
    let unavailable = serde_json::json!({"available":false,"missing":["No adapter"]});
    std::sync::Arc::new(serde_json::from_value(serde_json::json!({"schema":"dorobot.robot-asset.v1","meta":{"reference":{"id":id,"version":1},"name":id,"description":""},"content_sha256":id,"archive":"imports/robots/fixture","urdf":"robot.urdf","srdf":null,"category":category,"source":"fixture","license":"Fixture","files":[],"robot_name":id,"root_link":"base","links":["base"],"joints":[],"sensors":[],"control_interfaces":[],"semantic_groups":[],"import":{"available":true,"missing":[]},"preview":unavailable,"simulation":unavailable,"training":unavailable})).unwrap())
}
#[test]
fn search_archive_revision_configuration_and_task_navigation_use_exact_version_refs() {
    let (mut cx, mut panel, mut backend) = setup();
    let asset = description("fixture.humanoid", "humanoid");
    let other = description("fixture.arm", "fixed_arm");
    backend
        .state
        .resources
        .robot_assets
        .insert(asset.meta.reference.key(), asset.clone());
    backend
        .state
        .resources
        .robot_assets
        .insert(other.meta.reference.key(), other);
    backend.state.revision = 1;
    panel.sync(
        &mut cx,
        &PanelContext {
            backend: &backend,
            language: Language::English,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );
    assert_eq!(panel.rows.len(), 2);
    panel
        .root
        .text_input(&mut cx, ids!(rm_search))
        .set_text(&mut cx, "humanoid");
    panel.lists(&mut cx, &backend.state);
    assert_eq!(panel.rows.len(), 1);
    panel.select_asset(&mut cx, &backend.state, asset.meta.reference.clone());
    panel.switch(&mut cx, &backend.state, Mode::Configure);
    click(&mut cx, &mut panel, &mut backend, ids!(rm_new_version));
    assert_eq!(panel.import_id, asset.meta.reference.id);
    assert!(
        matches!(panel.import_request(&backend.state).unwrap(),RoboticsIntent::ImportRobot(r) if r.meta.reference.version==2)
    );
    panel.switch(&mut cx, &backend.state, Mode::Configure);
    click(&mut cx, &mut panel, &mut backend, ids!(rm_archive));
    assert!(backend.intents.is_empty());
    assert!(matches!(
        &panel.pending,
        Some(RoboticsIntent::SetRobotArchived { archived: true, .. })
    ));
    click(&mut cx, &mut panel, &mut backend, ids!(rm_cancel));
    backend
        .state
        .resources
        .archived_robot_assets
        .insert(asset.meta.reference.key());
    panel.lists(&mut cx, &backend.state);
    assert_eq!(panel.rows.len(), 0);
    click(&mut cx, &mut panel, &mut backend, ids!(rm_show_archived));
    assert_eq!(panel.rows.len(), 1);
    backend.state.resources.archived_robot_assets.clear();
    panel.switch(&mut cx, &backend.state, Mode::Configure);
    panel.fields["configuration_name"]
        .as_text_input()
        .set_text(&mut cx, "My body");
    let request = match panel.config_request().unwrap() {
        RoboticsIntent::ConfigureRobot(r) => r,
        _ => unreachable!(),
    };
    let (device, scene) = robot_assets::configure(&backend.state.resources, request).unwrap();
    let scene = scene.unwrap();
    assert_eq!(scene.principal_device, device.meta.reference);
    backend
        .state
        .resources
        .devices
        .insert(device.meta.reference.key(), device.clone());
    backend
        .state
        .resources
        .scenes
        .insert(scene.meta.reference.key(), scene.clone());
    panel.selected_device = Some(device.meta.reference);
    panel.list_signature.clear();
    panel.lists(&mut cx, &backend.state);
    assert_eq!(panel.scene_refs, vec![scene.meta.reference]);
    panel
        .root
        .drop_down(&mut cx, ids!(rm_scenes))
        .set_selected_item(&mut cx, 1);
    click(&mut cx, &mut panel, &mut backend, ids!(rm_training));
    assert_eq!(
        panel.take_navigation().as_deref(),
        Some("robotics_training_lab")
    );
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn quick_fill_presets_populate_import_draft_fields() {
    let (mut cx, mut panel, mut backend) = setup();
    let ctx = PanelContext {
        backend: &backend,
        language: Language::Chinese,
        rig_editing: false,
        show_help: false,
        show_details: false,
        live_controls: false,
    };
    panel.sync(&mut cx, &ctx);
    assert!(!panel.root.button(&cx, ids!(rm_quick_g1)).is_empty());
    click(&mut cx, &mut panel, &mut backend, ids!(rm_quick_g1));
    assert_eq!(panel.input("name"), "Unitree G1");
    assert!(std::path::Path::new(&panel.input("package"))
        .ends_with(std::path::Path::new("data").join("g1")));
    assert!(std::path::Path::new(&panel.input("urdf"))
        .ends_with(std::path::Path::new("data").join("g1").join("g1.urdf")));
    assert_eq!(panel.input("source"), "Unitree");
    assert_eq!(panel.input("license"), "BSD-3-Clause");
    click(&mut cx, &mut panel, &mut backend, ids!(rm_quick_so101));
    assert_eq!(panel.input("name"), "SO-101");
    assert!(panel.input("urdf").ends_with("so101_new_calib.urdf"));
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

#[test]
fn chinese_empty_state_has_no_english_preview_prompt_and_cta_navigates_to_training_lab() {
    let (mut cx, mut panel, mut backend) = setup();
    panel.sync(
        &mut cx,
        &PanelContext {
            backend: &backend,
            language: Language::Chinese,
            rig_editing: false,
            show_help: false,
            show_details: false,
            live_controls: false,
        },
    );
    let preview_txt = panel.root.label(&mut cx, ids!(rm_preview_state)).text();
    let empty_txt = panel.root.label(&mut cx, ids!(rm_empty_message)).text();
    let cta_txt = panel.root.button(&mut cx, ids!(rm_enter_sim_capture)).text();
    assert!(!preview_txt.contains("Select a description to preview"), "got {preview_txt}");
    assert!(!empty_txt.contains("Select a description to preview"), "got {empty_txt}");
    assert!(cta_txt.contains("仿真") || cta_txt.contains("示教"), "got {cta_txt}");
    assert!(panel.root.button(&mut cx, ids!(rm_enter_sim_capture)).visible());
    click(&mut cx, &mut panel, &mut backend, ids!(rm_enter_sim_capture));
    assert_eq!(
        panel.take_navigation().as_deref(),
        Some("robotics_training_lab")
    );
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
