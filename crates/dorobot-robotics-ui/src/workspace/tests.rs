use super::*;
use dorobot_studio_core::api::{
    mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState, Screen,
};
struct UiRecorder {
    inner: MockBackend,
    intents: Vec<Intent>,
    snapshot: Option<RoboticsSnapshot>,
}
impl Backend for UiRecorder {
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
    fn robotics(&self) -> Option<&RoboticsSnapshot> {
        self.snapshot.as_ref()
    }
}

fn click(cx: &mut Cx, panel: &mut RoboticsPanel, backend: &mut UiRecorder, path: &[LiveId]) {
    let uid = panel.root.widget(cx, path).widget_uid();
    let actions = cx.capture_actions(|cx| {
        cx.widget_action(uid, ButtonAction::Clicked(KeyModifiers::default()))
    });
    assert!(panel.handle_actions(cx, &actions, backend));
}
fn real_resources() -> RoboticsSnapshot {
    // Extracted from the user's retained Studio state on 2026-12-01.
    // No provider tag is invented for native checkpoints.
    let actual:Value=serde_json::from_str(r###"{"g1-stand-rl-task@1":{"configuration":{"backend":"zealot-nexus","command":[0.0,0.0,0.0],"iterations":1,"profile":"zealot-g1-stand23","schedule_horizon":500,"seed":231129},"contract":{"robot_profile":"zealot-g1-stand23","base_mode":"floating","action_schema":"zealot-g1-stand23.residual12.v1","observation_schema":"zealot-g1-stand23.actor79.v1","physics_profile":"zealot.g1-stand23.native-pd.floating.v1","sensor_profile":"zealot.head-rgb.v1"}},"g1-walk-rl-task@1":{"configuration":{"backend":"zealot-nexus","command":[0.3,0.0,0.0],"iterations":1,"profile":"zealot-g1-walk23","schedule_horizon":500,"seed":231129},"contract":{"robot_profile":"zealot-g1-walk23","base_mode":"floating","action_schema":"zealot-g1-walk23.residual12.v1","observation_schema":"zealot-g1-walk23.actor79.v1","physics_profile":"zealot.g1-walk23.native-pd.floating.v1","sensor_profile":"zealot.head-rgb.v1"}},"g1-woodblock-task@1":{"configuration":{"example_scope":{"generalization":"unverified","kind":"fixed-initial-single-case"},"model_refs":[],"preconditions":{"scene_loaded":true},"template_id":"pick-place-left","workflow":{"collection":{"method":"agent","seed":98105,"target_episodes":15,"variation":{"object_positions_m":[[0.3,0.14,0.74],[0.3,0.17,0.74],[0.3,0.2,0.74],[0.29,0.23,0.74],[0.28,0.26,0.74]],"position_jitter_m":0.0,"yaw_jitter_rad":0.0}},"goal":"Left arm contact pick and place","posture_profile":"g1-23.custom-dex1-inclined-jaw-y.v3","schema":"dorobot.g1-task-workflow.v1","success":{"hold_seconds":0.3,"kind":"pick-place","max_penetration_m":0.002,"min_lift_m":0.035,"object_id":"block","side":"left","target_id":"placement-target","timeout_seconds":30.0,"tolerance_m":0.03},"template_id":"pick-place-left"}},"contract":{"robot_profile":"g1-23dof-rev-1-0-dex1-3cam-candidate-v1","base_mode":"fixed","action_schema":"g1-23.custom-dex1.actions12.v1","observation_schema":"g1-23.custom-dex1.state12-rgb3.v1","physics_profile":"dimforge.nexus-0.7.0.position-slew.fixed.dt0025","sensor_profile":"nexus-balanced-rgbd-v3"}}}"###).unwrap();
    let mut s = RoboticsSnapshot::default();
    s.worker_available = true;
    for profile in [
        ExampleProfile::Woodblock,
        ExampleProfile::Stand,
        ExampleProfile::Walk,
    ] {
        let (mut device, mut scene, mut task) = crate::presets::example(&s.resources, profile);
        let value = &actual[&task.meta.reference.key()];
        task.configuration = value["configuration"].clone();
        task.contract = serde_json::from_value(value["contract"].clone()).unwrap();
        device.contract = task.contract.clone();
        scene.contract = task.contract.clone();
        let model = ModelRecord {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: format!("{}-cpu", profile.stem()),
                    version: 1,
                },
                name: format!("{} CPU fixture", profile.stem()),
                description: String::new(),
            },
            contract: task.contract.clone(),
            path: PathBuf::from("fixture/policy.safetensors"),
            source_job: None,
            training_step: None,
            provenance: if profile == ExampleProfile::Woodblock {
                json!({"provider":"act","diagnostic_only":false})
            } else {
                json!({"native_job":{"config":{"profile":profile.runner(),"native_reference":{"threshold":{"also_require":"existing motion_tracking_pass including forward progress and no falls or resets, no bypass","commands":[0.3,0,0],"max_tilt_deg":30,"min_alternating_touchdowns":4,"planar_rmse":0.15,"seconds":10,"yaw_rmse":0.15}}}},"reports":{}})
            },
        };
        s.resources
            .devices
            .insert(device.meta.reference.key(), device);
        s.resources.scenes.insert(scene.meta.reference.key(), scene);
        s.resources.tasks.insert(task.meta.reference.key(), task);
        s.resources.models.insert(model.meta.reference.key(), model);
    }
    s
}
#[test]
fn bounded_camera_geometry_handles_drawer_narrow_and_comparison_without_fill_gaps() {
    for width in [96., 220., 480., 800., 1600.] {
        for height in [200., 440., 900.] {
            for count in [1, 3] {
                for compare in [false, true] {
                    let (w, h, horizontal) =
                        camera_dimensions(width, height, count, compare, false);
                    assert!((w / (h - 20.) - 4. / 3.).abs() < 1e-10);
                    let total_w = if horizontal {
                        w * count as f64 + 4. * (count - 1) as f64
                    } else {
                        w
                    };
                    let total_h = if horizontal {
                        h
                    } else {
                        h * count as f64 + 4. * (count - 1) as f64
                    };
                    assert!(total_w <= width + 1e-8, "{width} {total_w}");
                    assert!(total_h <= height + 1e-8, "{height} {total_h}");
                }
            }
        }
    }
}
#[test]
fn native_feedback_toolbar_placeholder_and_localized_buttons_survive_theme_reapply() {
    let (mut cx, mut panel) = setup();
    panel.en = true;
    panel.build(&mut cx, &real_resources());
    panel.apply_toolbar(&mut cx, 2360.);
    assert_eq!(
        panel
            .root
            .widget(&cx, ids!(robotics_toolbar))
            .borrow::<View>()
            .unwrap()
            .layout
            .flow,
        Flow::right()
    );
    assert_eq!(
        panel
            .root
            .widget(&cx, ids!(robotics_toolbar_right))
            .borrow::<View>()
            .unwrap()
            .walk
            .width,
        Size::fit()
    );
    panel.apply_toolbar(&mut cx, 500.);
    assert_eq!(
        panel
            .root
            .widget(&cx, ids!(robotics_toolbar))
            .borrow::<View>()
            .unwrap()
            .layout
            .flow,
        Flow::Down
    );
    panel.apply_toolbar(&mut cx, 880.);
    assert_eq!(
        panel
            .root
            .widget(&cx, ids!(robotics_toolbar))
            .borrow::<View>()
            .unwrap()
            .layout
            .flow,
        Flow::right()
    );
    panel.fields["name"]
        .as_text_input()
        .set_empty_text(&mut cx, "Your text here".into());
    for light in [false, true] {
        style::apply_theme(&mut cx, &panel.root, light);
        panel.restore_control_selection(&mut cx);
        assert_eq!(panel.fields["name"].text(), "");
        assert_eq!(panel.fields["name"].as_text_input().empty_text(), "");
        assert_eq!(
            panel
                .root
                .text_input(&cx, ids!(robotics_search))
                .empty_text(),
            "Search"
        );
        assert_eq!(panel.steps[0].0.text(), "Task setup");
        assert_eq!(
            panel.root.label(&cx, ids!(robotics_left_title)).text(),
            "Left wrist RGB"
        );
    }
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn local_english_task_and_episode_captions_survive_the_real_chinese_host_localizer() {
    use dorobot_studio_core::i18n::{Language, Localizer};
    let (mut cx, mut panel) = setup();
    let mut host = Localizer::default();
    // Negative control reproduces the actual host route, rather than merely
    // comparing the two new strings against their own implementation.
    let old = cx.with_vm(|vm| {
        let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{
            task := mod.widgets.robotics.Action{text:"Task"}
            episode := mod.widgets.robotics.Action{text:"Start episode"}
        }});
        WidgetRef::script_from_value(vm, value)
    });
    host.apply_panel(&mut cx, &old, Language::Chinese);
    assert_eq!(old.widget(&cx, ids!(task)).text(), "任务");
    assert_eq!(old.widget(&cx, ids!(episode)).text(), "开始录制");
    let s = real_resources();
    panel.section = Section::Capture;
    for en in [true, false, true] {
        panel.en = en;
        panel.build(&mut cx, &s);
        let task = panel
            .steps
            .iter()
            .find(|(_, section)| *section == Section::Task)
            .unwrap()
            .0
            .clone();
        let episode = panel
            .actions
            .iter()
            .find(|action| matches!(action.command, Command::Capture("episode_start")))
            .unwrap()
            .widget
            .clone();
        let before = (task.text(), episode.text());
        assert_eq!(
            before,
            if en {
                ("Task setup".into(), "Begin episode".into())
            } else {
                ("任务".into(), "开始片段".into())
            }
        );
        for light in [false, true] {
            style::apply_theme(&mut cx, &panel.root, light);
            host.apply_panel(&mut cx, &panel.root, Language::Chinese);
            assert_eq!((task.text(), episode.text()), before);
        }
    }
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn duplicate_model_labels_remain_unique_and_select_the_exact_reference() {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    panel.section = Section::Models;
    panel.select(
        Kind::Task,
        ResourceRef {
            id: "g1-woodblock-task".into(),
            version: 1,
        },
        &s,
    );
    let original = s.resources.models.get_mut("g1-woodblock-cpu@1").unwrap();
    original.meta.name = "Same trained model".into();
    let mut second = original.clone();
    second.meta.reference.id = "g1-woodblock-cpu-seed43".into();
    let reference = second.meta.reference.clone();
    s.resources.models.insert(reference.key(), second);
    panel.build(&mut cx, &s);
    let picker = &panel.pickers[&Kind::Model];
    let labels = resource_picker_labels(&picker.records);
    assert_eq!(
        labels
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        labels.len()
    );
    assert!(labels
        .iter()
        .all(|label| label.contains("Same trained model · v1 ·")));
    let index = picker
        .records
        .iter()
        .position(|meta| meta.reference == reference)
        .unwrap()
        + 1;
    let uid = picker.widget.widget_uid();
    let actions = cx.capture_actions(|cx| cx.widget_action(uid, DropDownAction::Select(index)));
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s),
    };
    assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
    assert_eq!(panel.selected(Kind::Model), Some(reference));
    assert!(backend.intents.is_empty());
}
#[test]
fn comparison_one_large_two_small_preserves_all_three_four_by_three_images() {
    for width in [200., 320., 700., 1800.] {
        for height in [220., 500., 1000.] {
            let (large, small, w, h, side) = camera_comparison_dimensions(width, height);
            assert!(large > small);
            assert!(w <= width + 1e-8 && h <= height + 1e-8);
            for image in [large, small, small] {
                let card_h = image * 0.75 + 20.;
                assert!((image / (card_h - 20.) - 4. / 3.).abs() < 1e-9);
            }
            if side {
                assert!((large * 0.75 + 20. - (small * 0.75 + 20.) * 2. - 4.).abs() < 1e-9);
            } else {
                assert!((small * 2. + 4. - large).abs() < 1e-9);
            }
        }
    }
}
#[test]
fn data_operations_and_frame_controls_are_grouped_and_live_steps_restore_scene_priority() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    panel.section = Section::Data;
    panel.build(&mut cx, &s);
    let more = panel.root.widget(&cx, ids!(robotics_more));
    let view = more.borrow::<View>().unwrap();
    for key in ["id", "path", "title", "release_id"] {
        assert!(view
            .children
            .iter()
            .any(|(id, _)| *id == LiveId::from_str(&format!("robotics_field_row_{key}"))));
    }
    drop(view);
    assert!(!more.visible());
    assert_eq!(
        panel
            .root
            .widget(&cx, ids!(robotics_timeline))
            .borrow::<View>()
            .unwrap()
            .children
            .len(),
        5
    );
    panel
        .root
        .drop_down(&cx, ids!(robotics_layout))
        .set_selected_item(&mut cx, 2);
    panel.selected_episode = Some(json!({"id":"review","frames":100}));
    panel.switch(&mut cx, &s, Section::Capture);
    panel.apply_layout(&mut cx);
    assert_eq!(
        panel
            .root
            .drop_down(&cx, ids!(robotics_layout))
            .selected_item(),
        0
    );
    assert!(panel.root.widget(&cx, ids!(robotics_scene_view)).visible());
    panel.switch(&mut cx, &s, Section::Data);
    panel.apply_layout(&mut cx);
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s),
    };
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_left_focus));
    assert_eq!(panel.camera_return, 2);
    assert!(panel.selected_episode.is_some());
    click(
        &mut cx,
        &mut panel,
        &mut backend,
        ids!(robotics_camera_back),
    );
    assert!(panel.selected_episode.is_none());
    assert_eq!(
        panel
            .root
            .drop_down(&cx, ids!(robotics_layout))
            .selected_item(),
        0
    );
    assert!(backend.intents.is_empty());
}
#[test]
fn successful_seek_clears_old_validation_feedback_without_changing_job_history() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    panel.section = Section::Data;
    panel.build(&mut cx, &s);
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    let error = panel
        .run_command(&mut cx, &mut backend, Command::SeekFrame(0))
        .unwrap_err();
    panel.notice = error;
    panel.notice_error = true;
    panel.toast_until = Some(Instant::now() + Duration::from_secs(5));
    panel.selected_episode = Some(json!({"id":"review","frames":100}));
    panel.set_field(&mut cx, "frame", 60);
    panel
        .run_command(&mut cx, &mut backend, Command::SeekFrame(0))
        .unwrap();
    assert!(panel.notice.is_empty());
    assert!(!panel.notice_error);
    assert!(panel.toast_until.is_none());
    assert_eq!(panel.input("frame"), "60");
    assert_eq!(backend.snapshot.unwrap().jobs.len(), s.jobs.len());
}
#[test]
fn submitted_feedback_binds_new_exact_job_and_surfaces_failure_then_success_without_history_or_stop_retargeting(
) {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    panel.en = true;
    panel.section = Section::Models;
    panel.select(
        Kind::Task,
        ResourceRef {
            id: "g1-woodblock-task".into(),
            version: 1,
        },
        &s,
    );
    let model = ResourceRef {
        id: "g1-woodblock-cpu".into(),
        version: 1,
    };
    panel.select(Kind::Model, model.clone(), &s);
    s.loaded_scene = panel.selected(Kind::Scene);
    panel.build(&mut cx, &s);
    panel.sync_model_controls(&mut cx, &s);
    let request = panel.request(JobOperation::LoadModel);
    let old = JobRecord {
        id: "old-global-failure".into(),
        generation: 10,
        request: request.clone(),
        phase: JobPhase::Failed,
        progress: None,
        message: "old failure must stay historical".into(),
        log_path: None,
        success: None,
        evidence: json!({}),
    };
    s.jobs.insert(old.id.clone(), old);
    panel.selected_job = Some("old-global-failure".into());
    panel.active_id = Some("explicit-other-stop-target".into());
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::LoadModel))
        .unwrap();
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(!panel.notice_error);
    assert!(!panel.notice.contains("old failure"));
    let mut wrong = JobRecord {
        id: "new-unrelated-failure".into(),
        generation: 11,
        request: request.clone(),
        phase: JobPhase::Failed,
        progress: None,
        message: "wrong model failure".into(),
        log_path: None,
        success: None,
        evidence: json!({}),
    };
    wrong.request.model = Some(ResourceRef {
        id: "another-model".into(),
        version: 1,
    });
    s.jobs.insert(wrong.id.clone(), wrong);
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(!panel.notice.contains("wrong model"));
    let actual = JobRecord {
        id: "robotics-1796160267200".into(),
        generation: 12,
        request,
        phase: JobPhase::Failed,
        progress: None,
        message: "Module ID already exists: zealot-g1-walk23".into(),
        log_path: None,
        success: None,
        evidence: json!({}),
    };
    s.jobs.insert(actual.id.clone(), actual);
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(panel.notice_error);
    assert!(panel.notice.contains("Failed"));
    assert!(panel.notice.contains("Module ID already exists"));
    assert!(!panel.notice.contains("Request submitted"));
    assert_eq!(panel.selected_job.as_deref(), Some("old-global-failure"));
    assert_eq!(
        panel.active_id.as_deref(),
        Some("explicit-other-stop-target")
    );
    assert_eq!(
        panel.recent_submissions[&Section::Models].job_id.as_deref(),
        Some("robotics-1796160267200")
    );
    backend.snapshot = Some(s.clone());
    panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::LoadModel))
        .unwrap();
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(!panel.notice_error);
    assert!(!panel.notice.contains("Module ID"));
    let completed = JobRecord {
        id: "successful-retry".into(),
        generation: 13,
        request: panel.recent_submissions[&Section::Models].request.clone(),
        phase: JobPhase::Completed,
        progress: None,
        message: "Loaded".into(),
        log_path: None,
        success: None,
        evidence: json!({}),
    };
    s.loaded_models.push(model.clone());
    s.jobs.insert(completed.id.clone(), completed);
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(!panel.notice_error);
    assert!(panel.notice.contains("Model loaded"));
    assert!(s.jobs.contains_key("old-global-failure"));
    panel.select(
        Kind::Model,
        ResourceRef {
            id: "another-choice".into(),
            version: 1,
        },
        &s,
    );
    panel.clear_feedback(&mut cx);
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(panel.notice.is_empty());
    panel.select(Kind::Model, model, &s);
    panel.section = Section::Data;
    panel.clear_feedback(&mut cx);
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(panel.notice.is_empty());
}
#[test]
fn cancellation_feedback_follows_explicit_target_and_waits_for_terminal_confirmation() {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    panel.en = true;
    panel.section = Section::Models;
    panel.build(&mut cx, &s);
    let request = panel.request(JobOperation::RunModel);
    let job = JobRecord {
        id: "explicit-running-target".into(),
        generation: 14,
        request,
        phase: JobPhase::Running,
        progress: None,
        message: "still running".into(),
        log_path: None,
        success: None,
        evidence: json!({}),
    };
    s.jobs.insert(job.id.clone(), job);
    panel.active_id = Some("explicit-running-target".into());
    panel.selected_job = Some("unrelated-old-report".into());
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_stop));
    assert!(
        matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::StopJob(id))] if id=="explicit-running-target")
    );
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(panel.notice.contains("Cancellation requested"));
    assert!(!panel.notice.contains("Cancelled ·"));
    s.jobs.get_mut("explicit-running-target").unwrap().phase = JobPhase::Cancelled;
    panel.sync_submission_feedback(&mut cx, &s);
    assert!(panel.notice.contains("Cancelled · outcome unassessed"));
    assert!(!panel.notice_error);
    assert_eq!(panel.selected_job.as_deref(), Some("unrelated-old-report"));
}
#[test]
fn completed_feedback_distinguishes_resource_confirmation_measurement_and_unassessed_outcomes() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    panel.build(&mut cx, &s);
    let mut job = JobRecord {
        id: "outcome-fixture".into(),
        generation: 1,
        request: panel.request(JobOperation::TestModel),
        phase: JobPhase::Completed,
        progress: None,
        message: "worker completed".into(),
        log_path: None,
        success: None,
        evidence: json!({}),
    };
    assert!(submitted_job_feedback(&job, &s, true)
        .0
        .contains("business outcome unassessed"));
    job.success = Some(true);
    assert!(submitted_job_feedback(&job, &s, true)
        .0
        .contains("Measured success"));
    job.success = Some(false);
    assert!(submitted_job_feedback(&job, &s, true).1);
    job.request.operation = JobOperation::TrainAct;
    assert!(submitted_job_feedback(&job, &s, true)
        .0
        .contains("skill quality unassessed"));
    job.request.operation = JobOperation::LoadModel;
    job.success = None;
    assert!(submitted_job_feedback(&job, &s, true)
        .0
        .contains("resource state unconfirmed"));
}
#[test]
fn ordinary_model_diagnostics_hide_as_a_group_and_act_training_steps_stay_primary() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    panel.section = Section::Models;
    panel.select(
        Kind::Task,
        ResourceRef {
            id: "g1-woodblock-task".into(),
            version: 1,
        },
        &s,
    );
    panel.select(
        Kind::Model,
        ResourceRef {
            id: "g1-woodblock-cpu".into(),
            version: 1,
        },
        &s,
    );
    panel.build(&mut cx, &s);
    panel.sync_model_controls(&mut cx, &s);
    assert!(!panel
        .root
        .widget(&cx, ids!(robotics_model_diagnostic))
        .visible());
    panel.switch(&mut cx, &s, Section::Train);
    let form = panel.form(&mut cx);
    let view = form.borrow::<View>().unwrap();
    for key in ["steps", "batch_size", "device"] {
        assert!(view
            .children
            .iter()
            .any(|(id, _)| *id == LiveId::from_str(&format!("robotics_field_row_{key}"))));
    }
    assert!(!panel
        .root
        .widget(&cx, ids!(robotics_full_resume))
        .is_empty());
}
#[test]
fn agent_metrics_use_only_original_observations_and_never_replace_missing_values_with_zero() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    panel.lab = Lab::Assembly;
    panel.section = Section::Agent;
    panel.build(&mut cx, &s);
    let mut job = JobRecord {
        id: "robotics-1796153434160".into(),
        generation: 1,
        request: panel.request(JobOperation::TestAgent),
        phase: JobPhase::Completed,
        progress: None,
        message: "".into(),
        log_path: None,
        success: Some(true),
        evidence: json!({"reply":"ignore this claimed XY=0","trace":[{"tool_name":"skill","result":{}}],"observations":{"task_observation":{"assessment":{"sim_time":10.6,"distance_m":0.0141849601,"held_seconds":0.3,"lift_verified":true,"released":true,"geometry_quality":{"max_observed_penetration_m":0.000530203}}}}}),
    };
    let text = agent_measurement_summary(&job, true);
    assert!(text.contains("Calls 1"));
    assert!(text.contains("10.60 s"));
    assert!(text.contains("XY 14.18 mm"));
    assert!(text.contains("Stable 0.30 s"));
    assert!(text.contains("0.53 mm"));
    assert!(!text.contains("claimed"));
    job.evidence = json!({"reply":"XY=0 sim_time=0"});
    let missing = agent_measurement_summary(&job, true);
    assert!(missing.contains("not provided"));
    assert!(!missing.contains("0.00"));
}
#[test]
fn sequence_nodes_select_original_parameter_editors_and_result_summary_never_uses_another_page() {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    panel.lab = Lab::Assembly;
    panel.section = Section::Orchestration;
    let sequence = ResourceRef {
        id: "seq".into(),
        version: 1,
    };
    panel
        .selections
        .insert(Kind::Orchestration, sequence.clone());
    panel.build(&mut cx, &s);
    panel.set_field(
        &mut cx,
        "steps",
        serde_json::to_string(&vec![
            OrchestrationStep {
                skill: ResourceRef {
                    id: "a".into(),
                    version: 1,
                },
                arguments: json!({"value":1}),
                simulation_stub: false,
            },
            OrchestrationStep {
                skill: ResourceRef {
                    id: "b".into(),
                    version: 1,
                },
                arguments: json!({"value":2}),
                simulation_stub: false,
            },
        ])
        .unwrap(),
    );
    panel.assembly_sync(&mut cx, &s);
    panel.sync_business_panel(&mut cx, &s);
    let original = panel.fields["assembly_arguments_1"].widget_uid();
    panel.set_field(&mut cx, "assembly_arguments_1", "{\"unsaved\":true}");
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    click(
        &mut cx,
        &mut panel,
        &mut backend,
        ids!(robotics_sequence_node_1),
    );
    assert_eq!(panel.fields["assembly_arguments_1"].widget_uid(), original);
    assert_eq!(panel.input("assembly_arguments_1"), "{\"unsaved\":true}");
    assert!(!panel
        .root
        .widget(&cx, ids!(assembly_step_editor_0))
        .visible());
    assert!(panel
        .root
        .widget(&cx, ids!(assembly_step_editor_1))
        .visible());
    let home = JobRecord {
        id: "other-home".into(),
        generation: 100,
        request: panel.request(JobOperation::InvokeSkill),
        phase: JobPhase::Completed,
        progress: None,
        message: "old Home success".into(),
        log_path: None,
        success: Some(true),
        evidence: json!({}),
    };
    s.jobs.insert(home.id.clone(), home);
    panel.sync_business_panel(&mut cx, &s);
    assert!(!panel
        .root
        .label(&cx, ids!(robotics_workflow_summary))
        .text()
        .contains("Home"));
    assert!(backend.intents.is_empty());
    panel.switch(&mut cx, &s, Section::Agent);
    assert_eq!(
        panel
            .root
            .view(&cx, ids!(robotics_form_scroll))
            .scroll_pos(),
        dvec2(0., 0.)
    );
    panel.sync_business_panel(&mut cx, &s);
    assert!(!panel
        .root
        .label(&cx, ids!(robotics_workflow_summary))
        .text()
        .contains("Home"));
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn orchestration_primary_dispatches_save_validate_run_and_rejects_stale_validation_after_edits() {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    panel.lab = Lab::Assembly;
    panel.section = Section::Orchestration;
    let task = ResourceRef {
        id: "g1-woodblock-task".into(),
        version: 1,
    };
    panel.select(Kind::Task, task.clone(), &s);
    let scene = panel.selected(Kind::Scene).unwrap();
    let body = panel.selected(Kind::Device).unwrap();
    s.loaded_scene = Some(scene);
    let definition = ResourceRef {
        id: "primary-definition".into(),
        version: 1,
    };
    let skill = ResourceRef {
        id: "primary-skill".into(),
        version: 1,
    };
    s.resources.skill_definitions.insert(
        definition.key(),
        SkillDefinition {
            meta: ResourceMeta {
                reference: definition.clone(),
                name: "Step".into(),
                description: String::new(),
            },
            task: task.clone(),
            call_schema: json!({"type":"object"}),
            contract: s.resources.tasks[&task.key()].contract.clone(),
        },
    );
    s.resources.skill_instances.insert(
        skill.key(),
        SkillInstance {
            meta: ResourceMeta {
                reference: skill.clone(),
                name: "Step".into(),
                description: String::new(),
            },
            definition,
            device: body,
            model: None,
            enabled: true,
            arguments: json!({}),
        },
    );
    s.loaded_skills.insert(
        skill.key(),
        LoadedSkill {
            skill: skill.clone(),
            generation: 1,
            job_id: "fixture-loaded".into(),
            model: None,
        },
    );
    panel.build(&mut cx, &s);
    panel.set_field(&mut cx, "id", "sequence-primary");
    panel.set_field(&mut cx, "name", "Primary sequence");
    panel.set_field(
        &mut cx,
        "steps",
        serde_json::to_string(&vec![OrchestrationStep {
            skill,
            arguments: json!({}),
            simulation_stub: false,
        }])
        .unwrap(),
    );
    panel.update_primary(&mut cx, &s);
    let primary = panel.root.widget(&cx, ids!(robotics_primary)).widget_uid();
    assert!(matches!(
        panel
            .actions
            .iter()
            .find(|action| action.widget.widget_uid() == primary)
            .unwrap()
            .command,
        Command::Save
    ));
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_primary));
    let [Intent::Robotics(RoboticsIntent::SaveOrchestration(saved))] = &backend.intents[..] else {
        panic!("{:?}", backend.intents)
    };
    let saved = saved.clone();
    s.resources
        .orchestrations
        .insert(saved.meta.reference.key(), saved.clone());
    panel.select(Kind::Orchestration, saved.meta.reference.clone(), &s);
    panel.inspect(&mut cx, &s);
    panel.update_primary(&mut cx, &s);
    assert!(matches!(
        panel
            .actions
            .iter()
            .find(|action| action.widget.widget_uid() == primary)
            .unwrap()
            .command,
        Command::ValidateOrchestration
    ));
    backend.intents.clear();
    backend.snapshot = Some(s.clone());
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_primary));
    assert!(
        matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::SubmitJob(request))] if request.operation==JobOperation::ValidateOrchestration && request.orchestration.as_ref()==Some(&saved.meta.reference))
    );
    let context = validation_context(
        &s.resources,
        ValidationKind::Orchestration,
        &saved.meta.reference,
    )
    .unwrap();
    s.validations.insert(
        "approved-primary".into(),
        ValidationReceipt {
            id: "approved-primary".into(),
            kind: ValidationKind::Orchestration,
            subject: saved.meta.reference.clone(),
            subject_fingerprint: context.fingerprint,
            valid: true,
            message: "checked".into(),
            issues: vec![],
        },
    );
    panel.update_primary(&mut cx, &s);
    assert!(matches!(
        panel
            .actions
            .iter()
            .find(|action| action.widget.widget_uid() == primary)
            .unwrap()
            .command,
        Command::Job(JobOperation::RunOrchestration)
    ));
    assert!(panel
        .actions
        .iter()
        .any(|action| action.widget.widget_uid() != primary
            && matches!(action.command, Command::ValidateOrchestration)));
    backend.intents.clear();
    backend.snapshot = Some(s.clone());
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_primary));
    assert!(
        matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::SubmitJob(request))] if request.operation==JobOperation::RunOrchestration && request.orchestration.as_ref()==Some(&saved.meta.reference) && request.parameters["validation_id"]=="approved-primary")
    );
    let mut changed = saved.steps.clone();
    changed[0].arguments = json!({"changed":true});
    panel.set_field(&mut cx, "steps", serde_json::to_string(&changed).unwrap());
    panel.update_primary(&mut cx, &s);
    assert!(matches!(
        panel
            .actions
            .iter()
            .find(|action| action.widget.widget_uid() == primary)
            .unwrap()
            .command,
        Command::Save
    ));
    assert!(panel
        .job_reason(&s, JobOperation::RunOrchestration)
        .is_some());
    assert!(panel
        .run_command(
            &mut cx,
            &mut backend,
            Command::Job(JobOperation::RunOrchestration)
        )
        .is_err());
    panel.set_field(
        &mut cx,
        "steps",
        serde_json::to_string(&saved.steps).unwrap(),
    );
    panel.set_field(&mut cx, "sequence_timeout", 45);
    let mut bindings = saved.parameters.clone();
    bindings["timeout_sim_s"] = json!(45.);
    panel.set_field(
        &mut cx,
        "bindings",
        serde_json::to_string(&bindings).unwrap(),
    );
    panel.update_primary(&mut cx, &s);
    assert!(matches!(
        panel
            .actions
            .iter()
            .find(|action| action.widget.widget_uid() == primary)
            .unwrap()
            .command,
        Command::Save
    ));
    assert!(panel
        .job_reason(&s, JobOperation::RunOrchestration)
        .is_some());
    backend.intents.clear();
    backend.snapshot = Some(s.clone());
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_primary));
    let [Intent::Robotics(RoboticsIntent::SaveOrchestration(revision))] = &backend.intents[..]
    else {
        panic!("{:?}", backend.intents)
    };
    let revision = revision.clone();
    assert_ne!(revision.meta.reference, saved.meta.reference);
    s.resources
        .orchestrations
        .insert(revision.meta.reference.key(), revision.clone());
    panel.select(Kind::Orchestration, revision.meta.reference, &s);
    panel.inspect(&mut cx, &s);
    panel.update_primary(&mut cx, &s);
    assert!(matches!(
        panel
            .actions
            .iter()
            .find(|action| action.widget.widget_uid() == primary)
            .unwrap()
            .command,
        Command::ValidateOrchestration
    ));
    assert!(validation_receipt(&s, &panel.request(JobOperation::RunOrchestration)).is_none());
}
#[test]
fn model_import_fields_are_folded_but_other_new_objects_keep_required_identity_visible() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    panel.section = Section::Models;
    panel.build(&mut cx, &s);
    let form = panel.form(&mut cx);
    let more = panel.root.widget(&cx, ids!(robotics_more));
    assert!(!more.visible());
    for key in ["id", "path"] {
        let id = LiveId::from_str(&format!("robotics_field_row_{key}"));
        assert!(more
            .borrow::<View>()
            .unwrap()
            .children
            .iter()
            .any(|(child, _)| *child == id));
        assert!(!form
            .borrow::<View>()
            .unwrap()
            .children
            .iter()
            .any(|(child, _)| *child == id));
        assert!(panel.fields.contains_key(key));
    }
    for section in [Section::Task, Section::Skill, Section::Orchestration] {
        panel.lab = Lab::Assembly;
        panel.section = section;
        panel.build(&mut cx, &s);
        assert!(panel
            .form(&mut cx)
            .borrow::<View>()
            .unwrap()
            .children
            .iter()
            .any(|(id, _)| *id == live_id!(robotics_field_row_id)));
    }
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn actual_camera_button_actions_focus_return_and_folds_preserve_drafts_without_dispatch() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    panel.section = Section::Task;
    panel.build(&mut cx, &s);
    panel.set_field(&mut cx, "call_schema", r#"{"edited":true}"#);
    let original = panel.fields["call_schema"].widget_uid();
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    click(
        &mut cx,
        &mut panel,
        &mut backend,
        ids!(robotics_advanced_toggle),
    );
    assert!(panel.root.widget(&cx, ids!(robotics_advanced)).visible());
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_left_focus));
    assert_eq!(
        panel
            .root
            .drop_down(&cx, ids!(robotics_layout))
            .selected_item(),
        3
    );
    assert_eq!(
        panel
            .root
            .drop_down(&cx, ids!(robotics_single_camera))
            .selected_item(),
        2
    );
    click(
        &mut cx,
        &mut panel,
        &mut backend,
        ids!(robotics_camera_back),
    );
    assert_eq!(
        panel
            .root
            .drop_down(&cx, ids!(robotics_layout))
            .selected_item(),
        0
    );
    assert_eq!(panel.fields["call_schema"].widget_uid(), original);
    assert_eq!(panel.input("call_schema"), r#"{"edited":true}"#);
    style::apply_theme(&mut cx, &panel.root, false);
    assert!(panel.root.widget(&cx, ids!(robotics_advanced)).visible());
    assert!(backend.intents.is_empty());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn real_task_profiles_keep_branch_selection_model_pairs_and_semantic_summaries() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    let task = |id: &str| ResourceRef {
        id: format!("{id}-task"),
        version: 1,
    };
    let model = |id: &str| ResourceRef {
        id: format!("{id}-cpu"),
        version: 1,
    };
    panel.section = Section::Models;
    panel.select(Kind::Task, task("g1-woodblock"), &s);
    panel.select(Kind::Model, model("g1-woodblock"), &s);
    panel.build(&mut cx, &s);
    panel.sync_model_controls(&mut cx, &s);
    panel.set_field(&mut cx, "device", "cuda");
    panel.set_field(&mut cx, "n_action_steps", "7");
    panel.switch(&mut cx, &s, Section::Rl);
    assert!(panel.selected(Kind::Task).is_none());
    panel.select(Kind::Task, task("g1-stand-rl"), &s);
    panel.select(Kind::Model, model("g1-stand-rl"), &s);
    panel.switch(&mut cx, &s, Section::Models);
    panel.sync_model_controls(&mut cx, &s);
    let summary = panel.task_conditions_summary(&s);
    assert!(summary.contains("10 sim s"));
    assert!(!summary.contains("XY"));
    assert!(!panel
        .root
        .widget(&cx, ids!(robotics_field_row_device))
        .visible());
    panel.select(Kind::Task, task("g1-walk-rl"), &s);
    assert!(panel.selected(Kind::Model).is_none());
    panel.select(Kind::Model, model("g1-walk-rl"), &s);
    panel.sync_model_controls(&mut cx, &s);
    assert!(panel.task_conditions_summary(&s).contains("0.3"));
    panel.select(Kind::Task, task("g1-stand-rl"), &s);
    assert_eq!(panel.selected(Kind::Model), Some(model("g1-stand-rl")));
    panel.switch(&mut cx, &s, Section::Capture);
    assert_eq!(panel.selected(Kind::Task), Some(task("g1-woodblock")));
    assert_eq!(panel.selected(Kind::Model), Some(model("g1-woodblock")));
    panel.switch(&mut cx, &s, Section::Models);
    panel.sync_model_controls(&mut cx, &s);
    assert_eq!(panel.input("device"), "cuda");
    assert_eq!(panel.input("n_action_steps"), "7");
    assert!(panel
        .root
        .widget(&cx, ids!(robotics_field_row_device))
        .visible());
    assert!(panel.pickers[&Kind::Task]
        .records
        .iter()
        .all(|meta| !locomotion_task(&s.resources.tasks[&meta.reference.key()])));
    assert!(panel.pickers[&Kind::Model]
        .records
        .iter()
        .all(|meta| s.resources.models[&meta.reference.key()]
            .contract
            .robot_profile
            == s.resources.tasks[&task("g1-woodblock").key()]
                .contract
                .robot_profile));
}
#[test]
fn task_form_returns_to_its_own_unsaved_draft_after_native_branch_navigation() {
    let (mut cx, mut panel) = setup();
    let s = real_resources();
    panel.section = Section::Task;
    let arm = ResourceRef {
        id: "g1-woodblock-task".into(),
        version: 1,
    };
    let stand = ResourceRef {
        id: "g1-stand-rl-task".into(),
        version: 1,
    };
    panel.select(Kind::Task, arm.clone(), &s);
    panel.build(&mut cx, &s);
    panel.inspect(&mut cx, &s);
    panel.set_field(&mut cx, "description", "unsaved arm draft");
    panel.select(Kind::Task, stand.clone(), &s);
    panel.inspect(&mut cx, &s);
    panel.set_field(&mut cx, "description", "unsaved standing draft");
    panel.switch(&mut cx, &s, Section::Capture);
    panel.switch(&mut cx, &s, Section::Task);
    assert_eq!(panel.selected(Kind::Task), Some(arm));
    assert_eq!(panel.input("description"), "unsaved arm draft");
    panel.switch(&mut cx, &s, Section::Rl);
    panel.switch(&mut cx, &s, Section::Task);
    assert_eq!(panel.selected(Kind::Task), Some(stand));
    assert_eq!(panel.input("description"), "unsaved standing draft");
}
#[test]
fn models_primary_dispatches_exact_load_without_test_reset_or_execution() {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    panel.section = Section::Models;
    let task = ResourceRef {
        id: "g1-woodblock-task".into(),
        version: 1,
    };
    let model = ResourceRef {
        id: "g1-woodblock-cpu".into(),
        version: 1,
    };
    panel.select(Kind::Task, task.clone(), &s);
    panel.select(Kind::Model, model.clone(), &s);
    s.loaded_scene = panel.selected(Kind::Scene);
    panel.build(&mut cx, &s);
    panel.sync_model_controls(&mut cx, &s);
    panel.update_primary(&mut cx, &s);
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s),
    };
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_primary));
    let [Intent::Robotics(RoboticsIntent::SubmitJob(request))] = &backend.intents[..] else {
        panic!("{:?}", backend.intents)
    };
    assert_eq!(request.operation, JobOperation::LoadModel);
    assert_eq!(request.model, Some(model));
    assert_eq!(request.task, Some(task));
    assert!(request.parameters.get("reset_before_test").is_none());
    assert!(request.parameters.get("operation").is_none());
}
#[test]
fn existing_enabled_skill_primary_loads_exact_bound_model_then_skill_without_saving_or_invoking() {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    let task = ResourceRef {
        id: "g1-woodblock-task".into(),
        version: 1,
    };
    let model = ResourceRef {
        id: "g1-woodblock-cpu".into(),
        version: 1,
    };
    let definition = ResourceRef {
        id: "fixture-definition".into(),
        version: 1,
    };
    let skill = ResourceRef {
        id: "fixture-existing-skill".into(),
        version: 2,
    };
    let saved_task = &s.resources.tasks[&task.key()];
    let scene = saved_task.scene.clone();
    let body = s.resources.scenes[&scene.key()].principal_device.clone();
    s.resources.skill_definitions.insert(
        definition.key(),
        SkillDefinition {
            meta: ResourceMeta {
                reference: definition.clone(),
                name: "Existing skill".into(),
                description: String::new(),
            },
            task: task.clone(),
            contract: saved_task.contract.clone(),
            call_schema: saved_task.call_schema.clone(),
        },
    );
    s.resources.skill_instances.insert(
        skill.key(),
        SkillInstance {
            meta: ResourceMeta {
                reference: skill.clone(),
                name: "Existing skill".into(),
                description: String::new(),
            },
            definition,
            device: body,
            model: Some(model.clone()),
            enabled: true,
            arguments: json!({"side":"left"}),
        },
    );
    s.loaded_scene = Some(scene);
    panel.lab = Lab::Assembly;
    panel.section = Section::Skill;
    panel.select(Kind::Skill, skill.clone(), &s);
    panel.build(&mut cx, &s);
    panel.inspect(&mut cx, &s);
    panel.sync_model_controls(&mut cx, &s);
    panel.set_field(&mut cx, "device", "cuda");
    panel.set_field(&mut cx, "n_action_steps", "");
    panel.update_primary(&mut cx, &s);
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_primary));
    let [Intent::Robotics(RoboticsIntent::SubmitJob(request))] = &backend.intents[..] else {
        panic!("{:?}", backend.intents)
    };
    assert_eq!(request.operation, JobOperation::LoadModel);
    assert_eq!(request.model, Some(model.clone()));
    assert_eq!(request.task, Some(task));
    assert_eq!(request.parameters["device"], "cuda");
    assert!(request.parameters.get("arguments").is_none());
    assert!(request.parameters.get("reset_before_test").is_none());
    s.loaded_models.push(model);
    backend.intents.clear();
    backend.snapshot = Some(s.clone());
    panel.update_primary(&mut cx, &s);
    click(&mut cx, &mut panel, &mut backend, ids!(robotics_primary));
    assert!(
        matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::SubmitJob(request))]
        if request.operation==JobOperation::LoadSkill && request.skill.as_ref()==Some(&skill))
    );
    assert_eq!(panel.input("arguments"), "{\n  \"side\": \"left\"\n}");
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn preview_caption_and_frame_result_source_are_bound_without_claiming_physics() {
    let preview = FrameDescriptor {
        generation: 4,
        job_id: "preview-original".into(),
        frame_index: 0,
        simulated_s: 0.,
        source: "live-simulation".into(),
        cameras: BTreeMap::new(),
        joints: BTreeMap::new(),
        scene: json!({"snapshot":{"mode":"asset-preview","physics_started":false}}),
    };
    let text = frame_caption(&preview, false);
    assert!(text.contains("模型预览 · 未运行"));
    assert!(!text.contains("0.00 sim s"));
    let mut live = preview.clone();
    live.scene = json!({"snapshot":{"physics_started":true,"mode":"native-run"}});
    live.frame_index = 41;
    live.simulated_s = 0.82;
    let result = crate::cameras::CameraResult {
        key: crate::cameras::FrameKey {
            scene_generation: 1,
            job_generation: 4,
            frame: 41,
            simulated_time: 0.82f64.to_bits(),
        },
        caption: frame_caption(&live, true),
        images: vec![],
        errors: vec![],
    };
    live.job_id = "new-job".into();
    live.frame_index = 42;
    live.simulated_s = 0.84;
    assert!(result.caption.contains("preview-original"));
    assert!(result.caption.contains("frame 41"));
    assert!(result.caption.contains("0.82 sim s"));
    assert!(!result.caption.contains("new-job"));
}

