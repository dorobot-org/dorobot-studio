//! Assembly-only workflow. Resource state and results always come from Core receipts.
use super::*;
const AGENT_TIERS: [&str; 4] = [
    "observe",
    "safe_motion",
    "full_actuation",
    "emergency_override",
];
fn agent_limits(timeout: f64, rounds: u64, tier: &str) -> Result<Value, String> {
    if !timeout.is_finite() || !(1.0..=3600.0).contains(&timeout) {
        return Err(
            "Agent wall timeout must be finite and in 1..3600 seconds / Agent墙钟超时须为1–3600秒"
                .into(),
        );
    }
    if !(1..=16).contains(&rounds) {
        return Err(
            "Agent maximum_tool_rounds must be an integer in 1..16 / 工具轮数须为1–16的整数".into(),
        );
    }
    if !AGENT_TIERS.contains(&tier) {
        return Err(
            "Choose an existing Agent allowed_safety_tier / 请选择已有的动作授权等级".into(),
        );
    }
    Ok(json!({"timeout_seconds":timeout,"maximum_tool_rounds":rounds,"allowed_safety_tier":tier}))
}

#[derive(Clone, Debug)]
pub(super) enum AssemblyAction {
    Append(ResourceRef),
    Move(usize, i32),
    Remove(usize),
    ApplyArguments(usize),
    ToggleStub(usize),
    RemoveAgentTool(ResourceRef),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(id: &str) -> ResourceRef {
        ResourceRef {
            id: id.into(),
            version: 1,
        }
    }
    fn meta(id: &str) -> ResourceMeta {
        ResourceMeta {
            reference: reference(id),
            name: id.into(),
            description: String::new(),
        }
    }
    fn fixture() -> RoboticsSnapshot {
        let mut s = RoboticsSnapshot::default();
        let contract = crate::presets::contract(ExampleProfile::Woodblock);
        s.worker_available = true;
        for suffix in ["a", "b"] {
            let body = format!("body-{suffix}");
            let scene = format!("scene-{suffix}");
            let task = format!("task-{suffix}");
            let definition = format!("definition-{suffix}");
            let skill = format!("skill-{suffix}");
            s.resources.devices.insert(
                reference(&body).key(),
                DeviceDefinition {
                    meta: meta(&body),
                    contract: contract.clone(),
                    configuration: json!({}),
                    readiness: "ready".into(),
                },
            );
            s.resources.scenes.insert(
                reference(&scene).key(),
                SceneDefinition {
                    meta: meta(&scene),
                    principal_device: reference(&body),
                    contract: contract.clone(),
                    layout: json!({}),
                    props: json!({}),
                    simulator: Default::default(),
                    robot_initial_pose: Default::default(),
                    builtin_sample: false,
                },
            );
            s.resources.tasks.insert(
                reference(&task).key(),
                TaskDefinition {
                    meta: meta(&task),
                    scene: reference(&scene),
                    contract: contract.clone(),
                    call_schema: json!({"type":"object"}),
                    conditions: SuccessConditions::default(),
                    configuration: json!({"native_operation":"home"}),
                },
            );
            s.resources.skill_definitions.insert(
                reference(&definition).key(),
                SkillDefinition {
                    meta: meta(&definition),
                    task: reference(&task),
                    call_schema: json!({"type":"object"}),
                    contract: contract.clone(),
                },
            );
            s.resources.skill_instances.insert(
                reference(&skill).key(),
                SkillInstance {
                    meta: meta(&skill),
                    definition: reference(&definition),
                    device: reference(&body),
                    model: None,
                    enabled: true,
                    arguments: json!({}),
                },
            );
            s.loaded_skills.insert(
                reference(&skill).key(),
                LoadedSkill {
                    skill: reference(&skill),
                    generation: 1,
                    job_id: "load".into(),
                    model: None,
                },
            );
        }
        s
    }
    fn setup(section: Section) -> (Cx, RoboticsPanel, RoboticsSnapshot) {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let mut panel = cx.with_vm(|vm| {
            vm.capture_errors();
            dorobot_studio_core::register_ui(vm);
            crate::register(vm);
            RoboticsPanel::create(vm, Lab::Assembly)
        });
        let snapshot = fixture();
        panel.section = section;
        panel.selections.insert(Kind::Scene, reference("scene-a"));
        panel.selections.insert(Kind::Device, reference("body-a"));
        panel.selections.insert(Kind::Task, reference("task-a"));
        panel.build(&mut cx, &snapshot);
        (cx, panel, snapshot)
    }
    fn step(id: &str) -> OrchestrationStep {
        OrchestrationStep {
            skill: reference(id),
            arguments: json!({}),
            simulation_stub: false,
        }
    }

    #[test]
    fn identical_contracts_do_not_allow_another_scene_or_body() {
        let s = fixture();
        assert!(skill_in_scene(
            &s,
            &s.resources.skill_instances["skill-a@1"],
            &reference("scene-a"),
            &reference("body-a")
        ));
        assert!(!skill_in_scene(
            &s,
            &s.resources.skill_instances["skill-b@1"],
            &reference("scene-a"),
            &reference("body-a")
        ));
        let mut wrong_body = s.resources.skill_instances["skill-a@1"].clone();
        wrong_body.device = reference("body-b");
        assert!(!skill_in_scene(
            &s,
            &wrong_body,
            &reference("scene-a"),
            &reference("body-a")
        ));
    }

