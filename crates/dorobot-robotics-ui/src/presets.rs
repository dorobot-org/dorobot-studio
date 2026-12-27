//! Metadata templates only. They allocate no simulation, model or worker.
use dorobot_studio_core::api::robotics::*;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExampleProfile {
    Woodblock,
    Stand,
    Walk,
}
impl ExampleProfile {
    pub fn fixed(self) -> bool {
        self == Self::Woodblock
    }
    pub fn stem(self) -> &'static str {
        match self {
            Self::Woodblock => "g1-woodblock",
            Self::Stand => "g1-stand-rl",
            Self::Walk => "g1-walk-rl",
        }
    }
    pub fn runner(self) -> &'static str {
        match self {
            Self::Woodblock => "g1_fixed_woodblock",
            Self::Stand => "zealot-g1-stand23",
            Self::Walk => "zealot-g1-walk23",
        }
    }
    pub fn command(self) -> [f64; 3] {
        if self == Self::Walk {
            [0.3, 0., 0.]
        } else {
            [0., 0., 0.]
        }
    }
    pub fn device_name(self) -> &'static str {
        match self {
            Self::Woodblock => "G1 fixed base / 固定基座",
            Self::Stand => "G1 standing RL / 站立强化学习",
            Self::Walk => "G1 flat walking RL / 平地行走强化学习",
        }
    }
}
pub(crate) fn measured_completion_rules() -> Value {
    json!({"all":[{"source":"task_observation","path":"assessment.success","operator":"eq","value":true}]})
}
pub(crate) fn device_configuration(profile: ExampleProfile) -> Value {
    if profile.fixed() {
        json!({"template":profile.runner(),"cameras":["head","left_wrist","right_wrist"]})
    } else {
        json!({"template":profile.runner(),"cameras":["head"],"native_ppo":{"runner":profile.runner(),"actor_width":79,"critic_width":90,"action_dimension":12}})
    }
}
pub(crate) fn contract(profile: ExampleProfile) -> RobotContract {
    if profile.fixed() {
        RobotContract {
            robot_profile: "g1-23dof-rev-1-0-dex1-3cam-candidate-v1".into(),
            base_mode: BaseMode::Fixed,
            action_schema: "g1-23.custom-dex1.actions12.v1".into(),
            observation_schema: "g1-23.custom-dex1.state12-rgb3.v1".into(),
            physics_profile: "dimforge.nexus-0.7.0.position-slew.fixed.dt0025".into(),
            sensor_profile: "nexus-balanced-rgbd-v3".into(),
        }
    } else {
        RobotContract {
            robot_profile: profile.runner().into(),
            base_mode: BaseMode::Floating,
            action_schema: format!("{}.residual12.v1", profile.runner()),
            observation_schema: format!("{}.actor79.v1", profile.runner()),
            physics_profile: if profile == ExampleProfile::Stand {
                "zealot.g1-stand23.native-pd.floating.v1"
            } else {
                "zealot.g1-walk23.native-pd.floating.v1"
            }
            .into(),
            sensor_profile: "zealot.head-rgb.v1".into(),
        }
    }
}
/// Explicit single-case example domain, derived from the reviewed pick-place
/// template and fixed G1 profile, independently of any selected model record.
/// Completion values are generated from Core conditions, never a second gate.
fn fixed_woodblock_workflow(conditions: &SuccessConditions) -> Value {
    json!({
        "schema":"dorobot.g1-task-workflow.v1","template_id":"pick-place-left",
        "goal":"Left arm contact pick and place",
        "posture_profile":"g1-23.custom-dex1-inclined-jaw-y.v3",
        "success":{"kind":"pick-place","side":"left","object_id":"block","target_id":"placement-target",
            "min_lift_m":conditions.minimum_lift_mm/1000.,"max_penetration_m":conditions.maximum_penetration_mm/1000.,
            "tolerance_m":conditions.xy_tolerance_mm/1000.,"hold_seconds":conditions.continuous_stable_s,"timeout_seconds":conditions.timeout_sim_s},
        "collection":{"method":"agent","target_episodes":15,"seed":98105,
            "variation":{"object_positions_m":[[0.30,0.14,0.74],[0.30,0.17,0.74],[0.30,0.20,0.74],[0.29,0.23,0.74],[0.28,0.26,0.74]],"position_jitter_m":0.0,"yaw_jitter_rad":0.0}}
    })
}
pub(crate) fn example(
    store: &ResourceStore,
    profile: ExampleProfile,
) -> (DeviceDefinition, SceneDefinition, TaskDefinition) {
    let fixed = profile.fixed();
    let stem = profile.stem();
    let next = |id: String, versions: Vec<&ResourceMeta>| ResourceRef {
        id: id.clone(),
        version: versions
            .iter()
            .filter(|m| m.reference.id == id)
            .map(|m| m.reference.version)
            .max()
            .unwrap_or(0)
            + 1,
    };
    let meta = |reference: ResourceRef, name: &str, description: &str| ResourceMeta {
        reference,
        name: name.into(),
        description: description.into(),
    };
    let device_ref = next(
        format!("{stem}-device"),
        store.devices.values().map(|v| &v.meta).collect(),
    );
    let scene_ref = next(
        format!("{stem}-scene"),
        store.scenes.values().map(|v| &v.meta).collect(),
    );
    let task_ref = next(
        format!("{stem}-task"),
        store.tasks.values().map(|v| &v.meta).collect(),
    );
    let contract = contract(profile);
    let device = DeviceDefinition {
        meta: meta(
            device_ref.clone(),
            profile.device_name(),
            "Template metadata; resources require explicit load.",
        ),
        contract: contract.clone(),
        configuration: device_configuration(profile),
        readiness: "unloaded".into(),
    };
    let scene = SceneDefinition {
        meta: meta(
            scene_ref.clone(),
            if fixed {
                "G1 woodblock bench / 木块工作台"
            } else if profile == ExampleProfile::Stand {
                "G1 standing flat / 站立平地"
            } else {
                "G1 walking flat / 平地行走"
            },
            "Separate fixed/floating scene contract; no composed walk-to-bench claim.",
        ),
        principal_device: device_ref,
        contract: contract.clone(),
        simulator: SimulatorBackend::Mujoco,
        layout: json!({"environment_id":if fixed{"g1-nearbench-blocks"}else{"flat"},"observation_profile_id":if fixed{"nexus-balanced-rgbd-v3"}else{"zealot.head-rgb.v1"},"instances":[]}),
        props: json!({"source":"environment_catalog"}),
        robot_initial_pose: RobotInitialPose::default(),
        builtin_sample: false,
    };
    let conditions = SuccessConditions {
        observables: measured_completion_rules(),
        ..SuccessConditions::default()
    };
    let configuration = if fixed {
        json!({"template_id":"pick-place-left","workflow":fixed_woodblock_workflow(&conditions),"preconditions":{"scene_loaded":true},"model_refs":[],"example_scope":{"kind":"fixed-initial-single-case","generalization":"unverified"}})
    } else {
        json!({"backend":"zealot-nexus","profile":profile.runner(),"command":profile.command(),"iterations":1,"schedule_horizon":500,"seed":231129})
    };
    let task = TaskDefinition {
        meta: meta(
            task_ref,
            if fixed {
                "Fixed woodblock single-case / 固定木块单案例"
            } else if profile == ExampleProfile::Stand {
                "G1 standing / G1 站立"
            } else {
                "G1 flat walking 0.3 m/s / G1 平地行走 0.3 m/s"
            },
            if fixed {
                "Put the woodblock in the target zone. Single-case model scope; generalization remains unknown."
            } else if profile == ExampleProfile::Stand {
                "Standing RL only. No unverified walking or grasping composition."
            } else {
                "Existing walk23 tracking task with visible lateral/heading drift. New Studio training and execution are unverified; no strict-straight, running, hardware or walk-to-bench certification."
            },
        ),
        scene: scene_ref,
        contract,
        call_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        conditions,
        configuration,
    };
    (device, scene, task)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TeleopPreset {
    G1Dex1Sim,
    G1Dex1Real,
}

/// Pure-metadata 25-DoF Unitree G1 + Dex1 presets aligned with `dorobot/configs/robot_profiles/`.
/// Allocates no simulation, subprocess, network connection or listening port.
pub(crate) fn teleop_preset(
    store: &ResourceStore,
    preset: TeleopPreset,
) -> (DeviceDefinition, SceneDefinition, TaskDefinition) {
    let is_real = preset == TeleopPreset::G1Dex1Real;
    let stem = if is_real { "g1-dex1-real" } else { "g1-dex1-sim" };
    let scene_id = if is_real {
        "g1-dex1-tabletop-real-scene"
    } else {
        "g1-dex1-tabletop-sim-scene"
    };
    let task_id = if is_real {
        "g1-dex1-real-pick-task"
    } else {
        "g1-dex1-sample-pick-task"
    };
    let profile_id = if is_real {
        "unitree_g1_23dof_dex1_real"
    } else {
        "unitree_g1_23dof_dex1"
    };
    let next = |id: String, versions: Vec<&ResourceMeta>| ResourceRef {
        id: id.clone(),
        version: versions
            .iter()
            .filter(|m| m.reference.id == id)
            .map(|m| m.reference.version)
            .max()
            .unwrap_or(0)
            + 1,
    };
    let meta = |reference: ResourceRef, name: &str, description: &str| ResourceMeta {
        reference,
        name: name.into(),
        description: description.into(),
    };
    let device_ref = next(
        format!("{stem}-device"),
        store.devices.values().map(|v| &v.meta).collect(),
    );
    let scene_ref = next(
        scene_id.into(),
        store.scenes.values().map(|v| &v.meta).collect(),
    );
    let task_ref = next(
        task_id.into(),
        store.tasks.values().map(|v| &v.meta).collect(),
    );
    let cameras = json!(["head_rgb", "left_wrist_rgb", "right_wrist_rgb"]);
    let contract = RobotContract {
        robot_profile: profile_id.into(),
        base_mode: BaseMode::Fixed,
        action_schema: "dorobot.g1-23dof-dex1.pos25.v1".into(),
        observation_schema: "dorobot.g1-23dof-dex1.qpos25-rgb3.v1".into(),
        physics_profile: if is_real {
            "real.g1-dex1.arm-sdk.v1"
        } else {
            "mujoco.g1-dex1.sim.v1"
        }
        .into(),
        sensor_profile: "dorobot.g1-3cam-rgb.v1".into(),
    };
    let device_cfg = if is_real {
        json!({
            "cameras": cameras,
            "physical_device_id": "g1-01",
            "arp_ws_url": "ws://192.168.123.164:8090/ws",
            "zenoh_endpoint": "tcp/192.168.123.164:7447"
        })
    } else {
        json!({
            "cameras": cameras,
            "physical_device_id": "g1-sim-01"
        })
    };
    let device = DeviceDefinition {
        meta: meta(
            device_ref.clone(),
            if is_real {
                "Unitree G1 23-DoF + Dex1 (Real)"
            } else {
                "Unitree G1 23-DoF + Dex1 (Sim)"
            },
            "Pure metadata preset; requires explicit connection or simulation launch.",
        ),
        contract: contract.clone(),
        configuration: device_cfg,
        readiness: "unloaded".into(),
    };
    let scene = SceneDefinition {
        meta: meta(
            scene_ref.clone(),
            if is_real {
                "G1 Dex1 桌面工作台（实机）"
            } else {
                "G1 Dex1 桌面工作台（仿真）"
            },
            "Standard 25-DoF G1 Dex1 3-camera tabletop scene metadata.",
        ),
        principal_device: device_ref.clone(),
        contract: contract.clone(),
        simulator: SimulatorBackend::Mujoco,
        layout: json!({"environment_id": "g1-dex1-tabletop", "instances": []}),
        props: json!({
            "cameras": ["head_rgb", "left_wrist_rgb", "right_wrist_rgb"],
            "source": "teleop_preset"
        }),
        robot_initial_pose: RobotInitialPose::default(),
        builtin_sample: false,
    };
    let conditions = SuccessConditions {
        observables: measured_completion_rules(),
        ..SuccessConditions::default()
    };
    let task = TaskDefinition {
        meta: meta(
            task_ref,
            if is_real {
                "G1 Dex1 Real Tabletop Task"
            } else {
                "G1 Dex1 Tabletop Starter Task"
            },
            "G1 23-DoF + Dex1 tabletop starter task",
        ),
        scene: scene_ref,
        contract,
        call_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        conditions,
        configuration: json!({
            "dorobot_task_spec": {
                "schema_version": "dorobot.task.spec/v2",
                "lifecycle_state": "draft",
                "provenance_mode": if is_real { "real" } else { "sim" },
                "canonical_profile_id": profile_id,
                "principal_device_ref": device_ref.key(),
                "target_episodes": 20,
                "project": "local",
                "dataflow_template": if is_real { "g1_xr_teleop_record.yml" } else { "g1_sim_vr_collect.yml" },
                "abnormal_ratio": 0.0,
                "initial_state_desc": "G1 23-DoF + Dex1 tabletop starter task",
                "reset_countdown_sec": 3,
                "atomic_steps": [],
                "raw_dataset_roots": [],
                "archived": false,
                "source": {"kind": "local"}
            }
        }),
    };
    (device, scene, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_single_case_example_freezes_physical_domain_and_derives_acceptance_from_core() {
        let (_, _, task) = example(&ResourceStore::default(), ExampleProfile::Woodblock);
        let workflow = &task.configuration["workflow"];
        assert_eq!(workflow["schema"], "dorobot.g1-task-workflow.v1");
        assert_eq!(workflow["template_id"], task.configuration["template_id"]);
        assert_eq!(
            workflow["posture_profile"],
            "g1-23.custom-dex1-inclined-jaw-y.v3"
        );
        assert_eq!(workflow["success"]["kind"], "pick-place");
        assert_eq!(workflow["success"]["side"], "left");
        assert_eq!(workflow["success"]["object_id"], "block");
        assert_eq!(workflow["success"]["target_id"], "placement-target");
        assert_eq!(workflow["collection"]["seed"], 98105);
        assert_eq!(
            workflow["collection"]["variation"]["object_positions_m"],
            json!([
                [0.30, 0.14, 0.74],
                [0.30, 0.17, 0.74],
                [0.30, 0.20, 0.74],
                [0.29, 0.23, 0.74],
                [0.28, 0.26, 0.74]
            ])
        );
        assert_eq!(
            workflow["collection"]["variation"]["position_jitter_m"],
            0.0
        );
        assert_eq!(workflow["collection"]["variation"]["yaw_jitter_rad"], 0.0);
        assert_eq!(task.conditions.timeout_sim_s, 30.);
        assert_eq!(task.conditions.xy_tolerance_mm, 30.);
        assert_eq!(
            workflow["success"]["timeout_seconds"],
            task.conditions.timeout_sim_s
        );
        assert_eq!(
            workflow["success"]["tolerance_m"],
            task.conditions.xy_tolerance_mm / 1000.
        );
        assert!(task.configuration.get("model").is_none());
        assert!(task.configuration.get("diagnostic_episode").is_none());
        let changed = SuccessConditions {
            timeout_sim_s: 44.,
            xy_tolerance_mm: 22.,
            ..task.conditions.clone()
        };
        let derived = fixed_woodblock_workflow(&changed);
        assert_eq!(derived["success"]["timeout_seconds"], 44.);
        assert_eq!(derived["success"]["tolerance_m"], 0.022);
        assert_eq!(derived["collection"], workflow["collection"]);
        assert_eq!(derived["posture_profile"], workflow["posture_profile"]);
        // Exposed only under --nocapture, for independent CPU contract checking.
        println!(
            "STUDIO_FIXED_WOODBLOCK_TASK {}",
            serde_json::to_string(&task).unwrap()
        );
    }
    #[test]
    fn standing_and_walking_bundles_remain_incompatible_even_with_equal_tensor_widths() {
        let store = ResourceStore::default();
        let (stand_device, stand_scene, stand_task) = example(&store, ExampleProfile::Stand);
        let (walk_device, walk_scene, walk_task) = example(&store, ExampleProfile::Walk);
        for (device, scene, task) in [
            (&stand_device, &stand_scene, &stand_task),
            (&walk_device, &walk_scene, &walk_task),
        ] {
            assert_eq!(scene.principal_device, device.meta.reference);
            assert_eq!(task.scene, scene.meta.reference);
            assert!(task.contract.incompatibilities(&device.contract).is_empty());
            assert!(scene
                .contract
                .incompatibilities(&device.contract)
                .is_empty());
            assert_eq!(scene.layout["environment_id"], "flat");
            assert_eq!(device.configuration["cameras"], json!(["head"]));
            assert_eq!(device.configuration["native_ppo"]["actor_width"], 79);
            assert_eq!(device.configuration["native_ppo"]["critic_width"], 90);
            assert_eq!(device.configuration["native_ppo"]["action_dimension"], 12);
            assert_eq!(task.configuration["profile"], device.contract.robot_profile);
            assert_eq!(device.readiness, "unloaded");
        }
        assert_ne!(
            stand_device.meta.reference.id,
            walk_device.meta.reference.id
        );
        assert_ne!(stand_scene.meta.reference.id, walk_scene.meta.reference.id);
        assert_ne!(stand_task.meta.reference.id, walk_task.meta.reference.id);
        assert_eq!(stand_task.configuration["command"], json!([0., 0., 0.]));
        assert_eq!(walk_task.configuration["command"], json!([0.3, 0., 0.]));
        assert_eq!(walk_task.contract.robot_profile, "zealot-g1-walk23");
        assert!(stand_task
            .contract
            .incompatibilities(&walk_task.contract)
            .contains(&"robot_profile".into()));
        assert!(stand_task
            .contract
            .incompatibilities(&walk_task.contract)
            .contains(&"action_schema".into()));
        assert!(stand_task
            .contract
            .incompatibilities(&walk_task.contract)
            .contains(&"observation_schema".into()));
        assert!(stand_task
            .contract
            .incompatibilities(&walk_task.contract)
            .contains(&"physics_profile".into()));
    }
    #[test]
    fn new_walking_revision_pins_each_new_dependency_without_rewriting_previous_versions() {
        let mut store = ResourceStore::default();
        let (mut device, mut scene, mut task) = example(&store, ExampleProfile::Walk);
        device.meta.reference.version = 4;
        scene.meta.reference.version = 7;
        task.meta.reference.version = 2;
        scene.principal_device = device.meta.reference.clone();
        task.scene = scene.meta.reference.clone();
        let previous = serde_json::to_value((&device, &scene, &task)).unwrap();
        store
            .devices
            .insert(device.meta.reference.key(), device.clone());
        store
            .scenes
            .insert(scene.meta.reference.key(), scene.clone());
        store.tasks.insert(task.meta.reference.key(), task.clone());
        let (next_device, next_scene, next_task) = example(&store, ExampleProfile::Walk);
        assert_eq!(next_device.meta.reference.version, 5);
        assert_eq!(next_scene.meta.reference.version, 8);
        assert_eq!(next_task.meta.reference.version, 3);
        assert_eq!(next_scene.principal_device, next_device.meta.reference);
        assert_eq!(next_task.scene, next_scene.meta.reference);
        assert_eq!(
            serde_json::to_value((
                &store.devices[&device.meta.reference.key()],
                &store.scenes[&scene.meta.reference.key()],
                &store.tasks[&task.meta.reference.key()]
            ))
            .unwrap(),
            previous
        );
    }
}
