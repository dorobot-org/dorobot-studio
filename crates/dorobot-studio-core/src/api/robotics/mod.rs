//! Studio-owned simulation workflows. Independent from the original SO-101 backend.
//! Views only read snapshots and enqueue intents; persistence and workers run off-thread.
mod service;
pub mod mjcf_loader;
pub mod robot_assets;
pub use mjcf_loader::RobotModelFormat;
pub use robot_assets::{
    load_robot_for_profile_or_asset, resolve_builtin_robot_model, BuiltinRobotModelSpec,
    RobotAsset, RobotConfigurationRequest, RobotImportRequest,
};
pub use service::migrate_and_seed_v2;
pub use service::seed_default_g1_dex1_resources;
pub use service::validate_execution_target;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSimProtocolKind {
    DsimTcp,
    SimControlV1,
}

pub const fn default_nexus_rollout_steps() -> u64 {
    300
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PolicyExecutionTarget {
    #[default]
    LocalWorkbenchSim,
    RemoteSimProtocol {
        protocol: RemoteSimProtocolKind,
        control_endpoint: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data_endpoint: Option<String>,
    },
    ArpLiveRobot {
        robot_id: String,
        arp_ws_url: String,
        zenoh_endpoint: String,
        vla_server_url: String,
        c3_signoff_sha256: String,
    },
    NexusRollout {
        checkpoint: PathBuf,
        #[serde(default = "default_nexus_rollout_steps")]
        rollout_steps: u64,
    },
}

fn is_valid_sha256_hex(s: &str) -> bool {
    let t = s.trim();
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_loopback_endpoint(raw_url: &str) -> bool {
    let Ok(u) = url::Url::parse(raw_url) else {
        return false;
    };
    let Some(host) = u.host_str() else {
        return false;
    };
    let h = host.trim_matches(['[', ']']);
    h.eq_ignore_ascii_case("localhost") || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

impl PolicyExecutionTarget {
    pub fn validate_gate_c(&self) -> Result<(), String> {
        match self {
            Self::LocalWorkbenchSim => Ok(()),
            Self::RemoteSimProtocol {
                control_endpoint, ..
            } => {
                if control_endpoint.trim().is_empty() {
                    return Err("E_EXEC_TARGET_INVALID: control_endpoint must not be empty".into());
                }
                Ok(())
            }
            Self::ArpLiveRobot {
                robot_id,
                arp_ws_url,
                vla_server_url,
                c3_signoff_sha256,
                ..
            } => {
                if robot_id.trim().is_empty() {
                    return Err("E_EXEC_TARGET_INVALID: robot_id must not be empty".into());
                }
                if !is_valid_sha256_hex(c3_signoff_sha256) {
                    return Err(
                        "E_C3_SIGNOFF_REQUIRED: ArpLiveRobot requires a 64-hex c3_signoff_sha256"
                            .into(),
                    );
                }
                if arp_ws_url.starts_with("ws://") && !is_loopback_endpoint(arp_ws_url) {
                    return Err(
                        "E_GATE_C_INSECURE_ENDPOINT: non-loopback arp_ws_url must use wss://".into(),
                    );
                }
                if vla_server_url.starts_with("http://") && !is_loopback_endpoint(vla_server_url) {
                    return Err(
                        "E_GATE_C_INSECURE_ENDPOINT: non-loopback vla_server_url must use https://"
                            .into(),
                    );
                }
                Ok(())
            }
            Self::NexusRollout {
                checkpoint,
                rollout_steps,
            } => {
                if checkpoint.as_os_str().is_empty()
                    || checkpoint.to_string_lossy().trim().is_empty()
                {
                    return Err(
                        "WAIT_CHECKPOINT: 请指定有效的 ACT 检查点目录或权重路径".into(),
                    );
                }
                if *rollout_steps == 0 {
                    return Err("E_INPUT_INVALID: 推理步数须大于 0".into());
                }
                Ok(())
            }
        }
    }
}
pub use service::validation_context;
pub use service::RoboticsService;
pub mod worker;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ResourceRef {
    pub id: String,
    pub version: u64,
}
impl ResourceRef {
    pub fn key(&self) -> String {
        format!("{}@{}", self.id, self.version)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceMeta {
    pub reference: ResourceRef,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaseMode {
    Fixed,
    Floating,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RobotContract {
    pub robot_profile: String,
    pub base_mode: BaseMode,
    pub action_schema: String,
    pub observation_schema: String,
    pub physics_profile: String,
    pub sensor_profile: String,
}
impl RobotContract {
    pub fn incompatibilities(&self, other: &Self) -> Vec<String> {
        let mut out = Vec::new();
        macro_rules! check {
            ($field:ident) => {
                if self.$field != other.$field {
                    out.push(stringify!($field).into());
                }
            };
        }
        check!(robot_profile);
        check!(base_mode);
        check!(action_schema);
        check!(observation_schema);
        check!(physics_profile);
        check!(sensor_profile);
        out
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceDefinition {
    pub meta: ResourceMeta,
    pub contract: RobotContract,
    pub configuration: Value,
    pub readiness: String,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RobotInitialPose {
    #[serde(default)]
    pub position: [f64; 3],
    #[serde(default)]
    pub rpy_rad: [f64; 3],
}

impl RobotInitialPose {
    /// Intrinsic ZYX Euler `(roll, pitch, yaw)` in radians to quaternion `[x, y, z, w]`.
    pub fn quat_xyzw_f32(&self) -> [f32; 4] {
        let (sr, cr) = (self.rpy_rad[0] * 0.5).sin_cos();
        let (sp, cp) = (self.rpy_rad[1] * 0.5).sin_cos();
        let (sy, cy) = (self.rpy_rad[2] * 0.5).sin_cos();
        [
            (sr * cp * cy - cr * sp * sy) as f32,
            (cr * sp * cy + sr * cp * sy) as f32,
            (cr * cp * sy - sr * sp * cy) as f32,
            (cr * cp * cy + sr * sp * sy) as f32,
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimulatorBackend {
    #[default]
    Mujoco,
    DsimIsaac,
    Nexus,
}

impl SimulatorBackend {
    pub const ALL: [Self; 3] = [Self::Mujoco, Self::DsimIsaac, Self::Nexus];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Mujoco => "MuJoCo",
            Self::DsimIsaac => "DSIM (Isaac Sim)",
            Self::Nexus => "DoRobot Nexus",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SceneDefinition {
    pub meta: ResourceMeta,
    pub principal_device: ResourceRef,
    pub contract: RobotContract,
    #[serde(default)]
    pub simulator: SimulatorBackend,
    pub layout: Value,
    pub props: Value,
    #[serde(default)]
    pub robot_initial_pose: RobotInitialPose,
    #[serde(default)]
    pub builtin_sample: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SuccessConditions {
    pub timeout_sim_s: f64,
    pub xy_tolerance_mm: f64,
    pub minimum_lift_mm: f64,
    pub continuous_stable_s: f64,
    pub maximum_penetration_mm: f64,
    #[serde(default)]
    pub observables: Value,
}
impl Default for SuccessConditions {
    fn default() -> Self {
        Self {
            timeout_sim_s: 30.0,
            xy_tolerance_mm: 30.0,
            minimum_lift_mm: 35.0,
            continuous_stable_s: 0.3,
            maximum_penetration_mm: 2.0,
            observables: Value::Null,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskDefinition {
    pub meta: ResourceMeta,
    pub scene: ResourceRef,
    pub contract: RobotContract,
    pub call_schema: Value,
    pub conditions: SuccessConditions,
    pub configuration: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkillDefinition {
    pub meta: ResourceMeta,
    pub task: ResourceRef,
    pub call_schema: Value,
    pub contract: RobotContract,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkillInstance {
    pub meta: ResourceMeta,
    pub definition: ResourceRef,
    pub device: ResourceRef,
    pub model: Option<ResourceRef>,
    pub enabled: bool,
    pub arguments: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DatasetRecord {
    pub meta: ResourceMeta,
    pub task: ResourceRef,
    pub contract: RobotContract,
    pub path: PathBuf,
    pub episodes: u64,
    pub validation: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelRecord {
    pub meta: ResourceMeta,
    pub contract: RobotContract,
    pub path: PathBuf,
    pub source_job: Option<String>,
    pub training_step: Option<u64>,
    pub provenance: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrchestrationDefinition {
    pub meta: ResourceMeta,
    pub steps: Vec<OrchestrationStep>,
    #[serde(default)]
    pub parameters: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrchestrationStep {
    pub skill: ResourceRef,
    pub arguments: Value,
    pub simulation_stub: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentDefinition {
    pub meta: ResourceMeta,
    pub provider: String,
    pub endpoint: String,
    pub model: String,
    pub system_prompt: String,
    pub skills: Vec<ResourceRef>,
    pub parameters: Value,
}

fn default_llm_provider() -> String {
    "local".into()
}
fn default_max_tool_rounds() -> u32 {
    8
}
fn default_agent_timeout_s() -> u64 {
    60
}
fn default_allowed_safety_tier() -> String {
    "safe_motion".into()
}
fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssemblyRobotBinding {
    SimDevice {
        device: ResourceRef,
    },
    PhysicalFleet {
        robot_id: String,
        fallback_device: ResourceRef,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssemblyLlmConfig {
    /// "local" | "openai-compatible"
    #[serde(default = "default_llm_provider")]
    pub provider: String,
    /// Loopback HTTP (e.g. "http://127.0.0.1:11434/v1") or remote HTTPS (Gate C enforced).
    pub base_url: String,
    /// e.g. "qwen2.5:3b-instruct" or "Qwen/Qwen2.5-3B-Instruct"
    pub model: String,
    /// None for local loopback without auth; otherwise "DOROBOT_ROBOTICS_LLM_API_KEY" or "DOROBOT_VLM_*".
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default = "default_max_tool_rounds")]
    pub maximum_tool_rounds: u32,
    #[serde(default = "default_agent_timeout_s")]
    pub timeout_seconds: u64,
    #[serde(default = "default_allowed_safety_tier")]
    pub allowed_safety_tier: String,
    #[serde(default)]
    pub system_prompt: String,
}

impl AssemblyLlmConfig {
    pub fn validate_gate_c(&self) -> Result<(), String> {
        let base_url = self.base_url.trim();
        if base_url.is_empty() || self.model.trim().is_empty() {
            return Err(
                "E_GATE_C_INVALID_CONFIG: LLM base_url and model must not be empty".into(),
            );
        }
        let parsed = url::Url::parse(base_url)
            .map_err(|e| format!("E_GATE_C_INVALID_ENDPOINT: invalid LLM base_url: {e}"))?;
        match parsed.scheme() {
            "https" => {}
            "http" => {
                if !is_loopback_endpoint(base_url) {
                    return Err(
                        "E_GATE_C_INSECURE_ENDPOINT: non-loopback LLM base_url must use https://"
                            .into(),
                    );
                }
            }
            other => {
                return Err(format!(
                    "E_GATE_C_INVALID_ENDPOINT: unsupported LLM base_url scheme '{other}'"
                ));
            }
        }
        if let Some(raw_key) = self.api_key_env.as_deref() {
            let key = raw_key.trim();
            if !key.is_empty() {
                let valid_chars = key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_');
                let allowed_name = key == "DOROBOT_ROBOTICS_LLM_API_KEY"
                    || key.starts_with("DOROBOT_VLM_");
                if !valid_chars || !allowed_name {
                    return Err(
                        "E_GATE_C_INVALID_ENV: api_key_env must be DOROBOT_ROBOTICS_LLM_API_KEY or DOROBOT_VLM_*"
                            .into(),
                    );
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssemblySensorBusConfig {
    #[serde(default = "default_true")]
    pub enable_readonly_sensors: bool,
    #[serde(default = "default_true")]
    pub pose_odometry: bool,
    #[serde(default = "default_true")]
    pub map_waypoints: bool,
    #[serde(default = "default_true")]
    pub camera_keyframes: bool,
    #[serde(default = "default_true")]
    pub object_detection: bool,
    #[serde(default = "default_true")]
    pub joint_gripper_stillness: bool,
}

impl Default for AssemblySensorBusConfig {
    fn default() -> Self {
        Self {
            enable_readonly_sensors: true,
            pose_odometry: true,
            map_waypoints: true,
            camera_keyframes: true,
            object_detection: true,
            joint_gripper_stillness: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssemblySkillSlotBinding {
    pub slot: crate::whole_body::CapabilitySlot,
    pub skill: ResourceRef,
    #[serde(default)]
    pub task: Option<ResourceRef>,
    #[serde(default)]
    pub model: Option<ResourceRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssemblyProject {
    pub meta: ResourceMeta,
    pub robot: AssemblyRobotBinding,
    pub scene: ResourceRef,
    #[serde(default)]
    pub skill_slots: Vec<AssemblySkillSlotBinding>,
    #[serde(default)]
    pub extra_skills: Vec<ResourceRef>,
    pub llm: AssemblyLlmConfig,
    #[serde(default)]
    pub sensor_bus: AssemblySensorBusConfig,
    #[serde(default)]
    pub backing_agent: Option<ResourceRef>,
    #[serde(default)]
    pub default_prompt: String,
    #[serde(default)]
    pub builtin_sample: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationKind {
    Agent,
    Orchestration,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidationReceipt {
    pub id: String,
    pub kind: ValidationKind,
    pub subject: ResourceRef,
    pub subject_fingerprint: String,
    pub valid: bool,
    pub message: String,
    pub issues: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidationContext {
    pub kind: ValidationKind,
    pub subject: ResourceRef,
    pub fingerprint: String,
    pub document: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LoadedSkill {
    pub skill: ResourceRef,
    pub generation: u64,
    pub job_id: String,
    pub model: Option<ResourceRef>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ResourceStore {
    #[serde(default)]
    pub robot_assets: BTreeMap<String, std::sync::Arc<RobotAsset>>,
    #[serde(default)]
    pub archived_robot_assets: BTreeSet<String>,
    pub devices: BTreeMap<String, DeviceDefinition>,
    pub scenes: BTreeMap<String, SceneDefinition>,
    pub tasks: BTreeMap<String, TaskDefinition>,
    pub skill_definitions: BTreeMap<String, SkillDefinition>,
    pub skill_instances: BTreeMap<String, SkillInstance>,
    #[serde(default)]
    pub skill_activation: BTreeMap<String, bool>,
    /// Stable instance tombstones retain immutable revisions and historical references.
    #[serde(default)]
    pub removed_skill_ids: BTreeSet<String>,
    #[serde(default)]
    pub archived_tasks: BTreeSet<String>,
    #[serde(default)]
    pub archived_scenes: BTreeSet<String>,
    pub datasets: BTreeMap<String, DatasetRecord>,
    pub models: BTreeMap<String, ModelRecord>,
    pub orchestrations: BTreeMap<String, OrchestrationDefinition>,
    #[serde(default)]
    pub agents: BTreeMap<String, AgentDefinition>,
    #[serde(default)]
    pub assembly_projects: BTreeMap<String, AssemblyProject>,
    #[serde(default)]
    pub archived_assembly_projects: BTreeSet<String>,
    /// Monotonic seed marker so cold-start pure-metadata defaults are injected at most once.
    #[serde(default)]
    pub seed_version: u32,
}
impl ResourceStore {
    /// Current workers do not implement imported-body adapters. Keep the immutable catalog
    /// out of every normal G1 request; persistence and UI snapshots retain it in shared Arcs.
    pub fn worker_resources(&self) -> Self {
        let mut resources=self.clone();
        resources.robot_assets.clear();
        resources.archived_robot_assets.clear();
        resources
    }
    /// Configuration stays versioned; permission follows the stable instance ID.
    pub fn skill_is_enabled(&self, reference: &ResourceRef) -> bool {
        if self.removed_skill_ids.contains(&reference.id)
            || !self.skill_instances.contains_key(&reference.key())
        {
            return false;
        }
        self.skill_activation
            .get(&reference.id)
            .copied()
            .unwrap_or_else(|| {
                self.skill_instances
                    .values()
                    .filter(|skill| skill.meta.reference.id == reference.id)
                    .max_by_key(|skill| skill.meta.reference.version)
                    .is_some_and(|skill| skill.enabled)
            })
    }
    pub fn initialize_skill_activation(&mut self) {
        let mut latest = BTreeMap::<String, (u64, bool)>::new();
        for skill in self.skill_instances.values() {
            let entry = latest
                .entry(skill.meta.reference.id.clone())
                .or_insert((0, false));
            if skill.meta.reference.version > entry.0 {
                *entry = (skill.meta.reference.version, skill.enabled);
            }
        }
        for (id, (_, enabled)) in latest {
            self.skill_activation.entry(id).or_insert(enabled);
        }
    }
    pub fn request_skill_refs(&self, request: &JobRequest) -> Vec<ResourceRef> {
        let mut refs = Vec::new();
        if let Some(reference) = &request.skill {
            refs.push(reference.clone());
        }
        if let Some(agent) = request
            .agent
            .as_ref()
            .and_then(|reference| self.agents.get(&reference.key()))
        {
            refs.extend(agent.skills.iter().cloned());
        }
        if let Some(sequence) = request
            .orchestration
            .as_ref()
            .and_then(|reference| self.orchestrations.get(&reference.key()))
        {
            refs.extend(
                sequence
                    .steps
                    .iter()
                    .filter(|step| !step.simulation_stub)
                    .map(|step| step.skill.clone()),
            );
        }
        refs
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOperation {
    LoadScene,
    LoadModel,
    UnloadModel,
    LoadSkill,
    UnloadSkill,
    Collect,
    ValidateDataset,
    CleanDataset,
    PublishDataset,
    TrainRl,
    TrainAct,
    TestModel,
    RunModel,
    InvokeSkill,
    TestAgent,
    ValidateAgent,
    ValidateOrchestration,
    RunOrchestration,
    NativeOperation,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobControl {
    Pause,
    Resume,
    CaptureStart,
    CaptureStop,
    CaptureSave,
    CaptureDiscard,
    Reset,
    Home,
    End,
    Unload,
    Cancel,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobPhase {
    Queued,
    Starting,
    Running,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    Unavailable,
}
impl JobPhase {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Unavailable
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobRequest {
    pub operation: JobOperation,
    pub task: Option<ResourceRef>,
    pub scene: Option<ResourceRef>,
    pub model: Option<ResourceRef>,
    pub dataset: Option<ResourceRef>,
    pub skill: Option<ResourceRef>,
    pub orchestration: Option<ResourceRef>,
    pub robot_id: Option<String>,
    pub parameters: Value,
    #[serde(default)]
    pub agent: Option<ResourceRef>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: String,
    pub generation: u64,
    pub request: JobRequest,
    pub phase: JobPhase,
    pub progress: Option<f64>,
    pub message: String,
    pub log_path: Option<PathBuf>,
    /// None means no business outcome has been observed, including ACK and process exit.
    pub success: Option<bool>,
    pub evidence: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrameDescriptor {
    pub generation: u64,
    pub job_id: String,
    pub frame_index: u64,
    pub simulated_s: f64,
    pub source: String,
    pub cameras: BTreeMap<String, PathBuf>,
    pub joints: BTreeMap<String, f64>,
    pub scene: Value,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RoboticsSnapshot {
    pub revision: u64,
    pub resources: ResourceStore,
    pub jobs: BTreeMap<String, JobRecord>,
    #[serde(default)]
    pub scene_generation: u64,
    #[serde(default)]
    pub resource_generations: BTreeMap<String, u64>,
    pub latest_frame: Option<FrameDescriptor>,
    pub loaded_scene: Option<ResourceRef>,
    pub loaded_models: Vec<ResourceRef>,
    #[serde(default)]
    pub loaded_skills: BTreeMap<String, LoadedSkill>,
    #[serde(default)]
    pub validations: BTreeMap<String, ValidationReceipt>,
    pub controller_owners: BTreeMap<String, String>,
    pub status: String,
    pub worker_available: bool,
    pub data_root: PathBuf,
    #[serde(default)]
    pub robot_import: Option<RobotImportState>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RobotImportState {
    #[serde(default)]
    pub generation: u64,
    pub reference: ResourceRef,
    pub phase: String,
    pub message: String,
}
impl RoboticsSnapshot {
    /// Only the latest saved configuration per ID blocks removal; active jobs use frozen refs.
    pub fn skill_removal_blockers(&self, skill_id: &str) -> Vec<String> {
        let mut blockers = Vec::new();
        for job in self.jobs.values().filter(|job| !job.phase.terminal()) {
            if self
                .resources
                .request_skill_refs(&job.request)
                .iter()
                .any(|r| r.id == skill_id)
            {
                blockers.push(format!(
                    "Stop or cancel job {} ({:?}) and wait for completion",
                    job.id, job.phase
                ));
            }
        }
        for loaded in self
            .loaded_skills
            .values()
            .filter(|loaded| loaded.skill.id == skill_id)
        {
            blockers.push(format!("Unload skill {}", loaded.skill.key()));
        }
        if self
            .resources
            .skill_instances
            .values()
            .find(|skill| skill.meta.reference.id == skill_id)
            .is_some_and(|skill| self.resources.skill_is_enabled(&skill.meta.reference))
        {
            blockers.push(format!(
                "Disable skill {skill_id} after stopping active jobs"
            ));
        }
        let mut latest_agents = BTreeMap::<&str, &AgentDefinition>::new();
        for agent in self.resources.agents.values() {
            let entry = latest_agents
                .entry(&agent.meta.reference.id)
                .or_insert(agent);
            if agent.meta.reference.version > entry.meta.reference.version {
                *entry = agent;
            }
        }
        for agent in latest_agents
            .values()
            .filter(|agent| agent.skills.iter().any(|r| r.id == skill_id))
        {
            blockers.push(format!(
                "Revise Agent {} to remove this skill reference",
                agent.meta.reference.key()
            ));
        }
        let mut latest_sequences = BTreeMap::<&str, &OrchestrationDefinition>::new();
        for sequence in self.resources.orchestrations.values() {
            let entry = latest_sequences
                .entry(&sequence.meta.reference.id)
                .or_insert(sequence);
            if sequence.meta.reference.version > entry.meta.reference.version {
                *entry = sequence;
            }
        }
        for sequence in latest_sequences
            .values()
            .filter(|sequence| sequence.steps.iter().any(|step| step.skill.id == skill_id))
        {
            blockers.push(format!(
                "Revise orchestration {} to remove this skill reference",
                sequence.meta.reference.key()
            ));
        }
        blockers
    }
    pub fn skill_disable_blocker(&self, skill_id: &str) -> Option<&JobRecord> {
        self.jobs.values().find(|job| {
            !job.phase.terminal()
                && self
                    .resources
                    .request_skill_refs(&job.request)
                    .iter()
                    .any(|reference| reference.id == skill_id)
        })
    }
}
#[derive(Clone, Debug)]
pub enum RoboticsIntent {
    Refresh,
    ImportRobot(RobotImportRequest),
    ConfigureRobot(RobotConfigurationRequest),
    SetRobotArchived { asset: ResourceRef, archived: bool },
    DeleteRobotAsset { asset: ResourceRef },
    UpdateRobotAssetMeta { asset: ResourceRef, name: String, profile_id: Option<String> },
    SaveDevice(DeviceDefinition),
    SaveScene(SceneDefinition),
    RenameScene { scene: ResourceRef, name: String },
    SetSceneArchived { scene: ResourceRef, archived: bool },
    DeleteScene { scene: ResourceRef },
    SaveTask(TaskDefinition),
    SetTaskArchived { task: ResourceRef, archived: bool },
    DeleteTask { task: ResourceRef },
    SaveSkill(SkillInstance),
    SetSkillEnabled { skill_id: String, enabled: bool },
    RemoveSkill { skill_id: String },
    SaveAgent(AgentDefinition),
    SaveOrchestration(OrchestrationDefinition),
    SaveAssemblyProject(AssemblyProject),
    SetAssemblyProjectArchived { project: ResourceRef, archived: bool },
    DeleteAssemblyProject { project: ResourceRef },
    ImportDataset(DatasetRecord),
    ImportModel(ModelRecord),
    SubmitJob(JobRequest),
    ControlJob { job_id: String, control: JobControl },
    StopJob(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub runtime_version: String,
    pub project_root: PathBuf,
    pub data_root: PathBuf,
    pub worker_program: Option<PathBuf>,
    pub worker_args: Vec<String>,
    pub worker_root: PathBuf,
    #[serde(default = "default_shutdown_grace_s")]
    pub shutdown_grace_s: u64,
}
fn default_shutdown_grace_s() -> u64 {
    20
}
impl Default for RuntimeConfig {
    fn default() -> Self {
        let project_root = crate::runtime::root();
        let project_root = project_root.canonicalize().unwrap_or(project_root);
        let data_root = std::env::var_os("DOROBOT_ROBOTICS_DATA_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if crate::runtime::resources().is_some() {
                    PathBuf::new()
                } else {
                    project_root.join("workbench-data/robotics")
                }
            });
        let python = project_root.join(if cfg!(windows) {
            ".venv-robotics/Scripts/python.exe"
        } else {
            ".venv-robotics/bin/python"
        });
        let worker_program = std::env::var_os("DOROBOT_ROBOTICS_WORKER")
            .map(PathBuf::from)
            .or(Some(python));
        let worker_args = vec![project_root
            .join("tools/studio_robotics_worker.py")
            .to_string_lossy()
            .into_owned()];
        Self {
            runtime_version: "studio-robotics-v1".into(),
            worker_program,
            worker_args,
            worker_root: project_root.clone(),
            project_root,
            data_root,
            shutdown_grace_s: std::env::var("DOROBOT_ROBOTICS_SHUTDOWN_GRACE_S")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(20)
                .clamp(1, 120),
        }
    }
}
