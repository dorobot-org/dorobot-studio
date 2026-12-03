//! Studio-owned simulation workflows. Independent from the original SO-101 backend.
//! Views only read snapshots and enqueue intents; persistence and workers run off-thread.
mod service;
pub mod robot_assets;
pub use robot_assets::{RobotAsset, RobotImportRequest, RobotConfigurationRequest};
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SceneDefinition {
    pub meta: ResourceMeta,
    pub principal_device: ResourceRef,
    pub contract: RobotContract,
    pub layout: Value,
    pub props: Value,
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
    pub datasets: BTreeMap<String, DatasetRecord>,
    pub models: BTreeMap<String, ModelRecord>,
    pub orchestrations: BTreeMap<String, OrchestrationDefinition>,
    #[serde(default)]
    pub agents: BTreeMap<String, AgentDefinition>,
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
    SaveDevice(DeviceDefinition),
    SaveScene(SceneDefinition),
    SaveTask(TaskDefinition),
    SaveSkill(SkillInstance),
    SetSkillEnabled { skill_id: String, enabled: bool },
    RemoveSkill { skill_id: String },
    SaveAgent(AgentDefinition),
    SaveOrchestration(OrchestrationDefinition),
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