    #[test]
    fn default_rules_only_accept_measured_task_assessments() {
        assert!(rules_valid(&measured_rules()));
        for invalid in [
            json!({"all":[]}),
            json!({"source":"llm","path":"reply","operator":"eq","value":true}),
            json!({"all":[{"source":"task_observation","path":"assessment.success","operator":"eq","value":false}]}),
        ] {
            assert!(!rules_valid(&invalid));
        }
    }
    #[test]
    fn agent_limits_controls_defaults_preservation_and_explicit_full_actuation_revision() {
        let (mut cx, mut panel, mut s) = setup(Section::Agent);
        panel.set_field(&mut cx, "id", "budget-agent");
        panel.set_field(&mut cx, "name", "Budget Agent");
        panel.set_field(&mut cx, "llm_model", "local-model");
        assert_eq!(
            panel.assembly_agent_limits().unwrap(),
            json!({"timeout_seconds":120.,"maximum_tool_rounds":8,"allowed_safety_tier":"safe_motion"})
        );
        let mut saved = match panel.save(&s).unwrap() {
            RoboticsIntent::SaveAgent(a) => a,
            _ => unreachable!(),
        };
        saved.parameters["timeout_seconds"] = json!(180);
        saved.parameters["maximum_tool_rounds"] = json!(4);
        saved.parameters["allowed_safety_tier"] = json!("full_actuation");
        saved.parameters["timeout_sim_s"] = json!(90);
        saved.parameters["retained_custom_setting"] = json!("unchanged");
        s.resources
            .agents
            .insert(saved.meta.reference.key(), saved.clone());
        panel
            .selections
            .insert(Kind::Agent, saved.meta.reference.clone());
        panel.inspect(&mut cx, &s);
        assert_eq!(panel.input("timeout_seconds"), "180");
        assert_eq!(panel.input("maximum_tool_rounds"), "4");
        assert_eq!(panel.input("allowed_safety_tier"), "full_actuation");
        assert_eq!(
            panel
                .root
                .drop_down(&mut cx, ids!(robotics_agent_safety_tier))
                .selected_item(),
            2
        );
        let revised = match panel.save(&s).unwrap() {
            RoboticsIntent::SaveAgent(a) => a,
            _ => unreachable!(),
        };
        assert_eq!(revised.meta.reference.version, 2);
        assert_eq!(revised.parameters["timeout_sim_s"], 90);
        assert_eq!(revised.parameters["retained_custom_setting"], "unchanged");
        assert_eq!(
            s.resources.agents[&saved.meta.reference.key()].parameters,
            saved.parameters
        );
        let pick = panel
            .root
            .drop_down(&mut cx, ids!(robotics_agent_safety_tier));
        let actions =
            cx.capture_actions(|cx| cx.widget_action(pick.widget_uid(), DropDownAction::Select(0)));
        assert!(panel.assembly_handle_actions(&mut cx, &actions));
        assert_eq!(panel.input("allowed_safety_tier"), "observe");
        let reason = panel
            .assembly_job_reason(&s, JobOperation::TestAgent)
            .unwrap();
        assert!(
            reason.contains("Save a new version") || reason.contains("保存新版本"),
            "{reason}"
        );
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }
    #[test]
    fn agent_limits_reject_invalid_ranges_types_and_tiers_before_saving() {
        let (mut cx, mut panel, s) = setup(Section::Agent);
        panel.set_field(&mut cx, "id", "invalid-agent");
        panel.set_field(&mut cx, "name", "Invalid Agent");
        panel.set_field(&mut cx, "llm_model", "local-model");
        for (key, invalid) in [
            ("timeout_seconds", "0"),
            ("timeout_seconds", "3601"),
            ("timeout_seconds", "NaN"),
            ("maximum_tool_rounds", "0"),
            ("maximum_tool_rounds", "17"),
            ("maximum_tool_rounds", "1.5"),
            ("maximum_tool_rounds", "true"),
            ("allowed_safety_tier", "arbitrary-tier"),
        ] {
            panel.set_field(&mut cx, "timeout_seconds", 120);
            panel.set_field(&mut cx, "maximum_tool_rounds", 8);
            panel.set_field(&mut cx, "allowed_safety_tier", "safe_motion");
            panel.set_field(&mut cx, key, invalid);
            assert!(panel.save(&s).is_err(), "{key}={invalid}");
            assert!(panel
                .assembly_job_reason(&s, JobOperation::ValidateAgent)
                .is_some());
        }
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }
    #[test]
    fn task_presets_remain_reachable_in_more_without_duplicate_actions() {
        let (mut cx, mut panel, s) = setup(Section::Task);
        for lab in [Lab::Assembly, Lab::Training] {
            panel.lab = lab;
            panel.build(&mut cx, &s);
            assert!(!panel
                .root
                .widget(&cx, ids!(robotics_more_toggle))
                .is_empty());
            assert!(!panel.root.widget(&cx, ids!(robotics_more)).visible());
            assert!(!panel
                .root
                .widget(&cx, ids!(robotics_field_row_id))
                .is_empty());
            let group = panel.root.widget(&cx, ids!(robotics_task_examples));
            assert_eq!(group.borrow::<View>().unwrap().children.len(), 6);
            assert_eq!(
                panel
                    .actions
                    .iter()
                    .filter(|a| matches!(a.command, Command::Example(_)))
                    .count(),
                3
            );
            assert!(!panel
                .root
                .button(&mut cx, ids!(robotics_load_scene))
                .is_empty());
        }
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }
    #[test]
    fn viewport_load_scene_routes_exact_reference_and_refuses_missing_or_unadapted_scene() {
        use dorobot_studio_core::api::{
            mock::MockBackend, EvalState, HardwareState, LibraryState, PlaybackState, RecordState,
            Screen,
        };
        struct Recorder {
            inner: MockBackend,
            state: RoboticsSnapshot,
            intents: Vec<Intent>,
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
        let (mut cx, mut panel, mut s) = setup(Section::Models);
        s.loaded_skills.clear();
        for lab in [Lab::Training, Lab::Assembly] {
            panel.lab = lab;
            panel.build(&mut cx, &s);
            assert!(panel.job_reason(&s, JobOperation::LoadScene).is_none());
            let mut backend = Recorder {
                inner: MockBackend::new(),
                state: s.clone(),
                intents: vec![],
            };
            let button = panel.root.button(&mut cx, ids!(robotics_load_scene));
            let actions = cx.capture_actions(|cx| {
                cx.widget_action(
                    button.widget_uid(),
                    ButtonAction::Clicked(KeyModifiers::default()),
                )
            });
            assert!(panel.handle_actions(&mut cx, &actions, &mut backend));
            assert!(
                matches!(backend.intents.as_slice(),[Intent::Robotics(RoboticsIntent::SubmitJob(request))] if request.operation==JobOperation::LoadScene&&request.scene==Some(reference("scene-a"))&&request.robot_id.as_deref()==Some("body-a"))
            );
            backend.intents.clear();
            backend
                .state
                .resources
                .scenes
                .get_mut("scene-a@1")
                .unwrap()
                .contract
                .robot_profile = "imported:fixture".into();
            assert!(panel
                .job_reason(&backend.state, JobOperation::LoadScene)
                .is_some());
            panel.handle_actions(&mut cx, &actions, &mut backend);
            assert!(backend.intents.is_empty());
            panel.selections.remove(&Kind::Scene);
            assert!(panel.job_reason(&s, JobOperation::LoadScene).is_some());
            panel.selections.insert(Kind::Scene, reference("scene-a"));
        }
        cx.with_vm(|vm| {
            let errors = vm.take_errors();
            assert!(errors.is_empty(), "{errors:?}");
        });
    }

    #[test]
    fn sequential_scope_rejects_branches_retries_and_invalid_timeouts_but_keeps_navigation_stubs() {
        let steps = [step("skill-a")];
        assert!(sequence_valid(&steps, &sequential_parameters(30.)).is_ok());
        for config in [
            json!({"retry_limit":1}),
            json!({"branches":[]}),
            json!({"cancel_propagates":false}),
            json!({"timeout_sim_s":0}),
            json!({"bindings":[{}]}),
        ] {
            assert!(sequence_valid(&steps, &config).is_err());
        }
        let mut stub = step("skill-a");
        stub.simulation_stub = true;
        assert!(sequence_valid(&[stub], &sequential_parameters(30.)).is_ok());
    }

    #[test]
    fn sequence_editor_preserves_order_arguments_and_rejects_unapplied_edits() {
        let (mut cx, mut panel, s) = setup(Section::Orchestration);
        panel.set_field(&mut cx, "id", "ordered");
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel.set_field(&mut cx, "assembly_arguments_0", "{\"offset\":1}");
        assert!(panel.save(&s).unwrap_err().contains("尚未应用"));
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Move(1, -1))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        let steps: Vec<OrchestrationStep> = panel.parse("steps").unwrap();
        assert_eq!(steps[0].arguments, json!({}));
        assert_eq!(steps[1].arguments, json!({"offset":1}));
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Remove(0))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel.set_field(&mut cx, "sequence_timeout", "42");
        let RoboticsIntent::SaveOrchestration(document) = panel.save(&s).unwrap() else {
            panic!()
        };
        assert_eq!(document.steps.len(), 1);
        assert_eq!(document.steps[0].arguments, json!({"offset":1}));
        assert_eq!(document.parameters["timeout_sim_s"], 42.);
        assert_eq!(document.parameters["retry_limit"], 0);
        assert_eq!(
            panel.request(JobOperation::RunOrchestration).parameters,
            document.parameters
        );
        panel.set_field(&mut cx, "sequence_timeout", "NaN");
        assert!(panel.save(&s).is_err());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn enable_load_and_catalog_selection_do_not_run_a_skill() {
        let (mut cx, mut panel, mut s) = setup(Section::Orchestration);
        s.loaded_skills.clear();
        assert!(panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .is_err());
        assert!(s.jobs.is_empty());
        assert!(s.resources.skill_is_enabled(&reference("skill-a")));
        assert!(panel
            .assembly_action(
                &mut cx,
                &fixture(),
                AssemblyAction::Append(reference("skill-b"))
            )
            .is_err());
    }

