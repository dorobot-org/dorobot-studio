//! M1 Task Lifecycle specification (`dorobot.task.spec/v1`), state machine, version freezing,
//! atomic step templates, and multi-dimensional filtering.
//!
//! Stored inside `TaskDefinition.configuration["dorobot_task_spec"]` with zero changes to
//! `dorobot-studio-core`.

use crate::closed_loop::{EnvironmentMode, ReleaseManifest, RobotProfileId};
use crate::unified_orchestration::profile_control_spec;
use dorobot_studio_core::api::robotics::{
    BaseMode, DatasetRecord, DeviceDefinition, ModelRecord, ResourceMeta, ResourceRef,
    ResourceStore, RobotContract, SceneDefinition, SkillInstance, SuccessConditions,
    TaskDefinition,
};
use dorobot_studio_core::collection_task_client::{AtomicStep, CollectionTask};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const TASK_SPEC_SCHEMA_V1: &str = "dorobot.task.spec/v1";
pub const TASK_SPEC_SCHEMA_V2: &str = "dorobot.task.spec/v2";
pub const TASK_SPEC_CONFIG_KEY: &str = "dorobot_task_spec";
pub const NEXUS_G1_FIXED_12_PROFILE: &str = "g1-23dof-rev-1-0-dex1-3cam-candidate-v1";

pub fn is_known_task_profile(profile_id: &str) -> bool {
    RobotProfileId::from_profile_id(profile_id).is_some()
        || profile_id.trim() == NEXUS_G1_FIXED_12_PROFILE
}