#[test]
fn camera_strip_dynamic_apply_has_its_own_fill_scope_and_captures_real_errors() {
    let (mut cx, panel) = setup();
    let mut strip = panel.root.widget(&cx, ids!(robotics_camera_strip));
    cx.with_vm(|vm| {
        vm.capture_errors();
        // Reproduce the actual failed apply, not just a matching string.
        strip.script_apply_eval(vm, script! {__script_source__{width:Fill}});
        let errors = vm.take_errors();
        assert!(
            format!("{errors:?}").contains("Fill"),
            "Negative control inherited Fill"
        );
        for size in [
            Size::Fixed(160.),
            Size::fill(),
            Size::Fixed(48.),
            Size::fill(),
        ] {
            let script = RoboticsPanel::camera_strip_width_script(vm, size);
            strip.script_apply_eval(vm, script);
            assert!(vm.take_errors().is_empty());
            assert_eq!(
                strip
                    .borrow::<style::RoboticsFloatSurface>()
                    .unwrap()
                    .walk
                    .width,
                size
            );
        }
    });
}
#[test]
fn recorded_compare_and_single_camera_layouts_expand_the_actual_strip_and_restore_scene() {
    for lab in [Lab::Training, Lab::Assembly] {
        let (mut cx, mut panel) = setup();
        panel.lab = lab;
        panel.section = Section::Data;
        panel.selected_episode =
            Some(json!({"id":"recorded-fixture","frames":123,"review":{"frame_range":[0,123]}}));
        for (mode, single, width, scene, visible) in [
            (1, 0, Size::Fixed(160.), true, [true, true, true]),
            (2, 0, Size::fill(), false, [true, true, true]),
            (3, 1, Size::fill(), false, [true, false, false]),
            (3, 2, Size::fill(), false, [false, true, false]),
            (3, 3, Size::fill(), false, [false, false, true]),
            (3, 0, Size::Fixed(160.), true, [true, true, true]),
            (2, 0, Size::fill(), false, [true, true, true]),
            (1, 0, Size::Fixed(160.), true, [true, true, true]),
        ] {
            panel
                .root
                .drop_down(&cx, ids!(robotics_layout))
                .set_selected_item(&mut cx, mode);
            panel
                .root
                .drop_down(&cx, ids!(robotics_single_camera))
                .set_selected_item(&mut cx, single);
            panel.apply_layout(&mut cx);
            let strip = panel.root.widget(&cx, ids!(robotics_camera_strip));
            let _old_width_contract = width;
            assert!(matches!(
                strip
                    .borrow::<style::RoboticsFloatSurface>()
                    .unwrap()
                    .walk
                    .width,
                Size::Fixed(_)
            ));
            assert_eq!(
                strip
                    .borrow::<style::RoboticsFloatSurface>()
                    .unwrap()
                    .layout
                    .flow,
                if mode == 2 { Flow::right() } else { Flow::Down }
            );
            assert_eq!(strip.visible(), mode != 3 || single > 0);
            assert_eq!(
                panel.root.widget(&cx, ids!(robotics_scene_view)).visible(),
                scene
            );
            for (path, expected) in [
                ids!(robotics_head_view),
                ids!(robotics_left_view),
                ids!(robotics_right_view),
            ]
            .into_iter()
            .zip(visible)
            {
                let camera = panel.root.widget(&cx, path);
                assert_eq!(camera.visible(), expected);
                let camera = camera.borrow::<View>().unwrap();
                let (Size::Fixed(w), Size::Fixed(h)) = (camera.walk.width, camera.walk.height)
                else {
                    panic!("bounded camera card required")
                };
                assert!((w / (h - 20.) - 4. / 3.).abs() < 1e-9);
            }
            for path in [
                ids!(robotics_head),
                ids!(robotics_left),
                ids!(robotics_right),
            ] {
                assert!(matches!(
                    panel.root.image(&cx, path).fit(),
                    ImageFit::Smallest
                ));
            }
        }
    }
}
#[test]
fn robot_manager_transfer_has_one_scene_one_device_and_no_prior_task() {
    let scene = ResourceRef {
        id: "import.scene".into(),
        version: 2,
    };
    let device = ResourceRef {
        id: "import.body".into(),
        version: 3,
    };
    for lab in [Lab::Training, Lab::Assembly] {
        select_robot_scene(lab, scene.clone(), device.clone());
        let transfer = EDITOR_TRANSFER.with(|slot| slot.borrow_mut().take().unwrap());
        assert_eq!(transfer.lab, lab);
        assert_eq!(transfer.section, Section::Task);
        assert_eq!(transfer.selections.len(), 2);
        assert_eq!(transfer.selections[&Kind::Scene], scene);
        assert_eq!(transfer.selections[&Kind::Device], device);
        assert!(!transfer.selections.contains_key(&Kind::Task));
    }
}
fn setup() -> (Cx, RoboticsPanel) {
    let mut cx = Cx::new(Box::new(|_, _| {}));
    cx.init_cx_os();
    let panel = cx.with_vm(|vm| {
        dorobot_studio_core::register_ui(vm);
        crate::register(vm);
        crate::register(vm);
        assert!(vm.take_errors().is_empty());
        RoboticsPanel::create(vm, Lab::Training)
    });
    (cx, panel)
}
fn fixtures() -> RoboticsSnapshot {
    let mut snapshot = RoboticsSnapshot::default();
    let contract = RobotContract {
        robot_profile: "g1".into(),
        base_mode: BaseMode::Fixed,
        action_schema: "arms.v1".into(),
        observation_schema: "three_cameras.v1".into(),
        physics_profile: "woodblock.v1".into(),
        sensor_profile: "head_wrists.v1".into(),
    };
    let reference = ResourceRef {
        id: "scene".into(),
        version: 1,
    };
    snapshot.resources.scenes.insert(
        reference.key(),
        SceneDefinition {
            meta: ResourceMeta {
                reference,
                name: "Scene".into(),
                description: String::new(),
            },
            principal_device: ResourceRef {
                id: "g1".into(),
                version: 1,
            },
            contract,
            layout: json!({}),
            props: json!({}),
        },
    );
    snapshot
}
#[test]
fn every_context_builds_in_both_languages_and_themes_without_script_errors() {
    let (mut cx, mut panel) = setup();
    let snapshot = RoboticsSnapshot::default();
    for en in [false, true] {
        panel.en = en;
        for section in [
            Section::Device,
            Section::Scene,
            Section::Task,
            Section::Skill,
            Section::Agent,
            Section::Orchestration,
            Section::Capture,
            Section::Data,
            Section::Train,
            Section::Rl,
            Section::Models,
        ] {
            panel.section = section;
            panel.build(&mut cx, &snapshot);
            panel.sync_details(&mut cx, &snapshot);
            panel.sync_tools(&mut cx, &snapshot);
            for light in [true, false] {
                style::apply_theme(&mut cx, &panel.root, light);
            }
            cx.with_vm(|vm| {
                assert!(vm.take_errors().is_empty(), "{section:?}, en={en}");
            });
        }
    }
}
#[test]
fn task_editor_preserves_drafts_across_context_and_theme_changes_and_uses_new_defaults() {
    let (mut cx, mut panel) = setup();
    let snapshot = fixtures();
    panel.selections.insert(
        Kind::Scene,
        ResourceRef {
            id: "scene".into(),
            version: 1,
        },
    );
    panel.build(&mut cx, &snapshot);
    panel.set_field(&mut cx, "id", "woodblock");
    panel.set_field(&mut cx, "description", "把木块放入目标区");
    panel.switch(&mut cx, &snapshot, Section::Capture);
    panel.switch(&mut cx, &snapshot, Section::Task);
    style::apply_theme(&mut cx, &panel.root, false);
    assert_eq!(panel.input("description"), "把木块放入目标区");
    let RoboticsIntent::SaveTask(task) = panel.save(&snapshot).unwrap() else {
        panic!("Expected a task definition")
    };
    assert_eq!(task.conditions.timeout_sim_s, 30.);
    assert_eq!(task.conditions.xy_tolerance_mm, 30.);
    assert_eq!(task.meta.reference.version, 1);
    assert!(
        task.configuration.get("workflow").is_none(),
        "General new tasks must retain the runtime's ordinary default collection domain"
    );
}
#[test]
fn native_task_templates_save_assessment_rules_and_keep_their_typed_call_contracts() {
    let (mut cx, mut panel) = setup();
    let snapshot = fixtures();
    panel.select(
        Kind::Scene,
        ResourceRef {
            id: "scene".into(),
            version: 1,
        },
        &snapshot,
    );
    panel.build(&mut cx, &snapshot);
    for operation in ["home", "move_end_effector"] {
        panel.set_native_template(&mut cx, operation);
        let RoboticsIntent::SaveTask(task) = panel.save(&snapshot).unwrap() else {
            panic!("Expected saved task")
        };
        assert_eq!(task.configuration["native_operation"], operation);
        let rule = &task.conditions.observables["all"][0];
        assert_eq!(rule["source"], "task_observation");
        assert_eq!(rule["path"], "assessment.success");
        assert_eq!(rule["operator"], "eq");
        assert_eq!(rule["value"], true);
        assert_eq!(task.call_schema["additionalProperties"], false);
        if operation == "move_end_effector" {
            assert_eq!(
                task.call_schema["required"],
                json!(["side", "translation", "rotation"])
            );
        } else {
            assert_eq!(task.call_schema["properties"], json!({}));
        }
    }
}
fn choose_rl_initialization(
    cx: &mut Cx,
    panel: &mut RoboticsPanel,
    backend: &mut UiRecorder,
    index: usize,
) {
    let uid = panel
        .root
        .widget(cx, ids!(robotics_rl_initialization))
        .widget_uid();
    let actions = cx.capture_actions(|cx| cx.widget_action(uid, DropDownAction::Select(index)));
    assert!(panel.handle_actions(cx, &actions, backend));
}
#[test]
fn rl_initialization_dispatches_fresh_without_source_and_warm_start_with_exact_selected_weights() {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    panel.section = Section::Rl;
    let task = ResourceRef {
        id: "g1-walk-rl-task".into(),
        version: 1,
    };
    panel.select(Kind::Task, task, &s);
    let reference = ResourceRef {
        id: "g1-walk-rl-cpu".into(),
        version: 1,
    };
    panel.select(Kind::Model, reference.clone(), &s);
    s.loaded_scene = panel.selected(Kind::Scene);
    panel.build(&mut cx, &s);
    assert_eq!(
        panel
            .root
            .label(&cx, ids!(robotics_pick_label_Model))
            .text(),
        "训练来源 / 测试模型版本"
    );
    assert!(!panel.fields["rl_mode"].visible());
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    choose_rl_initialization(&mut cx, &mut panel, &mut backend, 0);
    assert!(
        backend.intents.is_empty(),
        "Selection must not load or run anything"
    );
    panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .unwrap();
    let [Intent::Robotics(RoboticsIntent::SubmitJob(fresh))] = &backend.intents[..] else {
        panic!("{:?}", backend.intents)
    };
    assert_eq!(fresh.parameters["resume_mode"], "fresh");
    assert!(fresh.model.is_none());
    assert!(fresh.parameters.get("checkpoint").is_none());
    assert!(fresh.parameters.get("source_archive").is_none());
    assert!(fresh.parameters.get("rl_mode").is_none());
    backend.intents.clear();
    choose_rl_initialization(&mut cx, &mut panel, &mut backend, 2);
    assert!(
        panel
            .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
            .is_err(),
        "Weights without a declared archive cannot restore optimizer state"
    );
    assert!(backend.intents.is_empty());
    choose_rl_initialization(&mut cx, &mut panel, &mut backend, 1);
    panel.set_field(&mut cx, "seeds", "[231129,231130]");
    panel.set_field(&mut cx, "iterations", 1);
    panel.set_field(&mut cx, "schedule_horizon", 500);
    panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .unwrap();
    let [Intent::Robotics(RoboticsIntent::SubmitJob(warm))] = &backend.intents[..] else {
        panic!("{:?}", backend.intents)
    };
    assert_eq!(warm.parameters["resume_mode"], "warm_start");
    assert_eq!(warm.model, Some(reference.clone()));
    assert_eq!(
        warm.parameters["checkpoint"],
        json!(s.resources.models[&reference.key()].path)
    );
    assert!(warm.parameters.get("source_archive").is_none());
    assert_eq!(warm.parameters["seeds"], json!([231129, 231130]));
    assert_eq!(warm.parameters["iterations"], 1);
    assert_eq!(warm.parameters["schedule_horizon"], 500);
    // A different exact version is reflected in the real serialized request.
    let mut other = s.resources.models[&reference.key()].clone();
    other.meta.reference.version = 2;
    other.path = PathBuf::from("fixture/exact-version-two.safetensors");
    let other_ref = other.meta.reference.clone();
    s.resources.models.insert(other_ref.key(), other.clone());
    panel.select(Kind::Model, other_ref.clone(), &s);
    backend.snapshot = Some(s.clone());
    backend.intents.clear();
    panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .unwrap();
    assert!(
        matches!(&backend.intents[..],[Intent::Robotics(RoboticsIntent::SubmitJob(r))] if r.model.as_ref()==Some(&other_ref) && r.parameters["checkpoint"]==json!(other.path))
    );
    // Explicit mode and hand-written recipe must agree; invalid input cannot submit.
    panel.set_field(&mut cx, "recipe", r#"{"resume_mode":"fresh"}"#);
    backend.intents.clear();
    assert!(panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .is_err());
    assert!(backend.intents.is_empty());
    panel.set_field(&mut cx, "recipe", "{}");
    panel.switch(&mut cx, &s, Section::Models);
    panel.switch(&mut cx, &s, Section::Rl);
    assert_eq!(panel.rl_mode(), "warm_start");
    assert_eq!(panel.selected(Kind::Model), Some(other_ref));
    for light in [true, false] {
        style::apply_theme(&mut cx, &panel.root, light);
        panel.sync_rl_training_controls(&mut cx);
        assert_eq!(
            panel
                .root
                .drop_down(&cx, ids!(robotics_rl_initialization))
                .selected_item(),
            1
        );
    }
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn rl_initialization_resume_retains_archive_seed_horizon_and_remaining_budget_gates() {
    let (mut cx, mut panel) = setup();
    let mut s = real_resources();
    panel.section = Section::Rl;
    panel.select(
        Kind::Task,
        ResourceRef {
            id: "g1-walk-rl-task".into(),
            version: 1,
        },
        &s,
    );
    let reference = ResourceRef {
        id: "g1-walk-rl-cpu".into(),
        version: 1,
    };
    // UI-only fixture: a declared archive and its counters. Full cryptographic
    // and optimizer state validation remains in the unchanged native backend.
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tmp/app-business-demo/ui-polish-20261201/cpu-rl-source");
    std::fs::create_dir_all(fixture.join("archive")).unwrap();
    let fixture = fixture.canonicalize().unwrap();
    let archive = fixture.join("archive");
    let model_path = fixture.join("policy.safetensors");
    std::fs::write(model_path.with_extension("json"),serde_json::to_vec(&json!({"training_archive":archive,"seed":42,"schedule_horizon":8,"completed_iterations":5})).unwrap()).unwrap();
    std::fs::write(
        archive.join("manifest.json"),
        serde_json::to_vec(&json!({"seed":42,"schedule_horizon":8,"completed_updates":5})).unwrap(),
    )
    .unwrap();
    s.resources.models.get_mut(&reference.key()).unwrap().path = model_path.clone();
    panel.select(Kind::Model, reference.clone(), &s);
    s.loaded_scene = panel.selected(Kind::Scene);
    panel.build(&mut cx, &s);
    let mut backend = UiRecorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: Some(s.clone()),
    };
    choose_rl_initialization(&mut cx, &mut panel, &mut backend, 2);
    assert!(panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .is_err());
    assert!(backend.intents.is_empty());
    panel.set_field(&mut cx, "seeds", "[42]");
    panel.set_field(&mut cx, "schedule_horizon", 8);
    panel.set_field(&mut cx, "iterations", 3);
    panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .unwrap();
    let [Intent::Robotics(RoboticsIntent::SubmitJob(resume))] = &backend.intents[..] else {
        panic!("{:?}", backend.intents)
    };
    assert_eq!(resume.model, Some(reference));
    assert_eq!(resume.parameters["checkpoint"], json!(model_path));
    assert_eq!(
        resume.parameters["resume_mode"],
        "optimizer_resume_new_episodes"
    );
    assert_eq!(resume.parameters["source_archive"], json!(archive));
    assert_eq!(resume.parameters["seeds"], json!([42]));
    assert_eq!(resume.parameters["schedule_horizon"], 8);
    backend.intents.clear();
    panel.set_field(&mut cx, "iterations", 4);
    assert!(panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .is_err());
    assert!(backend.intents.is_empty());
    panel.set_field(&mut cx, "iterations", 1);
    panel.set_field(&mut cx, "schedule_horizon", 9);
    assert!(panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .is_err());
    panel.set_field(&mut cx, "schedule_horizon", 8);
    panel.set_field(&mut cx, "seeds", "[43]");
    assert!(panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .is_err());
    panel.set_field(&mut cx, "seeds", "[42]");
    panel.set_field(
        &mut cx,
        "recipe",
        r#"{"source_archive":"unrelated-archive"}"#,
    );
    assert!(panel
        .run_command(&mut cx, &mut backend, Command::Job(JobOperation::TrainRl))
        .is_err());
    // Existing explicitly recorded recipe sources remain supported until
    // initialization is changed; no silent adoption of a selected model.
    panel.selections.remove(&Kind::Model);
    panel.set_field(&mut cx, "rl_mode", "");
    panel.set_field(&mut cx,"recipe",json!({"resume_mode":"optimizer_resume_new_episodes","source_archive":archive,"checkpoint":model_path}).to_string());
    let legacy = panel.rl_training_parameters().unwrap();
    assert_eq!(legacy["source_archive"], json!(archive));
    panel.set_field(&mut cx, "rl_mode", "fresh");
    assert!(panel.rl_training_parameters().is_err());
    assert!(panel
        .request(JobOperation::TrainRl)
        .parameters
        .get("checkpoint")
        .is_none());
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
#[test]
fn rl_device_presets_and_selected_task_keep_profile_cameras_and_velocity_together() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = RoboticsSnapshot::default();
    let mut tasks = Vec::new();
    for profile in [ExampleProfile::Stand, ExampleProfile::Walk] {
        let (device, scene, task) = crate::presets::example(&snapshot.resources, profile);
        tasks.push((profile, task.meta.reference.clone()));
        snapshot
            .resources
            .devices
            .insert(device.meta.reference.key(), device);
        snapshot
            .resources
            .scenes
            .insert(scene.meta.reference.key(), scene);
        snapshot
            .resources
            .tasks
            .insert(task.meta.reference.key(), task);
    }
    panel.section = Section::Device;
    panel.build(&mut cx, &snapshot);
    for (profile, _) in &tasks {
        panel.set_device_template(&mut cx, *profile);
        let RoboticsIntent::SaveDevice(device) = panel.save(&snapshot).unwrap() else {
            panic!("Expected saved device")
        };
        assert_eq!(device.contract.robot_profile, profile.runner());
        assert_eq!(device.configuration["cameras"], json!(["head"]));
    }
    panel.section = Section::Rl;
    for (profile, reference) in tasks.into_iter().rev() {
        panel.select(Kind::Task, reference.clone(), &snapshot);
        panel.build(&mut cx, &snapshot);
        panel.inspect(&mut cx, &snapshot);
        let request = panel.request(JobOperation::TrainRl);
        assert_eq!(request.task, Some(reference.clone()));
        assert_eq!(
            request.scene,
            Some(snapshot.resources.tasks[&reference.key()].scene.clone())
        );
        assert_eq!(request.parameters["command"], json!(profile.command()));
        assert!(request.model.is_none());
    }
}
#[test]
fn diagnostic_load_requires_source_episode_consent_and_a_bounded_explicit_horizon() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = fixtures();
    let model = ModelRecord {
        meta: ResourceMeta {
            reference: ResourceRef {
                id: "diagnostic-test-model".into(),
                version: 1,
            },
            name: "Diagnostic fixture".into(),
            description: String::new(),
        },
        contract: snapshot.resources.scenes["scene@1"].contract.clone(),
        path: PathBuf::from("fixture-checkpoint"),
        source_job: None,
        training_step: Some(4000),
        provenance: json!({"provider":"act","diagnostic_only":true,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["source-episode-fixture"]},"execution":{"chunk_size":10,"source_n_action_steps":2}}),
    };
    snapshot
        .resources
        .models
        .insert(model.meta.reference.key(), model.clone());
    panel.section = Section::Models;
    panel.select(Kind::Model, model.meta.reference.clone(), &snapshot);
    panel.build(&mut cx, &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    assert!(panel.model_load_reason(&snapshot).is_some());
    assert!(panel
        .request(JobOperation::LoadModel)
        .parameters
        .get("fixed_example_mode")
        .is_none());
    assert!(panel
        .request(JobOperation::LoadModel)
        .parameters
        .get("n_action_steps")
        .is_none());
    panel.fixed_example_mode = true;
    panel.diagnostic_episode = Some("foreign-episode".into());
    assert!(panel.model_load_reason(&snapshot).is_some());
    panel.diagnostic_episode = Some(panel.diagnostic_episodes[0].clone());
    panel.set_field(&mut cx, "n_action_steps", 11);
    assert!(panel.model_load_reason(&snapshot).is_some());
    panel.set_field(&mut cx, "n_action_steps", 10);
    assert!(panel.model_load_reason(&snapshot).is_none());
    let request = panel.request(JobOperation::LoadModel);
    assert_eq!(request.parameters["fixed_example_mode"], true);
    assert_eq!(
        request.parameters["diagnostic_episode"],
        model.provenance["sampling_scope"]["episode_ids"][0]
    );
    assert_eq!(request.parameters["n_action_steps"], 10);
    assert!(request.parameters.get("reset_before_test").is_none());
    let test = panel.request(JobOperation::TestModel);
    assert_eq!(test.parameters["reset_before_test"], false);
    assert!(test.parameters.get("fixed_example_mode").is_none());
    assert!(test.parameters.get("n_action_steps").is_none());
    panel.lab = Lab::Assembly;
    assert!(panel
        .request(JobOperation::InvokeSkill)
        .parameters
        .get("reset_before_test")
        .is_none());
    let mut unknown = model;
    unknown.meta.reference = ResourceRef {
        id: "unknown-source-model".into(),
        version: 1,
    };
    unknown.provenance = json!({"imported":true});
    snapshot
        .resources
        .models
        .insert(unknown.meta.reference.key(), unknown.clone());
    panel.select(Kind::Model, unknown.meta.reference, &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    assert!(!panel.fixed_example_mode);
    assert!(panel.diagnostic_episode.is_none());
    assert!(panel
        .root
        .widget(&cx, ids!(robotics_fixed_example_mode))
        .disabled(&cx));
}
#[test]
fn act_training_defaults_and_full_resume_require_an_explicit_fixed_source_selection() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = fixtures();
    let source = ModelRecord {
        meta: ResourceMeta {
            reference: ResourceRef {
                id: "full-act-source".into(),
                version: 3,
            },
            name: "Full checkpoint fixture".into(),
            description: String::new(),
        },
        contract: snapshot.resources.scenes["scene@1"].contract.clone(),
        path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixture/full-checkpoint"),
        source_job: None,
        training_step: Some(10),
        provenance: json!({"provider":"act","diagnostic_only":false}),
    };
    snapshot
        .resources
        .models
        .insert(source.meta.reference.key(), source.clone());
    panel.section = Section::Train;
    panel.select(Kind::Model, source.meta.reference.clone(), &snapshot);
    panel.build(&mut cx, &snapshot);
    panel.sync_training_controls(&mut cx, &snapshot);
    let fresh = panel.request(JobOperation::TrainAct);
    assert_eq!(fresh.parameters["batch_size"], 4);
    assert_eq!(fresh.parameters["microbatch_size"], 1);
    assert_eq!(fresh.parameters["device"], "auto");
    assert!(fresh.model.is_none());
    assert!(fresh.parameters.get("checkpoint").is_none());
    assert!(fresh.parameters.get("resume_mode").is_none());
    panel.set_full_resume(&snapshot, true).unwrap();
    let resumed = panel.request(JobOperation::TrainAct);
    assert_eq!(resumed.model, Some(source.meta.reference.clone()));
    assert_eq!(resumed.parameters["checkpoint"], json!(source.path));
    assert_eq!(resumed.parameters["resume_mode"], "full");
    assert!(panel.training_reason(&snapshot).is_none());
    let mut other = source.clone();
    other.meta.reference = ResourceRef {
        id: "other-full-source".into(),
        version: 1,
    };
    other.path = other.path.with_file_name("other-checkpoint");
    snapshot
        .resources
        .models
        .insert(other.meta.reference.key(), other.clone());
    panel.select(Kind::Model, other.meta.reference, &snapshot);
    panel.sync_training_controls(&mut cx, &snapshot);
    assert!(panel.training_reason(&snapshot).is_some());
    let still_bound = panel.request(JobOperation::TrainAct);
    assert_eq!(still_bound.model, Some(source.meta.reference));
    assert_eq!(still_bound.parameters["checkpoint"], json!(source.path));
    assert_eq!(still_bound.parameters["resume_mode"], "full");
    panel.set_full_resume(&snapshot, false).unwrap();
    let fresh = panel.request(JobOperation::TrainAct);
    assert!(fresh.model.is_none());
    assert!(fresh.parameters.get("checkpoint").is_none());
    assert!(fresh.parameters.get("resume_mode").is_none());
}
#[test]
fn act_training_rejects_invalid_batches_and_diagnostic_scope_without_implicit_json_resume() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = fixtures();
    let diagnostic = ModelRecord {
        meta: ResourceMeta {
            reference: ResourceRef {
                id: "diagnostic-resume-fixture".into(),
                version: 1,
            },
            name: "Episode-scoped fixture".into(),
            description: String::new(),
        },
        contract: snapshot.resources.scenes["scene@1"].contract.clone(),
        path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixture/diagnostic-checkpoint"),
        source_job: None,
        training_step: Some(4000),
        provenance: json!({"provider":"act","diagnostic_only":true,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["fixture-source-episode"]}}),
    };
    snapshot
        .resources
        .models
        .insert(diagnostic.meta.reference.key(), diagnostic.clone());
    panel.section = Section::Train;
    panel.select(Kind::Model, diagnostic.meta.reference, &snapshot);
    panel.build(&mut cx, &snapshot);
    panel.sync_training_controls(&mut cx, &snapshot);
    assert!(panel
        .root
        .widget(&cx, ids!(robotics_full_resume))
        .disabled(&cx));
    assert!(panel.set_full_resume(&snapshot, true).is_err());
    assert!(panel.request(JobOperation::TrainAct).model.is_none());
    assert!(panel.training_reason(&snapshot).is_none());
    panel.set_field(&mut cx, "microbatch_size", 5);
    assert!(panel.training_reason(&snapshot).is_some());
    panel.set_field(&mut cx, "microbatch_size", 1);
    panel.set_field(&mut cx, "batch_size", 0);
    assert!(panel.training_reason(&snapshot).is_some());
    panel.set_field(&mut cx, "batch_size", 4);
    for device in ["auto", "cpu", "cuda", "mps"] {
        panel.set_field(&mut cx, "device", device);
        assert_eq!(
            panel.request(JobOperation::TrainAct).parameters["device"],
            device
        );
    }
    panel.set_field(
        &mut cx,
        "recipe",
        r#"{"checkpoint":"hidden-source","resume_mode":"full"}"#,
    );
    assert!(panel.training_reason(&snapshot).is_some());
    let request = panel.request(JobOperation::TrainAct);
    assert!(request.parameters.get("checkpoint").is_none());
    assert!(request.parameters.get("resume_mode").is_none());
    panel.set_field(
        &mut cx,
        "recipe",
        r#"{"diagnostic_episode":"fixture-source-episode"}"#,
    );
    assert!(panel.training_reason(&snapshot).is_some());
    assert_eq!(
        panel.request(JobOperation::TrainAct).parameters["diagnostic_episode"],
        "fixture-source-episode"
    );
}
#[test]
fn current_world_is_default_and_only_training_test_can_explicitly_reset() {
    let (_cx, mut panel) = setup();
    assert_eq!(
        panel.request(JobOperation::TestModel).parameters["reset_before_test"],
        false
    );
    panel.reset_before_test = true;
    assert_eq!(
        panel.request(JobOperation::TestModel).parameters["reset_before_test"],
        true
    );
    assert!(panel
        .request(JobOperation::RunModel)
        .parameters
        .get("reset_before_test")
        .is_none());
    panel.lab = Lab::Assembly;
    assert!(panel
        .request(JobOperation::TestModel)
        .parameters
        .get("reset_before_test")
        .is_none());
}
#[test]
fn capture_and_model_requests_use_task_conditions_without_duplicate_timeouts_or_run_counts() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = RoboticsSnapshot::default();
    let (device, scene, mut task) =
        crate::presets::example(&snapshot.resources, ExampleProfile::Woodblock);
    task.conditions.timeout_sim_s = 47.;
    task.conditions.xy_tolerance_mm = 18.;
    let frozen = serde_json::to_value(&task).unwrap();
    snapshot
        .resources
        .devices
        .insert(device.meta.reference.key(), device);
    snapshot
        .resources
        .scenes
        .insert(scene.meta.reference.key(), scene);
    snapshot
        .resources
        .tasks
        .insert(task.meta.reference.key(), task.clone());
    panel.select(Kind::Task, task.meta.reference.clone(), &snapshot);
    panel.section = Section::Capture;
    panel.build(&mut cx, &snapshot);
    assert!(!panel.fields.contains_key("timeout_sim_s"));
    assert!(!panel.fields.contains_key("method"));
    panel.set_field(&mut cx, "episodes", 3);
    for method in ["agent", "manual", "external"] {
        panel.capture_method = method;
        let request = panel.request(JobOperation::Collect);
        assert_eq!(request.parameters["method"], method);
        assert_eq!(request.parameters["episodes"], 3);
        assert!(request.parameters.get("timeout_sim_s").is_none());
    }
    panel.en = true;
    assert!(panel
        .task_conditions_summary(&snapshot)
        .contains("Timeout: 47 sim s"));
    assert!(panel
        .task_conditions_summary(&snapshot)
        .contains("XY: 18 mm"));
    panel.section = Section::Models;
    panel.build(&mut cx, &snapshot);
    assert!(!panel.fields.contains_key("timeout_sim_s"));
    assert!(panel
        .actions
        .iter()
        .any(|action| matches!(action.command, Command::EditTask)));
    panel.set_field(&mut cx, "episodes", 3);
    panel.reset_before_test = true;
    let test = panel.request(JobOperation::TestModel);
    assert_eq!(test.parameters["episodes"], 3);
    assert!(test.parameters.get("timeout_sim_s").is_none());
    for operation in [
        JobOperation::LoadModel,
        JobOperation::RunModel,
        JobOperation::UnloadModel,
    ] {
        let request = panel.request(operation);
        assert!(request.parameters.get("episodes").is_none());
        assert!(request.parameters.get("timeout_sim_s").is_none());
        assert!(request.parameters.get("reset_before_test").is_none());
    }
    assert_eq!(
        serde_json::to_value(&snapshot.resources.tasks[&task.meta.reference.key()]).unwrap(),
        frozen
    );
}
#[test]
fn act_multiple_trials_require_training_initialization_and_rl_reports_its_frozen_gate() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = RoboticsSnapshot::default();
    let (device, scene, task) =
        crate::presets::example(&snapshot.resources, ExampleProfile::Woodblock);
    snapshot
        .resources
        .devices
        .insert(device.meta.reference.key(), device);
    snapshot
        .resources
        .scenes
        .insert(scene.meta.reference.key(), scene);
    snapshot
        .resources
        .tasks
        .insert(task.meta.reference.key(), task.clone());
    panel.select(Kind::Task, task.meta.reference, &snapshot);
    panel.section = Section::Models;
    panel.build(&mut cx, &snapshot);
    panel.set_field(&mut cx, "episodes", 3);
    assert!(panel.model_test_reason(&snapshot).is_some());
    panel.reset_before_test = true;
    assert!(panel.model_test_reason(&snapshot).is_none());
    panel.lab = Lab::Assembly;
    assert!(panel.model_test_reason(&snapshot).is_some());
    assert!(panel
        .request(JobOperation::TestModel)
        .parameters
        .get("reset_before_test")
        .is_none());
    panel.set_field(&mut cx, "episodes", 1);
    assert!(panel.model_test_reason(&snapshot).is_none());
    let (device, scene, task) = crate::presets::example(&snapshot.resources, ExampleProfile::Walk);
    snapshot
        .resources
        .devices
        .insert(device.meta.reference.key(), device);
    snapshot
        .resources
        .scenes
        .insert(scene.meta.reference.key(), scene);
    snapshot
        .resources
        .tasks
        .insert(task.meta.reference.key(), task.clone());
    panel.select(Kind::Task, task.meta.reference, &snapshot);
    panel.en = true;
    let summary = panel.task_conditions_summary(&snapshot);
    assert!(summary.contains("10 sim s"));
    assert!(summary.contains("0.3"));
    assert!(!summary.contains("XY"));
    assert!(!summary.contains("lift"));
    assert!(!summary.contains("penetration"));
    assert!(panel
        .request(JobOperation::TestModel)
        .parameters
        .get("timeout_sim_s")
        .is_none());
}
#[test]
fn skill_toggle_dispatches_stable_identity_without_creating_a_config_version() {
    use dorobot_studio_core::api::{
        mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState,
        Screen,
    };
    struct Recorder {
        inner: MockBackend,
        intents: Vec<Intent>,
        snapshot: Option<RoboticsSnapshot>,
    }
    impl Backend for Recorder {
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
        fn robotics(&self) -> Option<&RoboticsSnapshot> {
            self.snapshot.as_ref()
        }
    }
    let (mut cx, mut panel) = setup();
    let mut snapshot = fixtures();
    let reference = ResourceRef {
        id: "home".into(),
        version: 7,
    };
    snapshot.resources.skill_instances.insert(
        reference.key(),
        SkillInstance {
            meta: ResourceMeta {
                reference: reference.clone(),
                name: "Home".into(),
                description: String::new(),
            },
            definition: ResourceRef {
                id: "native-home".into(),
                version: 1,
            },
            device: ResourceRef {
                id: "g1".into(),
                version: 1,
            },
            model: None,
            enabled: true,
            arguments: json!({}),
        },
    );
    panel.selections.insert(Kind::Skill, reference.clone());
    let before = serde_json::to_value(&snapshot.resources).unwrap();
    let mut backend = Recorder {
        inner: MockBackend::new(),
        intents: vec![],
        snapshot: None,
    };
    panel
        .control_skill(&mut cx, &mut backend, &snapshot, "disable")
        .unwrap();
    assert!(
        matches!(&backend.intents[..], [Intent::Robotics(RoboticsIntent::SetSkillEnabled { skill_id, enabled:false })] if skill_id=="home")
    );
    assert_eq!(panel.selected(Kind::Skill), Some(reference.clone()));
    assert!(panel.pending_selection.is_none());
    assert_eq!(serde_json::to_value(&snapshot.resources).unwrap(), before);
    snapshot
        .resources
        .skill_activation
        .insert("home".into(), false);
    assert!(panel.skill_activation_reason(&snapshot, false).is_some());
    assert!(panel.skill_activation_reason(&snapshot, true).is_none());
    assert!(snapshot.resources.skill_instances[&reference.key()].enabled);
    panel.section = Section::Skill;
    panel.build(&mut cx, &snapshot);
    assert!(panel
        .commands()
        .iter()
        .any(|(command, _, _, _)| matches!(command, Command::Skill("remove"))));
    assert!(panel.skill_removal_reason(&snapshot).is_none());
    backend.intents.clear();
    let source = panel.root.widget(&mut cx, ids!(robotics_primary));
    panel
        .confirm_resource_action(&mut cx, &snapshot, Command::Skill("remove"), source)
        .unwrap();
    assert!(backend.intents.is_empty());
    assert!(panel.root.modal(&mut cx, ids!(robotics_confirm)).is_open());
    let message = panel
        .root
        .label(&mut cx, ids!(robotics_confirm_message))
        .text();
    assert!(message.contains("home"));
    assert!(message.contains("全部保留"));
    let (command, _) = panel.confirmation.take().unwrap();
    backend.snapshot = Some(snapshot.clone());
    panel.run_command(&mut cx, &mut backend, command).unwrap();
    assert!(
        matches!(&backend.intents[..], [Intent::Robotics(RoboticsIntent::RemoveSkill { skill_id })] if skill_id=="home")
    );
    snapshot.resources.removed_skill_ids.insert("home".into());
    assert!(Kind::Skill.records(&snapshot).is_empty());
    assert!(panel.skill_activation_reason(&snapshot, true).is_some());
    assert!(panel.skill_removal_reason(&snapshot).is_some());
    assert_eq!(
        snapshot.resources.skill_instances[&reference.key()]
            .meta
            .reference,
        reference
    );
    // The adjacent diagnostic action also waits for the same local confirmation.
    let mut snapshot = RoboticsSnapshot::default();
    snapshot.worker_available = true;
    let (device, scene, task) =
        crate::presets::example(&snapshot.resources, ExampleProfile::Woodblock);
    snapshot
        .resources
        .devices
        .insert(device.meta.reference.key(), device.clone());
    snapshot
        .resources
        .scenes
        .insert(scene.meta.reference.key(), scene.clone());
    snapshot
        .resources
        .tasks
        .insert(task.meta.reference.key(), task.clone());
    let model = ModelRecord {
        meta: ResourceMeta {
            reference: ResourceRef {
                id: "fixed-diagnostic".into(),
                version: 1,
            },
            name: "Fixture".into(),
            description: String::new(),
        },
        contract: task.contract.clone(),
        path: PathBuf::from("fixture"),
        source_job: None,
        training_step: None,
        provenance: json!({"provider":"act","diagnostic_only":true,"sampling_scope":{"episode_ids":["retained-source"]},"execution":{"chunk_size":10,"source_n_action_steps":2}}),
    };
    snapshot
        .resources
        .models
        .insert(model.meta.reference.key(), model.clone());
    panel.selections.clear();
    panel.section = Section::Models;
    panel.en = true;
    panel.select(Kind::Task, task.meta.reference.clone(), &snapshot);
    panel.select(Kind::Device, device.meta.reference, &snapshot);
    panel.select(Kind::Scene, scene.meta.reference.clone(), &snapshot);
    panel.select(Kind::Model, model.meta.reference.clone(), &snapshot);
    panel.build(&mut cx, &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    assert!(panel.fixed_example_visible(&snapshot));
    assert!(panel.prepare_fixed_example_reason(&snapshot).is_some());
    panel.fixed_example_mode = true;
    panel.diagnostic_episode = Some("retained-source".into());
    snapshot.loaded_scene = Some(scene.meta.reference.clone());
    assert!(panel.prepare_fixed_example_reason(&snapshot).is_none());
    snapshot.loaded_models.push(model.meta.reference.clone());
    assert!(panel
        .prepare_fixed_example_reason(&snapshot)
        .unwrap()
        .contains("Unload"));
    snapshot.loaded_models.clear();
    snapshot
        .controller_owners
        .insert("robot".into(), "active".into());
    assert!(panel
        .prepare_fixed_example_reason(&snapshot)
        .unwrap()
        .contains("Stop"));
    snapshot.controller_owners.clear();
    let source = panel.root.widget(&mut cx, ids!(robotics_primary));
    backend.intents.clear();
    panel
        .confirm_resource_action(&mut cx, &snapshot, Command::PrepareFixedExample, source)
        .unwrap();
    assert!(backend.intents.is_empty());
    let message = panel
        .root
        .label(&mut cx, ids!(robotics_confirm_message))
        .text();
    assert!(message.contains("resets the scene"));
    assert!(message.contains("retained-source"));
    let (command, _) = panel.confirmation.take().unwrap();
    backend.snapshot = Some(snapshot.clone());
    panel.run_command(&mut cx, &mut backend, command).unwrap();
    let [Intent::Robotics(RoboticsIntent::SubmitJob(request))] = &backend.intents[..] else {
        panic!("typed preparation job required")
    };
    assert_eq!(request.operation, JobOperation::NativeOperation);
    assert_eq!(request.task, Some(task.meta.reference));
    assert_eq!(request.model, Some(model.meta.reference));
    assert_eq!(request.scene, Some(scene.meta.reference));
    assert_eq!(
        request.parameters,
        json!({"operation":"prepare_fixed_example","fixed_example_mode":true,"diagnostic_episode":"retained-source"})
    );
    assert!(request.skill.is_none());
    assert!(request.agent.is_none());
    panel.section = Section::Rl;
    assert!(!panel.fixed_example_visible(&snapshot));
    panel.section = Section::Models;
    snapshot
        .resources
        .models
        .values_mut()
        .next()
        .unwrap()
        .provenance["diagnostic_only"] = json!(false);
    assert!(!panel.fixed_example_visible(&snapshot));
}
#[test]
fn skill_details_use_canonical_activation_and_bound_resource_refs_without_raw_instance() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = RoboticsSnapshot::default();
    let (device, scene, mut task) =
        crate::presets::example(&snapshot.resources, ExampleProfile::Woodblock);
    task.configuration["native_operation"] = json!("home");
    let definition = SkillDefinition {
        meta: ResourceMeta {
            reference: ResourceRef {
                id: "home-definition".into(),
                version: 2,
            },
            ..Default::default()
        },
        task: task.meta.reference.clone(),
        call_schema: json!({"type":"object"}),
        contract: task.contract.clone(),
    };
    let skill = SkillInstance {
        meta: ResourceMeta {
            reference: ResourceRef {
                id: "bound-home".into(),
                version: 3,
            },
            name: "Home fixture".into(),
            ..Default::default()
        },
        definition: definition.meta.reference.clone(),
        device: device.meta.reference.clone(),
        model: None,
        enabled: false,
        arguments: json!({"raw-instance-marker":"must not be displayed"}),
    };
    snapshot
        .resources
        .devices
        .insert(device.meta.reference.key(), device.clone());
    snapshot
        .resources
        .scenes
        .insert(scene.meta.reference.key(), scene);
    snapshot
        .resources
        .tasks
        .insert(task.meta.reference.key(), task);
    snapshot
        .resources
        .skill_definitions
        .insert(definition.meta.reference.key(), definition);
    snapshot
        .resources
        .skill_instances
        .insert(skill.meta.reference.key(), skill.clone());
    snapshot
        .resources
        .skill_activation
        .insert(skill.meta.reference.id.clone(), true);
    panel.lab = Lab::Assembly;
    panel.section = Section::Skill;
    panel.select(Kind::Skill, skill.meta.reference.clone(), &snapshot);
    // Summary must use the skill's saved device, not a changed picker draft.
    panel.selections.insert(
        Kind::Device,
        ResourceRef {
            id: "other-picker-device".into(),
            version: 9,
        },
    );
    panel.build(&mut cx, &snapshot);
    let before = serde_json::to_value(&snapshot.resources).unwrap();
    panel.sync_details(&mut cx, &snapshot);
    let details = panel.root.label(&cx, ids!(robotics_details)).text();
    assert!(details.contains("配置: 兼容 · 启用"));
    assert!(details.contains("资源: 未加载"));
    assert!(details.contains(&format!(
        "能力: Home fixture · {}",
        skill.meta.reference.key()
    )));
    assert!(details.contains(&format!("绑定设备: {}", device.meta.reference.key())));
    assert!(details.contains("原生动作无需模型"));
    assert!(!details.contains("other-picker-device"));
    assert!(!details.contains("enabled"));
    assert!(!details.contains("raw-instance-marker"));
    assert!(!snapshot.resources.skill_instances[&skill.meta.reference.key()].enabled);
    assert_eq!(before, serde_json::to_value(&snapshot.resources).unwrap());
    let model = ResourceRef {
        id: "bound-act-model".into(),
        version: 7,
    };
    snapshot
        .resources
        .skill_instances
        .get_mut(&skill.meta.reference.key())
        .unwrap()
        .model = Some(model.clone());
    snapshot
        .resources
        .skill_activation
        .insert(skill.meta.reference.id, false);
    panel.en = true;
    panel.sync_details(&mut cx, &snapshot);
    let details = panel.root.label(&cx, ids!(robotics_details)).text();
    assert!(details.contains("Configuration: Compatible · Disabled"));
    assert!(details.contains(&format!("Model: {}", model.key())));
}
#[test]
fn active_training_caption_formats_real_progress_values_and_preserves_other_messages() {
    let (mut cx, mut panel) = setup();
    let message = json!({"phase":"training","step":999,"total":3997,"training_step":4999,"loss":0.123456,"l1_loss":0.02,"kl_loss":0.01}).to_string();
    let mut job = JobRecord {
        id: "progress-fixture".into(),
        generation: 1,
        request: panel.request(JobOperation::TrainAct),
        phase: JobPhase::Running,
        progress: None,
        message: message.clone(),
        log_path: None,
        success: None,
        evidence: json!({}),
    };
    let mut snapshot = RoboticsSnapshot::default();
    snapshot.jobs.insert(job.id.clone(), job.clone());
    panel.sync_active(&mut cx, &snapshot);
    let caption = panel.root.label(&cx, ids!(robotics_active_status)).text();
    assert_eq!(
        caption,
        "Running: 本轮更新 999/3997 · loss 0.1235\n技能质量待测试\nprogress-fixture"
    );
    assert!(!caption.contains("4999"));
    assert_eq!(snapshot.jobs[&job.id].message, message);
    panel.en = true;
    panel.sync_active(&mut cx, &snapshot);
    assert!(panel
        .root
        .label(&cx, ids!(robotics_active_status))
        .text()
        .contains("Updates this run 999/3997"));
    job.phase = JobPhase::Failed;
    assert_eq!(panel.active_job_message(&job), message);
    job.phase = JobPhase::Running;
    job.request.operation = JobOperation::TestModel;
    assert_eq!(panel.active_job_message(&job), message);
    job.request.operation = JobOperation::TrainAct;
    for original in [
        "Training continues; progress observation disabled after 10 consecutive read refusals.",
        "{\"phase\":\"training\",\"step\":1,\"total\":0}",
        "{\"phase\":\"training\",\"step\":4,\"total\":3}",
        "{\"phase\":\"training\",\"step\":true,\"total\":3}",
        "{\"phase\":\"failed\",\"step\":1,\"total\":3}",
    ] {
        job.message = original.into();
        assert_eq!(panel.active_job_message(&job), original);
    }
}
#[test]
fn native_rl_model_controls_hide_only_act_fields_and_restore_on_task_and_source_changes() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = RoboticsSnapshot::default();
    let mut refs = Vec::new();
    for profile in [
        ExampleProfile::Stand,
        ExampleProfile::Walk,
        ExampleProfile::Woodblock,
    ] {
        let (device, scene, task) = crate::presets::example(&snapshot.resources, profile);
        let model = ModelRecord {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: format!("{}-model", profile.stem()),
                    version: 1,
                },
                ..Default::default()
            },
            contract: task.contract.clone(),
            path: PathBuf::from("C:/fixture/no-model-io"),
            source_job: None,
            training_step: None,
            provenance: json!({"imported":true,"provider":"unknown"}),
        };
        refs.push((
            task.meta.reference.clone(),
            model.meta.reference.clone(),
            device.meta.reference.clone(),
        ));
        snapshot
            .resources
            .devices
            .insert(device.meta.reference.key(), device);
        snapshot
            .resources
            .scenes
            .insert(scene.meta.reference.key(), scene);
        snapshot
            .resources
            .tasks
            .insert(task.meta.reference.key(), task);
        snapshot
            .resources
            .models
            .insert(model.meta.reference.key(), model);
    }
    panel.section = Section::Models;
    panel.build(&mut cx, &snapshot);
    let before = serde_json::to_value(&snapshot.resources).unwrap();
    for (task, model, _) in &refs[..2] {
        panel.select(Kind::Task, task.clone(), &snapshot);
        panel.select(Kind::Model, model.clone(), &snapshot);
        panel.set_field(&mut cx, "n_action_steps", "10");
        panel.sync_model_controls(&mut cx, &snapshot);
        assert!(panel.native_rl_task_selected(&snapshot));
        assert!(!panel.fields["n_action_steps"].visible());
        for path in [
            ids!(robotics_fixed_example_mode) as &[LiveId],
            ids!(robotics_diagnostic_episode_label),
            ids!(robotics_diagnostic_episode),
            ids!(robotics_diagnostic_notice),
            ids!(robotics_label_n_action_steps),
        ] {
            assert!(!panel.root.widget(&cx, path).visible());
        }
        assert!(panel
            .actions
            .iter()
            .filter(|a| matches!(
                a.command,
                Command::SetExecutionHorizon(_) | Command::PrepareFixedExample
            ))
            .all(|a| !a.widget.visible()));
        let scope = panel.root.label(&cx, ids!(robotics_model_scope)).text();
        assert!(scope.contains(&snapshot.resources.tasks[&task.key()].contract.robot_profile));
        assert!(!scope.contains("chunk_size"));
        assert!(panel
            .root
            .label(&cx, ids!(robotics_diagnostic_notice))
            .text()
            .is_empty());
        assert!(panel.input("n_action_steps").is_empty());
    }
    assert_eq!(before, serde_json::to_value(&snapshot.resources).unwrap());
    panel.select(Kind::Task, refs[2].0.clone(), &snapshot);
    panel.select(Kind::Model, refs[2].1.clone(), &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    assert!(!panel.native_rl_task_selected(&snapshot));
    assert!(panel.fields["n_action_steps"].visible());
    assert!(panel
        .root
        .widget(&cx, ids!(robotics_fixed_example_mode))
        .visible());
    assert!(panel
        .root
        .label(&cx, ids!(robotics_diagnostic_notice))
        .text()
        .contains("诊断元数据缺失"));
    let mut diagnostic = snapshot.resources.models[&refs[2].1.key()].clone();
    diagnostic.meta.reference.id = "actual-act-source".into();
    diagnostic.provenance = json!({"provider":"act","diagnostic_only":true,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["actual-source"]},"execution":{"chunk_size":10,"source_n_action_steps":2}});
    snapshot
        .resources
        .models
        .insert(diagnostic.meta.reference.key(), diagnostic.clone());
    panel.select(Kind::Model, diagnostic.meta.reference, &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    assert!(panel
        .root
        .widget(&cx, ids!(robotics_fixed_example_mode))
        .visible());
    assert!(!panel
        .root
        .widget(&cx, ids!(robotics_fixed_example_mode))
        .disabled(&cx));
    assert_eq!(panel.diagnostic_episodes, vec!["actual-source"]);
    panel.select(Kind::Task, refs[0].0.clone(), &snapshot);
    panel.select(Kind::Device, refs[2].2.clone(), &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    assert!(!panel.native_rl_task_selected(&snapshot));
    assert!(panel.fields["n_action_steps"].visible());
}
#[test]
fn native_rl_requests_strip_act_options_and_same_act_source_restores_its_draft() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = RoboticsSnapshot::default();
    let mut refs = Vec::new();
    for profile in [ExampleProfile::Woodblock, ExampleProfile::Stand] {
        let (device, scene, task) = crate::presets::example(&snapshot.resources, profile);
        let model = ModelRecord {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: format!("{}-source", profile.stem()),
                    version: 1,
                },
                ..Default::default()
            },
            contract: task.contract.clone(),
            path: PathBuf::from("C:/fixture/no-model-io"),
            source_job: None,
            training_step: None,
            provenance: if profile == ExampleProfile::Woodblock {
                json!({"provider":"act","diagnostic_only":true,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["saved-act-source"]},"execution":{"chunk_size":10,"source_n_action_steps":2}})
            } else {
                json!({"imported":true,"provider":"unknown"})
            },
        };
        refs.push((task.meta.reference.clone(), model.meta.reference.clone()));
        snapshot
            .resources
            .devices
            .insert(device.meta.reference.key(), device);
        snapshot
            .resources
            .scenes
            .insert(scene.meta.reference.key(), scene);
        snapshot
            .resources
            .tasks
            .insert(task.meta.reference.key(), task);
        snapshot
            .resources
            .models
            .insert(model.meta.reference.key(), model);
    }
    panel.section = Section::Models;
    panel.select(Kind::Task, refs[0].0.clone(), &snapshot);
    panel.select(Kind::Model, refs[0].1.clone(), &snapshot);
    panel.build(&mut cx, &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    panel.set_field(&mut cx, "n_action_steps", "10");
    panel.fixed_example_mode = true;
    panel.diagnostic_episode = Some("saved-act-source".into());
    panel.set_field(&mut cx, "device", "cuda");
    assert!(panel.model_load_reason(&snapshot).is_none());
    panel.select(Kind::Task, refs[1].0.clone(), &snapshot);
    panel.select(Kind::Model, refs[1].1.clone(), &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    // Even a stale/injected ACT draft must not enter a native model request.
    panel.set_field(&mut cx, "n_action_steps", "10");
    panel.fixed_example_mode = true;
    panel.diagnostic_episode = Some("saved-act-source".into());
    for operation in [
        JobOperation::LoadModel,
        JobOperation::TestModel,
        JobOperation::RunModel,
    ] {
        let request = panel.request(operation);
        assert_eq!(request.model, Some(refs[1].1.clone()));
        assert_eq!(request.task, Some(refs[1].0.clone()));
        for key in [
            "device",
            "n_action_steps",
            "fixed_example_mode",
            "diagnostic_episode",
            "diagnostic_source_episode",
        ] {
            assert!(
                request.parameters.get(key).is_none(),
                "{operation:?}: {key}"
            );
        }
    }
    assert_eq!(panel.input("device"), "cuda");
    panel.set_field(&mut cx, "device", "vulkan");
    assert_eq!(
        panel.request(JobOperation::TrainRl).parameters["device"],
        "vulkan"
    );
    panel.set_field(&mut cx, "device", "cuda");
    assert!(panel.model_load_reason(&snapshot).is_none());
    // Task and source can change on separate UI frames; keep the ACT draft
    // pending until its exact model version is selected again.
    panel.select(Kind::Task, refs[0].0.clone(), &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    panel.select(Kind::Model, refs[0].1.clone(), &snapshot);
    panel.sync_model_controls(&mut cx, &snapshot);
    let act = panel.request(JobOperation::LoadModel);
    assert_eq!(act.model, Some(refs[0].1.clone()));
    assert_eq!(act.parameters["n_action_steps"], 10);
    assert_eq!(act.parameters["device"], "cuda");
    assert_eq!(act.parameters["fixed_example_mode"], true);
    assert_eq!(act.parameters["diagnostic_episode"], "saved-act-source");
    assert!(panel.model_load_reason(&snapshot).is_none());
}
#[test]
fn imported_unknown_scope_allows_explicit_full_resume_but_real_diagnostic_scopes_stay_blocked() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = fixtures();
    let source = ModelRecord {
        meta: ResourceMeta {
            reference: ResourceRef {
                id: "imported-full-act".into(),
                version: 1,
            },
            name: "Full-release import".into(),
            ..Default::default()
        },
        contract: snapshot.resources.scenes["scene@1"].contract.clone(),
        path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixture/imported-full-checkpoint"),
        source_job: None,
        training_step: Some(1507),
        provenance: json!({"provider":"act","imported":true,"diagnostic_only":false,"sampling_scope":{"kind":"unknown","episode_ids":[]}}),
    };
    snapshot
        .resources
        .models
        .insert(source.meta.reference.key(), source.clone());
    panel.section = Section::Train;
    panel.select(Kind::Model, source.meta.reference.clone(), &snapshot);
    panel.build(&mut cx, &snapshot);
    panel.sync_training_controls(&mut cx, &snapshot);
    assert!(panel.resume_source_reason(&snapshot).is_none());
    assert!(!panel
        .root
        .widget(&cx, ids!(robotics_full_resume))
        .disabled(&cx));
    panel.set_full_resume(&snapshot, true).unwrap();
    let request = panel.request(JobOperation::TrainAct);
    assert_eq!(request.model, Some(source.meta.reference.clone()));
    assert_eq!(request.parameters["checkpoint"], json!(source.path));
    assert_eq!(request.parameters["resume_mode"], "full");
    assert!(panel.training_reason(&snapshot).is_none());
    assert_eq!(
        snapshot.resources.models[&source.meta.reference.key()].provenance,
        source.provenance
    );
    panel.set_full_resume(&snapshot, false).unwrap();
    for provenance in [
        json!({"diagnostic_only":true,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["real-source"]}}),
        json!({"diagnostic_only":false,"sampling_scope":{"kind":"single-training-episode-overfit","episode_ids":["real-source"]}}),
        json!({"diagnostic_only":false,"sampling_scope":{"kind":"unknown","episode_ids":["real-source"]}}),
        json!({"diagnostic_only":true,"sampling_scope":{"kind":"unknown","episode_ids":[]}}),
        json!({"diagnostic_only":false,"sampling_scope":{"kind":"unknown","episode_ids":[],"frame_range":[0,123]}}),
        json!({"diagnostic_only":false,"sampling_scope":{"kind":"restricted-training-subset","episode_ids":[]}}),
    ] {
        snapshot
            .resources
            .models
            .get_mut(&source.meta.reference.key())
            .unwrap()
            .provenance = provenance;
        panel.sync_training_controls(&mut cx, &snapshot);
        assert!(panel.resume_source_reason(&snapshot).is_some());
        assert!(panel
            .root
            .widget(&cx, ids!(robotics_full_resume))
            .disabled(&cx));
        assert!(panel.set_full_resume(&snapshot, true).is_err());
        assert!(panel
            .request(JobOperation::TrainAct)
            .parameters
            .get("checkpoint")
            .is_none());
    }
}
#[test]
fn task_first_example_preparation_requires_explicit_confirmation_exact_refs_and_idle_resources() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = RoboticsSnapshot {
        worker_available: true,
        ..Default::default()
    };
    let (device, scene, task) =
        crate::presets::example(&snapshot.resources, ExampleProfile::Woodblock);
    snapshot
        .resources
        .devices
        .insert(device.meta.reference.key(), device.clone());
    snapshot
        .resources
        .scenes
        .insert(scene.meta.reference.key(), scene.clone());
    snapshot
        .resources
        .tasks
        .insert(task.meta.reference.key(), task.clone());
    snapshot.loaded_scene = Some(scene.meta.reference.clone());
    panel.select(Kind::Task, task.meta.reference.clone(), &snapshot);
    let before = serde_json::to_value(&snapshot.resources).unwrap();
    for (lab, section) in [
        (Lab::Training, Section::Models),
        (Lab::Assembly, Section::Skill),
    ] {
        panel.lab = lab;
        panel.section = section;
        panel.build(&mut cx, &snapshot);
        assert!(panel
            .actions
            .iter()
            .any(|a| matches!(a.command, Command::PrepareTaskInitialState)));
        assert!(panel.task_initial_state_reason(&snapshot).is_none());
        let source = panel.root.widget(&cx, ids!(robotics_primary));
        panel
            .confirm_resource_action(&mut cx, &snapshot, Command::PrepareTaskInitialState, source)
            .unwrap();
        assert!(matches!(
            panel.confirmation.as_ref(),
            Some((Command::PrepareTaskInitialState, _))
        ));
        let message = panel.root.label(&cx, ids!(robotics_confirm_message)).text();
        assert!(message.contains("重置机器人和物体"));
        assert!(message.contains(&task.meta.reference.key()));
        assert!(message.contains(&task.configuration["workflow"]["collection"]["seed"].to_string()));
        let request = panel.task_initial_state_request();
        assert_eq!(request.operation, JobOperation::NativeOperation);
        assert_eq!(request.task, Some(task.meta.reference.clone()));
        assert_eq!(request.scene, Some(scene.meta.reference.clone()));
        assert_eq!(request.robot_id, Some(device.meta.reference.id.clone()));
        assert_eq!(
            request.parameters,
            json!({"operation":"prepare_task_initial_state","confirmed_task_initial_state":true})
        );
        assert!(request.model.is_none() && request.skill.is_none() && request.agent.is_none());
        snapshot.loaded_models.push(ResourceRef {
            id: "loaded-model".into(),
            version: 1,
        });
        assert!(panel.task_initial_state_reason(&snapshot).is_some());
        snapshot.loaded_models.clear();
        snapshot
            .controller_owners
            .insert(device.meta.reference.id.clone(), "other-job".into());
        assert!(panel.task_initial_state_reason(&snapshot).is_some());
        snapshot.controller_owners.clear();
        panel.selections.insert(
            Kind::Device,
            ResourceRef {
                id: "other-device".into(),
                version: 1,
            },
        );
        assert!(panel.task_initial_state_reason(&snapshot).is_some());
        panel.select(Kind::Task, task.meta.reference.clone(), &snapshot);
    }
    assert_eq!(before, serde_json::to_value(&snapshot.resources).unwrap());
    snapshot
        .resources
        .tasks
        .get_mut(&task.meta.reference.key())
        .unwrap()
        .configuration["workflow"]["collection"]["variation"]["position_jitter_m"] = json!(0.001);
    assert!(panel.task_initial_state_reason(&snapshot).is_some());
}
#[test]
fn actual_camera_channels_and_owner_boundaries_clear_old_textures_and_preserve_compare_layout() {
    let (mut cx, mut panel) = setup();
    let mut snapshot = RoboticsSnapshot::default();
    let (_, manipulation, _) =
        crate::presets::example(&snapshot.resources, ExampleProfile::Woodblock);
    let (_, rl, _) = crate::presets::example(&snapshot.resources, ExampleProfile::Walk);
    snapshot
        .resources
        .scenes
        .insert(manipulation.meta.reference.key(), manipulation.clone());
    snapshot
        .resources
        .scenes
        .insert(rl.meta.reference.key(), rl.clone());
    snapshot.loaded_scene = Some(manipulation.meta.reference.clone());
    snapshot.scene_generation = 1;
    snapshot.latest_frame = Some(FrameDescriptor {
        generation: 10,
        job_id: "capture".into(),
        frame_index: 3,
        simulated_s: 0.3,
        source: "fixture".into(),
        cameras: [
            ("head".into(), PathBuf::from("unused/head.png")),
            ("left_wrist".into(), PathBuf::from("unused/left.png")),
            ("right_wrist".into(), PathBuf::from("unused/right.png")),
        ]
        .into(),
        joints: BTreeMap::new(),
        scene: json!({}),
    });
    panel
        .root
        .drop_down(&cx, ids!(robotics_layout))
        .set_selected_item(&mut cx, 2);
    panel.sync_camera_presentation(
        &mut cx,
        (1, 10),
        RoboticsPanel::live_camera_channels(&snapshot),
    );
    for path in [
        ids!(robotics_head),
        ids!(robotics_left),
        ids!(robotics_right),
    ] {
        let texture = Texture::new(&mut cx);
        panel
            .root
            .image(&cx, path)
            .set_texture(&mut cx, Some(texture));
    }
    snapshot.loaded_scene = Some(rl.meta.reference.clone());
    snapshot.scene_generation = 2;
    // Even if a stale capture frame is still observed, the resident RL
    // sensor contract cannot expose its nonexistent wrist channels.
    panel.sync_camera_presentation(
        &mut cx,
        (2, 11),
        RoboticsPanel::live_camera_channels(&snapshot),
    );
    assert_eq!(panel.camera_channels, [true, false, false]);
    for (index, path) in [
        ids!(robotics_head_view),
        ids!(robotics_left_view),
        ids!(robotics_right_view),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(panel.root.widget(&cx, path).visible(), index == 0);
    }
    for path in [
        ids!(robotics_head),
        ids!(robotics_left),
        ids!(robotics_right),
    ] {
        assert!(!panel.root.image(&cx, path).has_texture());
    }
    let texture = Texture::new(&mut cx);
    panel
        .root
        .image(&cx, ids!(robotics_head))
        .set_texture(&mut cx, Some(texture));
    panel.sync_camera_presentation(&mut cx, (2, 12), [true, false, false]);
    assert!(!panel.root.image(&cx, ids!(robotics_head)).has_texture());
    snapshot.loaded_scene = Some(manipulation.meta.reference);
    snapshot.scene_generation = 3;
    panel.sync_camera_presentation(
        &mut cx,
        (3, 13),
        RoboticsPanel::live_camera_channels(&snapshot),
    );
    assert_eq!(panel.camera_channels, [true; 3]);
    panel.frame_key = Some(crate::cameras::FrameKey {
        scene_generation: 3,
        job_generation: 13,
        frame: 3,
        simulated_time: 0,
    });
    panel.sync_camera_presentation(&mut cx, (3, 13), [true, false, false]);
    assert!(panel.frame_key.is_none());
    panel.sync_camera_presentation(&mut cx, (3, 13), [true; 3]);
    assert!(panel
        .root
        .widget(&cx, ids!(robotics_camera_strip))
        .borrow::<style::RoboticsFloatSurface>()
        .is_some_and(|v| v.layout.flow == Flow::right()));
    for path in [
        ids!(robotics_head_view),
        ids!(robotics_left_view),
        ids!(robotics_right_view),
    ] {
        assert!(panel.root.widget(&cx, path).visible());
    }
}
#[test]
fn unavailable_runtime_and_missing_receipts_never_pass_execution_gate() {
    let (_cx, panel) = setup();
    let mut snapshot = RoboticsSnapshot::default();
    assert!(panel
        .job_reason(&snapshot, JobOperation::TrainAct)
        .is_some());
    snapshot.worker_available = true;
    assert!(panel
        .job_reason(&snapshot, JobOperation::TestAgent)
        .is_some());
    assert!(validation_receipt(&snapshot, &panel.request(JobOperation::TestAgent)).is_none());
}
#[test]
fn multi_policy_operation_titles_and_badges_match_all_five_architectures() {
    let cases = [
        ("act", "ACT", "ACT 训练", "ACT training"),
        ("diffusion", "Diffusion", "Diffusion 训练", "Diffusion training"),
        ("vqbet", "VQ-BET", "VQ-BET 训练", "VQ-BET training"),
        ("hil_serl", "HIL-SERL", "HIL-SERL 训练", "HIL-SERL training"),
        ("smolvla", "SmolVLA", "SmolVLA 训练", "SmolVLA training"),
    ];
    for (provider, badge, zh, en) in cases {
        assert_eq!(policy_provider_badge(Some(provider)), Some(badge));
        let req = JobRequest {
            operation: JobOperation::TrainAct,
            scene: None,
            task: None,
            dataset: None,
            model: None,
            skill: None,
            agent: None,
            orchestration: None,
            robot_id: None,
            parameters: json!({"provider": provider}),
        };
        assert_eq!(submitted_operation_title(&req, false), zh);
        assert_eq!(submitted_operation_title(&req, true), en);
    }
    let fallback = JobRequest {
        operation: JobOperation::TrainAct,
        scene: None,
        task: None,
        dataset: None,
        model: None,
        skill: None,
        agent: None,
        orchestration: None,
        robot_id: None,
        parameters: json!({}),
    };
    assert_eq!(submitted_operation_title(&fallback, false), "策略训练");
    assert_eq!(submitted_operation_title(&fallback, true), "Policy training");
}