    #[test]
    fn navigation_stub_stays_explicit_and_can_be_replaced_by_the_same_skill() {
        let (mut cx, mut panel, mut s) = setup(Section::Orchestration);
        panel.set_field(&mut cx, "id", "logical-navigation");
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::ToggleStub(0))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        s.loaded_skills.clear();
        s.resources.skill_activation.insert("skill-a".into(), false);
        panel.selections.remove(&Kind::Scene);
        panel.selections.remove(&Kind::Device);
        let RoboticsIntent::SaveOrchestration(document) = panel.save(&s).unwrap() else {
            panic!()
        };
        assert!(document.steps[0].simulation_stub);
        assert_eq!(document.steps[0].skill, reference("skill-a"));
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::ToggleStub(0))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        assert!(panel.save(&s).is_err());
        assert!(s.jobs.is_empty());
    }

    #[test]
    fn readiness_changes_keep_unapplied_argument_text_for_correction() {
        let (mut cx, mut panel, mut s) = setup(Section::Orchestration);
        panel
            .assembly_action(&mut cx, &s, AssemblyAction::Append(reference("skill-a")))
            .unwrap();
        panel.assembly_sync(&mut cx, &s);
        panel.set_field(&mut cx, "assembly_arguments_0", "{broken draft");
        s.loaded_skills.clear();
        panel.assembly_sync(&mut cx, &s);
        assert_eq!(panel.input("assembly_arguments_0"), "{broken draft");
        assert!(panel
            .assembly_action(&mut cx, &s, AssemblyAction::Remove(0))
            .is_err());
        assert_eq!(
            panel
                .parse::<Vec<OrchestrationStep>>("steps")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn unavailable_selected_agent_tools_can_be_removed_without_editing_protocol_json() {
        let (mut cx, mut panel, mut s) = setup(Section::Agent);
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-a"), reference("missing")]).unwrap(),
        );
        s.loaded_skills.clear();
        panel.assembly_sync(&mut cx, &s);
        assert_eq!(
            panel
                .actions
                .iter()
                .filter(|action| matches!(
                    action.command,
                    Command::Assembly(AssemblyAction::RemoveAgentTool(_))
                ))
                .count(),
            2
        );
        panel
            .assembly_action(
                &mut cx,
                &s,
                AssemblyAction::RemoveAgentTool(reference("missing")),
            )
            .unwrap();
        panel
            .assembly_action(
                &mut cx,
                &s,
                AssemblyAction::RemoveAgentTool(reference("skill-a")),
            )
            .unwrap();
        assert!(panel.parse::<Vec<ResourceRef>>("tools").unwrap().is_empty());
        assert!(s.jobs.is_empty());
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    #[test]
    fn agent_choices_and_saved_configuration_keep_exact_scene_and_user_endpoint() {
        let (mut cx, panel, mut s) = setup(Section::Agent);
        assert!(rules_valid(&panel.json("rules").unwrap()));
        panel.set_field(&mut cx, "id", "agent-user");
        panel.set_field(&mut cx, "endpoint", "https://llm.example.invalid/v1");
        panel.set_field(&mut cx, "credential_env", "USER_LLM_KEY");
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-a")]).unwrap(),
        );
        let RoboticsIntent::SaveAgent(document) = panel.save(&s).unwrap() else {
            panic!()
        };
        assert_eq!(document.endpoint, "https://llm.example.invalid/v1");
        assert_eq!(document.parameters["api_key_env"], "USER_LLM_KEY");
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-b")]).unwrap(),
        );
        assert!(panel.save(&s).is_err());
        panel.set_field(
            &mut cx,
            "tools",
            serde_json::to_string(&vec![reference("skill-a")]).unwrap(),
        );
        s.resources.skill_activation.insert("skill-a".into(), false);
        assert!(panel.save(&s).is_err());
        let tasks = RoboticsPanel::assembly_records(
            Lab::Assembly,
            Section::Agent,
            &panel.selections,
            Kind::Task,
            &s,
            Kind::Task.records(&s),
        );
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].reference, reference("task-a"));
    }

    #[test]
    fn reports_never_promote_ack_exit_cancel_or_failure_to_measured_success() {
        let (_, panel, _) = setup(Section::Agent);
        let mut job = JobRecord {
            id: "job".into(),
            generation: 1,
            request: panel.request(JobOperation::TestAgent),
            phase: JobPhase::Running,
            progress: None,
            message: "accepted".into(),
            log_path: None,
            success: None,
            evidence: json!({}),
        };
        assert!(outcome(&job, true).contains("no completion"));
        job.phase = JobPhase::Completed;
        assert!(outcome(&job, true).contains("unassessed"));
        job.success = Some(false);
        assert_eq!(outcome(&job, true), "Measured task not met");
        job.phase = JobPhase::Cancelling;
        assert!(outcome(&job, true).contains("awaiting confirmation"));
        job.phase = JobPhase::Failed;
        job.success = Some(true);
        assert_eq!(outcome(&job, true), "Execution failed");
    }

    #[test]
    fn bilingual_and_both_themes_build_sequence_without_a_window_or_script_errors() {
        let (mut cx, mut panel, s) = setup(Section::Orchestration);
        for en in [false, true] {
            panel.en = en;
            for section in [Section::Skill, Section::Agent, Section::Orchestration] {
                panel.section = section;
                panel.build(&mut cx, &s);
                panel.assembly_sync(&mut cx, &s);
                panel.sync_tools(&mut cx, &s);
                for light in [true, false] {
                    style::apply_theme(&mut cx, &panel.root, light);
                }
                cx.with_vm(|vm| assert!(vm.take_errors().is_empty(), "{section:?}, en={en}"));
            }
        }
    }
}

fn measured_rules() -> Value {
    json!({"all":[{"source":"task_observation","path":"assessment.success","operator":"eq","value":true}]})
}