pub fn is_cloud_publishable_profile(profile_id: &str) -> bool {
    RobotProfileId::from_profile_id(profile_id).is_some()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskSourceKind {
    #[default]
    Local,
    CloudPublished,
    CloudClaimed,
}

impl TaskSourceKind {
    pub const fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Local, false) => "本地",
            (Self::Local, true) => "LOCAL",
            (Self::CloudPublished, false) => "已发布",
            (Self::CloudPublished, true) => "PUBLISHED",
            (Self::CloudClaimed, false) => "云端已领",
            (Self::CloudClaimed, true) => "CLAIMED",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandardSceneBinding {
    pub scene_ref: ResourceRef,
    pub principal_device_ref: ResourceRef,
    pub canonical_profile_id: String,
    pub camera_names: Vec<String>,
    pub scene_sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskSource {
    #[default]
    Local,
    CloudPublished {
        cloud_url: String,
        #[serde(default)]
        is_local_test_server: bool,
        cloud_task_id: String,
        dataset_id: String,
        project: String,
        #[serde(default)]
        created_by: Option<String>,
        #[serde(default)]
        assignee: Option<String>,
        cloud_status: String,
        #[serde(default)]
        cloud_completed_episodes: u32,
        #[serde(default)]
        published_at_utc: String,
    },
    CloudClaimed {
        cloud_url: String,
        #[serde(default)]
        is_local_test_server: bool,
        cloud_task_id: String,
        dataset_id: String,
        project: String,
        claimed_device_id: String,
        #[serde(default)]
        created_by: Option<String>,
        #[serde(default)]
        assignee: Option<String>,
        cloud_status: String,
        #[serde(default)]
        cloud_completed_episodes: u32,
        #[serde(default)]
        claimed_at_utc: String,
    },
}

impl TaskSource {
    pub const fn kind(&self) -> TaskSourceKind {
        match self {
            Self::Local => TaskSourceKind::Local,
            Self::CloudPublished { .. } => TaskSourceKind::CloudPublished,
            Self::CloudClaimed { .. } => TaskSourceKind::CloudClaimed,
        }
    }

    pub fn created_by(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::CloudPublished { created_by, .. } | Self::CloudClaimed { created_by, .. } => {
                created_by.as_deref()
            }
        }
    }

    pub fn set_created_by(&mut self, owner: Option<String>) {
        match self {
            Self::Local => {}
            Self::CloudPublished { created_by, .. } | Self::CloudClaimed { created_by, .. } => {
                *created_by = owner;
            }
        }
    }

    pub fn project_name(&self) -> Option<&str> {
        match self {
            Self::Local => None,
            Self::CloudPublished { project, .. } | Self::CloudClaimed { project, .. } => {
                Some(project.as_str())
            }
        }
    }

    pub const fn is_local_test(&self) -> bool {
        match self {
            Self::Local => false,
            Self::CloudPublished {
                is_local_test_server,
                ..
            }
            | Self::CloudClaimed {
                is_local_test_server,
                ..
            } => *is_local_test_server,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskLifecycleState {
    #[default]
    Draft,
    Collecting,
    Curating,
    Frozen,
    Archived,
}

impl TaskLifecycleState {
    pub const fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Draft, false) => "草稿",
            (Self::Draft, true) => "Draft",
            (Self::Collecting, false) => "采集中",
            (Self::Collecting, true) => "Collecting",
            (Self::Curating, false) => "质检中",
            (Self::Curating, true) => "Curating",
            (Self::Frozen, false) => "已冻结",
            (Self::Frozen, true) => "Frozen",
            (Self::Archived, false) => "已归档",
            (Self::Archived, true) => "Archived",
        }
    }

    pub const fn contract_locked(self) -> bool {
        !matches!(self, Self::Draft)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskLifecycleSpec {
    pub schema_version: String,
    pub lifecycle_state: TaskLifecycleState,
    pub provenance_mode: EnvironmentMode,
    pub canonical_profile_id: String,
    pub principal_device_ref: String,
    pub target_episodes: u32,
    #[serde(default)]
    pub initial_state_desc: String,
    #[serde(default)]
    pub reset_countdown_sec: u32,
    #[serde(default)]
    pub atomic_steps: Vec<AtomicStep>,
    #[serde(default)]
    pub raw_dataset_roots: Vec<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub created_at_utc: String,
    #[serde(default)]
    pub updated_at_utc: String,
    #[serde(default)]
    pub source: TaskSource,
    #[serde(default = "default_project_local")]
    pub project: String,
    #[serde(default)]
    pub dataflow_template: String,
    #[serde(default)]
    pub abnormal_ratio: f64,
    #[serde(default)]
    pub scene_binding: Option<StandardSceneBinding>,
}

fn default_project_local() -> String {
    "local".into()
}

impl TaskLifecycleSpec {
    pub fn new(
        canonical_profile_id: impl Into<String>,
        principal_device_ref: impl Into<String>,
        provenance_mode: EnvironmentMode,
        target_episodes: u32,
        atomic_steps: Vec<AtomicStep>,
    ) -> Self {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let dataflow_template = if provenance_mode == EnvironmentMode::Real {
            "g1_xr_teleop_record.yml"
        } else {
            "g1_sim_vr_collect.yml"
        };
        Self {
            schema_version: TASK_SPEC_SCHEMA_V2.to_string(),
            lifecycle_state: TaskLifecycleState::Draft,
            provenance_mode,
            canonical_profile_id: canonical_profile_id.into(),
            principal_device_ref: principal_device_ref.into(),
            target_episodes: target_episodes.clamp(1, 100_000),
            initial_state_desc: String::new(),
            reset_countdown_sec: 3,
            atomic_steps,
            raw_dataset_roots: Vec::new(),
            archived: false,
            created_at_utc: now.clone(),
            updated_at_utc: now,
            source: TaskSource::Local,
            project: default_project_local(),
            dataflow_template: dataflow_template.into(),
            abnormal_ratio: 0.0,
            scene_binding: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != TASK_SPEC_SCHEMA_V1 && self.schema_version != TASK_SPEC_SCHEMA_V2 {
            return Err(format!("Unsupported task spec schema: {}", self.schema_version));
        }
        if !(1..=100_000).contains(&self.target_episodes) {
            return Err("target_episodes must be in 1..=100000".into());
        }
        if self.canonical_profile_id.trim().is_empty() {
            return Err("canonical_profile_id must not be empty".into());
        }
        if !is_known_task_profile(&self.canonical_profile_id) {
            return Err(format!(
                "Unsupported robot profile_id: {}",
                self.canonical_profile_id
            ));
        }
        if !self.abnormal_ratio.is_finite() || !(0.0..=1.0).contains(&self.abnormal_ratio) {
            return Err("abnormal_ratio must be finite in 0.0..=1.0".into());
        }
        if self.reset_countdown_sec > 120 {
            return Err("reset_countdown_sec must be <= 120".into());
        }
        for (i, st) in self.atomic_steps.iter().enumerate() {
            if st.label.trim().is_empty() {
                return Err(format!("Atomic step {} label must not be empty", i + 1));
            }
            if !st.expected_sec.is_finite() || st.expected_sec < 0.0 || st.expected_sec > 3600.0 {
                return Err(format!(
                    "Atomic step {} expected_sec must be finite in 0..=3600",
                    i + 1
                ));
            }
        }
        Ok(())
    }

    pub fn capability_notice(&self, en: bool) -> Option<&'static str> {
        let lang = if en {
            dorobot_studio_core::i18n::Language::English
        } else {
            dorobot_studio_core::i18n::Language::Chinese
        };
        RobotProfileId::from_profile_id(&self.canonical_profile_id)
            .and_then(|r| r.capability_notice(lang))
    }

    pub fn step_labels(&self) -> Vec<String> {
        self.atomic_steps.iter().map(|s| s.label.clone()).collect()
    }
}

pub fn is_valid_task_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

pub fn slugify_task_name(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "task-draft".to_string()
    } else {
        out
    }
}

pub fn preset_atomic_step_templates() -> Vec<(&'static str, &'static str, Vec<AtomicStep>)> {
    vec![
        (
            "单物块抓取放置 (3步)",
            "Pick & Place Block (3 steps)",
            vec![
                AtomicStep {
                    step_index: 0,
                    label: "reach_cube".into(),
                    display: "接近木块".into(),
                    expected_sec: 3.0,
                },
                AtomicStep {
                    step_index: 1,
                    label: "grasp_cube".into(),
                    display: "闭合夹爪抓取".into(),
                    expected_sec: 2.0,
                },
                AtomicStep {
                    step_index: 2,
                    label: "place_target".into(),
                    display: "移动放置目标垫".into(),
                    expected_sec: 3.5,
                },
            ],
        ),
        (
            "双臂交接 (4步)",
            "Dual-Arm Handover (4 steps)",
            vec![
                AtomicStep {
                    step_index: 0,
                    label: "left_grasp".into(),
                    display: "左臂抓取物块".into(),
                    expected_sec: 3.0,
                },
                AtomicStep {
                    step_index: 1,
                    label: "move_center".into(),
                    display: "移至交接中心区".into(),
                    expected_sec: 2.5,
                },
                AtomicStep {
                    step_index: 2,
                    label: "right_receive".into(),
                    display: "右臂闭合接力".into(),
                    expected_sec: 2.0,
                },
                AtomicStep {
                    step_index: 3,
                    label: "left_release_place".into(),
                    display: "左臂松开并放置".into(),
                    expected_sec: 3.0,
                },
            ],
        ),
        (
            "定点复位 (1步)",
            "Home Reset (1 step)",
            vec![AtomicStep {
                step_index: 0,
                label: "return_home".into(),
                display: "回 Home 基准位".into(),
                expected_sec: 2.0,
            }],
        ),
    ]
}

pub fn extract_task_spec(task: &TaskDefinition) -> Option<TaskLifecycleSpec> {
    let raw = task.configuration.get(TASK_SPEC_CONFIG_KEY)?;
    serde_json::from_value(raw.clone()).ok()
}

pub fn embed_task_spec(config: &mut Value, spec: &TaskLifecycleSpec) -> Result<(), String> {
    spec.validate()?;
    let obj = config
        .as_object_mut()
        .ok_or_else(|| "Task configuration must be a JSON object".to_string())?;
    obj.insert(
        TASK_SPEC_CONFIG_KEY.to_string(),
        serde_json::to_value(spec).map_err(|e| format!("serialize task spec failed: {e}"))?,
    );
    Ok(())
}

/// Derive effective lifecycle state honoring citation-freeze and explicit archive flags.
pub fn compute_effective_lifecycle_state(
    task: &TaskDefinition,
    releases: &[ReleaseManifest],
    datasets: &[&DatasetRecord],
    models: &[&ModelRecord],
    skills: &[&SkillInstance],
) -> TaskLifecycleState {
    let spec = extract_task_spec(task);
    if spec.as_ref().is_some_and(|s| s.archived) {
        return TaskLifecycleState::Archived;
    }
    let task_ref = &task.meta.reference;
    let task_key = task_ref.key();
    let referenced_by_release = releases.iter().any(|r| {
        !r.release_id.is_empty()
            && (r.release_id.contains(&task_ref.id)
                || r.dataset_root
                    .to_string_lossy()
                    .contains(&task_ref.id))
            && r.profile_id == task.contract.robot_profile
    });
    let referenced_by_validated_ds = datasets
        .iter()
        .any(|d| d.task == *task_ref && d.validation == "validated");
    let referenced_by_model = models.iter().any(|m| {
        m.provenance.get("task").and_then(|v| {
            serde_json::from_value::<ResourceRef>(v.clone())
                .ok()
                .map(|r| r == *task_ref)
        }) == Some(true)
            || m.provenance.get("task_ref").and_then(Value::as_str) == Some(task_key.as_str())
    });
    let referenced_by_skill = skills.iter().any(|sk| sk.definition.id == task_ref.id);
    if referenced_by_release
        || referenced_by_validated_ds
        || referenced_by_model
        || referenced_by_skill
    {
        return TaskLifecycleState::Frozen;
    }
    spec.map(|s| s.lifecycle_state)
        .unwrap_or(TaskLifecycleState::Draft)
}

/// Validate an in-place update against existing task lifecycle rules.
pub fn validate_task_mutation(
    existing: &TaskDefinition,
    candidate: &TaskDefinition,
    effective_state: TaskLifecycleState,
) -> Result<(), String> {
    if effective_state == TaskLifecycleState::Frozen {
        return Err(format!(
            "Task {} is Frozen because it is referenced by a verified release, model, or skill. Fork v{} instead.",
            existing.meta.reference.key(),
            existing.meta.reference.version + 1
        ));
    }
    if effective_state == TaskLifecycleState::Archived {
        let cand_archived = extract_task_spec(candidate).is_some_and(|s| s.archived);
        if cand_archived {
            return Err(format!(
                "Task {} is Archived; unarchive or fork a new version before editing.",
                existing.meta.reference.key()
            ));
        }
    }
    if effective_state.contract_locked() {
        if existing.scene != candidate.scene
            || existing.contract.robot_profile != candidate.contract.robot_profile
        {
            return Err(
                "Scene and primary robot profile are locked after capture begins; fork a new version to change them."
                    .into(),
            );
        }
        if let (Some(old_spec), Some(new_spec)) =
            (extract_task_spec(existing), extract_task_spec(candidate))
        {
            if old_spec.provenance_mode != new_spec.provenance_mode
                || old_spec.canonical_profile_id != new_spec.canonical_profile_id
                || old_spec.principal_device_ref != new_spec.principal_device_ref
            {
                return Err(
                    "provenance_mode, canonical_profile_id, and principal_device_ref are locked once collecting begins."
                        .into(),
                );
            }
        }
    }
    Ok(())
}

/// Derive immutable `v(N+1)` draft copy while leaving `existing` untouched.
pub fn fork_next_version(existing: &TaskDefinition, next_version: u64) -> TaskDefinition {
    let mut forked = existing.clone();
    forked.meta = ResourceMeta {
        reference: ResourceRef {
            id: existing.meta.reference.id.clone(),
            version: next_version.max(existing.meta.reference.version + 1),
        },
        name: existing.meta.name.clone(),
        description: existing.meta.description.clone(),
    };
    let mut spec = extract_task_spec(existing).unwrap_or_else(|| {
        TaskLifecycleSpec::new(
            existing.contract.robot_profile.clone(),
            "",
            EnvironmentMode::Sim,
            10,
            Vec::new(),
        )
    });
    spec.lifecycle_state = TaskLifecycleState::Draft;
    spec.source = TaskSource::Local;
    spec.archived = false;
    spec.raw_dataset_roots.clear();
    spec.updated_at_utc = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    if !forked.configuration.is_object() {
        forked.configuration = json!({});
    }
    let _ = embed_task_spec(&mut forked.configuration, &spec);
    forked
}

pub fn can_start_capture(effective_state: TaskLifecycleState) -> Result<(), String> {
    if effective_state == TaskLifecycleState::Archived {
        return Err("Archived task cannot start new captures.".into());
    }
    Ok(())
}

pub fn can_build_release(effective_state: TaskLifecycleState) -> Result<(), String> {
    if effective_state == TaskLifecycleState::Archived {
        return Err("Archived task cannot build new releases.".into());
    }
    Ok(())
}

pub fn task_completion_progress(enabled_episodes: u64, target_episodes: u32) -> f32 {
    if target_episodes == 0 {
        return 0.0;
    }
    (enabled_episodes as f32 / target_episodes as f32).clamp(0.0, 1.0)
}

#[derive(Clone, Debug, Default)]
pub struct TaskFilterQuery {
    pub search: String,
    pub state: Option<TaskLifecycleState>,
    pub profile_id: Option<String>,
    pub provenance: Option<EnvironmentMode>,
    pub source_kind: Option<TaskSourceKind>,
    pub include_archived: bool,
}

pub fn filter_tasks<'a>(
    items: &'a [(TaskDefinition, TaskLifecycleState)],
    query: &TaskFilterQuery,
) -> Vec<&'a (TaskDefinition, TaskLifecycleState)> {
    let q = query.search.trim().to_ascii_lowercase();
    items
        .iter()
        .filter(|(task, eff_state)| {
            if query.state.is_none() && !query.include_archived && *eff_state == TaskLifecycleState::Archived {
                return false;
            }
            if let Some(want) = query.state {
                if *eff_state != want {
                    return false;
                }
            }
            if let Some(ref pid) = query.profile_id {
                let want = pid.trim();
                if !want.is_empty() && task.contract.robot_profile != want {
                    return false;
                }
            }
            if let Some(want_prov) = query.provenance {
                let spec_prov = extract_task_spec(task)
                    .map(|s| s.provenance_mode)
                    .unwrap_or(EnvironmentMode::Sim);
                if spec_prov != want_prov {
                    return false;
                }
            }
            if let Some(want_src) = query.source_kind {
                let spec_src = extract_task_spec(task)
                    .map(|s| s.source.kind())
                    .unwrap_or(TaskSourceKind::Local);
                if spec_src != want_src {
                    return false;
                }
            }
            if !q.is_empty() {
                let hay = format!(
                    "{} {} {}",
                    task.meta.reference.id,
                    task.meta.name,
                    task.contract.robot_profile
                )
                .to_ascii_lowercase();
                if !hay.contains(&q) {
                    return false;
                }
            }
            true
        })
        .collect()
}