fn sequential_parameters(timeout: f64) -> Value {
    json!({"bindings":[],"retry_limit":0,"timeout_sim_s":timeout,"cancel_propagates":true})
}

fn rules_valid(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.len() == 1 {
        for name in ["all", "any"] {
            if let Some(children) = value.get(name).and_then(Value::as_array) {
                return !children.is_empty() && children.iter().all(rules_valid);
            }
        }
    }
    object.len() == 4
        && value["source"] == "task_observation"
        && value["path"] == "assessment.success"
        && value["operator"] == "eq"
        && value["value"] == true
}

/// Exact resource references matter even for two bodies with identical contracts.
fn skill_in_scene(
    s: &RoboticsSnapshot,
    skill: &SkillInstance,
    scene: &ResourceRef,
    device: &ResourceRef,
) -> bool {
    let Some(scene_definition) = s.resources.scenes.get(&scene.key()) else {
        return false;
    };
    let Some(body) = s.resources.devices.get(&device.key()) else {
        return false;
    };
    let Some(definition) = s.resources.skill_definitions.get(&skill.definition.key()) else {
        return false;
    };
    let Some(task) = s.resources.tasks.get(&definition.task.key()) else {
        return false;
    };
    scene_definition.principal_device == *device
        && skill.device == *device
        && task.scene == *scene
        && [&body.contract, &task.contract, &definition.contract]
            .iter()
            .all(|contract| {
                scene_definition
                    .contract
                    .incompatibilities(contract)
                    .is_empty()
            })
        && skill.model.as_ref().is_none_or(|reference| {
            s.resources
                .models
                .get(&reference.key())
                .is_some_and(|model| {
                    scene_definition
                        .contract
                        .incompatibilities(&model.contract)
                        .is_empty()
                })
        })
}

fn sequence_valid(steps: &[OrchestrationStep], parameters: &Value) -> Result<(), &'static str> {
    if steps.is_empty() {
        return Err("请至少添加一个能力步骤。 / Add at least one skill step.");
    }
    if steps.iter().any(|step| !step.arguments.is_object()) {
        return Err("顺序步骤参数须为对象。 / Sequential step arguments must be objects.");
    }
    let Some(object) = parameters.as_object() else {
        return Err("编排配置必须为对象。 / Sequence settings must be an object.");
    };
    if object.keys().any(|key| {
        ![
            "bindings",
            "retry_limit",
            "timeout_sim_s",
            "cancel_propagates",
        ]
        .contains(&key.as_str())
    }) || parameters.get("retry_limit").is_some_and(|v| v != 0)
        || parameters
            .get("cancel_propagates")
            .is_some_and(|v| v != true)
        || parameters
            .get("bindings")
            .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
    {
        return Err("当前仅支持顺序执行、失败停止和取消；不支持分支、连线或重试。 / Only sequential execution, stop on failure and cancellation are supported.");
    }
    let timeout = parameters
        .get("timeout_sim_s")
        .and_then(Value::as_f64)
        .unwrap_or(30.);
    if !timeout.is_finite() || !(0. < timeout && timeout <= 3600.) {
        return Err(
            "模拟超时须大于 0 且不超过 3600 秒。 / Simulation timeout must be in (0, 3600].",
        );
    }
    Ok(())
}

fn move_step(steps: &mut [OrchestrationStep], index: usize, delta: i32) -> bool {
    let target = index as i64 + delta as i64;
    if index >= steps.len() || target < 0 || target >= steps.len() as i64 {
        return false;
    }
    steps.swap(index, target as usize);
    true
}

pub(super) fn outcome(job: &JobRecord, en: bool) -> &'static str {
    match job.phase {
        JobPhase::Failed | JobPhase::Unavailable => {
            if en {
                "Execution failed"
            } else {
                "执行失败"
            }
        }
        JobPhase::Cancelled => {
            if en {
                "Cancelled"
            } else {
                "已取消"
            }
        }
        JobPhase::Cancelling => {
            if en {
                "Cancellation requested; awaiting confirmation"
            } else {
                "已请求取消，等待确认"
            }
        }
        JobPhase::Completed => match job.success {
            Some(true) => {
                if en {
                    "Measured success"
                } else {
                    "实测成功"
                }
            }
            Some(false) => {
                if en {
                    "Measured task not met"
                } else {
                    "实测未达标"
                }
            }
            None => {
                if en {
                    "Finished; business outcome unassessed"
                } else {
                    "作业结束，业务结果未评估"
                }
            }
        },
        _ => {
            if en {
                "Accepted / executing; no completion yet"
            } else {
                "已受理 / 执行中，尚未完成"
            }
        }
    }
}