pub fn extract_scene_cameras(
    scene: &SceneDefinition,
    device: Option<&DeviceDefinition>,
) -> Vec<String> {
    let read_list = |v: &Value| -> Vec<String> {
        v.get("cameras")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let from_scene = read_list(&scene.props);
    if !from_scene.is_empty() {
        return from_scene;
    }
    if let Some(dev) = device {
        let from_dev = read_list(&dev.configuration);
        if !from_dev.is_empty() {
            return from_dev;
        }
    }
    profile_control_spec(&scene.contract.robot_profile)
        .map(|spec| {
            spec.required_cameras
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn compute_scene_sha256(scene: &SceneDefinition, camera_names: &[String]) -> String {
    let payload = json!({
        "canonical_profile_id": scene.contract.robot_profile,
        "base_mode": scene.contract.base_mode,
        "action_schema": scene.contract.action_schema,
        "camera_names": camera_names,
        "layout": scene.layout,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    format!("{:x}", Sha256::digest(bytes))
}

pub fn build_standard_scene_binding(
    scene: &SceneDefinition,
    device: &DeviceDefinition,
) -> StandardSceneBinding {
    let camera_names = extract_scene_cameras(scene, Some(device));
    let scene_sha256 = compute_scene_sha256(scene, &camera_names);
    StandardSceneBinding {
        scene_ref: scene.meta.reference.clone(),
        principal_device_ref: device.meta.reference.clone(),
        canonical_profile_id: scene.contract.robot_profile.clone(),
        camera_names,
        scene_sha256,
    }
}

pub fn task_to_collection_task(
    task: &TaskDefinition,
    scene: &SceneDefinition,
    device: &DeviceDefinition,
) -> Result<CollectionTask, String> {
    let spec = extract_task_spec(task);
    let cameras = extract_scene_cameras(scene, Some(device));
    if cameras.is_empty() {
        return Err("Selected scene/device has no cameras declared".into());
    }
    let dev_id = device
        .configuration
        .get("physical_device_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&device.meta.reference.id)
        .to_string();
    let (project, scene_key, target_ep, abnormal_ratio, init_desc, reset_sec, steps, template) =
        match spec.as_ref() {
            Some(sp) => (
                if sp.project.trim().is_empty() {
                    "local".to_string()
                } else {
                    sp.project.clone()
                },
                scene.meta.reference.key(),
                sp.target_episodes,
                sp.abnormal_ratio,
                if sp.initial_state_desc.trim().is_empty() {
                    scene.meta.description.clone()
                } else {
                    sp.initial_state_desc.clone()
                },
                sp.reset_countdown_sec,
                sp.atomic_steps.clone(),
                if sp.dataflow_template.trim().is_empty() {
                    if sp.provenance_mode == EnvironmentMode::Real {
                        "g1_xr_teleop_record.yml".to_string()
                    } else {
                        "g1_sim_vr_collect.yml".to_string()
                    }
                } else {
                    sp.dataflow_template.clone()
                },
            ),
            None => (
                "local".to_string(),
                scene.meta.reference.key(),
                20,
                0.0,
                task.meta.description.clone(),
                3,
                Vec::new(),
                "g1_sim_vr_collect.yml".to_string(),
            ),
        };
    let (task_id, dataset_id, assignee, status, completed) = match spec.as_ref().map(|s| &s.source)
    {
        Some(TaskSource::CloudPublished {
            cloud_task_id,
            dataset_id,
            assignee,
            cloud_status,
            cloud_completed_episodes,
            ..
        }) => (
            cloud_task_id.clone(),
            dataset_id.clone(),
            assignee.clone(),
            cloud_status.clone(),
            *cloud_completed_episodes,
        ),
        Some(TaskSource::CloudClaimed {
            cloud_task_id,
            dataset_id,
            assignee,
            cloud_status,
            cloud_completed_episodes,
            ..
        }) => (
            cloud_task_id.clone(),
            dataset_id.clone(),
            assignee.clone(),
            cloud_status.clone(),
            *cloud_completed_episodes,
        ),
        _ => (
            task.meta.reference.id.clone(),
            task.meta.reference.id.clone(),
            None,
            "LOCAL".to_string(),
            0,
        ),
    };
    Ok(CollectionTask {
        task_id,
        dataset_id,
        project,
        scene: scene_key,
        robot_type: scene.contract.robot_profile.clone(),
        device_id: Some(dev_id),
        dataflow_template: template,
        target_episodes: target_ep,
        completed_episodes: completed,
        abnormal_ratio,
        initial_state_desc: init_desc,
        reset_countdown_sec: reset_sec,
        camera_names: cameras,
        atomic_steps: steps,
        assignee,
        status,
    })
}

#[derive(Clone, Debug)]
pub enum SceneMatchOutcome {
    Matched(SceneDefinition),
    ContractConflict {
        existing_scene_key: String,
        reasons: Vec<String>,
    },
    NeedsMaterialization {
        scene_id: String,
        scene_version: u64,
        robot_type: String,
        camera_names: Vec<String>,
        initial_state_desc: String,
    },
    UnsupportedProfile(String),
}

fn parse_cloud_scene_ref(raw: &str) -> (String, Option<u64>) {
    let trimmed = raw.trim();
    if let Some((id, ver)) = trimmed.rsplit_once('@') {
        if let Ok(v) = ver.parse::<u64>() {
            if v > 0 {
                return (slugify_task_name(id), Some(v));
            }
        }
    }
    (slugify_task_name(trimmed), None)
}

pub fn match_cloud_task_scene(store: &ResourceStore, ctask: &CollectionTask) -> SceneMatchOutcome {
    let trimmed = ctask.scene.trim();
    let exact = store
        .scenes
        .get(trimmed)
        .or_else(|| {
            let (id, ver) = parse_cloud_scene_ref(trimmed);
            if let Some(v) = ver {
                store.scenes.get(&format!("{id}@{v}"))
            } else {
                store
                    .scenes
                    .values()
                    .filter(|s| s.meta.reference.id == id || s.meta.reference.id == trimmed)
                    .max_by_key(|s| s.meta.reference.version)
            }
        })
        .cloned();
    if let Some(scene) = exact {
        let mut reasons = Vec::new();
        if scene.contract.robot_profile != ctask.robot_type {
            reasons.push(format!(
                "scene robot_profile={} != cloud robot_type={}",
                scene.contract.robot_profile, ctask.robot_type
            ));
        }
        let dev = store.devices.get(&scene.principal_device.key());
        let local_cams = extract_scene_cameras(&scene, dev);
        if !ctask.camera_names.is_empty() && local_cams != ctask.camera_names {
            reasons.push(format!(
                "scene cameras={local_cams:?} != cloud cameras={:?}",
                ctask.camera_names
            ));
        }
        if reasons.is_empty() {
            return SceneMatchOutcome::Matched(scene);
        }
        return SceneMatchOutcome::ContractConflict {
            existing_scene_key: scene.meta.reference.key(),
            reasons,
        };
    }
    if profile_control_spec(&ctask.robot_type).is_err() || ctask.camera_names.is_empty() {
        return SceneMatchOutcome::UnsupportedProfile(ctask.robot_type.clone());
    }
    let (scene_id, scene_ver) = parse_cloud_scene_ref(trimmed);
    let next_ver = scene_ver.unwrap_or(1).max(
        store
            .scenes
            .values()
            .filter(|s| s.meta.reference.id == scene_id)
            .map(|s| s.meta.reference.version + 1)
            .max()
            .unwrap_or(1),
    );
    SceneMatchOutcome::NeedsMaterialization {
        scene_id,
        scene_version: next_ver,
        robot_type: ctask.robot_type.clone(),
        camera_names: ctask.camera_names.clone(),
        initial_state_desc: ctask.initial_state_desc.clone(),
    }
}

pub fn materialize_scene_and_claimed_task(
    store: &ResourceStore,
    ctask: &CollectionTask,
    cloud_url: &str,
    is_local_test_server: bool,
    claimed_device_id: &str,
) -> Result<(Option<DeviceDefinition>, Option<SceneDefinition>, TaskDefinition), String> {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let (created_dev, created_scene, scene, device) = match match_cloud_task_scene(store, ctask) {
        SceneMatchOutcome::Matched(scene) => {
            let dev = store
                .devices
                .get(&scene.principal_device.key())
                .cloned()
                .ok_or_else(|| {
                    format!(
                        "Scene {} references missing device {}",
                        scene.meta.reference.key(),
                        scene.principal_device.key()
                    )
                })?;
            (None, None, scene, dev)
        }
        SceneMatchOutcome::ContractConflict {
            existing_scene_key,
            reasons,
        } => {
            return Err(format!(
                "Scene {existing_scene_key} contract conflict: {}",
                reasons.join("; ")
            ));
        }
        SceneMatchOutcome::UnsupportedProfile(pid) => {
            return Err(format!(
                "Unsupported cloud robot_type or empty cameras: {pid}"
            ));
        }
        SceneMatchOutcome::NeedsMaterialization {
            scene_id,
            scene_version,
            robot_type,
            camera_names,
            initial_state_desc,
        } => {
            let is_real = robot_type.contains("_real");
            let contract = RobotContract {
                robot_profile: robot_type.clone(),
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
            let existing_dev = store
                .devices
                .values()
                .find(|d| d.contract.robot_profile == robot_type)
                .cloned();
            let (new_dev, dev) = if let Some(d) = existing_dev {
                (None, d)
            } else {
                let dev_id = format!("cloud-{}-device", slugify_task_name(&robot_type));
                let dev_ver = store
                    .devices
                    .values()
                    .filter(|d| d.meta.reference.id == dev_id)
                    .map(|d| d.meta.reference.version)
                    .max()
                    .unwrap_or(0)
                    + 1;
                let d = DeviceDefinition {
                    meta: ResourceMeta {
                        reference: ResourceRef {
                            id: dev_id,
                            version: dev_ver,
                        },
                        name: format!("{robot_type} (Cloud)"),
                        description: "Materialized from Cloud collection task contract.".into(),
                    },
                    contract: contract.clone(),
                    configuration: json!({
                        "cameras": camera_names,
                        "physical_device_id": claimed_device_id,
                    }),
                    readiness: "unloaded".into(),
                };
                (Some(d.clone()), d)
            };
            let sc = SceneDefinition {
                meta: ResourceMeta {
                    reference: ResourceRef {
                        id: scene_id,
                        version: scene_version,
                    },
                    name: format!("{} (Cloud)", ctask.scene),
                    description: initial_state_desc,
                },
                principal_device: dev.meta.reference.clone(),
                contract,
                simulator: dorobot_studio_core::api::robotics::SimulatorBackend::Mujoco,
                layout: json!({"environment_id": "cloud-materialized", "instances": []}),
                props: json!({
                    "cameras": camera_names,
                    "source": "cloud_materialized"
                }),
                robot_initial_pose: dorobot_studio_core::api::robotics::RobotInitialPose::default(),
                builtin_sample: false,
            };
            (new_dev, Some(sc.clone()), sc, dev)
        }
    };

    let task_id = format!("cloud-{}", slugify_task_name(&ctask.task_id));
    let task_ver = store
        .tasks
        .values()
        .filter(|t| t.meta.reference.id == task_id)
        .map(|t| t.meta.reference.version)
        .max()
        .unwrap_or(0)
        + 1;
    let is_real = ctask.robot_type.contains("_real");
    let mut spec = TaskLifecycleSpec::new(
        scene.contract.robot_profile.clone(),
        device.meta.reference.key(),
        if is_real {
            EnvironmentMode::Real
        } else {
            EnvironmentMode::Sim
        },
        ctask.target_episodes.max(1),
        ctask.atomic_steps.clone(),
    );
    spec.project = ctask.project.clone();
    spec.dataflow_template = ctask.dataflow_template.clone();
    spec.abnormal_ratio = ctask.abnormal_ratio;
    spec.initial_state_desc = ctask.initial_state_desc.clone();
    spec.reset_countdown_sec = ctask.reset_countdown_sec;
    spec.scene_binding = Some(build_standard_scene_binding(&scene, &device));
    spec.source = TaskSource::CloudClaimed {
        cloud_url: cloud_url.trim_end_matches('/').to_string(),
        is_local_test_server,
        cloud_task_id: ctask.task_id.clone(),
        dataset_id: ctask.dataset_id.clone(),
        project: ctask.project.clone(),
        claimed_device_id: claimed_device_id.to_string(),
        created_by: None,
        assignee: ctask.assignee.clone(),
        cloud_status: ctask.status.clone(),
        cloud_completed_episodes: ctask.completed_episodes,
        claimed_at_utc: now,
    };
    let mut cfg = json!({});
    embed_task_spec(&mut cfg, &spec)?;
    let task = TaskDefinition {
        meta: ResourceMeta {
            reference: ResourceRef {
                id: task_id,
                version: task_ver,
            },
            name: format!("{} ({})", ctask.task_id, ctask.project),
            description: ctask.initial_state_desc.clone(),
        },
        scene: scene.meta.reference.clone(),
        contract: scene.contract.clone(),
        call_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        conditions: SuccessConditions::default(),
        configuration: cfg,
    };
    Ok((created_dev, created_scene, task))
}

pub fn profile_contract_summary(profile_id: &str, en: bool) -> String {
    match profile_control_spec(profile_id) {
        Ok(spec) => {
            if en {
                format!(
                    "{} joints · cams: {} · {} FPS",
                    spec.joint_names.len(),
                    spec.required_cameras.join(", "),
                    spec.recording_fps
                )
            } else {
                format!(
                    "{} 关节 · 相机: {} · {} FPS",
                    spec.joint_names.len(),
                    spec.required_cameras.join(", "),
                    spec.recording_fps
                )
            }
        }
        Err(_) => format!("{profile_id} (adapter metadata pending)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::closed_loop::QaMetrics;
    use crate::presets::{contract, ExampleProfile};
    use dorobot_studio_core::api::robotics::SuccessConditions;

    fn sample_task(id: &str, version: u64, profile_id: &str) -> TaskDefinition {
        let (_, _, steps) = preset_atomic_step_templates().remove(0);
        let mut cfg = json!({});
        let spec = TaskLifecycleSpec::new(profile_id, "dev-1@1", EnvironmentMode::Sim, 20, steps);
        embed_task_spec(&mut cfg, &spec).unwrap();
        let mut c = contract(ExampleProfile::Woodblock);
        c.robot_profile = profile_id.to_string();
        TaskDefinition {
            meta: ResourceMeta {
                reference: ResourceRef {
                    id: id.into(),
                    version,
                },
                name: format!("Task {id}"),
                description: String::new(),
            },
            scene: ResourceRef {
                id: "scene-1".into(),
                version: 1,
            },
            contract: c,
            call_schema: json!({"type": "object"}),
            conditions: SuccessConditions::default(),
            configuration: cfg,
        }
    }

    #[test]
    fn p1_2_task_lifecycle_freeze_fork_and_archive_gates() {
        let t1 = sample_task("g1-pick", 1, "unitree_g1_23dof_dex1");
        assert_eq!(
            compute_effective_lifecycle_state(&t1, &[], &[], &[], &[]),
            TaskLifecycleState::Draft
        );
        assert!(can_start_capture(TaskLifecycleState::Draft).is_ok());

        // Collecting locks scene/profile/provenance.
        let mut t1_collecting = t1.clone();
        let mut sp = extract_task_spec(&t1_collecting).unwrap();
        sp.lifecycle_state = TaskLifecycleState::Collecting;
        embed_task_spec(&mut t1_collecting.configuration, &sp).unwrap();
        let mut changed_profile = t1_collecting.clone();
        changed_profile.contract.robot_profile = "rebot_b601_rs".into();
        assert!(validate_task_mutation(&t1_collecting, &changed_profile, TaskLifecycleState::Collecting).is_err());

        // Referencing a ModelRecord freezes v1; in-place save rejected, fork v2 allowed.
        let model = ModelRecord {
            meta: ResourceMeta {
                reference: ResourceRef { id: "m-1".into(), version: 1 },
                name: "m-1".into(),
                description: String::new(),
            },
            contract: t1.contract.clone(),
            path: std::path::PathBuf::from("/tmp/m-1"),
            source_job: None,
            training_step: None,
            provenance: json!({"task_ref": "g1-pick@1"}),
        };
        let eff = compute_effective_lifecycle_state(&t1, &[], &[], &[&model], &[]);
        assert_eq!(eff, TaskLifecycleState::Frozen);
        assert!(validate_task_mutation(&t1, &t1, eff).is_err());

        let v2 = fork_next_version(&t1, 2);
        assert_eq!(v2.meta.reference.version, 2);
        assert_eq!(extract_task_spec(&v2).unwrap().lifecycle_state, TaskLifecycleState::Draft);

        // Referencing a ReleaseManifest also freezes the task.
        let rel = ReleaseManifest {
            release_id: "rel-g1-pick-1".into(),
            format: crate::closed_loop::DatasetFormat::LeRobotV3,
            dataset_root: std::path::PathBuf::from("/tmp/g1-pick"),
            robot: RobotProfileId::UnitreeG1Dex1,
            profile_id: "unitree_g1_23dof_dex1".into(),
            provenance: EnvironmentMode::Sim,
            cloud_records: Vec::new(),
            qa: QaMetrics {
                total_frames: 10,
                dropped_frames: 0,
                missing_camera_frames: 0,
                actual_hz: 20.0,
                target_hz: 20.0,
            },
            files: std::collections::BTreeMap::new(),
            bundle_sha256: "a".repeat(64),
            schema_version: "dorobot.closed_loop.release/v1".into(),
            created_at_utc: "2026-12-23T00:00:00Z".into(),
        };
        assert_eq!(
            compute_effective_lifecycle_state(&t1, &[rel], &[], &[], &[]),
            TaskLifecycleState::Frozen
        );

        // Archived blocks new capture and release.
        assert!(can_start_capture(TaskLifecycleState::Archived).is_err());
        assert!(can_build_release(TaskLifecycleState::Archived).is_err());

        // Handless profile emits capability notice.
        let a3 = sample_task("a3-nav", 1, "agibot_a3");
        assert!(extract_task_spec(&a3).unwrap().capability_notice(false).is_some());
        assert!(extract_task_spec(&a3).unwrap().capability_notice(true).is_some());
        assert!((task_completion_progress(10, 20) - 0.5).abs() < 1e-6);
        assert!(is_valid_task_id("g1-pick_v1.0"));
        assert!(!is_valid_task_id("-bad-id"));
        assert_eq!(slugify_task_name("Pick Cube #1!"), "pick-cube-1");
    }

    #[test]
    fn red_green_empty_atomic_steps_valid_end_to_end() {
        let mut cfg = json!({});
        let spec = TaskLifecycleSpec::new(
            "unitree_g1_23dof_dex1",
            "g1-dex1-sim-device@1",
            EnvironmentMode::Sim,
            15,
            Vec::new(),
        );
        assert_eq!(spec.schema_version, TASK_SPEC_SCHEMA_V2);
        assert!(spec.validate().is_ok(), "empty atomic_steps must validate");
        embed_task_spec(&mut cfg, &spec).unwrap();
        let mut task = sample_task("free-cap", 1, "unitree_g1_23dof_dex1");
        task.configuration = cfg;
        let roundtrip = extract_task_spec(&task).unwrap();
        assert!(roundtrip.atomic_steps.is_empty());
        assert_eq!(roundtrip.source.kind(), TaskSourceKind::Local);

        // V1 payload without new fields still deserializes and validates cleanly.
        let v1_json = json!({
            "schema_version": TASK_SPEC_SCHEMA_V1,
            "lifecycle_state": "draft",
            "provenance_mode": "sim",
            "canonical_profile_id": "unitree_g1_23dof_dex1",
            "principal_device_ref": "g1-dex1-sim-device@1",
            "target_episodes": 10,
            "atomic_steps": []
        });
        let v1_spec: TaskLifecycleSpec = serde_json::from_value(v1_json).unwrap();
        assert!(v1_spec.validate().is_ok());
        assert_eq!(v1_spec.source.kind(), TaskSourceKind::Local);
    }

    #[test]
    fn red_green_woodblock_and_g1_dex1_preserve_task_spec() {
        assert!(is_known_task_profile(NEXUS_G1_FIXED_12_PROFILE));
        assert!(!is_cloud_publishable_profile(NEXUS_G1_FIXED_12_PROFILE));
        assert!(is_cloud_publishable_profile("unitree_g1_23dof_dex1"));
        assert!(is_cloud_publishable_profile("unitree_g1_23dof_dex1_real"));

        let spec = TaskLifecycleSpec::new(
            NEXUS_G1_FIXED_12_PROFILE,
            "g1-woodblock-device@1",
            EnvironmentMode::Sim,
            10,
            Vec::new(),
        );
        assert!(spec.validate().is_ok());
        let mut cfg = json!({});
        embed_task_spec(&mut cfg, &spec).unwrap();
        assert!(cfg.get(TASK_SPEC_CONFIG_KEY).is_some());
    }

    #[test]
    fn test_scene_and_cloud_task_against_real_robot_profiles() {
        let snap_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/g1_workbench/dorobot_profiles_snapshot.json");
        let raw: Value = serde_json::from_slice(&std::fs::read(&snap_path).unwrap()).unwrap();
        let profiles = raw["profiles"].as_object().unwrap();

        let mut store = ResourceStore::default();
        dorobot_studio_core::api::robotics::seed_default_g1_dex1_resources(&mut store);

        for pid in [
            "unitree_g1_23dof_dex1",
            "unitree_g1_23dof_dex1_real",
            "g1_29dof",
            "rebot_b601_rs",
            "dora_max",
        ] {
            let p = profiles
                .get(pid)
                .unwrap_or_else(|| panic!("missing real profile {pid} in snapshot"));
            let cams: Vec<String> = p["required_cameras"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if cams.is_empty() {
                continue;
            }
            let ctask = CollectionTask {
                task_id: format!("ctask_{pid}"),
                dataset_id: format!("ds_{pid}"),
                project: "pilot1".into(),
                scene: format!("scene-{pid}@1"),
                robot_type: pid.into(),
                device_id: Some("dev-01".into()),
                dataflow_template: "g1_sim_vr_collect.yml".into(),
                target_episodes: 5,
                completed_episodes: 0,
                abnormal_ratio: 0.0,
                initial_state_desc: format!("real profile {pid}"),
                reset_countdown_sec: 3,
                camera_names: cams.clone(),
                atomic_steps: Vec::new(),
                assignee: None,
                status: "PENDING".into(),
            };
            let outcome = match_cloud_task_scene(&store, &ctask);
            match pid {
                "unitree_g1_23dof_dex1" | "unitree_g1_23dof_dex1_real" | "rebot_b601_rs" | "dora_max" => {
                    assert!(
                        matches!(outcome, SceneMatchOutcome::NeedsMaterialization { .. }),
                        "pid={pid} got {outcome:?}"
                    );
                }
                _ => {
                    // g1_29dof may or may not have a control spec; ensure no panic and explicit outcome.
                    assert!(matches!(
                        outcome,
                        SceneMatchOutcome::NeedsMaterialization { .. }
                            | SceneMatchOutcome::UnsupportedProfile(_)
                    ));
                }
            }
        }

        // Exact match with seeded sim scene succeeds; mutated camera list reports ContractConflict.
        let mut exact = CollectionTask {
            task_id: "ctask_exact".into(),
            dataset_id: "ds_exact".into(),
            project: "pilot1".into(),
            scene: "g1-dex1-tabletop-sim-scene@1".into(),
            robot_type: "unitree_g1_23dof_dex1".into(),
            device_id: Some("g1-sim-01".into()),
            dataflow_template: "g1_sim_vr_collect.yml".into(),
            target_episodes: 5,
            completed_episodes: 0,
            abnormal_ratio: 0.0,
            initial_state_desc: String::new(),
            reset_countdown_sec: 3,
            camera_names: vec!["head_rgb".into(), "left_wrist_rgb".into(), "right_wrist_rgb".into()],
            atomic_steps: Vec::new(),
            assignee: None,
            status: "PENDING".into(),
        };
        assert!(matches!(
            match_cloud_task_scene(&store, &exact),
            SceneMatchOutcome::Matched(_)
        ));
        exact.camera_names = vec!["head_rgb".into()];
        assert!(matches!(
            match_cloud_task_scene(&store, &exact),
            SceneMatchOutcome::ContractConflict { .. }
        ));
    }
}