impl RoboticsPanel {
    fn agent_tier_labels(&self) -> Vec<String> {
        [
            self.tr("仅观察", "Observe only"),
            self.tr("安全动作", "Safe motion"),
            self.tr("完整动作（含抓取）", "Full actuation (including grasp)"),
            self.tr("紧急覆盖", "Emergency override"),
        ]
        .into_iter()
        .map(String::from)
        .collect()
    }
    fn sync_agent_tier(&self, cx: &mut Cx) {
        let pick = self.root.drop_down(cx, ids!(robotics_agent_safety_tier));
        if pick.is_empty() {
            return;
        }
        let mut labels = self.agent_tier_labels();
        let value = self.input("allowed_safety_tier");
        let index = AGENT_TIERS
            .iter()
            .position(|v| *v == value)
            .unwrap_or_else(|| {
                labels.push(
                    self.tr(
                        "无效保存值，请重新选择",
                        "Invalid saved value; choose a tier",
                    )
                    .into(),
                );
                4
            });
        pick.set_labels(cx, labels);
        pick.set_selected_item(cx, index);
    }
    fn assembly_agent_limits(&self) -> Result<Value, String> {
        let timeout = self.input("timeout_seconds").parse::<f64>().map_err(|_| {
            self.tr(
                "Agent墙钟超时须为数值。",
                "Agent wall timeout must be numeric.",
            )
            .to_string()
        })?;
        let rounds = self
            .input("maximum_tool_rounds")
            .parse::<u64>()
            .map_err(|_| {
                self.tr(
                    "工具轮数须为1–16的整数。",
                    "Maximum tool rounds must be an integer in 1–16.",
                )
                .to_string()
            })?;
        agent_limits(timeout, rounds, &self.input("allowed_safety_tier")).map_err(|message| {
            message
                .split_once(" / ")
                .map(|(en, zh)| self.tr(zh, en).to_string())
                .unwrap_or(message)
        })
    }
    pub(super) fn assembly_agent_parameters(
        &self,
        s: &RoboticsSnapshot,
        base: Value,
    ) -> Result<Value, String> {
        if self.lab != Lab::Assembly {
            return Ok(base);
        }
        let limits = self.assembly_agent_limits()?;
        let mut parameters = self
            .selected(Kind::Agent)
            .and_then(|r| s.resources.agents.get(&r.key()))
            .and_then(|a| a.parameters.as_object())
            .cloned()
            .unwrap_or_default();
        parameters.extend(
            base.as_object()
                .ok_or("Agent parameters must be an object")?
                .clone(),
        );
        parameters.extend(limits.as_object().unwrap().clone());
        Ok(Value::Object(parameters))
    }
    pub(super) fn assembly_handle_actions(&mut self, cx: &mut Cx, actions: &Actions) -> bool {
        if self.lab == Lab::Assembly && self.section == Section::Agent {
            if let Some(index) = self
                .root
                .drop_down(cx, ids!(robotics_agent_safety_tier))
                .selected(actions)
            {
                if let Some(tier) = AGENT_TIERS.get(index) {
                    self.set_field(cx, "allowed_safety_tier", tier);
                    self.notice=self.tr("动作授权草稿已修改；保存新版本后再校验执行。","Action authorization draft changed. Save a new version before validation and execution.").into();
                }
                return true;
            }
        }
        false
    }
    fn assembly_label(cx: &mut Cx, parent: &WidgetRef, id: &str, text: &str, caption: bool) {
        let widget = cx.with_vm(|vm| {
            let value = if caption {
                script_eval!(vm, {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Caption{width:Fill max_lines:12}})
            } else {
                script_eval!(vm, {use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Body{width:Fill max_lines:12}})
            };
            WidgetRef::script_from_value(vm, value)
        });
        widget.set_text(cx, text);
        Self::append(cx, parent, id, widget);
    }
    pub(super) fn assembly_fields(&self, fields: &mut Vec<Field>) {
        if self.lab != Lab::Assembly {
            return;
        }
        let draft = self.drafts.get(&self.section);
        if self.section == Section::Agent {
            for (key, zh, en, default) in [
                (
                    "timeout_seconds",
                    "Agent墙钟超时（1–3600秒）",
                    "Agent wall timeout (1–3600 seconds)",
                    "120",
                ),
                (
                    "maximum_tool_rounds",
                    "最多工具轮数（1–16）",
                    "Maximum tool rounds (1–16)",
                    "8",
                ),
                (
                    "allowed_safety_tier",
                    "动作授权等级",
                    "Allowed action safety tier",
                    "safe_motion",
                ),
            ] {
                fields.push(field(
                    key,
                    zh,
                    en,
                    draft
                        .and_then(|d| d.get(key))
                        .map(String::as_str)
                        .unwrap_or(default),
                ));
            }
        }
        for field in fields.iter_mut() {
            match (self.section, field.key) {
                (Section::Skill, "arguments") if draft.is_none() => field.initial = "{}".into(),
                (Section::Agent, "rules") if draft.is_none() => {
                    field.initial = serde_json::to_string_pretty(&measured_rules()).unwrap()
                }
                (Section::Agent, "instruction") => {
                    field.zh = "自然语言测试指令";
                    field.en = "Natural-language test instruction";
                }
                (Section::Agent, "endpoint") => {
                    field.zh = "本地 LLM endpoint（兼容 OpenAI，如 http://127.0.0.1:端口/v1）";
                    field.en =
                        "Local LLM endpoint (OpenAI compatible, e.g. http://127.0.0.1:port/v1)";
                }
                (Section::Orchestration, "bindings") => {
                    field.zh = "顺序执行配置";
                    field.en = "Sequential execution settings";
                    if draft.is_none() {
                        field.initial = serde_json::to_string(&sequential_parameters(30.)).unwrap()
                    }
                }
                _ => {}
            }
        }
        if self.section == Section::Orchestration {
            fields.push(field(
                "sequence_timeout",
                "总超时（模拟秒）",
                "Total timeout (simulation seconds)",
                draft
                    .and_then(|v| v.get("sequence_timeout"))
                    .cloned()
                    .unwrap_or_else(|| "30".into()),
            ));
        }
    }

    pub(super) fn assembly_hidden_field(&self, key: &str) -> bool {
        self.lab == Lab::Assembly
            && match self.section {
                Section::Agent => matches!(key, "tools" | "arguments" | "allowed_safety_tier"),
                Section::Orchestration => matches!(key, "steps" | "bindings"),
                _ => false,
            }
    }

    pub(super) fn assembly_build(&mut self, cx: &mut Cx, parent: &WidgetRef) {
        if self.lab != Lab::Assembly {
            return;
        }
        Self::assembly_label(cx, parent, "robotics_assembly_status", "", true);
        if self.section == Section::Agent {
            Self::label(
                cx,
                parent,
                "robotics_agent_tier_label",
                self.tr("本次允许的最高动作等级", "Highest permitted action tier"),
                false,
            );
            let picker=cx.with_vm(|vm|{let value=script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Pick{width:Fill}});WidgetRef::script_from_value(vm,value)});
            picker
                .as_drop_down()
                .set_labels(cx, self.agent_tier_labels());
            picker.as_drop_down().set_selected_item(
                cx,
                AGENT_TIERS
                    .iter()
                    .position(|v| *v == self.input("allowed_safety_tier"))
                    .unwrap_or(1),
            );
            Self::append(cx, parent, "robotics_agent_safety_tier", picker);
            Self::label(cx,parent,"robotics_agent_tier_notice",self.tr("等级只授权本次已选工具；不改变工具自身等级或运行端门禁。抓取可明确选择完整动作授权。","This authorizes only selected tools; tool tiers and runtime gates remain unchanged. Grasping can explicitly request full actuation."),true);
            let view = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down spacing:6}});
                WidgetRef::script_from_value(vm, value)
            });
            Self::append(cx, parent, "robotics_assembly_unavailable_tools", view);
        }
        if self.section == Section::Orchestration {
            Self::assembly_label(cx, parent, "robotics_assembly_sequence_help", self.tr(
                "按顺序添加当前场景机器人的已就绪能力。每步可改参数或切换逻辑导航占位；占位不执行能力，也不证明到位。任一步失败即停止，取消需运行端确认。",
                "Append ready skills for this scene's robot. Edit arguments or mark a logical navigation stub; stubs execute no skill and never prove arrival. Failure stops the sequence; cancellation needs runtime confirmation."), true);
            let view = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* View{width:Fill height:Fit flow:Down spacing:6}});
                WidgetRef::script_from_value(vm, value)
            });
            Self::append(cx, parent, "robotics_assembly_sequence", view);
        }
        Self::assembly_label(cx, parent, "robotics_assembly_report", "", true);
    }

    pub(super) fn assembly_tool_eligible(
        &self,
        s: &RoboticsSnapshot,
        skill: &SkillInstance,
    ) -> bool {
        if self.lab != Lab::Assembly {
            return true;
        }
        self.selected(Kind::Scene)
            .zip(self.selected(Kind::Device))
            .is_some_and(|(scene, device)| skill_in_scene(s, skill, &scene, &device))
    }

    pub(super) fn assembly_records(
        lab: Lab,
        section: Section,
        selections: &BTreeMap<Kind, ResourceRef>,
        kind: Kind,
        s: &RoboticsSnapshot,
        records: Vec<ResourceMeta>,
    ) -> Vec<ResourceMeta> {
        if lab != Lab::Assembly
            || !matches!(
                section,
                Section::Skill | Section::Agent | Section::Orchestration
            )
        {
            return records;
        }
        records
            .into_iter()
            .filter(|record| match kind {
                Kind::Task => s
                    .resources
                    .tasks
                    .get(&record.reference.key())
                    .is_some_and(|task| selections.get(&Kind::Scene) == Some(&task.scene)),
                Kind::Device => selections
                    .get(&Kind::Scene)
                    .and_then(|r| s.resources.scenes.get(&r.key()))
                    .is_some_and(|scene| scene.principal_device == record.reference),
                _ => true,
            })
            .collect()
    }

    fn assembly_context(&self, s: &RoboticsSnapshot) -> Result<(ResourceRef, ResourceRef), String> {
        let scene = self.required(Kind::Scene)?;
        let device = self.required(Kind::Device)?;
        let definition = s
            .resources
            .scenes
            .get(&scene.key())
            .ok_or("Missing scene")?;
        if definition.principal_device != device {
            return Err(self
                .tr(
                    "请使用场景的唯一主机器人。",
                    "Select the scene's single principal robot.",
                )
                .into());
        }
        Ok((scene, device))
    }

    /// Called for saved definitions and job submission, not for browsing the library.
    pub(super) fn assembly_check(&self, s: &RoboticsSnapshot) -> Result<(), String> {
        if self.lab != Lab::Assembly
            || !matches!(
                self.section,
                Section::Skill | Section::Agent | Section::Orchestration
            )
        {
            return Ok(());
        }
        if self.section == Section::Agent {
            self.assembly_agent_limits()?;
        }
        let references: Vec<ResourceRef> = match self.section {
            Section::Agent => self.parse("tools")?,
            Section::Orchestration => {
                let steps: Vec<OrchestrationStep> = self.parse("steps")?;
                for (index, step) in steps.iter().enumerate() {
                    if let Some(editor) = self.fields.get(&format!("assembly_arguments_{index}")) {
                        let edited: Value = serde_json::from_str(&editor.text())
                            .map_err(|e| format!("Step {}: {e}", index + 1))?;
                        if edited != step.arguments {
                            return Err(self.tr("步骤参数尚未应用，请先应用参数再保存或执行。", "Step arguments have unapplied edits. Apply them before saving or executing.").into());
                        }
                    }
                }
                sequence_valid(&steps, &self.assembly_sequence_parameters()?)
                    .map_err(str::to_owned)?;
                steps
                    .into_iter()
                    .filter(|step| !step.simulation_stub)
                    .map(|step| step.skill)
                    .collect()
            }
            _ => Vec::new(),
        };
        if references.is_empty() && self.section == Section::Orchestration {
            return Ok(());
        }
        let (scene, device) = self.assembly_context(s)?;
        if matches!(self.section, Section::Skill | Section::Agent) {
            let task = self.required(Kind::Task)?;
            if s.resources
                .tasks
                .get(&task.key())
                .is_none_or(|task| task.scene != scene)
            {
                return Err(self
                    .tr(
                        "任务必须属于当前场景。",
                        "The task must belong to the selected scene.",
                    )
                    .into());
            }
        }
        for reference in references {
            let skill = s
                .resources
                .skill_instances
                .get(&reference.key())
                .ok_or_else(|| format!("Missing skill {}", reference.key()))?;
            if !skill_in_scene(s, skill, &scene, &device) {
                return Err(format!(
                    "{} {}",
                    self.tr(
                        "能力不属于当前场景的主机器人：",
                        "Skill does not belong to the selected scene's principal robot:"
                    ),
                    reference.key()
                ));
            }
            if !s.resources.skill_is_enabled(&reference) {
                return Err(format!(
                    "{} {}",
                    self.tr("能力已停用或移除：", "Skill is disabled or removed:"),
                    reference.key()
                ));
            }
        }
        Ok(())
    }

    pub(super) fn assembly_sequence_parameters(&self) -> Result<Value, String> {
        let mut parameters = self.json("bindings")?;
        if self.lab != Lab::Assembly {
            return Ok(parameters);
        }
        let timeout = self.input("sequence_timeout").parse::<f64>().map_err(|_| {
            self.tr("模拟超时须为数字。", "Simulation timeout must be numeric.")
                .to_owned()
        })?;
        if !timeout.is_finite() || !(0. < timeout && timeout <= 3600.) {
            return Err(self
                .tr(
                    "模拟超时须大于 0 且不超过 3600 秒。",
                    "Simulation timeout must be in (0, 3600].",
                )
                .into());
        }
        if parameters.is_object() && parameters["timeout_sim_s"].as_f64() != Some(timeout) {
            parameters["timeout_sim_s"] = json!(timeout);
        }
        Ok(parameters)
    }

    pub(super) fn assembly_inspect(&mut self, cx: &mut Cx, record: &Value) {
        if self.lab == Lab::Assembly && self.section == Section::Agent {
            let p = &record["parameters"];
            self.set_field(
                cx,
                "timeout_seconds",
                p.get("timeout_seconds").cloned().unwrap_or(json!(120)),
            );
            self.set_field(
                cx,
                "maximum_tool_rounds",
                p.get("maximum_tool_rounds").cloned().unwrap_or(json!(8)),
            );
            self.set_field(
                cx,
                "allowed_safety_tier",
                p.get("allowed_safety_tier")
                    .and_then(Value::as_str)
                    .unwrap_or("safe_motion"),
            );
            self.sync_agent_tier(cx);
        }
        if self.lab == Lab::Assembly && self.section == Section::Orchestration {
            self.set_field(
                cx,
                "sequence_timeout",
                record["parameters"]["timeout_sim_s"]
                    .as_f64()
                    .unwrap_or(30.),
            );
            self.scene_signature.clear();
        }
    }

    pub(super) fn assembly_job_reason(
        &self,
        s: &RoboticsSnapshot,
        operation: JobOperation,
    ) -> Option<String> {
        if self.lab != Lab::Assembly
            || !matches!(
                operation,
                JobOperation::ValidateAgent
                    | JobOperation::TestAgent
                    | JobOperation::ValidateOrchestration
                    | JobOperation::RunOrchestration
            )
        {
            return None;
        }
        if let Err(reason) = self.assembly_check(s) {
            return Some(reason);
        }
        if self.section == Section::Agent {
            if let Some(saved) = self
                .selected(Kind::Agent)
                .and_then(|r| s.resources.agents.get(&r.key()))
            {
                let p = &saved.parameters;
                let frozen = agent_limits(
                    p.get("timeout_seconds")
                        .and_then(Value::as_f64)
                        .unwrap_or(120.),
                    p.get("maximum_tool_rounds")
                        .and_then(Value::as_u64)
                        .unwrap_or(8),
                    p.get("allowed_safety_tier")
                        .and_then(Value::as_str)
                        .unwrap_or("safe_motion"),
                );
                if self.assembly_agent_limits().ok() != frozen.ok() {
                    return Some(self.tr("Agent预算或动作授权已修改；请保存新版本后再校验和执行。","Agent budget or action authorization changed. Save a new version before validation and execution.").into());
                }
            }
        }
        if operation == JobOperation::TestAgent {
            if !self.json("rules").is_ok_and(|rules| rules_valid(&rules)) {
                return Some(self.tr("完成规则只能组合真实 task_observation.assessment.success == true。", "Completion rules must compose measured task_observation.assessment.success == true.").into());
            }
        }
        None
    }

    fn assembly_button(
        &mut self,
        cx: &mut Cx,
        parent: &WidgetRef,
        id: &str,
        label: &str,
        action: AssemblyAction,
    ) {
        let widget = cx.with_vm(|vm| {
            let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Action{width:Fill}});
            WidgetRef::script_from_value(vm, value)
        });
        widget.set_text(cx, label);
        Self::append(cx, parent, id, widget.clone());
        self.actions.push(Action {
            widget,
            command: Command::Assembly(action),
        });
    }

    pub(super) fn assembly_action(
        &mut self,
        cx: &mut Cx,
        s: &RoboticsSnapshot,
        action: AssemblyAction,
    ) -> Result<(), String> {
        if let AssemblyAction::RemoveAgentTool(reference) = action {
            let mut selected: Vec<ResourceRef> = self.parse("tools")?;
            selected.retain(|tool| tool != &reference);
            self.set_field(cx, "tools", serde_json::to_string(&selected).unwrap());
            self.tool_signature.clear();
            self.scene_signature.clear();
            self.notice = self
                .tr(
                    "工具选集已修改；请保存新版本再校验。",
                    "Tool selection changed. Save a new version before validation.",
                )
                .into();
            return Ok(());
        }
        let mut steps: Vec<OrchestrationStep> = self.parse("steps")?;
        // Retain all edited rows when appending, moving, removing or applying a
        // row. Invalid text leaves the entire draft untouched for correction.
        for (index, step) in steps.iter_mut().enumerate() {
            if self
                .fields
                .contains_key(&format!("assembly_arguments_{index}"))
            {
                let arguments: Value = self.parse(&format!("assembly_arguments_{index}"))?;
                if !arguments.is_object() {
                    return Err("Step arguments must be an object".into());
                }
                step.arguments = arguments;
            }
        }
        match action {
            AssemblyAction::Append(reference) => {
                let skill = s
                    .resources
                    .skill_instances
                    .get(&reference.key())
                    .ok_or("Missing skill")?;
                if !self.assembly_tool_eligible(s, skill)
                    || !s.resources.skill_is_enabled(&reference)
                    || !s.loaded_skills.contains_key(&reference.key())
                {
                    return Err(self
                        .tr(
                            "能力尚未就绪，请检查场景、启用和加载状态。",
                            "Skill is not ready. Check scene, enable and load states.",
                        )
                        .into());
                }
                steps.push(OrchestrationStep {
                    skill: reference,
                    arguments: skill.arguments.clone(),
                    simulation_stub: false,
                });
            }
            AssemblyAction::Move(index, delta) => {
                if !move_step(&mut steps, index, delta) {
                    return Err("Step cannot move outside the sequence".into());
                }
            }
            AssemblyAction::Remove(index) => {
                if index >= steps.len() {
                    return Err("Missing step".into());
                }
                steps.remove(index);
            }
            AssemblyAction::ApplyArguments(index) => {
                let arguments: Value = self.parse(&format!("assembly_arguments_{index}"))?;
                if !arguments.is_object() {
                    return Err("Step arguments must be an object".into());
                }
                steps.get_mut(index).ok_or("Missing step")?.arguments = arguments;
            }
            AssemblyAction::ToggleStub(index) => {
                let step = steps.get_mut(index).ok_or("Missing step")?;
                step.simulation_stub = !step.simulation_stub;
            }
            AssemblyAction::RemoveAgentTool(_) => unreachable!(),
        }
        self.set_field(cx, "steps", serde_json::to_string(&steps).unwrap());
        self.scene_signature.clear();
        self.notice = self
            .tr(
                "步骤草稿已修改；保存新版本后再校验执行。",
                "Step draft changed. Save a new version, then validate before execution.",
            )
            .into();
        Ok(())
    }

    /// Hidden inputs retain the existing frozen-document contract; visible rows edit them.
    pub(super) fn assembly_sync(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        if self.lab != Lab::Assembly {
            return;
        }
        if self.section == Section::Agent {
            self.sync_agent_tier(cx);
        }
        let scene = self.selected(Kind::Scene);
        let device = self.selected(Kind::Device);
        let status = format!(
            "{}: {}\n{}: {}\n{}",
            self.tr("场景", "Scene"),
            scene
                .as_ref()
                .map(ResourceRef::key)
                .unwrap_or_else(|| "—".into()),
            self.tr("唯一主机器人", "Single principal robot"),
            device
                .as_ref()
                .map(ResourceRef::key)
                .unwrap_or_else(|| "—".into()),
            self.tr(
                "启用 ≠ 加载 ≠ 运行；收到指令不等于完成。",
                "Enabled ≠ loaded ≠ running. Accepting an instruction does not prove completion."
            )
        );
        self.root
            .label(cx, ids!(robotics_assembly_status))
            .set_text(cx, &status);
        let report = self
            .selected_job
            .as_ref()
            .and_then(|id| s.jobs.get(id))
            .map(|job| {
                let steps = job.evidence.get("steps").and_then(Value::as_array);
                let trace = job.evidence.get("trace").and_then(Value::as_array);
                let count = steps.or(trace).map_or(0, Vec::len);
                format!(
                    "{}: {}\n{}\n{}: {}",
                    self.tr("所选报告", "Selected report"),
                    outcome(job, self.en),
                    job.message,
                    self.tr("实际返回步骤 / 工具回执数", "Returned step / tool receipts"),
                    count
                )
            })
            .unwrap_or_default();
        self.root
            .label(cx, ids!(robotics_assembly_report))
            .set_text(cx, &report);
        if self.section == Section::Agent {
            self.assembly_sync_unavailable_tools(cx, s);
        }
        if self.section != Section::Orchestration {
            return;
        }
        let steps: Vec<OrchestrationStep> = self.parse("steps").unwrap_or_default();
        let ready: Vec<_> = s
            .resources
            .skill_instances
            .values()
            .filter(|skill| {
                self.assembly_tool_eligible(s, skill)
                    && s.resources.skill_is_enabled(&skill.meta.reference)
                    && s.loaded_skills.contains_key(&skill.meta.reference.key())
            })
            .cloned()
            .collect();
        let signature = format!(
            "{}|{:?}|{}",
            self.input("steps"),
            ready
                .iter()
                .map(|skill| &skill.meta.reference)
                .collect::<Vec<_>>(),
            self.en
        );
        if self.scene_signature == signature {
            return;
        }
        let unchanged_steps = self
            .scene_signature
            .starts_with(&format!("{}|", self.input("steps")));
        let argument_drafts: BTreeMap<usize, String> = if unchanged_steps {
            steps
                .iter()
                .enumerate()
                .filter_map(|(index, _)| {
                    self.fields
                        .get(&format!("assembly_arguments_{index}"))
                        .map(|editor| (index, editor.text()))
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        self.scene_signature = signature;
        self.actions
            .retain(|action| !matches!(action.command, Command::Assembly(_)));
        self.fields
            .retain(|key, _| !key.starts_with("assembly_arguments_"));
        let parent = self.root.widget(cx, ids!(robotics_assembly_sequence));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear()
        }
        for (index, step) in steps.iter().enumerate() {
            let editor = self.column(cx);
            Self::append(
                cx,
                &parent,
                &format!("assembly_step_editor_{index}"),
                editor.clone(),
            );
            let parent = editor;
            let name = s
                .resources
                .skill_instances
                .get(&step.skill.key())
                .map(|skill| skill.meta.name.as_str())
                .unwrap_or("Missing skill");
            let role = if step.simulation_stub {
                self.tr(
                    "逻辑导航桩（未执行能力，未证明到位）",
                    "Logical navigation stub (no skill execution or arrival evidence)",
                )
            } else {
                self.tr("能力调用", "Skill invocation")
            };
            Self::assembly_label(
                cx,
                &parent,
                &format!("assembly_step_{index}"),
                &format!("{}. {} · {}\n{}", index + 1, name, step.skill.key(), role),
                false,
            );
            let arguments = cx.with_vm(|vm| {
                let value = script_eval!(vm,{use mod.prelude.widgets.* use mod.widgets.* mod.widgets.robotics.Input{width:Fill height:72 is_multiline:true}});
                WidgetRef::script_from_value(vm, value)
            });
            arguments.set_text(
                cx,
                &argument_drafts.get(&index).cloned().unwrap_or_else(|| {
                    serde_json::to_string_pretty(&step.arguments).unwrap_or_default()
                }),
            );
            let key = format!("assembly_arguments_{index}");
            Self::append(cx, &parent, &key, arguments.clone());
            self.fields.insert(key, arguments);
            for (suffix, zh, en, action) in [
                (
                    "apply",
                    "应用步骤参数",
                    "Apply step arguments",
                    AssemblyAction::ApplyArguments(index),
                ),
                ("up", "上移", "Move up", AssemblyAction::Move(index, -1)),
                ("down", "下移", "Move down", AssemblyAction::Move(index, 1)),
                (
                    "remove",
                    "移除此步",
                    "Remove step",
                    AssemblyAction::Remove(index),
                ),
                (
                    "stub",
                    if step.simulation_stub {
                        "改为实际能力调用"
                    } else {
                        "改为逻辑导航桩"
                    },
                    if step.simulation_stub {
                        "Use actual skill invocation"
                    } else {
                        "Use logical navigation stub"
                    },
                    AssemblyAction::ToggleStub(index),
                ),
            ] {
                if suffix == "up" && index == 0 || suffix == "down" && index + 1 == steps.len() {
                    continue;
                }
                self.assembly_button(
                    cx,
                    &parent,
                    &format!("assembly_{suffix}_{index}"),
                    self.tr(zh, en),
                    action,
                );
            }
        }
        if steps.is_empty() {
            Self::assembly_label(
                cx,
                &parent,
                "assembly_no_steps",
                self.tr("尚无步骤；从下方添加能力。", "No steps. Add a skill below."),
                true,
            );
        }
        for (index, skill) in ready.iter().enumerate() {
            let label = format!(
                "{} {} · {}",
                self.tr("添加", "Add"),
                skill.meta.name,
                skill.meta.reference.key()
            );
            self.assembly_button(
                cx,
                &parent,
                &format!("assembly_append_{index}"),
                &label,
                AssemblyAction::Append(skill.meta.reference.clone()),
            );
        }
        if ready.is_empty() {
            Self::assembly_label(cx, &parent, "assembly_no_ready", self.tr("当前场景没有已启用且已加载的能力；请先在机器人能力页准备。", "No enabled and loaded skills for this scene. Prepare them in Robot skills first."), true);
        }
        self.theme = None;
    }

    fn assembly_sync_unavailable_tools(&mut self, cx: &mut Cx, s: &RoboticsSnapshot) {
        let selected: Vec<ResourceRef> = self.parse("tools").unwrap_or_default();
        let unavailable: Vec<_> = selected
            .into_iter()
            .filter(|reference| {
                s.resources
                    .skill_instances
                    .get(&reference.key())
                    .is_none_or(|skill| {
                        !self.assembly_tool_eligible(s, skill)
                            || !s.resources.skill_is_enabled(reference)
                            || !s.loaded_skills.contains_key(&reference.key())
                    })
            })
            .collect();
        let signature = format!("{unavailable:?}|{}", self.en);
        if self.scene_signature == signature {
            return;
        }
        self.scene_signature = signature;
        self.actions.retain(|action| {
            !matches!(
                action.command,
                Command::Assembly(AssemblyAction::RemoveAgentTool(_))
            )
        });
        let parent = self
            .root
            .widget(cx, ids!(robotics_assembly_unavailable_tools));
        if let Some(mut view) = parent.borrow_mut::<View>() {
            view.children.clear()
        }
        for (index, reference) in unavailable.into_iter().enumerate() {
            let label = format!(
                "{} {}",
                self.tr("从选集移除不可用工具", "Remove unavailable selected tool"),
                reference.key()
            );
            self.assembly_button(
                cx,
                &parent,
                &format!("assembly_remove_tool_{index}"),
                &label,
                AssemblyAction::RemoveAgentTool(reference),
            );
        }
        self.theme = None;
    }
}

#[cfg(test)]
pub(crate) fn format_sequence_receipt_line(
    receipt: &crate::unified_orchestration::SequenceStepReceipt,
    en: bool,
) -> String {
    let sec = receipt.elapsed_ms as f64 / 1000.0;
    let step_no = receipt.index + 1;
    if receipt.simulation_stub {
        return if en {
            format!(
                "[STUB] #{step_no} {} · {sec:.2}s · Logical stub only (not physical arrival evidence) — {}",
                receipt.label, receipt.message
            )
        } else {
            format!(
                "[模拟桩 STUB] 第{step_no}步 {} · 耗时 {sec:.2}s · 仅逻辑桩 · 不构成物理到位证据 — {}",
                receipt.label, receipt.message
            )
        };
    }
    match receipt.observed_success {
        Some(true) => {
            if en {
                format!(
                    "[✓] #{step_no} {} · {sec:.2}s · Measured pass — {}",
                    receipt.label, receipt.message
                )
            } else {
                format!(
                    "[✓] 第{step_no}步 {} · 耗时 {sec:.2}s · 实测通过 — {}",
                    receipt.label, receipt.message
                )
            }
        }
        Some(false) => {
            if en {
                format!(
                    "[✕] #{step_no} {} · {sec:.2}s · Measured fail — {}",
                    receipt.label, receipt.message
                )
            } else {
                format!(
                    "[✕] 第{step_no}步 {} · 耗时 {sec:.2}s · 实测失败 — {}",
                    receipt.label, receipt.message
                )
            }
        }
        None => {
            if en {
                format!(
                    "[○] #{step_no} {} · {sec:.2}s · Unassessed — {}",
                    receipt.label, receipt.message
                )
            } else {
                format!(
                    "[○] 第{step_no}步 {} · 耗时 {sec:.2}s · 未评估 — {}",
                    receipt.label, receipt.message
                )
            }
        }
    }
}
